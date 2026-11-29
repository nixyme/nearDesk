//! Transfer-only Gear chunk signatures. The agreed file digest and its 128 KiB wire blocks
//! keep their original format. Changing these boundary rules requires a new capability.
use super::{limits, BLOCK_SIZE};
use hbb_common::{bail, ResultType};
use sha2::{Digest, Sha256};
use std::io::Read;

const MIN: usize = BLOCK_SIZE;
const MAX: usize = 4 * BLOCK_SIZE;
const MASK: u64 = (1 << 16) - 1;
const RECORD: usize = 4 + 16;
pub(super) const MAX_SIGNATURE_BYTES: usize = RECORD * limits::MAX_BLOCKS;

pub(super) fn signature_limit(size: u64) -> usize {
    size.div_ceil(MIN as u64).min(limits::MAX_BLOCKS as u64) as usize * RECORD
}

// A fixed SplitMix64 table makes boundaries identical on all machines.
const GEAR: [u64; 256] = {
    let mut table = [0; 256];
    let mut state = 0u64;
    let mut i = 0;
    while i < table.len() {
        state = state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        table[i] = z ^ (z >> 31);
        i += 1;
    }
    table
};

pub(super) fn signatures(mut reader: impl Read, size: u64) -> ResultType<Vec<u8>> {
    if size.div_ceil(MIN as u64) > limits::MAX_BLOCKS as u64 {
        bail!("sync file exceeds chunk signature limit");
    }
    let mut out = Vec::new();
    let mut buf = vec![0; 64 * 1024];
    let mut seen = 0u64;
    let mut length = 0usize;
    let mut gear = 0u64;
    let mut digest = Sha256::new();
    loop {
        let n = match reader.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 {
            break;
        }
        seen += n as u64;
        if seen > size {
            bail!("sync file grew during chunk scan");
        }
        let mut start = 0;
        for (i, &byte) in buf[..n].iter().enumerate() {
            length += 1;
            // Only the last 64 bytes contribute to the rolling fingerprint.
            if length > MIN - 64 {
                gear = (gear << 1).wrapping_add(GEAR[byte as usize]);
            }
            if length >= MIN && (gear & MASK == 0 || length == MAX) {
                digest.update(&buf[start..=i]);
                out.extend_from_slice(&(length as u32).to_le_bytes());
                out.extend_from_slice(&digest.finalize_reset()[..16]);
                start = i + 1;
                length = 0;
                gear = 0;
            }
        }
        digest.update(&buf[start..n]);
    }
    if seen != size {
        bail!("sync file shrank during chunk scan");
    }
    if length != 0 {
        out.extend_from_slice(&(length as u32).to_le_bytes());
        out.extend_from_slice(&digest.finalize()[..16]);
    }
    Ok(out)
}

pub(super) struct Chunk<'a> {
    pub offset: u64,
    pub len: u32,
    pub digest: &'a [u8],
}

pub(super) fn decode(data: &[u8], size: u64) -> ResultType<impl Iterator<Item = Chunk<'_>>> {
    if data.len() % RECORD != 0 || data.len() > MAX_SIGNATURE_BYTES {
        bail!("invalid sync chunk signatures");
    }
    let entries = data.chunks_exact(RECORD).scan(0u64, |start, record| {
        let len = u32::from_le_bytes([record[0], record[1], record[2], record[3]]);
        let chunk = Chunk {
            offset: *start,
            len,
            digest: &record[4..],
        };
        *start += u64::from(len);
        Some(chunk)
    });
    let mut end = 0;
    for chunk in entries.clone() {
        end = chunk.offset + u64::from(chunk.len);
        if chunk.len == 0
            || chunk.len as usize > MAX
            || end > size
            || (end != size && (chunk.len as usize) < MIN)
        {
            bail!("invalid sync chunk length");
        }
    }
    if end != size {
        bail!("incomplete sync chunk signatures");
    }
    Ok(entries)
}
