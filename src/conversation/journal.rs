use super::{fold_jsonl, ConversationRecord, STATUS_INTERRUPTED, STATUS_SENDING};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

#[derive(Serialize, Deserialize)]
pub(super) struct Entry {
    #[serde(flatten)]
    pub record: ConversationRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    writer: Option<uuid::Uuid>,
}

fn lock_file(path: &Path) -> io::Result<File> {
    File::options().read(true).write(true).create(true).truncate(false).open(path)
}

pub(super) fn lock(log: &Path) -> io::Result<File> {
    let parent = log.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let file = lock_file(&log.with_extension("lock"))?;
    FileExt::lock_exclusive(&file)?;
    Ok(file)
}

static WRITERS: OnceLock<Mutex<HashMap<PathBuf, File>>> = OnceLock::new();

fn writer_file(root: &Path, id: uuid::Uuid) -> PathBuf {
    root.join(format!(".chat-writer-{id}.lock"))
}

impl Entry {
    pub fn new(record: ConversationRecord, path: &Path) -> io::Result<Self> {
        let mut writer = None;
        if record.status == STATUS_SENDING {
            static ID: OnceLock<uuid::Uuid> = OnceLock::new();
            let id = *ID.get_or_init(uuid::Uuid::new_v4);
            let root = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
            let mut writers = WRITERS.get_or_init(Default::default).lock().unwrap();
            if !writers.contains_key(root) {
                let _registry = lock(&root.join(".chat-writers.registry"))?;
                let file = lock_file(&writer_file(root, id))?;
                FileExt::lock_shared(&file)?;
                writers.insert(root.to_owned(), file);
            }
            writer = Some(id);
        }
        Ok(Self { record, writer })
    }
}

// The cursor-based agent reader requires every newline-terminated row to be valid.
fn repair_tail(file: &mut File, end: u64) -> io::Result<()> {
    let mut block = [0; 4096];
    let mut pos = end;
    let start = loop {
        let n = pos.min(block.len() as u64) as usize;
        pos -= n as u64;
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut block[..n])?;
        if let Some(i) = block[..n].iter().rposition(|&c| c == b'\n') {
            break pos + i as u64 + 1;
        }
        if pos == 0 { break 0; }
    };
    file.seek(SeekFrom::Start(start))?;
    match serde_json::from_reader::<_, serde::de::IgnoredAny>(io::BufReader::new(&mut *file)) {
        Ok(_) => { file.write_all(b"\n")?; }
        Err(e) if e.is_io() => return Err(e.into()),
        Err(_) => {
            file.set_len(start)?;
            file.seek(SeekFrom::Start(start))?;
        }
    }
    Ok(())
}

// The caller holds the journal lock across tail recovery and append.
pub(super) fn append_row(path: &Path, row: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(row)?;
    line.push(b'\n');
    let mut file = File::options().create(true).read(true).write(true).truncate(false).open(path)?;
    let end = file.seek(SeekFrom::End(0))?;
    if end > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last != [b'\n'] {
            repair_tail(&mut file, end)?;
        }
    }
    file.write_all(&line)?;
    file.sync_data()
}

pub(super) fn replace_rows<T: Serialize>(path: &Path, rows: &[T]) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut output = BufWriter::new(temp.as_file_mut());
        for row in rows {
            serde_json::to_writer(&mut output, row)?;
            output.write_all(b"\n")?;
        }
        output.flush()?;
    }
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

pub(super) fn entries(path: &Path) -> io::Result<Vec<Entry>> {
    fold_jsonl(path, |e: &Entry| &e.record.id)
}

fn writer_gone(path: &Path) -> io::Result<bool> {
    let file = match File::options().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error),
    };
    match FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(true),
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn recover(root: &Path) -> io::Result<()> {
    let files = match fs::read_dir(root) {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for file in files {
        let file = file?;
        if !file.file_type()?.is_file() { continue; }
        let path = file.path();
        let name = file.file_name();
        let name = name.to_string_lossy();
        if name.strip_prefix(".chat-writer-").and_then(|n| n.strip_suffix(".lock"))
            .and_then(|n| n.parse::<uuid::Uuid>().ok()).is_some() {
            let _registry = lock(&root.join(".chat-writers.registry"))?;
            if path.try_exists()? && writer_gone(&path)? { fs::remove_file(&path)?; }
            continue;
        }
        if name.ends_with(".conversation.jsonl") {
            let _lock = lock(&path)?;
            let mut rows = entries(&path)?;
            let mut changed = false;
            for entry in rows.iter_mut().filter(|e| e.record.status == STATUS_SENDING) {
                if let Some(id) = entry.writer {
                    if !writer_gone(&writer_file(root, id))? { continue; }
                }
                entry.record.status = STATUS_INTERRUPTED.into();
                entry.writer = None;
                changed = true;
            }
            if changed { replace_rows(&path, &rows)?; }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn release_test_writer(root: &Path) {
    if let Some(writers) = WRITERS.get() { writers.lock().unwrap().remove(root); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{append_locked, MAX_ENTRIES, STATUS_SENT};

    #[test]
    fn concurrent_processes_keep_all_new_rows_during_compaction() {
        const CHILD_PATH: &str = "NEARDESK_TEST_JOURNAL_CHILD_PATH";
        const ROWS: usize = 16;
        if let Some(path) = std::env::var_os(CHILD_PATH) {
            let path = PathBuf::from(path);
            for i in 0..ROWS {
                let _guard = lock(&path).unwrap();
                append_locked(&path, ConversationRecord {
                    id: format!("writer-{}-{i}", std::process::id()),
                    status: STATUS_SENT.into(),
                    ..Default::default()
                }).unwrap();
            }
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peer.conversation.jsonl");
        let seed: Vec<_> = (0..MAX_ENTRIES).map(|i| ConversationRecord {
            id: format!("seed-{i}"),
            ..Default::default()
        }).collect();
        replace_rows(&path, &seed).unwrap();
        let test_name = std::thread::current().name().unwrap().to_owned();
        let mut children: Vec<_> = (0..2).map(|_| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &test_name])
                .env(CHILD_PATH, &path)
                .spawn().unwrap()
        }).collect();
        for child in &mut children {
            assert!(child.wait().unwrap().success());
        }
        let rows = entries(&path).unwrap();
        assert_eq!(rows.len(), MAX_ENTRIES);
        for child in children {
            for i in 0..ROWS {
                let id = format!("writer-{}-{i}", child.id());
                assert!(rows.iter().any(|row| row.record.id == id));
            }
        }
    }
}
