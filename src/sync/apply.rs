//! Landing: writing pulled blocks to disk, conflict renames, delete application.
//!
//! All of it obeys the module's one crash rule: a partial write is always a
//! `.sync-partial-*` file, never the target; the target appears only by atomic rename of a
//! complete file.

use std::io::Write;
use std::path::{Path, PathBuf};

use super::diff::Pull;
use super::{CONFLICT_MARKER, PARTIAL_SUFFIX_PREFIX};

/// Same-directory staging, including when the final name already fills a component.
pub fn partial_path(target: &Path, tag: &str) -> PathBuf {
    let mut id = target
        .file_name()
        .unwrap_or_default()
        .as_encoded_bytes()
        .to_vec();
    id.push(0);
    id.extend_from_slice(tag.as_bytes());
    target.with_file_name(format!("{PARTIAL_SUFFIX_PREFIX}{}", super::block_hash(&id)))
}

/// Writes one block into the partial file at its block offset, pre-sizing the file to
/// `total_size` on first touch (sparse on platforms that support it) so out-of-order
/// arrivals cannot fool the length. The [`complete`] hash check over every block is what
/// actually gates the rename — the length is bookkeeping, the hashes are the wall.
pub fn write_block(
    target: &Path,
    tag: &str,
    block_id: usize,
    data: &[u8],
    total_size: u64,
) -> std::io::Result<()> {
    write_partial_block(&partial_path(target, tag), block_id, data, total_size)
}

pub(super) fn write_partial_block(
    p: &Path,
    block_id: usize,
    data: &[u8],
    total_size: u64,
) -> std::io::Result<()> {
    validate_write(block_id, data.len(), total_size)?;
    let mut f = open_partial(p, total_size)?;
    write_at(&mut f, block_id, data)
}

pub(super) fn validate_write(block_id: usize, len: usize, total_size: u64) -> std::io::Result<()> {
    // An empty file uses a single empty initialization call; nonempty files require the exact
    // advertised block length. Reject before opening or resizing anything.
    if !(total_size == 0 && block_id == 0 && len == 0)
        && super::blocks::length(total_size, block_id) != Some(len)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid sync block offset or length",
        ));
    }
    Ok(())
}

pub(super) fn write_at(f: &mut std::fs::File, block_id: usize, data: &[u8]) -> std::io::Result<()> {
    let offset = (block_id as u64) * (super::BLOCK_SIZE as u64);
    use std::io::Seek;
    f.seek(std::io::SeekFrom::Start(offset))?;
    f.write_all(data)
}

pub(super) fn open_partial(p: &Path, total_size: u64) -> std::io::Result<std::fs::File> {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(false)
        .read(true)
        .write(true)
        .open(p)?;
    if f.metadata()?.len() != total_size {
        f.set_len(total_size)?;
    }
    Ok(f)
}

/// Whether a partial file holds every needed block with matching hashes — the only gate
/// through which a rename to the real name happens.
pub fn complete(target: &Path, tag: &str, pull: &Pull) -> bool {
    let p = partial_path(target, tag);
    let Ok(mut file) = std::fs::File::open(&p) else {
        return false;
    };
    if file.metadata().map(|m| m.len()).ok() != Some(pull.size) {
        return false;
    }
    super::blocks::matches(&mut file, pull.size, &pull.peer_blocks).unwrap_or(false)
}

/// Atomically moves a verified partial file into place. The following scan rehashes content;
/// it never infers an unchanged file from the timestamp assigned by this rename.
pub fn land(target: &Path, tag: &str) -> std::io::Result<()> {
    let p = partial_path(target, tag);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(&p, target)
}

/// Deletes a path the peer deleted. Missing file is success: convergence, not bookkeeping.
/// A file's now-empty parent directories go too — a synced tree mirrors its peer's shape,
/// and folders are never synced as content themselves.
pub fn apply_delete(root: &Path, rel: &str) -> std::io::Result<()> {
    let root = root.canonicalize()?;
    let target = safe_join(&root, rel)?;
    let meta = match std::fs::symlink_metadata(&target) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.is_file() {
        std::fs::remove_file(&target)?;
        prune_empty_parents(&root, &target);
        Ok(())
    } else if meta.is_dir() {
        if target
            .read_dir()
            .map(|mut d| d.next().is_none())
            .unwrap_or(false)
        {
            std::fs::remove_dir(&target)?;
        }
        Ok(())
    } else {
        Ok(())
    }
}

pub(super) fn prune_empty_parents(root: &Path, target: &Path) {
        let mut dir = target.parent();
        while let Some(d) = dir {
            if d == root {
                break;
            }
            if d.read_dir()
                .map(|mut it| it.next().is_none())
                .unwrap_or(false)
            {
                if std::fs::remove_dir(d).is_err() {
                    break;
                }
            } else {
                break;
            }
            dir = d.parent();
        }
}

