//! Per-connection MCP subscriptions and cancellable inbox waits, outside command workers.
use crate::protocol::{self, Revision, SUBSCRIPTION_KEY};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

pub const INBOX_URI: &str = "neardesk://inbox";
const INTERVAL: Duration = Duration::from_millis(100);
const MAX_PENDING: usize = 64;

/// The product owns its history format and cross-process change detection.
pub trait InboxSource: Send + Sync {
    fn read_inbox(&self, arguments: &Value) -> Result<Value, String>;
    fn contacts(&self) -> Result<Value, String>;
    fn revision(&self, peer: Option<&str>) -> Result<String, String>;
}

pub fn inbox_uri(peer: &str) -> String {
    let mut uri = format!("{INBOX_URI}/");
    for byte in peer.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

fn peer_from_uri(uri: &str) -> Result<Option<String>, String> {
    if uri == INBOX_URI {
        return Ok(None);
    }
    let raw = uri
        .strip_prefix(&format!("{INBOX_URI}/"))
        .ok_or("Unknown inbox URI")?;
    if raw.len() > 3 * 1024 { return Err("Inbox contact ID exceeds 1024 bytes".into()); }
    let mut bytes = Vec::new();
    let mut input = raw.bytes();
    while let Some(byte) = input.next() {
        bytes.push(if byte == b'%' {
            let hi = input.next().and_then(|b| (b as char).to_digit(16));
            let lo = input.next().and_then(|b| (b as char).to_digit(16));
            match (hi, lo) {
                (Some(hi), Some(lo)) => (hi * 16 + lo) as u8,
                _ => return Err("Invalid inbox URI escape".into()),
            }
        } else {
            byte
        });
    }
    let peer = String::from_utf8(bytes).map_err(|_| "Invalid inbox URI UTF-8")?;
    if peer.is_empty() || peer.len() > 1024 || inbox_uri(&peer) != uri {
        return Err("Use the canonical inbox URI returned by neardesk_contacts".into());
    }
    Ok(Some(peer))
}

pub(crate) fn definition() -> Value {
    json!({"name":"neardesk_wait",
        "description":"Wait for this contact's new local chat, file receipts or events without blocking command tools. First drain neardesk_inbox and save next_cursor; call this with that cursor and immediately wait again after each reply during remote work. Omit cursor to read retained history first. Returns text in preview (up to 8192 characters per record), content_ref and next_cursor. Follow truncated content with neardesk_record. timeout_ms defaults to 25000, max 30000; timeout returns an empty page with the cursor preserved. Supports notifications/cancelled. Does not mark the human UI read. A host must keep calling or subscribe to resources; MCP cannot itself wake an idle model.",
        "inputSchema":{"type":"object","properties":{
            "peer":{"type":"string","description":"Contact ID or configured fleet alias"},
            "cursor":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":100},
            "timeout_ms":{"type":"integer","minimum":0,"maximum":30000}},
            "required":["peer"],"additionalProperties":false}})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitArgs {
    peer: String,
    cursor: Option<String>,
    limit: Option<usize>,
    timeout_ms: Option<u64>,
}

#[derive(Clone)]
struct Wait {
    id: Value,
    wire: Revision,
    generation: u64,
    peer: String,
    args: Value,
    deadline: Instant,
    revision: Option<String>,
    empty: Option<Value>,
}

#[derive(Clone)]
struct Subscription {
    stream_id: Option<Value>,
    peer: Option<String>,
    generation: u64,
    acknowledged: bool,
    revision: Option<Result<String, String>>,
}

#[derive(Default)]
struct State {
    closed: bool,
    initialized: bool,
    generation: u64,
    waits: BTreeMap<String, Wait>,
    // A legacy subscription is keyed by URI. A modern stream may watch the same URI independently.
    subscriptions: BTreeMap<(Option<String>, String), Subscription>,
    streams: BTreeMap<String, Value>,
}

enum ResourceError {
    Invalid(String),
    Source(String),
    Capacity(&'static str),
}

impl From<String> for ResourceError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

impl From<&str> for ResourceError {
    fn from(message: &str) -> Self {
        Self::Invalid(message.to_owned())
    }
}

impl ResourceError {
    fn response(self, id: &Value, wire: Revision) -> Value {
        let (code, message) = match self {
            Self::Invalid(message) => (-32602, message),
            Self::Source(message) => (-32603, message),
            Self::Capacity(message) => (protocol::BUSY, message.to_owned()),
        };
        protocol::error(id, if wire.modern() { code } else { -32002 }, &message)
    }
}

pub(crate) struct Session {
    source: Arc<dyn InboxSource>,
    state: Mutex<State>,
    changed: Condvar,
}

impl Session {
    pub fn new(source: Arc<dyn InboxSource>) -> Self {
        Self {
            source,
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
        }
    }

    pub fn accepts(&self, message: &Value) -> bool {
        if message["jsonrpc"] != "2.0" {
            return false;
        }
        match message["method"].as_str().unwrap_or_default() {
            "notifications/initialized" | "notifications/cancelled" => true,
            "tools/call" => message["params"]["name"] == "neardesk_wait",
            "subscriptions/listen" | "resources/templates/list" | "resources/subscribe" | "resources/unsubscribe" => true,
            "resources/read" => message["params"]["uri"] != "neardesk://catalog",
            _ => false,
        }
    }

    pub fn pending(&self, id: &str) -> bool {
        let state = self.state.lock().unwrap();
        state.waits.contains_key(id) || state.streams.contains_key(id)
    }

    pub fn handle(&self, message: &Value) -> Option<Value> {
        self.handle_as(message, Revision::Nov2024)
    }

    pub fn handle_as(&self, message: &Value, wire: Revision) -> Option<Value> {
        let method = message["method"].as_str().unwrap_or_default();
        if method == "notifications/initialized" && message.get("id").is_none() {
            self.state.lock().unwrap().initialized = true;
            self.changed.notify_one();
            return None;
        }
        if method == "notifications/cancelled" && message.get("id").is_none() {
            if let Some(id) = protocol::cancelled_request(message) {
                let key = id.to_string();
                let mut state = self.state.lock().unwrap();
                state.waits.remove(&key);
                if state.streams.remove(&key).is_some() {
                    state
                        .subscriptions
                        .retain(|(stream, _), _| stream.as_ref() != Some(&key));
                }
                self.changed.notify_one();
            }
            return None;
        }
        let id = message.get("id")?;
        let result = match method {
            "subscriptions/listen" => {
                return Some(
                    self.listen(id, &message["params"])
                        .unwrap_or_else(|error| error.response(id, wire)),
                )
            }
            "tools/call" => return self.wait(id, &message["params"]["arguments"], wire),
            "resources/templates/list" => Ok(json!({"resourceTemplates":[{
                "uriTemplate":"neardesk://inbox/{peer}","name":"NearDesk contact inbox",
                "description":"Subscribe for changes; read the latest page then use its next_cursor with neardesk_inbox/neardesk_wait to resume without gaps.",
                "mimeType":"application/json"}]})),
            "resources/read" | "resources/subscribe" | "resources/unsubscribe" => {
                self.resource(method, &message["params"])
            }
            _ => return None,
        };
        Some(match result {
            Ok(value) => reply(id, value),
            Err(error) => error.response(id, wire),
        })
    }

    fn listen(&self, id: &Value, params: &Value) -> Result<Value, ResourceError> {
        let filter = params["notifications"]
            .as_object()
            .ok_or("notifications must be an object")?;
        for name in [
            "toolsListChanged",
            "resourcesListChanged",
            "promptsListChanged",
        ] {
            if filter.get(name).is_some_and(|v| !v.is_boolean()) {
                return Err(format!("{name} must be boolean").into());
            }
        }
        let mut watched = BTreeMap::new();
        if let Some(uris) = filter.get("resourceSubscriptions") {
            let uris = uris
                .as_array()
                .filter(|a| a.len() <= MAX_PENDING)
                .ok_or("invalid resourceSubscriptions")?;
            for value in uris {
                let uri = value.as_str().ok_or("subscription URI must be a string")?;
                if uri == INBOX_URI || uri.starts_with("neardesk://inbox/") {
                    let peer = peer_from_uri(uri)?;
                    watched.insert(uri.to_owned(), peer);
                }
            }
        }
        for peer in watched.values() {
            self.source
                .revision(peer.as_deref())
                .map_err(ResourceError::Source)?;
        }
        let mut state = self.state.lock().unwrap();
        let key = id.to_string();
        if state.streams.contains_key(&key) {
            return Err("Duplicate subscription request ID".into());
        }
        if state.closed
            || state.streams.len() >= MAX_PENDING
            || state.subscriptions.len() + watched.len() > MAX_PENDING
        {
            return Err(ResourceError::Capacity(
                "Subscription capacity is unavailable",
            ));
        }
        let mut accepted = json!({});
        if !watched.is_empty() {
            accepted["resourceSubscriptions"] = json!(watched.keys().collect::<Vec<_>>());
        }
        state.streams.insert(key.clone(), id.clone());
        for (uri, peer) in watched {
            state.generation += 1;
            let sub = Subscription {
                stream_id: Some(id.clone()),
                peer,
                generation: state.generation,
                acknowledged: false,
                revision: None,
            };
            state.subscriptions.insert((Some(key.clone()), uri), sub);
        }
        Ok(
            json!({"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged",
            "params":{"_meta":{(SUBSCRIPTION_KEY):id},"notifications":accepted}}),
        )
    }

    fn resource(&self, method: &str, params: &Value) -> Result<Value, ResourceError> {
        let uri = params["uri"].as_str().ok_or("uri is required")?;
        let peer = peer_from_uri(uri)?;
        if method == "resources/unsubscribe" {
            self.state.lock().unwrap().subscriptions.remove(&(None, uri.to_owned()));
            return Ok(json!({}));
        }
        if method == "resources/read" {
            let value = match peer {
                Some(peer) => self.source.read_inbox(
                    &json!({"peer":peer,"tail":true,"limit":20,"max_text_chars":8192}),
                ).map_err(ResourceError::Source)?,
                None => self.source.contacts().map_err(ResourceError::Source)?,
            };
            return Ok(
                json!({"contents":[{"uri":uri,"mimeType":"application/json","text":value.to_string()}]}),
            );
        }
        self.source.revision(peer.as_deref()).map_err(ResourceError::Source)?;
        let mut state = self.state.lock().unwrap();
        let key = (None, uri.to_owned());
        if state.subscriptions.contains_key(&key) {
            return Ok(json!({}));
        }
        if state.subscriptions.len() >= MAX_PENDING {
            return Err(ResourceError::Capacity("subscription_limit: unsubscribe an unused inbox first"));
        }
        state.generation += 1;
        let generation = state.generation;
        // An initial update closes the race between a previous read and subscribing.
        state.subscriptions.insert(
            key,
            Subscription {
                stream_id: None,
                peer,
                generation,
                acknowledged: false,
                revision: None,
            },
        );
        self.changed.notify_one();
        Ok(json!({}))
    }

    pub fn after_reply(&self, request: &Value) {
        if request["method"] == "subscriptions/listen" {
            let key = request["id"].to_string();
            let mut state = self.state.lock().unwrap();
            for ((stream, _), sub) in &mut state.subscriptions {
                if stream.as_ref() == Some(&key) {
                    sub.acknowledged = true;
                }
            }
            self.changed.notify_one();
            return;
        }
        if request["method"] != "resources/subscribe" {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if let Some(subscription) = request["params"]["uri"]
            .as_str()
            .and_then(|uri| state.subscriptions.get_mut(&(None, uri.to_owned())))
        {
            subscription.acknowledged = true;
            self.changed.notify_one();
        }
    }

    fn wait(&self, id: &Value, arguments: &Value, wire: Revision) -> Option<Value> {
        let args = match serde_json::from_value::<WaitArgs>(arguments.clone()) {
            Ok(args) if !args.peer.is_empty() && args.peer.len() <= 1024
                && args.cursor.as_ref().map_or(true, |c| c.len() <= 4096)
                && (1..=100).contains(&args.limit.unwrap_or(20))
                && args.timeout_ms.unwrap_or(25000) <= 30000 => args,
            _ => return Some(tool_reply(id, Err("bad_args: expected peer, optional cursor, limit 1..100 and timeout_ms 0..30000".into()))),
        };
        let mut state = self.state.lock().unwrap();
        if state.waits.len() >= MAX_PENDING || state.waits.contains_key(&id.to_string()) {
            return Some(tool_reply(
                id,
                Err(
                    "wait_limit: finish or cancel an existing wait; request IDs must be unique"
                        .into(),
                ),
            ));
        }
        state.generation += 1;
        let generation = state.generation;
        let wait = Wait {
            wire,
            id: id.clone(),
            generation,
            peer: args.peer.clone(),
            args: json!({"peer":args.peer,"cursor":args.cursor,"limit":args.limit.unwrap_or(20),"max_text_chars":8192}),
            deadline: Instant::now() + Duration::from_millis(args.timeout_ms.unwrap_or(25000)),
            revision: None,
            empty: None,
        };
        state.waits.insert(id.to_string(), wait);
        self.changed.notify_one();
        None
    }

    pub fn close(&self, emit: impl Fn(Value)) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.waits.clear();
        state.subscriptions.clear();
        for id in std::mem::take(&mut state.streams).into_values() {
            emit(Revision::Jul2026.result(reply(&id, json!({"_meta":{(SUBSCRIPTION_KEY):id}}))));
        }
        self.changed.notify_one();
    }

    pub fn run(&self, emit: impl Fn(Value)) {
        loop {
            self.poll(&emit);
            let mut state = self.state.lock().unwrap();
            if state.closed {
                break;
            }
            if state.waits.is_empty() && !state.subscriptions.values()
                .any(|s| s.acknowledged && (state.initialized || s.stream_id.is_some())) {
                state = self.changed.wait(state).unwrap();
            } else {
                state = self.changed.wait_timeout(state, INTERVAL).unwrap().0;
            }
            if state.closed {
                break;
            }
        }
    }

    fn poll(&self, emit: &impl Fn(Value)) {
        let (waits, subscriptions) = {
            let state = self.state.lock().unwrap();
            if state.closed {
                return;
            }
            (
                state.waits.clone(),
                state
                    .subscriptions
                    .iter()
                    .filter(|(_, s)| s.acknowledged && (state.initialized || s.stream_id.is_some()))
                    .map(|(k, s)| (k.clone(), s.clone()))
                    .collect::<BTreeMap<_, _>>(),
            )
        };
        let mut revisions = BTreeMap::new();
        for (key, subscription) in subscriptions {
            let uri = &key.1;
            let revision = revisions
                .entry(subscription.peer.clone())
                .or_insert_with(|| self.source.revision(subscription.peer.as_deref()));
            if subscription.revision.as_ref() == Some(revision) {
                continue;
            }
            let mut state = self.state.lock().unwrap();
            if let Some(current) = state.subscriptions.get_mut(&key) {
                if current.generation == subscription.generation {
                    current.revision = Some(revision.clone());
                    let mut params = json!({"uri":uri});
                    if let Some(stream) = &current.stream_id {
                        params["_meta"][SUBSCRIPTION_KEY] = stream.clone();
                    }
                    emit(
                        json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":params}),
                    );
                }
            }
        }
        for (key, mut wait) in waits {
            let revision = revisions
                .entry(Some(wait.peer.clone()))
                .or_insert_with(|| self.source.revision(Some(&wait.peer)));
            let timed_out = Instant::now() >= wait.deadline;
            if revision.as_ref().ok() == wait.revision.as_ref()
                && wait.empty.is_some()
                && !timed_out
            {
                continue;
            }
            let result = match revision {
                Err(error) => Err(error.clone()),
                Ok(revision) => {
                    wait.revision = Some(revision.clone());
                    self.source.read_inbox(&wait.args)
                }
            };
            let mut state = self.state.lock().unwrap();
            if !state
                .waits
                .get(&key)
                .is_some_and(|current| current.generation == wait.generation)
            {
                continue;
            }
            match result {
                Ok(mut page) => {
                    let has_records = page["records"].as_array().is_some_and(|r| !r.is_empty());
                    if has_records || timed_out {
                        page["timed_out"] = json!(!has_records);
                        state.waits.remove(&key);
                        emit(wait.wire.result(tool_reply(&wait.id, Ok(page))));
                    } else {
                        wait.args["cursor"] = page["next_cursor"].clone();
                        wait.empty = Some(page);
                        state.waits.insert(key, wait);
                    }
                }
                Err(error) => {
                    state.waits.remove(&key);
                    emit(wait.wire.result(tool_reply(&wait.id, Err(error))));
                }
            }
        }
    }
}

fn reply(id: &Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}
fn tool_reply(id: &Value, result: Result<Value, String>) -> Value {
    reply(id, crate::surface::tool_result(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nearlink_fleet::{agent::Agent, FleetHub};
    use std::{
        io::{self, BufReader, Read, Write},
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
    };

    #[derive(Default)]
    struct Inbox(AtomicUsize);
    impl InboxSource for Inbox {
        fn read_inbox(&self, args: &Value) -> Result<Value, String> {
            if args["cursor"] == "stale" {
                return Err("cursor_reset_required: replaced".into());
            }
            let current = self.0.load(Ordering::SeqCst);
            let since = args["cursor"]
                .as_str()
                .unwrap_or("0")
                .parse::<usize>()
                .unwrap();
            Ok(
                json!({"records": if current > since { vec![json!({"id":current,"preview":"板子已重启"})] } else { vec![] },"next_cursor":current.to_string()}),
            )
        }
        fn contacts(&self) -> Result<Value, String> {
            Ok(json!({"contacts":[{"peer":"test","inbox_uri":inbox_uri("test")}]}))
        }
        fn revision(&self, _: Option<&str>) -> Result<String, String> {
            Ok(self.0.load(Ordering::SeqCst).to_string())
        }
    }
    struct Client;
    impl crate::ClientTools for Client {
        fn definitions(&self) -> Vec<Value> {
            vec![]
        }
        fn call(&self, _: &str, _: &Value) -> Option<Result<Value, String>> {
            None
        }
    }
    struct Input(mpsc::Receiver<Vec<u8>>, io::Cursor<Vec<u8>>);
    impl Read for Input {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            if self.1.position() as usize == self.1.get_ref().len() {
                match self.0.recv() {
                    Ok(value) => self.1 = io::Cursor::new(value),
                    Err(_) => return Ok(0),
                }
            }
            self.1.read(bytes)
        }
    }
    struct Output(mpsc::Sender<Value>, Vec<u8>);
    impl Write for Output {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.1.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            let value = serde_json::from_slice(&self.1).unwrap();
            self.1.clear();
            self.0
                .send(value)
                .map_err(|_| io::ErrorKind::BrokenPipe.into())
        }
    }
    fn call(session: &Session, id: i64, method: &str, params: Value) -> Option<Value> {
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let reply = session.handle(&request);
        session.after_reply(&request);
        reply
    }
    fn page(reply: &Value) -> Value {
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    #[test]
    fn concurrent_streams_acknowledge_and_cancel_independently() {
        let cases = crate::interop_tests::examples();
        let inbox = Arc::new(Inbox::default());
        let session = Session::new(inbox.clone());
        let messages = Mutex::new(Vec::new());
        let emit = |v| messages.lock().unwrap().push(v);
        let listen = &cases["listen"];
        assert_eq!(
            session.handle_as(listen, Revision::Jul2026).unwrap(),
            cases["acknowledged"]
        );
        let mut other = listen.clone();
        other["id"] = json!(7);
        let ack = session.handle_as(&other, Revision::Jul2026).unwrap();
        assert_eq!(ack["params"]["_meta"][SUBSCRIPTION_KEY], 7);
        assert!(ack["params"]["notifications"]
            .get("toolsListChanged")
            .is_none());
        session.poll(&emit);
        assert!(messages.lock().unwrap().is_empty());
        session.after_reply(listen);
        session.poll(&emit);
        assert_eq!(*messages.lock().unwrap(), vec![cases["updated"].clone()]);
        messages.lock().unwrap().clear();
        session.after_reply(&other);
        session.poll(&emit);
        assert_eq!(
            messages.lock().unwrap()[0]["params"]["_meta"][SUBSCRIPTION_KEY],
            7
        );
        messages.lock().unwrap().clear();

        assert!(session.handle(&cases["cancel"]).is_none());
        assert!(!session.pending(&listen["id"].to_string()));
        inbox.0.fetch_add(1, Ordering::SeqCst);
        session.poll(&emit);
        session.close(&emit);
        let out = messages.lock().unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["method"], "notifications/resources/updated");
        assert_eq!(out[0]["params"]["_meta"][SUBSCRIPTION_KEY], 7);
        let mut closed = cases["closed"].clone();
        closed["id"] = json!(7);
        closed["result"]["_meta"][SUBSCRIPTION_KEY] = json!(7);
        assert_eq!(out[1], closed);
    }

    #[test]
    fn subscriptions_initialize_unsubscribe_and_reconnect_without_advancing_a_cursor() {
        let inbox = Arc::new(Inbox::default());
        let session = Session::new(inbox.clone());
        let messages = Mutex::new(Vec::new());
        let emit = |v| messages.lock().unwrap().push(v);
        assert_eq!(
            inbox_uri("peer@domain:21116"),
            "neardesk://inbox/peer%40domain%3A21116"
        );
        assert_eq!(peer_from_uri(&inbox_uri("对端")), Ok(Some("对端".into())));
        assert!(peer_from_uri("neardesk://inbox/%oops").is_err());
        let subscribe = json!({"jsonrpc":"2.0","id":1,"method":"resources/subscribe","params":{"uri":inbox_uri("test")}});
        session.handle(&subscribe).unwrap();
        session.poll(&emit);
        assert!(messages.lock().unwrap().is_empty());
        inbox.0.store(1, Ordering::SeqCst);
        session.handle(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        session.poll(&emit);
        assert!(messages.lock().unwrap().is_empty());
        session.after_reply(&subscribe);
        session.poll(&emit);
        assert_eq!(messages.lock().unwrap().len(), 1);
        assert_eq!(
            messages.lock().unwrap()[0]["method"],
            "notifications/resources/updated"
        );
        session.poll(&emit);
        assert_eq!(messages.lock().unwrap().len(), 1);
        let read = call(
            &session,
            2,
            "resources/read",
            json!({"uri":inbox_uri("test")}),
        )
        .unwrap();
        let content: Value =
            serde_json::from_str(read["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(content["records"][0]["preview"], "板子已重启");
        call(
            &session,
            3,
            "resources/unsubscribe",
            json!({"uri":inbox_uri("test")}),
        );
        inbox.0.store(2, Ordering::SeqCst);
        session.poll(&emit);
        assert_eq!(messages.lock().unwrap().len(), 1);
        let other = Session::new(inbox);
        for current in [&session, &other] {
            call(
                current,
                4,
                "tools/call",
                json!({"name":"neardesk_wait","arguments":{"peer":"test","cursor":"0"}}),
            );
            current.poll(&emit);
        }
        let messages = messages.lock().unwrap();
        assert_eq!(page(&messages[1])["records"], page(&messages[2])["records"]);
    }

    #[test]
    fn waits_timeout_cancel_and_report_cursor_gaps() {
        let session = Session::new(Arc::new(Inbox::default()));
        let messages = Mutex::new(Vec::new());
        let emit = |v| messages.lock().unwrap().push(v);
        call(
            &session,
            1,
            "tools/call",
            json!({"name":"neardesk_wait","arguments":{"peer":"test","cursor":"0","timeout_ms":0}}),
        );
        session.poll(&emit);
        assert_eq!(page(&messages.lock().unwrap()[0])["timed_out"], true);
        assert_eq!(page(&messages.lock().unwrap()[0])["next_cursor"], "0");
        call(
            &session,
            2,
            "tools/call",
            json!({"name":"neardesk_wait","arguments":{"peer":"test","cursor":"0"}}),
        );
        session.handle(
            &json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}}),
        );
        session.poll(&emit);
        assert_eq!(messages.lock().unwrap().len(), 1);
        call(
            &session,
            3,
            "tools/call",
            json!({"name":"neardesk_wait","arguments":{"peer":"test","cursor":"stale"}}),
        );
        session.poll(&emit);
        assert_eq!(
            page(&messages.lock().unwrap()[1])["code"],
            "cursor_reset_required"
        );
        assert!(session.state.lock().unwrap().waits.is_empty());
    }

    #[test]
    fn malformed_cancellation_leaves_waits_and_subscriptions_active() {
        let session = Session::new(Arc::new(Inbox::default()));
        let stream = crate::interop_tests::examples()["listen"].clone();
        session.handle_as(&stream, Revision::Jul2026).unwrap();
        call(
            &session,
            42,
            "tools/call",
            json!({"arguments":{"peer":"test","cursor":"0"}}),
        );
        for id in [json!(42), stream["id"].clone()] {
            for invalid in [
                json!({"requestId":id,"reason":11}),
                json!({"requestId":id,"_meta":[]}),
                json!({"requestId":id,"_meta":{(SUBSCRIPTION_KEY):false}}),
            ] {
                let message =
                    json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":invalid});
                assert!(session.handle(&message).is_none());
                assert!(session.pending(&id.to_string()));
            }
            let valid = json!({"jsonrpc":"2.0","method":"notifications/cancelled",
                "params":{"requestId":id,"reason":"closing this view","_meta":{}}});
            assert!(session.handle(&valid).is_none());
            assert!(!session.pending(&id.to_string()));
        }
    }

    #[test]
    fn blocked_stdout_allows_a_later_request_to_be_cancelled() {
        struct PausedOutput {
            output: Output,
            first_flush: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
        }
        impl Write for PausedOutput {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.output.write(bytes)
            }
            fn flush(&mut self) -> io::Result<()> {
                if let Some((paused, resume)) = self.first_flush.take() {
                    paused.send(()).unwrap();
                    resume.recv_timeout(Duration::from_secs(8)).unwrap();
                }
                self.output.flush()
            }
        }

        let (send, input) = mpsc::sync_channel(0);
        let (out, replies) = mpsc::channel();
        let (paused, writing) = mpsc::channel();
        let (resume, gate) = mpsc::channel();
        let output = PausedOutput {
            output: Output(out, Vec::new()),
            first_flush: Some((paused, gate)),
        };
        let server = std::thread::spawn(move || {
            crate::mcp::serve(
                Agent::new(FleetHub::new(16)),
                BufReader::new(Input(input, io::Cursor::new(Vec::new()))),
                output,
            )
        });
        let mut call = crate::interop_tests::examples()["peers"].clone();
        call["id"] = json!("first");
        send.send(format!("{call}\n").into_bytes()).unwrap();
        writing.recv_timeout(Duration::from_secs(4)).unwrap();

        let (processed, received) = mpsc::channel();
        let client = std::thread::spawn(move || {
            call["id"] = json!("second");
            send.send(format!("{call}\n").into_bytes()).unwrap();
            let cancel = json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"second"}});
            send.send(format!("{cancel}\n").into_bytes()).unwrap();
            // This zero-capacity send completes once the reader has processed the preceding cancellation.
            let marker = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
            send.send(format!("{marker}\n").into_bytes()).unwrap();
            processed.send(()).unwrap();
        });
        let consumed_while_paused = received.recv_timeout(Duration::from_secs(4));
        resume.send(()).unwrap();
        client.join().unwrap();
        server.join().unwrap().unwrap();
        assert!(consumed_while_paused.is_ok());
        let output: Vec<_> = replies.try_iter().collect();
        assert_eq!(output.len(), 1, "{output:?}");
        assert_eq!(output[0]["id"], "first");
    }

    #[test]
    fn full_stdio_queue_reuses_cancelled_slots_before_workers_finish() {
        use crate::mcp::CONCURRENCY;

        struct BlockingTools {
            entered: mpsc::Sender<usize>,
            gate: Arc<(Mutex<bool>, Condvar)>,
        }
        impl crate::ClientTools for BlockingTools {
            fn definitions(&self) -> Vec<Value> {
                vec![json!({"name":"fixture_echo","inputSchema":{"type":"object"}})]
            }

            fn call(&self, name: &str, args: &Value) -> Option<Result<Value, String>> {
                if name != "fixture_echo" {
                    return None;
                }
                let number = args["number"].as_u64().unwrap() as usize;
                self.entered.send(number).unwrap();
                if args["block"] == true {
                    let (flag, ready) = &*self.gate;
                    let (open, _) = ready
                        .wait_timeout_while(flag.lock().unwrap(), Duration::from_secs(10), |open| {
                            !*open
                        })
                        .unwrap();
                    if !*open {
                        return Some(Err("fixture gate timed out".into()));
                    }
                }
                Some(Ok(json!(number)))
            }
        }

        let (send, input) = mpsc::channel();
        let (output, receive) = mpsc::channel();
        let (entered, invocations) = mpsc::channel();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let tools = Arc::new(BlockingTools {
            entered,
            gate: gate.clone(),
        });
        let server = std::thread::spawn(move || {
            crate::mcp::serve_with_client(
                Agent::new(FleetHub::new(16)),
                Some(tools),
                BufReader::new(Input(input, io::Cursor::new(Vec::new()))),
                Output(output, Vec::new()),
            )
        });
        let cases = crate::interop_tests::examples();
        let write = |msg: &Value| send.send(format!("{msg}\n").into_bytes()).unwrap();
        let enqueue = |id: usize, block: bool| {
            let mut msg = cases["peers"].clone();
            msg["id"] = json!(id);
            msg["params"]["name"] = json!("fixture_echo");
            msg["params"]["arguments"] = json!({"number":id,"block":block});
            write(&msg);
        };
        let read = || receive.recv_timeout(Duration::from_secs(4)).unwrap();

        for id in 0..CONCURRENCY {
            enqueue(id, true);
        }
        let mut executing: Vec<_> = (0..CONCURRENCY)
            .map(|_| invocations.recv_timeout(Duration::from_secs(4)).unwrap())
            .collect();
        executing.sort_unstable();
        assert_eq!(executing, (0..CONCURRENCY).collect::<Vec<_>>());
        let full = CONCURRENCY * 3;
        for id in CONCURRENCY..=full {
            enqueue(id, false);
        }
        let busy = read();
        assert_eq!(busy["id"], full);
        assert_eq!(busy["error"]["code"], protocol::BUSY);
        assert_eq!(busy["error"]["data"]["executed"], false);

        let cancelled = |params: Value| {
            write(&json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":params}))
        };
        cancelled(json!({"requestId":CONCURRENCY}));
        cancelled(json!({"requestId":0}));
        cancelled(json!({"requestId":CONCURRENCY+1,"reason":55}));
        enqueue(full + 1, false);
        let mut fence = cases["discover"].clone();
        fence["id"] = json!("fence");
        write(&fence);
        let before_release = read();
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        drop(send);
        server.join().unwrap().unwrap();
        assert_eq!(before_release["id"], "fence", "{before_release}");
        let mut replies: Vec<usize> = receive
            .try_iter()
            .map(|message| {
                assert_eq!(message["result"]["isError"], false, "{message}");
                let id = message["id"].as_u64().unwrap() as usize;
                assert_eq!(page(&message), json!(id));
                id
            })
            .collect();
        replies.sort_unstable();
        let expected: Vec<_> = (1..=full + 1)
            .filter(|&id| id != CONCURRENCY && id != full)
            .collect();
        assert_eq!(replies, expected);
        let invoked: Vec<_> = invocations.try_iter().collect();
        assert!(!invoked.contains(&CONCURRENCY));
        assert!(!invoked.contains(&full));
    }

    #[test]
    fn stdio_waits_do_not_starve_tools_and_eof_cancels_pending_reception() {
        let inbox = Arc::new(Inbox::default());
        let (send, input) = mpsc::channel();
        let (output, receive) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let source = inbox.clone();
        let server = std::thread::spawn(move || {
            let result = crate::mcp::serve_with_client_events(
                Agent::new(FleetHub::new(16)),
                Arc::new(Client),
                source,
                BufReader::new(Input(input, io::Cursor::new(Vec::new()))),
                Output(output, Vec::new()),
            );
            done.send(result).unwrap();
        });
        let write = |v: Value| send.send(format!("{v}\n").into_bytes()).unwrap();
        let read = || receive.recv_timeout(Duration::from_secs(3)).unwrap();
        write(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}}));
        assert_eq!(
            read()["result"]["capabilities"]["resources"]["subscribe"],
            true
        );
        write(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        for id in 10..42 {
            write(
                json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"neardesk_wait","arguments":{"peer":"test","cursor":"0"}}}),
            );
        }
        write(
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"fleet_peers"}}),
        );
        assert_eq!(read()["id"], 2);
        inbox.0.store(1, Ordering::SeqCst);
        let mut ids = Vec::new();
        for _ in 10..42 {
            let reply = read();
            assert_eq!(page(&reply)["records"][0]["preview"], "板子已重启");
            assert_eq!(page(&reply)["timed_out"], false);
            ids.push(reply["id"].as_i64().unwrap());
        }
        ids.sort();
        assert_eq!(ids, (10..42).collect::<Vec<_>>());
        write(
            json!({"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":"neardesk_wait","arguments":{"peer":"test","cursor":"1","timeout_ms":30000}}}),
        );
        drop(send);
        finished
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        server.join().unwrap();
    }
}
