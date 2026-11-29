//! Lossless desktop updates. Each 128x128 block is self-contained; only pending
//! updates to the same block may be replaced. Predictive video uses its old path.
use base::message_proto::{
    video_frame, DesktopBlock, DesktopBlockRequest, DesktopBlocks, Message, Misc, VideoFrame,
};
use hbb_common::{anyhow::anyhow, bail, compress, ResultType};
use std::{
    borrow::Cow,
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
};

pub const EDGE: usize = 128;
pub const MAX_PIXELS: usize = 3840 * 2160;
pub const MAX_DISPLAYS: usize = 8;
// Avoid converting continuous, high-entropy motion into a large lossless stream.
const MAX_BATCH_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHANGED_BYTES: usize = 64 * 1024;
static GENERATION: AtomicU64 = AtomicU64::new(1);

pub fn is_frame(vf: &VideoFrame) -> bool {
    matches!(vf.union, Some(video_frame::Union::DesktopBlocks(_)))
}
pub fn blocks(vf: &VideoFrame) -> Option<&DesktopBlocks> {
    match &vf.union {
        Some(video_frame::Union::DesktopBlocks(b)) => Some(b),
        _ => None,
    }
}
pub fn bytes(b: &DesktopBlocks) -> usize {
    b.blocks.iter().map(|t| t.data.len()).sum()
}
// validate() has already checked uniqueness and bounds at queue admission.
pub fn covers_surface(update: &DesktopBlocks) -> bool {
    geometry(update.width as usize, update.height as usize)
        .is_ok_and(|(cols, rows)| update.blocks.len() == cols * rows)
}
fn geometry(w: usize, h: usize) -> ResultType<(usize, usize)> {
    if w == 0 || h == 0 || w > 8192 || h > 8192 || w.checked_mul(h).is_none_or(|n| n > MAX_PIXELS) {
        bail!("desktop block surface exceeds bounds");
    }
    Ok((w.div_ceil(EDGE), h.div_ceil(EDGE)))
}
fn rect(index: usize, w: usize, h: usize) -> ResultType<(usize, usize, usize, usize)> {
    let (cols, rows) = geometry(w, h)?;
    if index >= cols * rows {
        bail!("desktop block index out of bounds");
    }
    let x = index % cols * EDGE;
    let y = index / cols * EDGE;
    Ok((x, y, EDGE.min(w - x), EDGE.min(h - y)))
}

pub fn validate(update: &DesktopBlocks) -> ResultType<()> {
    let (w, h) = (update.width as usize, update.height as usize);
    let (cols, rows) = geometry(w, h)?;
    if update.generation == 0 || update.blocks.is_empty() || update.blocks.len() > cols * rows {
        bail!("invalid desktop block batch");
    }
    let mut seen = vec![false; cols * rows];
    let mut total = 0usize;
    for block in &update.blocks {
        let index = block.index as usize;
        let (_, _, tw, th) = rect(index, w, h)?;
        if seen[index]
            || block.version == 0
            || block.data.is_empty()
            || block.data.len() > tw * th * 4
        {
            bail!("invalid desktop block metadata");
        }
        seen[index] = true;
        total += block.data.len();
        if total > MAX_BATCH_BYTES {
            bail!("desktop block batch byte limit");
        }
    }
    Ok(())
}

pub fn repair_request(vf: &VideoFrame, initialized: bool) -> Option<Message> {
    let update = blocks(vf)?;
    let mut misc = Misc::new();
    misc.set_desktop_block_request(DesktopBlockRequest {
        display: vf.display,
        generation: update.generation,
        indices: if initialized {
            update.blocks.iter().map(|b| b.index).collect()
        } else {
            vec![]
        },
        ..Default::default()
    });
    let mut message = Message::new();
    message.set_misc(misc);
    Some(message)
}

