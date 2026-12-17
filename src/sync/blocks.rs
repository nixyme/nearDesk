//! Shared block layout and streaming digests. Index validation, writing and completion must
//! agree on the final short block and on the zero-block representation of an empty file.

use super::BLOCK_SIZE;
use sha2::{Digest, Sha256};
use std::io::{self, Read};
use std::path::Path;

pub(super) fn validate(size: u64, hashes: &[String]) -> io::Result<()> {
    if size.div_ceil(BLOCK_SIZE as u64) != hashes.len() as u64
        || hashes
            .iter()
            .any(|h| h.len() != 32 || !h.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sync index has an invalid block layout or digest",
        ));
    }
    Ok(())
}

pub(super) fn length(size: u64, id: usize) -> Option<usize> {
    let start = (id as u64).checked_mul(BLOCK_SIZE as u64)?;
    (start < size).then(|| (size - start).min(BLOCK_SIZE as u64) as usize)
}

/// Read at most one block, filling short reads before hashing. Only EOF ends a short final block.
fn read_block(reader: &mut impl Read, block: &mut [u8]) -> io::Result<usize> {
    let mut used = 0;
    while used < block.len() {
        match reader.read(&mut block[used..]) {
            Ok(0) => break,
            Ok(n) => used += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(used)
}

pub fn hash_blocks(path: &Path) -> io::Result<Vec<String>> {
    hash_reader(&mut std::fs::File::open(path)?, &mut vec![0; BLOCK_SIZE])
}

pub(super) fn hash_reader(reader: &mut impl Read, block: &mut [u8]) -> io::Result<Vec<String>> {
    hash_reader_with(reader, block, hex::encode, || Ok(()))
}

pub(super) fn hash_reader_with<T>(
    reader: &mut impl Read,
    block: &mut [u8],
    encode: impl Fn([u8; 16]) -> T,
    checkpoint: impl Fn() -> io::Result<()>,
) -> io::Result<Vec<T>> {
    assert_eq!(block.len(), BLOCK_SIZE);
    let mut hashes = Vec::new();
    loop {
        let n = read_block(reader, block)?;
        if n == 0 {
            return Ok(hashes);
        }
        if hashes.len() == super::limits::MAX_BLOCKS {
            return Err(super::limits::block_limit());
        }
        hashes.push(encode(block_digest(&block[..n])));
        if n < BLOCK_SIZE {
            return Ok(hashes);
        }
        checkpoint()?;
    }
}

pub fn block_hash(block: &[u8]) -> String {
    hex::encode(block_digest(block))
}

fn block_digest(block: &[u8]) -> [u8; 16] {
    Sha256::digest(block)[..16].try_into().unwrap()
}

/// Fixed one-block payload buffer; the supplied index was already allocated by the caller.
pub(super) fn matches(reader: &mut impl Read, size: u64, hashes: &[String]) -> io::Result<bool> {
    validate(size, hashes)?;
    let mut block = vec![0; BLOCK_SIZE];
    for (id, hash) in hashes.iter().enumerate() {
        let n = read_block(reader, &mut block)?;
        if Some(n) != length(size, id) || block_hash(&block[..n]) != *hash {
            return Ok(false);
        }
    }
    // Also reject data appended after the last advertised block (including empty files).
    Ok(read_block(reader, &mut block[..1])? == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_rejects_missing_extra_and_invalid_hashes_without_overflow() {
        let hash = block_hash(b"x");
        assert!(validate(0, &[]).is_ok());
        assert!(validate(0, &[hash.clone()]).is_err());
        assert!(validate(1, &[]).is_err());
        assert!(validate(u64::MAX, &[]).is_err());
        assert!(validate(1, &["not-a-digest".into()]).is_err());
        assert_eq!(length(1, usize::MAX), None);
        assert_eq!(length(BLOCK_SIZE as u64 + 1, 1), Some(1));
    }

    #[test]
    fn streaming_verification_covers_empty_tail_truncation_and_extra_data() {
        for size in [0, 1, BLOCK_SIZE, BLOCK_SIZE + 1] {
            let data = vec![7; size];
            let hashes = hash_reader(&mut &data[..], &mut vec![0; BLOCK_SIZE]).unwrap();
            assert!(matches(&mut &data[..], size as u64, &hashes).unwrap());
            let mut extra = data.clone();
            extra.push(0);
            assert!(!matches(&mut &extra[..], size as u64, &hashes).unwrap());
            if size > 0 {
                assert!(!matches(&mut &data[..size - 1], size as u64, &hashes).unwrap());
            }
        }
    }

    #[test]
    fn short_reads_do_not_change_block_boundaries() {
        struct ShortReads(std::io::Cursor<Vec<u8>>);
        impl Read for ShortReads {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                let n = out.len().min(13);
                self.0.read(&mut out[..n])
            }
        }
        let data = vec![3; BLOCK_SIZE + 50];
        let mut buffer = vec![0; BLOCK_SIZE];
        let expected = hash_reader(&mut &data[..], &mut buffer).unwrap();
        assert_eq!(
            hash_reader(&mut ShortReads(std::io::Cursor::new(data)), &mut buffer).unwrap(),
            expected
        );
    }
}
