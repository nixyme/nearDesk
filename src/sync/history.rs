//! Independent, verified recovery copies. The timestamped data tree is directly usable in Explorer.
use super::{
    apply, blocks, journal,
    scan::{FileIndexEntry, FolderIndex},
};
use hbb_common::{anyhow::anyhow, bail, ResultType};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub const DIRECTORY: &str = ".neardesk-history";

/// Archived versions expire after this long: the archive exists so a delete or an
/// overwrite can be recovered, not as permanent version history.
const RETENTION_DAYS: i64 = 90;
/// A `.partial-*` snapshot left by a crash is scrap after this long.
const PARTIAL_RETENTION_HOURS: u64 = 24;

/// Housekeeping for one root's archive: drop expired versions and crashed snapshots.
/// At most one scan per day, tracked by a marker file next to the archive.
fn prune(base: &Path) -> ResultType<()> {
    let today = chrono::Local::now().format("%Y%m%d").to_string();
    let marker = base.join(".last-prune");
    if std::fs::read_to_string(&marker).ok().as_deref() == Some(today.as_str()) {
        return Ok(());
    }
    let cutoff = (chrono::Local::now() - chrono::Duration::days(RETENTION_DAYS))
        .format("%Y%m%d-%H%M%S")
        .to_string();
    let partial_cutoff = std::time::Duration::from_secs(PARTIAL_RETENTION_HOURS * 3600);
    for entry in std::fs::read_dir(base)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(".partial-") {
            let stale = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|modified| modified.elapsed().ok())
                .is_none_or(|age| age > partial_cutoff);
            if stale {
                let _ = std::fs::remove_dir_all(entry.path());
            }
            continue;
        }
        if name.starts_with('.') || !(name.contains("-file-") || name.contains("-vault-")) {
            continue;
        }
        if name.as_str() < cutoff.as_str() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    std::fs::write(&marker, today)?;
    Ok(())
}

pub fn allowed_root(root: &Path) -> ResultType<()> {
    if root.canonicalize()?.components().any(|part| {
        part.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(DIRECTORY)
    }) {
        bail!("恢复目录受保护");
    }
    Ok(())
}

fn managed_dir(path: &Path) -> ResultType<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            if let Err(e) = builder.create(path) {
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(e.into());
                }
            }
        }
        Err(e) => return Err(e.into()),
        Ok(_) => (),
    }
    let meta = fs::symlink_metadata(path)?;
    if super::paths::is_link(&meta) || !meta.is_dir() {
        bail!("invalid sync recovery directory");
    }
    Ok(())
}

pub fn location(root: &Path) -> ResultType<PathBuf> {
    let root = root.canonicalize()?;
    allowed_root(&root)?;
    let id = journal::object(&root)?;
    let parent = root
        .parent()
        .filter(|p| journal::object(p).is_ok_and(|parent| parent.0 == id.0));
    let base = parent.unwrap_or(&root).join(DIRECTORY);
    Ok(base.join(format!("{:x}-{:x}-{:x}", id.0, id.1, id.2)))
}
pub fn directory(root: &Path) -> ResultType<PathBuf> {
    let dir = location(root)?;
    managed_dir(
        dir.parent()
            .ok_or_else(|| anyhow!("invalid recovery path"))?,
    )?;
    managed_dir(&dir)?;
    Ok(dir)
}

pub fn available(root: &Path) -> Option<PathBuf> {
    let dir = location(root).ok()?;
    let available =
        fs::read_dir(&dir).ok()?.flatten().any(|entry| {
            entry.file_name().to_str().is_some_and(|n| {
                !n.starts_with('.') && (n.contains("-file-") || n.contains("-vault-"))
            }) && entry.file_type().is_ok_and(|kind| kind.is_dir())
        });
    available.then_some(dir)
}

fn copy_verified(root: &Path, path: &str, entry: &FileIndexEntry, dest: &Path) -> ResultType<()> {
    let source = apply::safe_join(root, path)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut input = fs::File::open(source)?;
    let mut output = fs::OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(dest)?;
    io::copy(&mut input, &mut output)?;
    use std::io::Seek;
    output.rewind()?;
    if !blocks::matches(&mut output, entry.size, &entry.blocks)? {
        bail!("保存旧版本时文件已改变：{path}");
    }
    let times = fs::FileTimes::new().set_modified(input.metadata()?.modified()?);
    output.set_times(times)?;
    output.sync_all()?;
    Ok(())
}