pub struct Encoder {
    generation: u64,
    version: u64,
    width: usize,
    height: usize,
    previous: Vec<u8>,
    encoded_sizes: Vec<usize>,
}
impl Encoder {
    pub fn new(width: usize, height: usize) -> Option<Self> {
        geometry(width, height).ok()?;
        Some(Self {
            generation: GENERATION.fetch_add(1, Ordering::Relaxed),
            version: 0,
            width,
            height,
            previous: Vec::new(),
            encoded_sizes: vec![0; width.div_ceil(EDGE) * height.div_ceil(EDGE)],
        })
    }
    // None means use the existing encoder instead; no partial update has escaped.
    pub fn encode(&mut self, rgba: Vec<u8>, pts: i64) -> ResultType<Option<DesktopBlocks>> {
        if rgba.len() != self.width * self.height * 4 {
            bail!("invalid desktop pixel buffer");
        }
        self.version = self
            .version
            .checked_add(1)
            .ok_or_else(|| anyhow!("desktop version exhausted"))?;
        let (cols, rows) = geometry(self.width, self.height)?;
        let mut update = DesktopBlocks {
            generation: self.generation,
            width: self.width as _,
            height: self.height as _,
            pts,
            ..Default::default()
        };
        let mut total = 0;
        for index in 0..cols * rows {
            let (x, y, w, h) = rect(index, self.width, self.height)?;
            let changed = self.previous.is_empty()
                || (y..y + h).any(|row| {
                    let start = (row * self.width + x) * 4;
                    rgba[start..start + w * 4] != self.previous[start..start + w * 4]
                });
            if !changed {
                continue;
            }
            let mut raw = Vec::with_capacity(w * h * 4);
            for row in y..y + h {
                let start = (row * self.width + x) * 4;
                raw.extend_from_slice(&rgba[start..start + w * 4]);
            }
            let compressed = compress::compress(&raw);
            let use_compressed = !compressed.is_empty() && compressed.len() < raw.len();
            let data = if use_compressed { compressed } else { raw };
            self.encoded_sizes[index] = data.len();
            total += data.len();
            if total > MAX_BATCH_BYTES || (!self.previous.is_empty() && total > MAX_CHANGED_BYTES) {
                return Ok(None);
            }
            update.blocks.push(DesktopBlock {
                index: index as _,
                version: self.version,
                data: data.into(),
                compressed: use_compressed,
                ..Default::default()
            });
        }
        if self.encoded_sizes.iter().sum::<usize>() > MAX_BATCH_BYTES {
            return Ok(None);
        }
        self.previous = rgba;
        Ok(Some(update))
    }
}

// Merge only before a message is handed to the ordered transport. Keeping every
// unchanged pending block is essential: dropping a whole old batch loses pixels.
pub fn merge(older: &mut DesktopBlocks, newer: &DesktopBlocks) -> ResultType<()> {
    validate(newer)?;
    if newer.generation < older.generation {
        return Ok(());
    }
    if newer.generation != older.generation {
        *older = newer.clone();
        return Ok(());
    }
    if (older.width, older.height) != (newer.width, newer.height) {
        bail!("desktop geometry changed within generation");
    }
    // The encoder emits tiles in raster order. A typical cursor or text update
    // changes one tile in the full repair cache; keep the other tiles in place.
    let (cols, rows) = geometry(older.width as usize, older.height as usize)?;
    let mut positions = vec![None; cols * rows];
    let mut total = 0;
    for (i, tile) in older.blocks.iter().enumerate() {
        let slot = positions
            .get_mut(tile.index as usize)
            .ok_or_else(|| anyhow!("desktop block index out of bounds"))?;
        *slot = Some(i);
        total += tile.data.len();
    }
    for tile in &newer.blocks {
        if let Some(i) = positions[tile.index as usize] {
            let old = &older.blocks[i];
            if old.version >= tile.version {
                continue;
            }
            total -= old.data.len();
        }
        total += tile.data.len();
    }
    if total > MAX_BATCH_BYTES {
        bail!("merged desktop block byte limit");
    }
    for tile in &newer.blocks {
        if let Some(i) = positions[tile.index as usize] {
            if tile.version > older.blocks[i].version {
                older.blocks[i] = tile.clone();
            }
        } else {
            older.blocks.push(tile.clone());
        }
    }
    if !older.blocks.is_sorted_by_key(|tile| tile.index) {
        older.blocks.sort_unstable_by_key(|tile| tile.index);
    }
    older.pts = older.pts.max(newer.pts);
    Ok(())
}

