//! Selection is a hint to the existing owner (which may be the tray process).
//! Only the owner's verified contact set can create a dial, never a hint alone.
use super::{dir, ssh, Arc, BTreeSet, Duration, SystemTime};
use hbb_common::tokio::{
    self,
    sync::{watch, OwnedSemaphorePermit, Semaphore},
};
use std::{fs, path::PathBuf, sync::Mutex};

const FOCUS: &str = "focus";
const ONLINE: &str = "online";
const TTL: Duration = Duration::from_secs(90);

fn hint(name: &str, ids: &str) {
    static WRITE: Mutex<()> = Mutex::new(());
    if ids.len() > 8192 || !ids.split(',').all(ssh::valid_id) {
        return;
    }
    let Ok(_lock) = WRITE.lock() else { return };
    let path = dir().join(name);
    if name == FOCUS
        && fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(2))
        && fs::read_to_string(&path).is_ok_and(|s| s == ids)
    {
        return;
    }
    let _ = neardesk_update::atomic_write(&path, ids.as_bytes());
}

pub(crate) fn focus(id: &str) {
    if ssh::valid_id(id) {
        hint(FOCUS, id);
    }
}

pub(crate) fn returned_online(ids: &str) {
    hint(ONLINE, ids);
}

pub(super) fn just_selected(id: &str) -> bool {
    let path = dir().join(FOCUS);
    fs::symlink_metadata(&path).is_ok_and(|m| {
        m.is_file()
            && m.len() == id.len() as u64
            && m.modified()
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age < Duration::from_secs(5))
    }) && fs::read_to_string(path).is_ok_and(|s| s == id)
}

// There is one worker per contact, at most LIMIT in total. A new selection
// need not wait for either background work or a previous selection to time out.
pub(super) enum Admission {
    Selected,
    Background { _permit: OwnedSemaphorePermit },
}

pub(super) async fn admit(
    cancel: &mut watch::Receiver<bool>,
    wake: &mut watch::Receiver<bool>,
    permits: &Arc<Semaphore>,
) -> Option<Admission> {
    loop {
        if *cancel.borrow() || cancel.has_changed().is_err() {
            return None;
        }
        if *wake.borrow_and_update() {
            return Some(Admission::Selected);
        }
        tokio::select! {
            biased;
            _ = cancel.changed() => return None,
            permit = permits.clone().acquire_owned() => return Some(Admission::Background { _permit: permit.ok()? }),
            result = wake.changed() => if result.is_err() { return None; },
        }
    }
}

pub(super) struct Hints {
    root: PathBuf,
    events: tokio::sync::mpsc::Receiver<()>,
    seen: [Option<SystemTime>; 2],
    focus: Option<(String, SystemTime)>,
}

impl Hints {
    pub fn new(root: PathBuf) -> Self {
        let (tx, events) = tokio::sync::mpsc::channel(1);
        let _ = crate::composition_reload::directory_events(&root).and_then(|mut next| {
            std::thread::Builder::new()
                .name("standby-selection".into())
                .spawn(move || {
                    while next().is_ok() && !tx.is_closed() {
                        let _ = tx.try_send(());
                    }
                })
        });
        let mut hints = Self {
            root,
            events,
            seen: [None; 2],
            focus: None,
        };
        hints.read();
        hints
    }

    pub fn active(&self) -> Option<String> {
        self.focus
            .as_ref()
            .filter(|(_, t)| t.elapsed().is_ok_and(|age| age < TTL))
            .map(|(id, _)| id.clone())
    }

    fn read(&mut self) -> BTreeSet<String> {
        let mut changed = BTreeSet::new();
        for (i, name) in [FOCUS, ONLINE].into_iter().enumerate() {
            let path = self.root.join(name);
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let Ok(modified) = meta.modified() else {
                continue;
            };
            if self.seen[i] == Some(modified) || !meta.is_file() || meta.len() > 8192 {
                continue;
            }
            let Ok(age) = modified.elapsed() else {
                continue;
            };
            if age >= TTL {
                continue;
            }
            let Ok(raw) = fs::read_to_string(path) else {
                continue;
            };
            self.seen[i] = Some(modified);
            if name == FOCUS && ssh::valid_id(&raw) {
                self.focus = Some((raw.clone(), modified));
            }
            changed.extend(
                raw.split(',')
                    .filter(|id| ssh::valid_id(id))
                    .map(str::to_owned),
            );
        }
        changed
    }

    pub async fn wait(&mut self) -> BTreeSet<String> {
        let refresh = tokio::time::sleep(Duration::from_secs(30));
        tokio::pin!(refresh);
        loop {
            tokio::select! {
                _ = &mut refresh => return self.read(),
                Some(()) = self.events.recv() => {
                    let changes = self.read();
                    if !changes.is_empty() { return changes; }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn selecting_a_queued_peer_bypasses_offline_dials_and_respects_revocation() {
        let (stop, mut cancel) = watch::channel(false);
        let (focus, mut wake) = watch::channel(false);
        let permits = Arc::new(Semaphore::new(0));
        let select = async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            focus.send_replace(true);
        };
        let (permit, _) = tokio::join!(admit(&mut cancel, &mut wake, &permits), select);
        assert!(matches!(permit, Some(Admission::Selected)));
        let second = tokio::time::timeout(
            Duration::from_millis(1),
            admit(&mut cancel, &mut wake, &permits),
        )
        .await
        .unwrap();
        assert!(matches!(second, Some(Admission::Selected)));
        stop.send_replace(true);
        assert!(admit(&mut cancel, &mut wake, &permits).await.is_none());
    }

    #[tokio::test]
    async fn tray_observes_atomic_writes_ignores_tickets_and_expires_selection() {
        let tmp = tempfile::tempdir().unwrap();
        let mut hints = Hints::new(tmp.path().to_owned());
        for (name, ids) in [(FOCUS, "selected"), (ONLINE, "a,b")] {
            neardesk_update::atomic_write(&tmp.path().join("ticket.json"), b"{}").unwrap();
            neardesk_update::atomic_write(&tmp.path().join(name), ids.as_bytes()).unwrap();
            let changed = tokio::time::timeout(Duration::from_secs(2), hints.wait())
                .await
                .unwrap();
            assert_eq!(changed, ids.split(',').map(str::to_owned).collect());
            assert_eq!(hints.active().as_deref(), Some("selected"));
        }
        hints.focus.as_mut().unwrap().1 = SystemTime::now() - TTL;
        assert_eq!(hints.active(), None);
    }
}
