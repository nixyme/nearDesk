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
//! the same history. JSONL with last-wins folding gives each of those a single `write_line`, no
//! locking beyond the file append, and a natural cap enforcement (trim to
//! [`MAX_ENTRIES`] oldest-out on append).
//!
//! ## Startup reconciliation
//!
//! An entry left `sending` by a previous process can never complete: the job it described is
//! gone. The first [`load`] per peer per process rewrites such entries to `interrupted`, so the
//! UI never shows a transfer as in-flight that no one is driving.

use hbb_common::serde_json;
use hbb_common::{bail, ResultType};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
/// How many entries a conversation keeps. Older entries are trimmed when a new one arrives;
/// DragTo keeps history as a convenience, not an archive.
pub const MAX_ENTRIES: usize = 1000;

/// Entry kinds. `screenshot` is its own kind, not `file`: the conversation window shows it as
/// the captured image, and the receiving side wants to open it from the inbox.
pub const KIND_TEXT: &str = "text";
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
    /// Unique within the peer's file: `{ts_millis}-{counter}`. Stable across status appends —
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
}

static RECONCILED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static ID_COUNTER: Mutex<u64> = Mutex::new(0);

/// The conversation file for a peer, following the peer-config naming rule (base64 for ids
/// with path-forbidden characters). The `.jsonl` extension keeps it out of the peer-config
/// listing, which only reads `.toml`.
fn file_for(id: &str) -> PathBuf {
    let forbidden = id.bytes().any(|b| {
        matches!(b, b'<' | b'>' | b':' | b'/' | b'\\' | b'|' | b'?' | b'*')
    });
    let name = if forbidden {
        // Same alphabet and padding as the peer-config decoder expects (sodiumoxide's
        // "Original" variant and base64 0.22's STANDARD agree).
        use hbb_common::base64::Engine;
        format!(
            "base64_{}",
            hbb_common::base64::engine::general_purpose::STANDARD.encode(id.as_bytes())
        )
    } else {
        id.to_string()
    };
    hbb_common::config::Config::path(hbb_common::config::PEERS).join(format!("{name}.conversation.jsonl"))
}

/// Reads a peer's history, folded to one record per id, oldest first.
///
/// `sending` entries from previous processes are reconciled to `interrupted` on the first load
/// per peer per process (see the module doc); the rewrite is what makes the correction durable.
pub fn load(id: &str) -> Vec<ConversationRecord> {
    let path = file_for(id);
    let folded = fold_file(&path);
    let needs_reconcile = folded
        .iter()
        .any(|r| r.status == STATUS_SENDING);
    if !needs_reconcile {
        return folded;
    }
    let mut first = true;
    {
        let mut guard = RECONCILED.lock().unwrap();
        let set = guard.get_or_insert_with(HashSet::new);
        first = set.insert(id.to_string());
    }
    let mut records = folded;
    if first {
        for r in records.iter_mut() {
            if r.status == STATUS_SENDING {
                r.status = STATUS_INTERRUPTED.to_string();
            }
        }
        rewrite(&path, &records);
    } else {
        for r in records.iter_mut() {
            if r.status == STATUS_SENDING {
                r.status = STATUS_INTERRUPTED.to_string();
            }
        }
    }
    records
}

/// Appends one record (assigning id and ts when the caller left them empty) and trims to the
/// cap. Returns the record as stored — the id it assigned is the one later status appends
/// must quote.
pub fn append(id: &str, mut rec: ConversationRecord) -> ResultType<ConversationRecord> {
    if rec.id.is_empty() {
        rec.id = fresh_id();
    }
    if rec.ts == 0 {
        rec.ts = now_millis();
    }
    let path = file_for(id);
    let mut line = serde_json::to_string(&rec)?;
    line.push('\n');
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
        f.write_all(line.as_bytes())?;
        f.sync_data().ok();
    }
    trim(&path);
    Ok(rec)
}

/// Appends a status correction for an existing entry (a full copy of the record with the new
/// status; last-wins folding does the update).
pub fn set_status(id: &str, rec_id: &str, status: &str) -> ResultType<()> {
    let path = file_for(id);
    let mut folded = fold_file(&path);
    let Some(rec) = folded.iter_mut().find(|r| r.id == rec_id) else {
        bail!("no conversation entry {rec_id} for peer");
    };
    rec.status = status.to_string();
    let line = serde_json::to_string(rec)?;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
    writeln!(f, "{line}")?;
    Ok(())
}

pub fn clear(id: &str) -> ResultType<()> {
    let path = file_for(id);
    if path.exists() {
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

fn fold_file(path: &std::path::Path) -> Vec<ConversationRecord> {
    let Ok(f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut order: Vec<ConversationRecord> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for line in std::io::BufReader::new(f).lines().map_while(Result::ok) {
        match serde_json::from_str::<ConversationRecord>(&line) {
            Ok(rec) => {
                if seen.insert(rec.id.clone()) {
                    order.push(rec);
                } else if let Some(existing) = order.iter_mut().find(|r| r.id == rec.id) {
                    *existing = rec;
                }
            }
            Err(_) => {
                // A torn last line (crash mid-append) is history noise, not a reason to lose
                // the rest of the file.
            }
        }
    }
    order
}

fn trim(path: &std::path::Path) {
    let folded = fold_file(path);
    if folded.len() > MAX_ENTRIES {
        let kept = &folded[folded.len() - MAX_ENTRIES..];
        rewrite(path, kept);
    }
}

fn rewrite(path: &std::path::Path, records: &[ConversationRecord]) {
    let tmp = path.with_extension("jsonl.tmp");
    let Ok(mut f) = std::fs::File::create(&tmp) else {
        return;
    };
    for r in records {
        if writeln!(f, "{}", serde_json::to_string(r).unwrap_or_default()).is_err() {
            return;
        }
    }
    f.sync_data().ok();
    let _ = std::fs::rename(&tmp, path);
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn fresh_id() -> String {
    let c = {
        let mut g = ID_COUNTER.lock().unwrap();
        *g += 1;
        *g
    };
    format!("{}-{c}", now_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let id = temp_peer("round");
        let a = append(&id, sample(DIR_OUT, KIND_TEXT)).unwrap();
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
    fn stale_sending_is_interrupted_on_load() {
        let id = temp_peer("stale");
        let mut rec = sample(DIR_OUT, KIND_FOLDER);
        rec.status = STATUS_SENDING.to_string();
        append(&id, rec).unwrap();
        let loaded = load(&id);
        assert_eq!(loaded[0].status, STATUS_INTERRUPTED);
        // and the correction is durable: a fresh load (simulated by reading the fold directly)
        // sees it on disk too.
        assert_eq!(fold_file(&file_for(&id))[0].status, STATUS_INTERRUPTED);
        clear(&id).unwrap();
    }

    #[test]
    fn torn_last_line_does_not_lose_history() {
        let id = temp_peer("torn");
        append(&id, sample(DIR_IN, KIND_TEXT)).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(file_for(&id))
            .unwrap();
        write!(f, "{{\"id\":\"broken").unwrap();
        let loaded = load(&id);
        assert_eq!(loaded.len(), 1, "the good line survives");
        clear(&id).unwrap();
    }

    #[test]
    fn cap_trims_oldest() {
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