fn snapshot(
    root: &Path,
    kind: &str,
    save: impl FnOnce(&Path) -> ResultType<()>,
) -> ResultType<PathBuf> {
    let base = directory(root)?;
    // Retention is housekeeping, never a reason to fail an archive.
    let _ = prune(&base);
    let name = format!(
        "{}-{kind}-{}",
        chrono::Local::now().format("%Y%m%d-%H%M%S"),
        uuid::Uuid::new_v4().simple()
    );
    let partial = base.join(format!(".partial-{name}"));
    fs::create_dir(&partial)?;
    let dest = base.join(name);
    let result = save(&partial).and_then(|_| {
        fs::rename(&partial, &dest)?;
        Ok(dest)
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&partial);
    }
    result
}

pub fn file(root: &Path, path: &str, expected: &FileIndexEntry) -> ResultType<()> {
    snapshot(root, "file", |dir| {
        copy_verified(root, path, expected, &dir.join(path))
    })
    .map(drop)
}

#[path = "vault_history.rs"]
mod vault_history;
pub use vault_history::vault;

/// Write once by atomic publication; a crash cannot expose a partially written grant or receipt.
pub fn remember(root: &Path, file: &str, value: &[u8]) -> ResultType<()> {
    write_record(root, file, value, false)
}

fn write_record(root: &Path, file: &str, value: &[u8], replace: bool) -> ResultType<()> {
    let dir = directory(root)?.join(".records");
    managed_dir(&dir)?;
    let dest = dir.join(file);
    match read_record(&dest)? {
        Some(old) if old == value => return Ok(()),
        Some(_) if !replace => bail!("同步配对凭据已改变"),
        _ => (),
    }
    let temp = dir.join(format!(".tmp-{}", uuid::Uuid::new_v4()));
    let mut output = fs::File::create_new(&temp)?;
    let result = (|| -> ResultType<()> {
        output.write_all(value)?;
        output.sync_all()?;
        drop(output);
        if replace { return Ok(fs::rename(&temp, &dest)?); }
        match publish_record(&temp, &dest) {
            Ok(()) => Ok(()),
            Err(e)
                if e.kind() == io::ErrorKind::AlreadyExists
                    && read_record(&dest)?.as_deref() == Some(value) =>
            {
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    })();
    let _ = fs::remove_file(temp);
    result
}

#[cfg(windows)]
fn publish_record(temp: &Path, dest: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use winapi::um::winbase::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
    let src: Vec<_> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst: Vec<_> = dest.as_os_str().encode_wide().chain(Some(0)).collect();
    // Without REPLACE_EXISTING, concurrent registration cannot replace an earlier grant.
    if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn publish_record(temp: &Path, dest: &Path) -> io::Result<()> {
    fs::hard_link(temp, dest)
}

fn read_record(path: &Path) -> ResultType<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(meta) if super::paths::is_link(&meta) || !meta.is_file() || meta.len() > 4096 => {
            bail!("invalid sync receipt")
        }
        Ok(_) => Ok(Some(fs::read(path)?)),
    }
}
pub fn record(root: &Path, file: &str) -> ResultType<Option<Vec<u8>>> {
    let dir = directory(root)?.join(".records");
    managed_dir(&dir)?;
    read_record(&dir.join(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_archives_are_pruned_and_recent_ones_kept() {
        let root = std::env::temp_dir().join(format!(
            "nd-history-prune-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let base = directory(&root).unwrap();
        let old = base.join("20000101-000000-file-deadbeef");
        std::fs::create_dir_all(&old).unwrap();
        let recent = base.join(format!(
            "{}-file-beef",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        ));
        std::fs::create_dir_all(&recent).unwrap();
        prune(&base).unwrap();
        assert!(!old.exists());
        assert!(recent.exists());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&base);
    }
}
