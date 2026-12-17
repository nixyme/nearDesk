//! Per-peer conversation history: the file- and message log behind the conversation window
//! (task 19 B4, the DragTo interaction model).
//!
//! ## Shape
//!
//! One append-only JSONL file per peer under `config/peers/`: `<id>.conversation.jsonl`, each
//! line one [`ConversationRecord`}] serialized. Readers **fold by `id`, last line wins**, which
//! makes status transitions (`sending` → `sent`, → `interrupted`, …) plain appends — a crash
//! between "the transfer finished" and "the history says so" costs a stale status, never a torn
//! file, and no write ever needs a read-modify-write cycle on the hot path.
//!
//! ## Why this is not another confy store
//!
//! The peer config file is a toml rewritten whole on every change; a conversation is written on
//! every message and every status tick, and the two ends of a transfer write different fields of
//! the same history. A per-file lock serializes appends and compaction (trim to
//! [`MAX_ENTRIES`] oldest-out on append).
//!
//! ## Startup reconciliation
//!
//! Startup reconciles abandoned sends. A process lease distinguishes live writers from
//! interrupted transfers when multiple windows or services use the same profile.

use hbb_common::serde_json;
use hbb_common::{bail, ResultType};
use serde::{Deserialize, Serialize};
use std::io::BufRead;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Agent-readable progress events, kept apart from the display history — see the module docs
/// of [`event_log`].
pub mod event_log;
pub mod contacts;
pub(crate) mod outbox;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(crate) mod images;
mod journal;
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub mod agent;
#[doc(hidden)]
pub mod lan_chat;

/// How many entries a conversation keeps. Older entries are trimmed when a new one arrives;
/// DragTo keeps history as a convenience, not an archive.
pub const MAX_ENTRIES: usize = 1000;

/// Entry kinds. `screenshot` is its own kind, not `file`: the conversation window shows it as
/// the captured image, and the receiving side wants to open it from the inbox.
pub const KIND_TEXT: &str = "text";
/// Formatted text: a safe Markdown subset (bold/italic/code/lists/links).
///
/// A separate kind rather than a flag on `text`, because the rendering decision must be made by
/// the *sender*: a message the sender intended as literal text must never be re-rendered because
/// it happens to contain asterisks.
pub const KIND_MARKDOWN: &str = "markdown";
pub const KIND_FILE: &str = "file";
pub const KIND_FOLDER: &str = "folder";
pub const KIND_SCREENSHOT: &str = "screenshot";

/// Directions and statuses, as stored (and as the UI receives them).
pub const DIR_OUT: &str = "out";
pub const DIR_IN: &str = "in";
pub const STATUS_SENDING: &str = "sending";
pub const STATUS_SENT: &str = "sent";
pub const STATUS_INTERRUPTED: &str = "interrupted";
pub const STATUS_FAILED: &str = "failed";
pub const STATUS_RECEIVED: &str = "received";

/// One history entry as stored on disk and handed to the UI.
#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct ConversationRecord {
    /// Unique within the peer's file. Stable across status appends —
    /// that stability is what last-wins folding keys on.
    pub id: String,
    pub ts: i64,
    pub dir: String,
    pub kind: String,
    /// For text entries, the message itself; empty otherwise.
    pub text: String,
    /// File/folder/screenshot names as shown in the bubble.
    pub items: Vec<String>,
    /// Total bytes when the entry carries files; 0 for text.
    pub size: u64,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) recipient_key: Option<String>,
}


/// The conversation file for a peer, following the peer-config naming rule (base64 for ids
/// with path-forbidden characters). The `.jsonl` extension keeps it out of the peer-config
/// listing, which only reads `.toml`.
fn file_for(id: &str) -> PathBuf {
    peers_dir().join(format!("{}.conversation.jsonl", peer_base(id)))
}

/// Root of the per-peer stores.
///
/// One function so both stores resolve the same way (a peer with two different homes would be
/// split into two). Tests redirect it: writing into the real config directory from a test suite
/// is a bet that the directory is writable by whoever runs the tests, and on a machine where the
/// service created it that bet loses with `Access is denied`.
fn peers_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = test_support::current() {
        return dir;
    }
    hbb_common::config::Config::path(hbb_common::config::PEERS)
}

/// Test-only redirection of [`peers_dir`].
///
/// Thread-local: each test owns one directory, so parallel tests cannot see each other's peers
/// and the suite leaves nothing behind.
#[cfg(test)]
pub(crate) mod test_support {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::sync::Mutex;

