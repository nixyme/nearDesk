//! Structured progress events: how the centre agent learns what a human did.
//!
//! ## Why this is not in the conversation history
//!
//! The conversation file ([`super`]) is a *display* store: it is trimmed to a thousand entries,
//! it folds status transitions, and its shape is what the window renders. This store is a
//! *contract* store:
//!
//! - an agent must be able to answer "what is waiting for me" without parsing chat text;
//! - the events are correlated with an operation (`task_id`) — the fleet layer's request id —
//!   so "B machine's engineer says the board is plugged in" attaches to the right step;
//! - a display history that drops its oldest entries must not silently drop unread work.
//!
//! Different lifetimes, different consumers, so different files. Both live beside each other
//! under `config/peers/` and share the peer filename rule (see `super::peer_base`), because a
//! peer with two different names would be split into two people.
//!
//! ## The roles are fixed here, not by the caller
//!
//! [`post`] refuses a role outside [`ROLES`]. The HTTP/MCP surface that will expose this store
//! must not accept a `role` from a request body — an agent that could post as `human-remote`
//! could fabricate a human's sign-off, which is exactly the kind of authority
//! requirement 09 forbids. Enforcing it in the store as well as at the edge means a new caller
//! out of policy cannot quietly widen the contract.
//!
//! ## Delivery is the transport's job; this store is durable and idempotent
//!
//! Events are appended locally on the machine that produced them, keyed by **the thread** — the
//! other party's peer id. When a transport delivers an event, the receiving side re-posts it
//! under the sender's id (its own view of the same thread); because ids are preserved, the
//! replay is idempotent and the two logs converge without a merge protocol.
//!
//! Whether an event reached the other end is a delivery-status question that belongs to the
//! conversation transport (task 30 S2); this module answers "what is on record here, and what
//! has the agent already seen". Appending an event whose `id` already exists replaces it (last
//! wins), so a replay after a reconnect cannot duplicate a human's report.

use hbb_common::serde_json::{self, Value};
use hbb_common::{bail, ResultType};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Mutex;

/// How many events one peer keeps. Large because this is a work log rather than a chat view;
/// trimming only starts at this count.
pub const MAX_EVENTS_PER_PEER: usize = 5000;

/// Rewrite only when the file grows past this; folding the whole file on every post would make
/// typing a message read the archive each time.
const TRIM_THRESHOLD_BYTES: u64 = 4 * 1024 * 1024;

/// Who produced an event.
pub const ROLE_CONTROLLER: &str = "human-controller";
/// A human sitting at the remote machine.
pub const ROLE_REMOTE: &str = "human-remote";
/// The centre agent. Never a human.
pub const ROLE_AGENT: &str = "agent";

/// Every role the store accepts.
pub const ROLES: &[&str] = &[ROLE_CONTROLLER, ROLE_REMOTE, ROLE_AGENT];

/// A plain note from either side.
pub const KIND_NOTE: &str = "note";
/// Partial progress, e.g. "step 2 of 4".
pub const KIND_PROGRESS: &str = "progress";
/// The remote human finished the requested action.
pub const KIND_DONE: &str = "done";
/// The remote human cannot continue; `message` says why.
pub const KIND_BLOCKED: &str = "blocked";
/// The remote human needs an authorization decision before touching something.
pub const KIND_NEED_APPROVAL: &str = "need_approval";
/// A human asked for a screenshot (or is waiting for one to be sent).
pub const KIND_REQUEST_SCREENSHOT: &str = "request_screenshot";
/// The agent asking a human to do something.
pub const KIND_AGENT_INSTRUCTION: &str = "agent_instruction";

/// Every event kind this version knows.
pub const KINDS: &[&str] = &[
    KIND_NOTE,
    KIND_PROGRESS,
    KIND_DONE,
    KIND_BLOCKED,
    KIND_NEED_APPROVAL,
    KIND_REQUEST_SCREENSHOT,
    KIND_AGENT_INSTRUCTION,
];