#[derive(Default)]
pub struct Pending {
    surfaces: HashMap<i32, DesktopBlocks>,
    latest: HashMap<i32, DesktopBlocks>,
}
impl Pending {
    // True requests one wake token. Additional changes replace data behind it.
    pub fn push(&mut self, display: i32, update: &DesktopBlocks) -> ResultType<bool> {
        if display < 0 || display as usize >= MAX_DISPLAYS {
            bail!("desktop display exceeds bounds");
        }
        validate(update)?;
        if let Some(latest) = self.latest.get_mut(&display) {
            merge(latest, update)?;
        } else {
            self.latest.insert(display, update.clone());
        }
        if let Some(old) = self.surfaces.get_mut(&display) {
            let new_generation = old.generation < update.generation;
            merge(old, update)?;
            Ok(new_generation)
        } else {
            self.surfaces.insert(display, update.clone());
            Ok(true)
        }
    }
    pub fn forget(&mut self, display: i32) {
        self.surfaces.remove(&display);
        self.latest.remove(&display);
    }

    pub fn repair(&mut self, request: &DesktopBlockRequest) -> Option<DesktopBlocks> {
        let surface = self.latest.get(&request.display)?;
        if request.generation != surface.generation || request.indices.len() > surface.blocks.len()
        {
            return None;
        }
        if request
            .indices
            .iter()
            .any(|index| !surface.blocks.iter().any(|b| b.index == *index))
        {
            return None;
        }
        let mut update = surface.clone();
        if !request.indices.is_empty() {
            update.blocks.retain(|b| request.indices.contains(&b.index));
        }
        Some(update)
    }

    pub fn take(&mut self, display: i32, generation: u64) -> Option<DesktopBlocks> {
        if self.surfaces.get(&display)?.generation != generation {
            return None;
        }
        self.surfaces.remove(&display)
    }
}

pub struct Decoder {
    generation: u64,
    versions: Vec<u64>,
    image: scrap::ImageRgb,
}