    thread_local! {
        static DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    static COUNTER: Mutex<u64> = Mutex::new(0);

    pub(crate) fn current() -> Option<PathBuf> {
        DIR.with(|dir| dir.borrow().clone())
    }

    /// A scratch store root that removes itself and resets the redirection on drop.
    pub struct StoreDir(PathBuf);

    impl StoreDir {
        pub fn new(tag: &str) -> Self {
            let n = {
                let mut counter = COUNTER.lock().unwrap_or_else(|e| e.into_inner());
                *counter += 1;
                *counter
            };
            let dir = std::env::temp_dir().join(format!(
                "neardesk-conversation-{tag}-{}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create store dir");
            DIR.with(|slot| *slot.borrow_mut() = Some(dir.clone()));
            Self(dir)
        }
    }

    impl Drop for StoreDir {
        fn drop(&mut self) {
            super::journal::release_test_writer(&self.0);
            DIR.with(|slot| *slot.borrow_mut() = None);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// The filename stem for a peer id: the id itself when it is safe as a filename, base64
/// otherwise.
///
/// Shared with [`event_log`] so the two per-peer stores cannot disagree about what a peer's
/// files are called — a disagreement here would silently split one peer into two histories.
fn peer_base(id: &str) -> String {
    hbb_common::config::PeerConfig::filename_stem(id)
}

/// Reads a peer's history, folded to one record per id, oldest first.
///
pub fn load(id: &str) -> Vec<ConversationRecord> {
    fold_file(&file_for(id))
}

pub(crate) fn recover_on_startup() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if let Err(error) = std::thread::Builder::new().name("chat-history-recovery".into()).spawn(|| {
            if let Err(error) = journal::recover(&peers_dir()) {
                hbb_common::log::warn!("conversation startup recovery: {error}");
            }
        }) {
            hbb_common::log::warn!("start conversation recovery: {error}");
        }
    });
}

/// Appends one record (assigning id and ts when the caller left them empty) and trims to the
/// cap. Returns the record as stored — the id it assigned is the one later status appends
/// must quote.
pub fn append(id: &str, rec: ConversationRecord) -> ResultType<ConversationRecord> {
    let path = file_for(id);
    let _lock = journal::lock(&path)?;
    append_locked(&path, rec)
}

fn append_locked(path: &std::path::Path, mut rec: ConversationRecord) -> ResultType<ConversationRecord> {
    if rec.id.is_empty() {
        rec.id = uuid::Uuid::new_v4().to_string();
    }
    if rec.ts == 0 {
        rec.ts = now_millis();
    }
    let row = journal::Entry::new(rec, path)?;
    journal::append_row(path, &row)?;
    let rows = journal::entries(path)?;
    if rows.len() > MAX_ENTRIES {
        let mut excess = rows.iter().filter(|e| !outbox::pending(&e.record)).count()
            .saturating_sub(MAX_ENTRIES);
        if excess > 0 {
            let mut retained = Vec::with_capacity(rows.len() - excess);
            for entry in rows {
                if excess == 0 || outbox::pending(&entry.record) {
                    retained.push(entry);
                    continue;
                }
                outbox::keep_receipt(path, &entry.record)?;
                #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
                images::forget_thumbnail(path, &entry.record)?;
                excess -= 1;
            }
            journal::replace_rows(path, &retained)?;
        }
    }
    Ok(row.record)
}

/// Appends a status correction for an existing entry (a full copy of the record with the new
/// status; last-wins folding does the update).
pub fn set_status(id: &str, rec_id: &str, status: &str) -> ResultType<()> {
    let path = file_for(id);
    let _lock = journal::lock(&path)?;
    let mut folded = fold_jsonl(&path, |r: &ConversationRecord| r.id.as_str())?;
    let Some(rec) = folded.iter_mut().find(|r| r.id == rec_id) else {
        bail!("no conversation entry {rec_id} for peer");
    };
    rec.status = status.to_string();
    journal::append_row(&path, &journal::Entry::new(rec.clone(), &path)?)?;
    Ok(())
}

pub fn clear(id: &str) -> ResultType<()> {
    let path = file_for(id);
    let _lock = journal::lock(&path)?;
    if path.exists() {
        std::fs::remove_file(&path)?;
    }
    let receipts = path.with_extension("receipts");
    if receipts.try_exists()? {
        std::fs::remove_dir_all(receipts)?;
    }
    let previews = path.with_extension("previews");
    if previews.try_exists()? { std::fs::remove_dir_all(previews)?; }
    Ok(())
}

fn fold_file(path: &std::path::Path) -> Vec<ConversationRecord> {
    fold_jsonl(path, |record: &ConversationRecord| record.id.as_str()).unwrap_or_default()
}

/// An absent log is a new thread. Other I/O errors must not become a cached empty thread.
fn fold_jsonl<T: serde::de::DeserializeOwned>(
    path: &std::path::Path,
    id: impl Fn(&T) -> &str,
) -> std::io::Result<Vec<T>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut reader = std::io::BufReader::new(file);
    let mut line = Vec::new();
    let mut order = Vec::new();
    let mut slots = std::collections::HashMap::new();
    while reader.read_until(b'\n', &mut line)? != 0 {
        // A crash can leave a torn record. Keep all the other complete records.
        if let Ok(record) = serde_json::from_slice::<T>(&line) {
            if let Some(&slot) = slots.get(id(&record)) {
                order[slot] = record;
            } else {
                slots.insert(id(&record).to_owned(), order.len());
                order.push(record);
            }
        }
        line.clear();
    }
    Ok(order)
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_peer(tag: &str) -> String {
        // A peer id the config path accepts; uniqueness keeps tests independent.
        format!("conv_test_{tag}_{}", std::process::id())
    }

    fn sample(dir: &str, kind: &str) -> ConversationRecord {
        ConversationRecord {
            dir: dir.to_string(),
            kind: kind.to_string(),
            text: if kind == KIND_TEXT { "hello".into() } else { String::new() },
            items: if kind == KIND_TEXT { vec![] } else { vec!["a.bin".into()] },
            size: 128,
            status: STATUS_SENT.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn append_load_roundtrip_and_folding() {
        let _store = test_support::StoreDir::new("round");
        let id = temp_peer("round");
        append(&id, sample(DIR_OUT, KIND_TEXT)).unwrap();
        let mut b = sample(DIR_OUT, KIND_FILE);
        b.status = STATUS_SENDING.to_string();
        let b = append(&id, b).unwrap();
        set_status(&id, &b.id, STATUS_SENT).unwrap();
        let loaded = load(&id);
        assert_eq!(loaded.len(), 2, "two entries");
        assert_eq!(loaded[1].status, STATUS_SENT, "last-wins folds the update in");
        clear(&id).unwrap();
        assert!(load(&id).is_empty());
    }

    #[test]
    fn reads_preserve_active_sends_and_startup_recovers_a_dead_writer() {
        let _store = test_support::StoreDir::new("stale");
        let id = temp_peer("stale");
        let mut rec = sample(DIR_OUT, KIND_FOLDER);
        rec.status = STATUS_SENDING.to_string();
        append(&id, rec).unwrap();
        let root = peers_dir();
        assert_eq!(load(&id)[0].status, STATUS_SENDING);
        journal::recover(&root).unwrap();
        assert_eq!(load(&id)[0].status, STATUS_SENDING);
        journal::release_test_writer(&root);
        journal::recover(&root).unwrap();
        let loaded = load(&id);
        assert_eq!(loaded[0].status, STATUS_INTERRUPTED);
        // and the correction is durable: a fresh load (simulated by reading the fold directly)
        // sees it on disk too.
        assert_eq!(fold_file(&file_for(&id))[0].status, STATUS_INTERRUPTED);
        clear(&id).unwrap();
    }

    #[test]
    fn torn_last_line_does_not_lose_history() {
        let _store = test_support::StoreDir::new("torn");
        let id = temp_peer("torn");
        append(&id, sample(DIR_IN, KIND_TEXT)).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(file_for(&id))
            .unwrap();
        write!(f, "{{\"id\":\"broken").unwrap();
        let loaded = load(&id);
        assert_eq!(loaded.len(), 1, "the good line survives");
        drop(f);
        let next = append(&id, sample(DIR_IN, KIND_TEXT)).unwrap();
        let loaded = load(&id);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[1].id, next.id);
        clear(&id).unwrap();
    }

    #[test]
    fn cap_trims_oldest() {
        let _store = test_support::StoreDir::new("cap");
        let id = temp_peer("cap");
        for i in 0..MAX_ENTRIES + 5 {
            let mut r = sample(DIR_IN, KIND_TEXT);
            r.text = format!("m{i}");
            // distinct ids per entry so nothing folds
            r.id = format!("e{i}");
            r.ts = i as i64;
            append(&id, r).unwrap();
        }
        let loaded = load(&id);
        assert_eq!(loaded.len(), MAX_ENTRIES);
        assert_eq!(loaded[0].text, "m5", "the oldest beyond the cap are gone");
        clear(&id).unwrap();
    }
}