/// One progress event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Event {
    /// Unique per producer: `{ts_millis}-{counter}`. Replaying the same id is a no-op.
    #[serde(default)]
    pub id: String,
    /// Unix milliseconds.
    #[serde(default)]
    pub ts: i64,
    /// The peer this event belongs to (the machine, not the person).
    pub peer: String,
    /// One of [`ROLES`].
    pub role: String,
    /// One of [`KINDS`].
    pub kind: String,
    /// The operation this reports on — the fleet layer's request id when one exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Free-form step label ("flash firmware", "step 2/4").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// Human-readable line shown in the window.
    #[serde(default)]
    pub message: String,
    /// Optional structured payload (a blocked reason code, a screenshot path, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl Event {
    /// An event with no id or timestamp yet; [`post`] assigns both.
    pub fn new(peer: impl Into<String>, role: impl Into<String>, kind: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            ts: 0,
            peer: peer.into(),
            role: role.into(),
            kind: kind.into(),
            task_id: None,
            step: None,
            message: String::new(),
            data: None,
        }
    }

    /// A report from the human at the remote machine.
    pub fn remote(peer: impl Into<String>, kind: impl Into<String>, message: impl Into<String>) -> Self {
        let mut event = Self::new(peer, ROLE_REMOTE, kind);
        event.message = message.into();
        event
    }

    /// A message from the centre agent.
    pub fn agent(peer: impl Into<String>, kind: impl Into<String>, message: impl Into<String>) -> Self {
        let mut event = Self::new(peer, ROLE_AGENT, kind);
        event.message = message.into();
        event
    }

    /// With the operation this event belongs to.
    pub fn with_task(mut self, task_id: impl Into<String>) -> Self {
        self.task_id = Some(task_id.into());
        self
    }

    /// With a step label.
    pub fn at_step(mut self, step: impl Into<String>) -> Self {
        self.step = Some(step.into());
        self
    }

    /// With a structured payload.
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// Where the event file for a peer lives.
pub fn events_file(peer: &str) -> PathBuf {
    super::peers_dir().join(format!("{}.events.jsonl", super::peer_base(peer)))
}

/// Where the agent's read cursor lives (one file, all peers).
pub fn cursor_file() -> PathBuf {
    super::peers_dir().join("agent-inbox.json")
}

static ID_COUNTER: Mutex<u64> = Mutex::new(0);

fn fresh_id(ts: i64) -> String {
    let c = {
        let mut guard = ID_COUNTER.lock().unwrap();
        *guard += 1;
        *guard
    };
    format!("{ts}-{c}")
}

/// Appends an event, assigning id and timestamp when absent.
///
/// Returns the event as stored — the id is what a caller must quote if it later needs to refer
/// to this report.
pub fn post(mut event: Event) -> ResultType<Event> {
    if event.peer.trim().is_empty() {
        bail!("an event needs a peer");
    }
    if !ROLES.contains(&event.role.as_str()) {
        bail!("unknown event role {:?} (known: {ROLES:?})", event.role);
    }
    if !KINDS.contains(&event.kind.as_str()) {
        bail!("unknown event kind {:?} (known: {KINDS:?})", event.kind);
    }
    if event.ts == 0 {
        event.ts = super::now_millis();
    }
    if event.id.is_empty() {
        event.id = fresh_id(event.ts);
    }
    let path = events_file(&event.peer);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut line = serde_json::to_string(&event)?;
    line.push('\n');
    {
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
        file.write_all(line.as_bytes())?;
        file.sync_data().ok();
    }
    if std::fs::metadata(&path).map(|m| m.len() >= TRIM_THRESHOLD_BYTES).unwrap_or(false) {
        trim(&path);
    }
    Ok(event)
}

/// Reads one peer's events, folded by id (last wins), in `(ts, id)` order.
pub fn load(peer: &str) -> Vec<Event> {
    let mut events = fold_file(&events_file(peer));
    sort_events(&mut events);
    events
}

/// Every peer's events, folded and ordered, filtered to those the agent has not seen.
///
/// Peers are discovered from the files on disk, so a peer that has never been marked seen
/// (`cursor` absent) contributes all of its events.
pub fn unseen() -> Vec<Event> {
    let cursor = read_cursor();
    let mut all = Vec::new();
    for peer in peers_with_events() {
        let last = cursor.peers.get(&peer).cloned();
        for event in load(&peer) {
            if last.as_ref().map(|c| after(&event, c)).unwrap_or(true) {
                all.push(event);
            }
        }
    }
    all.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));
    all
}

/// How many events are waiting for the agent, across all peers.
pub fn unseen_count() -> usize {
    unseen().len()
}

/// Marks one peer's events seen through `(ts, id)`.
///
/// Passing the last event returned by [`unseen`] is the normal use; a smaller cursor is honoured
/// too, which makes "mark these five as read" expressible.
pub fn mark_seen(peer: &str, ts: i64, id: &str) -> ResultType<()> {
    let mut cursor = read_cursor();
    let entry = cursor
        .peers
        .entry(peer.to_string())
        .or_insert_with(|| Cursor { ts, id: id.to_string() });
    if (ts, id) > (entry.ts, entry.id.as_str()) {
        *entry = Cursor {
            ts,
            id: id.to_string(),
        };
    }
    write_cursor(&cursor)
}

