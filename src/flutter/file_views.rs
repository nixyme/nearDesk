use super::{try_send_close_event, EventToUI, FlutterSession, SessionID, StreamSink};
use crate::ui_session_interface::{io_loop, ConnectionRoundState};
use hbb_common::{anyhow::anyhow, ResultType};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
};

#[derive(Clone)]
pub(super) struct Publisher {
    pub state: Arc<Mutex<ConnectionRoundState>>,
    pub round: u32,
}

impl Publisher {
    pub fn record(&self, name: &str, field: Option<&str>, event: &str) -> Option<MutexGuard<'_, ConnectionRoundState>> {
        let mut state = self.state.lock().unwrap();
        if !state.accepts_file_events(self.round) {
            return None;
        }
        state.file_view_events.get_or_insert_with(Default::default).record(name, field, event);
        Some(state)
    }
}

#[derive(Default)]
pub(crate) struct ReadyEvents {
    transport: Option<String>,
    permissions: BTreeMap<String, String>,
    peer_info: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_views_share_one_worker_and_only_replay_the_current_login() {
        let mut state = ConnectionRoundState::default();
        let first = state.start_idle_file_round().unwrap();
        assert!(state.start_idle_file_round().is_none());
        assert!(!state.accepts_file_events(first));
        state.set_connected();
        assert!(state.accepts_file_events(first));
        let events = state.file_view_events.get_or_insert_with(Default::default);
        events.record("connection_ready", None, "encrypted");
        events.record("permission", Some("file"), "allowed");
        events.record("permission", Some("file"), "revoked");
        events.record("peer_info", None, "logged in");
        assert_eq!(events.ordered().map(|(_, s)| s.as_str()).collect::<Vec<_>>(),
            ["encrypted", "revoked", "logged in"]);
        let second = state.new_round();
        assert!(state.file_view_events.is_none());
        assert!(!state.set_disconnected(first));
        state.set_connected();
        assert!(!state.accepts_file_events(first));
        assert!(state.accepts_file_events(second));
        state.file_view_events = Some(Default::default());
        assert!(state.set_disconnected(second));
        assert!(state.file_view_events.is_none());
        assert!(!state.accepts_file_events(second));
        assert!(state.start_idle_file_round().is_some());
    }
}

impl ReadyEvents {
    pub(super) fn record(&mut self, name: &str, field: Option<&str>, event: &str) {
        match name {
            "connection_ready" => self.transport = Some(event.to_owned()),
            "permission" => {
                if let Some(key) = field {
                    self.permissions.insert(key.to_owned(), event.to_owned());
                }
            }
            "peer_info" => self.peer_info = Some(event.to_owned()),
            _ => {}
        }
    }

    fn ordered(&self) -> impl Iterator<Item = (&str, &String)> {
        self.transport.iter().map(|s| ("connection_ready", s))
            .chain(self.permissions.values().map(|s| ("permission", s)))
            .chain(self.peer_info.iter().map(|s| ("peer_info", s)))
    }
}

pub(super) fn attach(session: &FlutterSession, id: &SessionID, stream: StreamSink<EventToUI>) -> ResultType<()> {
    // Live delivery takes these locks in the same order. A new stream sees each startup
    // event either in the snapshot or in the subsequent broadcast.
    let mut handlers = session.session_handlers.write().unwrap();
    let view = handlers.get_mut(id).ok_or_else(|| anyhow!("File view has closed"))?;
    let mut state = session.connection_round_state.lock().unwrap();
    try_send_close_event(&view.event_stream);
    if state.is_connected() {
        if let Some(events) = &state.file_view_events {
            for (_name, event) in events.ordered() {
                #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
                if _name != "permission" {
                    if let Ok(value) = serde_json::from_str(event) {
                        crate::agent_bridge::operations::event(&id.to_string(), _name, &value);
                    }
                }
                stream.add(EventToUI::Event(event.clone()));
            }
        }
    }
    view.event_stream = Some(stream);
    if let Some(round) = state.start_idle_file_round() {
        let worker = (**session).clone();
        *session.thread.lock().unwrap() = Some(std::thread::spawn(move || io_loop(worker, round)));
    }
    Ok(())
}
