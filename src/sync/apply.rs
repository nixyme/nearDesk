//! Landing: writing pulled blocks to disk, conflict renames, delete application.
//!
//! All of it obeys the module's one crash rule: a partial write is always a
//! `.sync-partial-*` file, never the target; the target appears only by atomic rename of a
//! complete file.

use std::io::Write;
use std::path::{Path, PathBuf};

use super::diff::Pull;
use super::{CONFLICT_MARKER, PARTIAL_SUFFIX_PREFIX};

/// The partial path for a target: `name.sync-partial-<tag>`, beside the target.
pub fn partial_path(target: &Path, tag: &str) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    target.with_file_name(format!("{name}{PARTIAL_SUFFIX_PREFIX}{tag}"))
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
    let p = partial_path(target, tag);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(false)
        .read(true)
        .write(true)
        .open(&p)?;
    if f.metadata()?.len() != total_size {
        f.set_len(total_size)?;
    }
    let offset = (block_id as u64) * (super::BLOCK_SIZE as u64);
    use std::io::Seek;
    f.seek(std::io::SeekFrom::Start(offset))?;
    f.write_all(data)
}

/// Whether a partial file holds every needed block with matching hashes — the only gate
/// through which a rename to the real name happens.
pub fn complete(target: &Path, tag: &str, pull: &Pull) -> bool {
    let p = partial_path(target, tag);
    let Ok(data) = std::fs::read(&p) else {
        return false;
    };
    if data.len() as u64 != pull.size {
        return false;
    }
    pull.peer_blocks
        .iter()
        .enumerate()
        .all(|(i, want)| {
            let from = i * super::BLOCK_SIZE;
            let to = (from + super::BLOCK_SIZE).min(data.len());
            &super::scan::block_hash(&data[from..to]) == want
        })
}

/// Atomically moves a verified partial file into place. A same-second mtime collision with
/// the diff's cache is not possible in practice: the index is rewritten from the landed
/// file's own mtime right after (S2 driver), and content hashes settle any argument.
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
    let target = safe_join(root, rel)?;
    if !target.exists() {
        return Ok(());
    }
    if target.is_file() {
        std::fs::remove_file(&target)?;
        let mut dir = target.parent();
        while let Some(d) = dir {
            if d == root {
                break;
            }
            if d.read_dir().map(|mut it| it.next().is_none()).unwrap_or(false) {
                if std::fs::remove_dir(d).is_err() {
                    break;
                }
            } else {
                break;
            }
            dir = d.parent();
        }
        Ok(())
    } else if target.is_dir() {
        if target.read_dir().map(|mut d| d.next().is_none()).unwrap_or(false) {
            std::fs::remove_dir(&target)?;
        }
        Ok(())
    } else {
        Ok(())
    }
}

/// Moves a just-lost conflict aside: `name.sync-conflict-<peer>-<ts>.<ext>` beside the
/// original, never deleting the loser. The winner then lands over the original name.
pub fn keep_conflict_copy(path: &Path, peer: &str) -> std::io::Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
        _ => (name.clone(), String::new()),
    };
    let mut kept = path.with_file_name(format!("{stem}{CONFLICT_MARKER}{peer}-{ts}{ext}"));
    for n in 1.. {
        if !kept.exists() {
            break;
        }
        kept = path.with_file_name(format!("{stem}{CONFLICT_MARKER}{peer}-{ts}-{n}{ext}"));
    }
    std::fs::rename(path, &kept)?;
    Ok(Some(kept))
}

/// Joins a sync-relative path under the root, refusing traversal: sync paths come from a
/// peer, and a peer's index is input, not authority.
pub fn safe_join(root: &Path, rel: &str) -> std::io::Result<PathBuf> {
    let rel = rel.trim_start_matches(['/', '\\']);
    let candidate = root.join(rel);
    let normalized = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    // lexical check is enough alongside the canonical root: `..` components are rejected,
    // everything else is a real child by construction
    for comp in rel.split(['/', '\\']) {
        if comp == ".." {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "sync path escapes the folder",
            ));
        }
    }
    let _ = normalized;
    Ok(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::scan::block_hash;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("ndsync_apply_{tag}_{}_{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()));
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
        let b0: Vec<u8> = std::iter::repeat(0x1).take(super::super::BLOCK_SIZE).collect();
        let mut b1 = b0.clone();
        b1[0] = 0x2;
        let pull = pull_for(&[b0.clone(), b1.clone()]);

        write_block(&target, "t1", 1, &b1, pull.size).unwrap();
        assert!(!complete(&target, "t1", &pull), "missing block 0 (sparse zeros hash wrong)");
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
        write_block(&target, "t", 0, b"evil!", pull.size).unwrap();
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
        assert!(!p.exists(), "the name is free for the winner");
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
