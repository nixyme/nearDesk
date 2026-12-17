//! The workspace polls summaries every two seconds. Other windows and the connection
//! manager can change any of these files without going through this process.
use super::{badges, event_log, preferences, revision, thread, ConversationRecord, PeerConfig};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

type Stamp = Option<(u64, SystemTime, Option<SystemTime>)>;
const MAX_AGE: Duration = Duration::from_secs(30);
const MAX_ROWS: usize = 500;
const MAX_ROW_BYTES: usize = 16 * 1024;

struct Row {
    files: [PathBuf; 3],
    stamps: [Stamp; 3],
    loaded: Instant,
    json: Arc<str>,
}

lazy_static::lazy_static! {
    static ref ROWS: Mutex<HashMap<String, Row>> = Default::default();
}

fn stamp(path: &Path) -> io::Result<Stamp> {
    match fs::metadata(path) {
        Ok(m) => Ok(Some((m.len(), m.modified()?, m.created().ok()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn stamps(files: &[PathBuf; 3]) -> io::Result<[Stamp; 3]> {
    Ok([stamp(&files[0])?, stamp(&files[1])?, stamp(&files[2])?])
}

fn row(
    rows: &Mutex<HashMap<String, Row>>,
    peer: &str,
    files: [PathBuf; 3],
    now: Instant,
    load: impl FnOnce() -> io::Result<String>,
) -> io::Result<Arc<str>> {
    let Ok(before) = stamps(&files) else {
        return load().map(Into::into);
    };
    if let Some(hit) = rows.lock().unwrap().get(peer) {
        if now.saturating_duration_since(hit.loaded) < MAX_AGE
            && hit.files == files
            && hit.stamps == before
        {
            return Ok(hit.json.clone());
        }
    }
    let json = Arc::<str>::from(load()?);
    // Ignore observations that crossed a write. A bounded lifetime also refreshes
    // same-size replacements on filesystems with coarse or preserved timestamps.
    if json.len() <= MAX_ROW_BYTES && stamps(&files).ok() == Some(before) {
        let mut rows = rows.lock().unwrap();
        if rows.len() >= MAX_ROWS && !rows.contains_key(peer) {
            rows.retain(|_, r| now.saturating_duration_since(r.loaded) < MAX_AGE);
        }
        if rows.len() < MAX_ROWS || rows.contains_key(peer) {
            rows.insert(
                peer.to_owned(),
                Row {
                    files,
                    stamps: before,
                    loaded: now,
                    json: json.clone(),
                },
            );
        }
    }
    Ok(json)
}

// The contact list renders one line. Its preview must stay small even when the
// full conversation holds a long message or hundreds of attachment names.
fn preview(mut record: ConversationRecord) -> ConversationRecord {
    fn shorten(value: &mut String, chars: usize) {
        if let Some((end, _)) = value.char_indices().nth(chars) {
            value.truncate(end);
            value.push('…');
        }
    }
    shorten(&mut record.text, 160);
    let more_items = record.items.len() > 6;
    record.items.truncate(6);
    for name in &mut record.items {
        shorten(name, 80);
    }
    if more_items {
        record.items.push("…".into());
    }
    record
}

pub(super) fn read(peers: &[String]) -> String {
    let mut response = String::from("{\"contacts\":[");
    for (i, peer) in peers.iter().enumerate() {
        let files = [
            super::super::file_for(peer),
            event_log::events_file(peer),
            PeerConfig::path(peer),
        ];
        let summary = row(&ROWS, peer, files, Instant::now(), || {
            let mut entries = thread(peer)?;
            let (seen, muted) = preferences(peer)?;
            let (unread, attention) = badges(&entries, |record| {
                seen.get(&record.id).is_some_and(|s| *s == revision(record))
            });
            Ok(serde_json::json!({
                "peer": peer, "unread": unread, "attention": attention,
                "agent_queued": entries.iter().rev().find(|row| row.recipient_key.is_some() &&
                    row.status == super::super::outbox::QUEUED).map(|row| &row.id),
                "muted": muted, "latest": entries.pop().map(preview),
            })
            .to_string())
        });
        if i != 0 {
            response.push(',');
        }
        match summary {
            Ok(json) => response.push_str(&json),
            Err(_) => response.push_str(
                &serde_json::json!({"peer": peer, "error": "无法读取联系人记录"}).to_string(),
            ),
        }
    }
    response.push_str("],\"watch_root\":");
    response.push_str(&serde_json::json!(super::super::peers_dir()).to_string());
    response.push('}');
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn idle_polls_reuse_only_stable_summaries_from_the_same_store() {
        let _store = super::super::super::test_support::StoreDir::new("inbox-cache");
        let root = super::super::super::peers_dir();
        let files = [
            root.join("history"),
            root.join("events"),
            root.join("profile"),
        ];
        let rows = Mutex::default();
        let loads = Cell::new(0);
        let query = |files: &[PathBuf; 3], now| {
            row(&rows, "peer", files.clone(), now, || {
                loads.set(loads.get() + 1);
                Ok(loads.get().to_string())
            })
            .unwrap()
        };
        let now = Instant::now();
        assert_eq!(&*query(&files, now), "1");
        assert_eq!(&*query(&files, now), "1");
        for (i, file) in files.iter().enumerate() {
            fs::write(file, b"new data").unwrap();
            assert_eq!(query(&files, now).as_ref(), (i + 2).to_string());
        }
        fs::remove_file(&files[1]).unwrap();
        assert_eq!(&*query(&files, now), "5");
        assert_eq!(&*query(&files, now + MAX_AGE), "6");
        let mut other = files.clone();
        other[1] = root.join("other-events");
        assert_eq!(&*query(&other, now + MAX_AGE), "7");
    }

    #[test]
    fn a_write_overlapping_the_read_does_not_freeze_a_partial_summary() {
        let _store = super::super::super::test_support::StoreDir::new("inbox-race");
        let root = super::super::super::peers_dir();
        let files = [
            root.join("history"),
            root.join("events"),
            root.join("profile"),
        ];
        let rows = Mutex::default();
        let now = Instant::now();
        row(&rows, "peer", files.clone(), now, || {
            fs::write(&files[0], b"new message").unwrap();
            Ok("old".into())
        })
        .unwrap();
        assert_eq!(
            row(&rows, "peer", files, now, || Ok("new".into()))
                .unwrap()
                .as_ref(),
            "new"
        );
    }
}
