//! The active file belongs to one folder round or one authenticated file connection.
//! Dropping that owner closes the handle even when the peer disconnects before commit.
use super::{apply, blocks};
use std::{
    fs::{self, File},
    io::{self, Seek},
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Debug, Default)]
pub(crate) struct Staging(Mutex<Option<Partial>>);

#[derive(Debug)]
struct Partial {
    path: PathBuf,
    size: u64,
    file: File,
    #[cfg(windows)]
    hashes: Vec<Option<[u8; 16]>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_out_of_order_and_verifies_again_after_losing_the_handle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("partial");
        let body = vec![1; crate::sync::BLOCK_SIZE];
        let size = body.len() as u64 + 1;
        let hashes = vec![blocks::block_hash(&body), blocks::block_hash(b"z")];
        let staging = Staging::default();
        staging.write(dir.path(), &path, 1, b"x", size).unwrap();
        staging.write(dir.path(), &path, 0, &body, size).unwrap();
        staging.write(dir.path(), &path, 1, b"z", size).unwrap();
        drop(staging.verified(dir.path(), &path, size, &hashes).unwrap());
        staging.write(dir.path(), &path, 0, &body, size).unwrap();
        staging.release();
        fs::write(&path, vec![0; size as usize]).unwrap();
        assert!(staging.verified(dir.path(), &path, size, &hashes).is_err());
    }
}

impl Partial {
    fn open(root: &Path, path: &Path, size: u64) -> io::Result<Self> {
        let file = super::rooted::Entry::staging(root, path, true)?.sized_partial(size)?;
        Ok(Self {
            path: path.to_owned(), size, file,
            #[cfg(windows)]
            hashes: Vec::new(),
        })
    }

    fn matches_path(&self, path: &Path, size: u64) -> io::Result<bool> {
        if self.path != path || self.size != size {
            return Ok(false);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let a = self.file.metadata()?;
            let b = fs::symlink_metadata(path)?;
            return Ok(a.nlink() == 1 && a.dev() == b.dev() && a.ino() == b.ino());
        }
        #[cfg(not(unix))]
        Ok(true)
    }

    fn write(&mut self, block: usize, data: &[u8]) -> io::Result<()> {
        apply::write_at(&mut self.file, block, data)?;
        #[cfg(windows)]
        if !data.is_empty() && self.size.div_ceil(super::BLOCK_SIZE as u64) <= 65536 {
            use sha2::{Digest, Sha256};
            let mut digest = [0; 16];
            digest.copy_from_slice(&Sha256::digest(data)[..16]);
            if self.hashes.len() <= block {
                self.hashes.resize(block + 1, None);
            }
            self.hashes[block] = Some(digest);
        }
        Ok(())
    }
}

impl Staging {
    pub(super) fn release(&self) {
        self.0.lock().unwrap().take();
    }

    pub(super) fn write(&self, root: &Path, path: &Path, block: usize, data: &[u8], size: u64) -> io::Result<()> {
        apply::validate_write(block, data.len(), size)?;
        let mut slot = self.0.lock().unwrap();
        let mut partial = match slot.take() {
            Some(active) if active.matches_path(path, size)? => active,
            old => {
                drop(old);
                Partial::open(root, path, size)?
            }
        };
        partial.write(block, data)?;
        *slot = Some(partial);
        Ok(())
    }

    pub(super) fn verified(&self, root: &Path, path: &Path, size: u64, hashes: &[String]) -> io::Result<File> {
        let mut file = match self.0.lock().unwrap().take() {
            Some(mut active) if active.matches_path(path, size)? => {
                #[cfg(windows)]
                if active.file.metadata()?.len() == size
                    && active.hashes.len() == hashes.len()
                    && active.hashes.iter().zip(hashes).all(|(got, expected)| {
                        let mut bytes = [0; 16];
                        hex::decode_to_slice(expected, &mut bytes).is_ok() && *got == Some(bytes)
                    })
                {
                    return Ok(active.file);
                }
                active.file.rewind()?;
                active.file
            }
            old => {
                drop(old);
                super::rooted::Entry::staging(root, path, false)?.partial(false)?
            }
        };
        if !blocks::matches(&mut file, size, hashes)? {
            return Err(io::Error::other("incomplete or changed sync file"));
        }
        Ok(file)
    }
}