/// Marks every currently-unseen event as seen. Returns how many were marked.
pub fn mark_all_seen() -> ResultType<usize> {
    let pending = unseen();
    let mut by_peer: BTreeMap<String, (i64, String)> = BTreeMap::new();
    for event in &pending {
        let entry = by_peer
            .entry(event.peer.clone())
            .or_insert_with(|| (event.ts, event.id.clone()));
        if (event.ts, event.id.as_str()) > (entry.0, entry.1.as_str()) {
            *entry = (event.ts, event.id.clone());
        }
    }
    for (peer, (ts, id)) in &by_peer {
        mark_seen(peer, *ts, id)?;
    }
    Ok(pending.len())
}

/// Removes one peer's event log.
pub fn clear(peer: &str) -> ResultType<()> {
    let path = events_file(peer);
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// The agent's position in each peer's log.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Cursor {
    /// Unix milliseconds of the last seen event.
    pub ts: i64,
    /// Id of the last seen event (tie-break for events in the same millisecond).
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CursorFile {
    #[serde(default = "cursor_version")]
    version: u32,
    #[serde(default)]
    peers: BTreeMap<String, Cursor>,
}

impl Default for CursorFile {
    fn default() -> Self {
        Self {
            version: cursor_version(),
            peers: BTreeMap::new(),
        }
    }
}

fn cursor_version() -> u32 {
    1
}

fn read_cursor() -> CursorFile {
    let Ok(text) = std::fs::read_to_string(cursor_file()) else {
        return CursorFile::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn write_cursor(cursor: &CursorFile) -> ResultType<()> {
    let path = cursor_file();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string(cursor)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// `true` when `event` sorts after the cursor.
fn after(event: &Event, cursor: &Cursor) -> bool {
    (event.ts, event.id.as_str()) > (cursor.ts, cursor.id.as_str())
}

fn sort_events(events: &mut [Event]) {
    events.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));
}

fn fold_file(path: &std::path::Path) -> Vec<Event> {
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut order: Vec<Event> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for line in std::io::BufReader::new(file).lines().map_while(Result::ok) {
        match serde_json::from_str::<Event>(&line) {
            Ok(event) => {
                if let Some(&slot) = index.get(&event.id) {
                    order[slot] = event;
                } else {
                    index.insert(event.id.clone(), order.len());
                    order.push(event);
                }
            }
            Err(_) => {
                // A torn last line from a crash mid-append is noise; the rest of the file is
                // still a valid log.
            }
        }
    }
    order
}

fn trim(path: &std::path::Path) {
    let mut events = fold_file(path);
    if events.len() <= MAX_EVENTS_PER_PEER {
        return;
    }
    sort_events(&mut events);
    let kept = &events[events.len() - MAX_EVENTS_PER_PEER..];
    let tmp = path.with_extension("jsonl.tmp");
    let Ok(mut file) = std::fs::File::create(&tmp) else {
        return;
    };
    for event in kept {
        if writeln!(file, "{}", serde_json::to_string(event).unwrap_or_default()).is_err() {
            return;
        }
    }
    file.sync_data().ok();
    let _ = std::fs::rename(&tmp, path);
}

/// Peers that have an event file on disk.
fn peers_with_events() -> Vec<String> {
    let dir = super::peers_dir();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut peers = HashSet::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(stem) = name.strip_suffix(".events.jsonl") else {
            continue;
        };
        peers.insert(decode_peer(stem));
    }
    let mut peers: Vec<String> = peers.into_iter().collect();
    peers.sort();
    peers
}

/// Inverse of `super::peer_base` for names the base64 rule produced.
fn decode_peer(stem: &str) -> String {
    let Some(encoded) = stem.strip_prefix("base64_") else {
        return stem.to_string();
    };
    use hbb_common::base64::Engine;
    match hbb_common::base64::engine::general_purpose::STANDARD.decode(encoded) {
        Ok(bytes) => String::from_utf8(bytes).unwrap_or_else(|_| stem.to_string()),
        Err(_) => stem.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::test_support::StoreDir;

    /// A scratch store plus a peer id for it.
    fn setup(tag: &str) -> (StoreDir, String) {
        (StoreDir::new(tag), format!("peer-{tag}"))
    }

    #[test]
    fn post_and_load_round_trip() {
        let (_store, peer) = setup("roundtrip");
        let stored = post(
            Event::remote(&peer, KIND_DONE, "board flashed")
                .with_task("req-7")
                .at_step("flash"),
        )
        .unwrap();
        assert!(!stored.id.is_empty());
        assert!(stored.ts > 0);

        let loaded = load(&peer);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0], stored);
        assert_eq!(loaded[0].role, ROLE_REMOTE);
        assert_eq!(loaded[0].task_id.as_deref(), Some("req-7"));
        assert_eq!(loaded[0].step.as_deref(), Some("flash"));
    }

    #[test]
    fn replaying_an_id_replaces_instead_of_duplicating() {
        let (_store, peer) = setup("dedup");
        let first = post(Event::remote(&peer, KIND_PROGRESS, "step 1")).unwrap();
        let mut replay = first.clone();
        replay.message = "step 1 (corrected)".into();
        post(replay).unwrap();
        let loaded = load(&peer);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].message, "step 1 (corrected)");
    }

    #[test]
    fn roles_outside_policy_are_refused() {
        let (_store, peer) = setup("role");
        let mut forged = Event::new(&peer, ROLE_REMOTE, KIND_DONE);
        forged.role = "admin".into();
        assert!(post(forged).is_err());

        let mut unknown_kind = Event::remote(&peer, KIND_DONE, "x");
        unknown_kind.kind = "whatever".into();
        assert!(post(unknown_kind).is_err());
    }

    #[test]
    fn unseen_starts_at_everything_and_stops_after_marking() {
        let (_store, peer) = setup("unseen");
        let a = post(Event::remote(&peer, KIND_PROGRESS, "working")).unwrap();
        let b = post(Event::remote(&peer, KIND_DONE, "done")).unwrap();

        let pending = unseen();
        assert!(pending.iter().any(|e| e.id == a.id));
        assert!(pending.iter().any(|e| e.id == b.id));
        assert_eq!(unseen_count(), 2);

        mark_seen(&peer, a.ts, &a.id).unwrap();
        let pending = unseen();
        assert!(!pending.iter().any(|e| e.id == a.id), "seen event came back");
        assert!(pending.iter().any(|e| e.id == b.id), "unseen event was skipped");

        assert_eq!(mark_all_seen().unwrap(), 1);
        assert!(unseen().is_empty());
    }

    #[test]
    fn the_inbox_spans_peers_and_keeps_order() {
        let (_store, _) = setup("inbox");
        let first = post(Event::remote("peer-a", KIND_NOTE, "from a")).unwrap();
        let second = post(Event::remote("peer-b", KIND_NOTE, "from b")).unwrap();
        let pending = unseen();
        let ids: Vec<&str> = pending.iter().map(|e| e.id.as_str()).collect();
        let pos_first = ids.iter().position(|id| *id == first.id).unwrap();
        let pos_second = ids.iter().position(|id| *id == second.id).unwrap();
        assert!(pos_first < pos_second, "events must be in (ts, id) order");
    }

    #[test]
    fn a_cursor_from_the_same_millisecond_still_advances() {
        let (_store, peer) = setup("same-ms");
        let mut first = Event::remote(&peer, KIND_PROGRESS, "one");
        first.ts = 1_700_000_000_000;
        first.id = "1700000000000-1".into();
        let mut second = Event::remote(&peer, KIND_PROGRESS, "two");
        second.ts = 1_700_000_000_000;
        second.id = "1700000000000-2".into();
        post(first.clone()).unwrap();
        post(second.clone()).unwrap();

        mark_seen(&peer, first.ts, &first.id).unwrap();
        let pending: Vec<String> = unseen().into_iter().map(|e| e.id).collect();
        assert!(pending.contains(&second.id), "same-millisecond sibling was skipped");
        assert!(!pending.contains(&first.id));

        mark_seen(&peer, second.ts, &second.id).unwrap();
        assert!(unseen().is_empty());
    }

    #[test]
    fn a_tear_toward_the_cursor_does_not_resurrect_seen_work() {
        let (_store, peer) = setup("cursor-monotonic");
        let first = post(Event::remote(&peer, KIND_NOTE, "a")).unwrap();
        mark_seen(&peer, first.ts, &first.id).unwrap();
        // A stale cursor must not move backwards.
        mark_seen(&peer, 1, "0-1").unwrap();
        assert!(unseen().is_empty(), "cursor moved backwards");
    }

    #[test]
    fn a_torn_line_does_not_lose_the_log() {
        let (_store, peer) = setup("torn");
        let stored = post(Event::remote(&peer, KIND_NOTE, "kept")).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(events_file(&peer))
            .unwrap();
        file.write_all(b"{\"peer\": \"trunc").unwrap();
        let loaded = load(&peer);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, stored.id);
    }

    #[test]
    fn ids_with_path_characters_survive_the_filename_rule() {
        let (_store, _) = setup("weird-id");
        // Peer ids can contain characters a filename cannot; the store must still find its own
        // files, and the inbox scan must decode the name back to the original id.
        let weird = "peer:x/y".to_string();
        let stored = post(Event::remote(weird.clone(), KIND_NOTE, "weird id")).unwrap();
        let loaded = load(&weird);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, stored.id);
        assert!(unseen().iter().any(|e| e.id == stored.id));
    }
}
