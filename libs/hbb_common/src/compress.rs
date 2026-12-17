use std::{
    cell::RefCell,
    io::{self, Read},
};
use zstd::bulk::{Compressor, Decompressor};

const MAX_DECOMPRESSED_SIZE: usize = 256 * 1024 * 1024;

// The library supports regular compression levels from 1 up to ZSTD_maxCLevel(),
// which is currently 22. Levels >= 20
// Default level is ZSTD_CLEVEL_DEFAULT==3.
// value 0 means default, which is controlled by ZSTD_CLEVEL_DEFAULT
thread_local! {
    static DECOMPRESSOR: RefCell<io::Result<Decompressor<'static>>> = RefCell::new(Decompressor::new());
    static COMPRESSOR: RefCell<io::Result<Compressor<'static>>> = RefCell::new(Compressor::new(crate::config::COMPRESS_LEVEL));
}

pub fn compress(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    compress_into(data, &mut out);
    out
}

/// Retain scratch capacity across independent blocks. Empty output signals fallback to raw.
pub fn compress_into(data: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve_exact(zstd::zstd_safe::compress_bound(data.len()));
    COMPRESSOR.with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() {
            match &mut *c {
                Ok(c) => {
                    if let Err(err) = c.compress_to_buffer(data, out) {
                        out.clear();
                        crate::log::debug!("Failed to compress: {}", err);
                    }
                }
                Err(err) => {
                    crate::log::debug!("Failed to get compressor: {}", err);
                }
            }
        }
    });
}

/// Decode one independent block into a caller-bounded destination.
pub fn decompress_into(data: &[u8], out: &mut [u8]) -> io::Result<usize> {
    DECOMPRESSOR.with(|d| {
        let mut d = d.try_borrow_mut().map_err(|_| io::Error::other("decoder in use"))?;
        match &mut *d {
            Ok(d) => d.decompress_to_buffer(data, out),
            Err(e) => Err(io::Error::new(e.kind(), e.to_string())),
        }
    })
}

pub fn decompress(data: &[u8]) -> Vec<u8> {
    decompress_with_limit(data, MAX_DECOMPRESSED_SIZE).unwrap_or_default()
}

pub fn decompress_with_limit(data: &[u8], limit: usize) -> io::Result<Vec<u8>> {
    let decoder = zstd::Decoder::new(data)?;
    let mut output = Vec::new();
    decoder
        .take(limit.saturating_add(1) as u64)
        .read_to_end(&mut output)?;
    if output.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "decompressed data exceeds size limit",
        ));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reusable_buffers_recover_from_oversize_and_corrupt_blocks() {
        let mut data = Vec::new();
        let mut out = [0; 1024];
        compress_into(&[1; 1025], &mut data);
        assert!(decompress_into(&data, &mut out).is_err());
        assert!(decompress_into(&[0], &mut out).is_err());
        let buffer = data.as_ptr();
        compress_into(&[2; 1024], &mut data);
        assert_eq!(buffer, data.as_ptr());
        assert_eq!(decompress_into(&data, &mut out).unwrap(), out.len());
        assert_eq!(out, [2; 1024]);
    }

    #[test]
    fn rejects_data_larger_than_limit() {
        let compressed = zstd::encode_all(&vec![0u8; 1025][..], 0).unwrap();
        assert!(decompress_with_limit(&compressed, 1024).is_err());
    }

    #[test]
    fn accepts_data_at_limit() {
        let input = vec![0u8; 1024];
        let compressed = zstd::encode_all(&input[..], 0).unwrap();
        assert_eq!(
            decompress_with_limit(&compressed, input.len()).unwrap(),
            input
        );
    }
}