impl Default for Decoder {
    fn default() -> Self {
        Self {
            generation: 0,
            versions: Vec::new(),
            image: scrap::ImageRgb::new(scrap::ImageFormat::ABGR, 1),
        }
    }
}
impl Decoder {
    pub fn active(&self) -> bool {
        self.generation != 0
    }
    pub fn initialized_for(&self, generation: u64) -> bool {
        self.generation == generation
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn image(&self) -> &scrap::ImageRgb {
        &self.image
    }

    pub fn apply(&mut self, update: &DesktopBlocks) -> ResultType<bool> {
        validate(update)?;
        let (w, h) = (update.width as usize, update.height as usize);
        let (cols, rows) = geometry(w, h)?;
        if update.generation == 0 {
            bail!("invalid desktop generation");
        }
        if update.generation < self.generation {
            return Ok(false);
        }
        let fresh = update.generation != self.generation;
        if !fresh && (w, h) != (self.image.w, self.image.h) {
            bail!("desktop geometry changed within generation");
        }
        if update.blocks.len() > cols * rows {
            bail!("too many desktop blocks");
        }
        let mut decoded = Vec::with_capacity(update.blocks.len());
        // Validate and decode the entire batch before touching visible pixels.
        for tile in &update.blocks {
            let index = tile.index as usize;
            let (x, y, tw, th) = rect(index, w, h)?;
            if !fresh && tile.version <= self.versions[index] {
                continue;
            }
            let expected = tw * th * 4;
            if tile.data.len() > expected {
                bail!("desktop block payload exceeds bounds");
            }
            let raw = if tile.compressed {
                Cow::Owned(compress::decompress_with_limit(&tile.data, expected)?)
            } else {
                Cow::Borrowed(tile.data.as_ref())
            };
            if raw.len() != expected {
                bail!("invalid desktop block pixel count");
            }
            decoded.push((index, tile.version, x, y, tw, th, raw));
        }
        // validate() guarantees unique in-range indices, so a full tile count
        // proves that a new generation contains every tile.
        if fresh && update.blocks.len() != cols * rows {
            bail!("new desktop surface is incomplete");
        }
        if fresh {
            self.generation = update.generation;
            self.image.w = w;
            self.image.h = h;
            self.versions.resize(cols * rows, 0);
            self.image.raw.resize(w * h * 4, 0);
        }
        if decoded.is_empty() {
            return Ok(false);
        }
        for (index, version, x, y, tw, th, raw) in decoded {
            for row in 0..th {
                let start = ((y + row) * w + x) * 4;
                self.image.raw[start..start + tw * 4]
                    .copy_from_slice(&raw[row * tw * 4..(row + 1) * tw * 4]);
            }
            self.versions[index] = version;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lossless_edges_and_alpha_survive_initial_and_local_updates() {
        let (w, h) = (257, 131);
        let mut pixels: Vec<u8> = (0..w * h * 4).map(|n| (n * 17 % 251) as u8).collect();
        let mut enc = Encoder::new(w, h).unwrap();
        let mut dec = Decoder::default();
        let initial = enc.encode(pixels.clone(), 1).unwrap().unwrap();
        assert!(dec.apply(&initial).unwrap());
        assert_eq!(dec.image().raw, pixels);
        pixels[(130 * w + 256) * 4] ^= 127;
        let update = enc.encode(pixels.clone(), 2).unwrap().unwrap();
        assert_eq!(update.blocks.len(), 1);
        assert!(!update.blocks[0].data.is_empty());
        assert!(dec.apply(&update).unwrap());
        assert_eq!(dec.image().raw, pixels);
        assert!(!dec.apply(&initial).unwrap());
        assert_eq!(dec.image().raw, pixels);
    }
    #[test]
    fn stalled_viewer_coalesces_without_losing_other_changed_blocks() {
        let mut enc = Encoder::new(256, 128).unwrap();
        let mut pixels = vec![0; 256 * 128 * 4];
        let first = enc.encode(pixels.clone(), 1).unwrap().unwrap();
        let mut pending = Pending::default();
        assert!(pending.push(0, &first).unwrap());
        pixels[0] = 1;
        let second = enc.encode(pixels.clone(), 2).unwrap().unwrap();
        assert!(!pending.push(0, &second).unwrap());
        pixels[128 * 4] = 2;
        let third = enc.encode(pixels.clone(), 3).unwrap().unwrap();
        assert!(!pending.push(0, &third).unwrap());
        let latest = pending.take(0, first.generation).unwrap();
        assert_eq!(latest.blocks.len(), 2);
        let mut dec = Decoder::default();
        dec.apply(&latest).unwrap();
        assert_eq!(dec.image().raw, pixels);
        assert!(pending.take(0, first.generation).is_none());
    }
    #[test]
    fn missing_or_corrupt_block_never_partially_changes_the_display() {
        let mut enc = Encoder::new(256, 128).unwrap();
        let initial = enc.encode(vec![9; 256 * 128 * 4], 1).unwrap().unwrap();
        let mut dec = Decoder::default();
        let mut missing = initial.clone();
        missing.blocks.pop();
        assert!(dec.apply(&missing).is_err());
        assert!(dec.image().raw.is_empty());
        dec.apply(&initial).unwrap();
        let before = dec.image().raw.clone();
        let mut bad = enc.encode(vec![7; 256 * 128 * 4], 2).unwrap().unwrap();
        bad.blocks[1].data = vec![0].into();
        assert!(dec.apply(&bad).is_err());
        assert_eq!(dec.image().raw, before);
        let mut duplicate = initial.clone();
        duplicate.blocks[1] = duplicate.blocks[0].clone();
        assert!(dec.apply(&duplicate).is_err());
    }
    #[test]
    fn generation_change_cannot_reuse_old_pixels_or_wake_tokens() {
        let a = Encoder::new(1, 1)
            .unwrap()
            .encode(vec![1; 4], 1)
            .unwrap()
            .unwrap();
        let b = Encoder::new(2, 1)
            .unwrap()
            .encode(vec![2; 8], 1)
            .unwrap()
            .unwrap();
        let mut pending = Pending::default();
        pending.push(0, &a).unwrap();
        assert!(pending.push(0, &b).unwrap());
        assert!(pending.take(0, a.generation).is_none());
        let mut dec = Decoder::default();
        dec.apply(&a).unwrap();
        dec.apply(&b).unwrap();
        assert!(!dec.apply(&a).unwrap());
        assert_eq!(dec.image().raw, vec![2; 8]);
    }
    #[test]
    fn dimensions_and_expanding_payloads_are_bounded() {
        assert!(Encoder::new(usize::MAX, 2).is_none());
        let mut update = Encoder::new(128, 128)
            .unwrap()
            .encode(vec![0; 128 * 128 * 4], 1)
            .unwrap()
            .unwrap();
        update.blocks[0].data = compress::compress(&vec![0; 128 * 128 * 4 + 1]).into();
        update.blocks[0].compressed = true;
        assert!(Decoder::default().apply(&update).is_err());
    }
    #[test]
    fn local_repair_uses_only_requested_latest_blocks_and_keeps_retryable() {
        let mut encoder = Encoder::new(256, 128).unwrap();
        let mut pixels = vec![1; 256 * 128 * 4];
        let init = encoder.encode(pixels.clone(), 1).unwrap().unwrap();
        let mut pending = Pending::default();
        pending.push(0, &init).unwrap();
        pending.take(0, init.generation);
        pixels[0] = 7;
        let change = encoder.encode(pixels.clone(), 2).unwrap().unwrap();
        pending.push(0, &change).unwrap();
        let request = DesktopBlockRequest {
            display: 0,
            generation: init.generation,
            indices: vec![0],
            ..Default::default()
        };
        let repair = pending.repair(&request).unwrap();
        assert_eq!(repair.blocks.len(), 1);
        assert_eq!(repair.blocks[0].version, 2);
        assert!(
            pending.repair(&request).is_some(),
            "a second missing batch must not be silently suppressed"
        );
        let mut decoder = Decoder::default();
        decoder.apply(&init).unwrap();
        decoder.apply(&repair).unwrap();
        assert_eq!(decoder.image().raw, pixels);
        let wrong = DesktopBlockRequest {
            generation: 0,
            ..request.clone()
        };
        assert!(pending.repair(&wrong).is_none());
        pending.forget(0);
        assert!(pending.repair(&request).is_none());
    }

    #[test]
    fn invalid_merge_does_not_change_existing_pending_pixels() {
        let a = Encoder::new(256, 128)
            .unwrap()
            .encode(vec![1; 256 * 128 * 4], 1)
            .unwrap()
            .unwrap();
        let mut pending = a.clone();
        let mut bad = a.clone();
        bad.blocks[0].index = u32::MAX;
        assert!(merge(&mut pending, &bad).is_err());
        assert_eq!(pending, a);
    }

    #[test]
    fn sparse_merge_handles_unordered_input_and_reuses_the_full_surface() {
        let mut encoder = Encoder::new(384, 128).unwrap();
        let initial = encoder
            .encode(vec![0; 384 * 128 * 4], 1)
            .unwrap()
            .unwrap();
        let mut pending = initial.clone();
        pending.blocks.swap_remove(0);
        let mut update = initial.clone();
        update.blocks[0].version = 3;
        update.blocks[1].version = 2;
        update.blocks.reverse();
        merge(&mut pending, &update).unwrap();
        assert_eq!(
            pending
                .blocks
                .iter()
                .map(|b| (b.index, b.version))
                .collect::<Vec<_>>(),
            [(0, 3), (1, 2), (2, 1)]
        );
        let allocation = pending.blocks.as_ptr();
        update.blocks.retain(|b| b.index == 1);
        update.blocks[0].version = 4;
        merge(&mut pending, &update).unwrap();
        assert_eq!(pending.blocks[1].version, 4);
        assert_eq!(pending.blocks.as_ptr(), allocation);
        merge(&mut pending, &initial).unwrap();
        assert_eq!(pending.blocks[1].version, 4);
    }

    #[test]
    fn oversized_union_leaves_the_repair_cache_intact() {
        let tile = DesktopBlock {
            version: 1,
            data: vec![0; EDGE * EDGE * 4].into(),
            ..Default::default()
        };
        let mut pending = DesktopBlocks {
            width: (33 * EDGE) as _,
            height: EDGE as _,
            generation: 1,
            pts: 1,
            blocks: (0..32)
                .map(|index| DesktopBlock { index, ..tile.clone() })
                .collect(),
            ..Default::default()
        };
        let before = pending.clone();
        let update = DesktopBlocks {
            pts: 2,
            blocks: vec![
                DesktopBlock { version: 2, ..tile.clone() },
                DesktopBlock { index: 32, ..tile },
            ],
            ..before.clone()
        };
        assert!(validate(&update).is_ok());
        assert!(merge(&mut pending, &update).is_err());
        assert_eq!(pending, before);
    }

    #[test]
    fn predictive_fallback_rejects_large_motion_without_publishing_partial_blocks() {
        let mut encoder = Encoder::new(256, 256).unwrap();
        encoder.encode(vec![0; 256 * 256 * 4], 1).unwrap().unwrap();
        let mut n = 123u32;
        let pixels: Vec<u8> = (0..256 * 256 * 4)
            .map(|_| {
                n ^= n << 13;
                n ^= n >> 17;
                n ^= n << 5;
                n as u8
            })
            .collect();
        assert!(encoder.encode(pixels, 2).unwrap().is_none());
    }
}