/// Preserve an independent copy before the verified winner atomically replaces the original.
pub fn keep_conflict_copy(path: &Path, peer: &str) -> std::io::Result<Option<PathBuf>> {
    use std::{fs, io};
    let mut source = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(source.metadata()?.permissions().mode());
    }
    let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let (stem, ext) = name.split_at(name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len()));
    let peer: String = peer
        .chars()
        .take(32)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    for n in 0u64.. {
        let serial = if n == 0 {
            String::new()
        } else {
            format!("-{n}")
        };
        let suffix = format!("{CONFLICT_MARKER}{peer}-{ts}{serial}");
        let filename = if stem.len() + suffix.len() + ext.len() <= 255 {
            format!("{stem}{suffix}{ext}")
        } else {
            let prefix: String = stem.chars().take(16).collect();
            let id = super::block_hash(name.as_bytes());
            let ext = if ext.len() <= 32 { ext } else { "" };
            format!("{prefix}-{id}{suffix}{ext}")
        };
        let kept = path.with_file_name(filename);
        let mut copy = match options.open(&kept) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        if let Err(e) = io::copy(&mut source, &mut copy).and_then(|_| copy.sync_all()) {
            drop(copy);
            let _ = fs::remove_file(&kept);
            return Err(e);
        }
        return Ok(Some(kept));
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "conflict names exhausted",
    ))
}

/// Reject non-relative names and existing links/reparse points beneath the selected root.
/// This is a preflight check, not a race-free filesystem capability: a local actor can still
/// replace a component after validation. Handle-relative I/O is required to close that boundary.
pub fn safe_join(root: &Path, rel: &str) -> std::io::Result<PathBuf> {
    super::paths::validate(rel)?;
    let mut candidate = root.canonicalize()?;
    for component in rel.split('/') {
        candidate.push(component);
        match std::fs::symlink_metadata(&candidate) {
            Ok(meta) if super::paths::is_link(&meta) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "sync path contains a link or reparse point",
                ))
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::scan::block_hash;

    #[test]
    fn malformed_layout_never_panics_or_accepts_unverified_bytes() {
        let dir = temp_dir("layout");
        let target = dir.join("f.bin");
        let mut pull = pull_for(&[b"good".to_vec()]);
        write_block(&target, "t", 0, b"good", pull.size).unwrap();
        pull.peer_blocks.clear();
        assert!(!complete(&target, "t", &pull));
        pull.peer_blocks = vec![block_hash(b"good"), block_hash(b"extra")];
        assert!(!complete(&target, "t", &pull));
        assert!(write_block(&target, "t", usize::MAX, b"bad", 4).is_err());
        assert!(write_block(&target, "t", 0, b"too long", 4).is_err());
        assert_eq!(std::fs::read(partial_path(&target, "t")).unwrap(), b"good");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn existing_junction_cannot_redirect_a_delete_outside_the_root() {
        let root = temp_dir("junction-root");
        let outside = temp_dir("junction-outside");
        std::fs::write(outside.join("sentinel.txt"), b"keep").unwrap();
        let junction = root.join("link");
        // A junction does not require Windows developer mode or symlink privileges.
        let result = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let refused = apply_delete(&root, "link/sentinel.txt").is_err();
        std::fs::remove_dir(&junction).unwrap();
        assert!(refused);
        assert_eq!(
            std::fs::read(outside.join("sentinel.txt")).unwrap(),
            b"keep"
        );
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "ndsync_apply_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn pull_for(parts: &[Vec<u8>]) -> Pull {
        Pull {
            path: "f.bin".into(),
            size: parts.iter().map(|p| p.len() as u64).sum(),
            peer_blocks: parts.iter().map(|p| block_hash(p)).collect(),
            needed_block_ids: (0..parts.len()).collect(),
        }
    }

    #[test]
    fn blocks_land_in_any_order_and_only_complete_renames() {
        let dir = temp_dir("land");
        let target = dir.join("f.bin");
        // Real block layout: every block but the last is a full BLOCK_SIZE.
        let b0: Vec<u8> = std::iter::repeat(0x1)
            .take(super::super::BLOCK_SIZE)
            .collect();
        let mut b1 = b0.clone();
        b1[0] = 0x2;
        let pull = pull_for(&[b0.clone(), b1.clone()]);

        write_block(&target, "t1", 1, &b1, pull.size).unwrap();
        assert!(
            !complete(&target, "t1", &pull),
            "missing block 0 (sparse zeros hash wrong)"
        );
        write_block(&target, "t1", 0, &b0, pull.size).unwrap();
        assert!(complete(&target, "t1", &pull));
        land(&target, "t1").unwrap();
        let landed = std::fs::read(&target).unwrap();
        assert_eq!(landed.len() as u64, pull.size);
        assert_eq!(&landed[..super::super::BLOCK_SIZE], &b0[..]);
        assert!(!partial_path(&target, "t1").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn corrupt_partial_never_lands() {
        let dir = temp_dir("corrupt");
        let target = dir.join("f.bin");
        let pull = pull_for(&[b"good".to_vec()]);
        write_block(&target, "t", 0, b"evil", pull.size).unwrap();
        assert!(!complete(&target, "t", &pull));
        assert!(!target.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn conflict_loser_is_kept_not_destroyed() {
        let dir = temp_dir("conflict");
        let p = dir.join("doc.txt");
        std::fs::write(&p, b"loser").unwrap();
        let kept = keep_conflict_copy(&p, "pc9950").unwrap().unwrap();
        assert!(kept.to_string_lossy().contains(".sync-conflict-pc9950-"));
        assert_eq!(std::fs::read(&kept).unwrap(), b"loser");
        assert_eq!(std::fs::read(&p).unwrap(), b"loser");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn deletes_converge_and_traversal_is_refused() {
        let dir = temp_dir("del");
        let f = dir.join("sub").join("x.txt");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(&f, b"x").unwrap();
        apply_delete(&dir, "sub/x.txt").unwrap();
        assert!(!f.exists());
        assert!(!dir.join("sub").exists(), "the emptied dir goes too");

        let err = safe_join(&dir, "../escape.txt").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        std::fs::remove_dir_all(&dir).ok();
    }
}
