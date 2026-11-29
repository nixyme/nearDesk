//! Observe the shared on-disk inbox; the GUI/connection manager may be another process.
use super::{fail, hash, read_source, Tools, SOURCES};
use neardesk_agent::InboxSource;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

struct Cached {
    len: u64,
    modified: SystemTime,
    checked: Instant,
    digest: String,
}

#[derive(Default)]
pub(super) struct Revisions(Mutex<BTreeMap<PathBuf, Cached>>);

impl Revisions {
    fn file(&self, path: &Path) -> Result<String, String> {
        let meta = match fs::metadata(path) {
            Ok(meta) if meta.is_file() => meta,
            Ok(_) => return Err(fail("source_unavailable", "history path is not a file")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.0.lock().unwrap().remove(path);
                return Ok("missing".into());
            }
            Err(e) => return Err(fail("source_unavailable", e)),
        };
        let modified = meta.modified().map_err(|e| fail("source_unavailable", e))?;
        let mut cache = self.0.lock().unwrap();
        if let Some(cached) = cache.get(path) {
            // Periodically verify content too: replacement may preserve length and mtime.
            if cached.len == meta.len()
                && cached.modified == modified
                && cached.checked.elapsed() < Duration::from_secs(1)
            {
                return Ok(cached.digest.clone());
            }
        }
        let digest = hash(&read_source(path)?);
        cache.insert(
            path.into(),
            Cached {
                len: meta.len(),
                modified,
                checked: Instant::now(),
                digest: digest.clone(),
            },
        );
        Ok(digest)
    }
}

impl InboxSource for Tools {
    fn read_inbox(&self, arguments: &Value) -> Result<Value, String> {
        self.inbox(arguments)
    }

    fn contacts(&self) -> Result<Value, String> {
        self.contacts(&json!({"limit":200}))
    }

    fn revision(&self, peer: Option<&str>) -> Result<String, String> {
        let mut paths = BTreeSet::new();
        if let Some(peer) = peer {
            let peer = self.peer(&json!({"peer":peer}))?;
            for (source, _) in SOURCES {
                paths.insert(self.source(&peer, source)?);
            }
        } else {
            match fs::read_dir(&self.root) {
                Ok(entries) => {
                    for entry in entries {
                        let entry = entry.map_err(|e| fail("source_unavailable", e))?;
                        if SOURCES.iter().any(|(_, suffix)| {
                            entry
                                .file_name()
                                .to_string_lossy()
                                .ends_with(&format!(".{suffix}"))
                        }) {
                            paths.insert(entry.path());
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(fail("source_unavailable", e)),
            }
        }
        let mut revisions = Vec::new();
        for path in paths {
            revisions.push((path.clone(), self.revisions.file(&path)?));
        }
        Ok(hash(
            &serde_json::to_vec(&revisions).map_err(|e| fail("invalid_source", e))?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::test_support::StoreDir;
    use std::io::Write;

    #[test]
    fn observes_external_writes_and_waits_for_complete_records() {
        let _store = StoreDir::new("agent-realtime-external");
        let tools = Tools::new(BTreeMap::new());
        let path = tools.source("peer", "conversation").unwrap();
        let start = tools.inbox(&json!({"peer":"peer"})).unwrap();
        let initial = tools.revision(Some("peer")).unwrap();
        let text = "现场串口日志".repeat(200);
        let record =
            json!({"id":"external","text":text,"dir":"in","kind":"text","status":"received"});
        std::thread::spawn({
            let path = path.clone();
            move || fs::write(path, record.to_string()).unwrap()
        })
        .join()
        .unwrap();
        assert_ne!(initial, tools.revision(Some("peer")).unwrap());
        let args = json!({"peer":"peer","cursor":start["next_cursor"],"max_text_chars":8192});
        let partial = tools.read_inbox(&args).unwrap();
        assert!(partial["records"].as_array().unwrap().is_empty());
        assert_eq!(partial["next_cursor"], start["next_cursor"]);
        let before = tools.revision(None).unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\n")
            .unwrap();
        assert_ne!(before, tools.revision(None).unwrap());
        let read = tools.read_inbox(&args).unwrap();
        assert_eq!(read["records"][0]["preview"], text);
        assert_eq!(read["records"][0]["preview_truncated"], false);
        assert_eq!(read["records"], tools.read_inbox(&args).unwrap()["records"]);
        fs::remove_file(path).unwrap();
        assert!(tools
            .read_inbox(&json!({"peer":"peer","cursor":read["next_cursor"]}))
            .unwrap_err()
            .starts_with("cursor_reset_required:"));
    }

    #[test]
    fn content_recheck_detects_replacement_with_unchanged_metadata() {
        let _store = StoreDir::new("agent-realtime-replace");
        let tools = Tools::new(BTreeMap::new());
        let path = tools.source("peer", "events").unwrap();
        fs::write(&path, b"old\n").unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let before = tools.revision(Some("peer")).unwrap();
        fs::write(&path, b"new\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        tools
            .revisions
            .0
            .lock()
            .unwrap()
            .get_mut(&path)
            .unwrap()
            .checked -= Duration::from_secs(2);
        assert_ne!(before, tools.revision(Some("peer")).unwrap());
    }

    #[test]
    fn resource_tail_is_recent_and_its_cursor_resumes_all_sources() {
        let _store = StoreDir::new("agent-realtime-tail");
        let tools = Tools::new(BTreeMap::new());
        let path = tools.source("peer", "conversation").unwrap();
        fs::write(
            &path,
            (0..25)
                .map(|n| format!("{}\n", json!({"id":n.to_string(),"text":n.to_string()})))
                .collect::<String>(),
        )
        .unwrap();
        let recent = tools
            .read_inbox(&json!({"peer":"peer","tail":true,"limit":20}))
            .unwrap();
        assert_eq!(recent["records"][0]["id"], "5");
        assert_eq!(recent["records"][19]["id"], "24");
        fs::write(
            tools.source("peer", "attachments").unwrap(),
            b"{\"id\":\"file\",\"files\":[\"received.log\"]}\n",
        )
        .unwrap();
        let next = tools
            .read_inbox(&json!({"peer":"peer","cursor":recent["next_cursor"]}))
            .unwrap();
        assert_eq!(next["records"].as_array().unwrap().len(), 1);
        assert_eq!(next["records"][0]["source"], "attachments");
        assert_eq!(
            InboxSource::contacts(&tools).unwrap()["contacts"][0]["inbox_uri"],
            "neardesk://inbox/peer"
        );
    }
}
