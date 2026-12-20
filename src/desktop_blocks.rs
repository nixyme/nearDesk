//! Lossless desktop updates. Pending 128x128 blocks are self-contained until
//! the negotiated sender replaces exact repetitions with confirmed references.
use base::message_proto::{
    video_frame, DesktopBlock, DesktopBlockRequest, DesktopBlocks, Message, Misc, VideoFrame,
};
use hbb_common::{anyhow::anyhow, bail, compress, ResultType};
use std::{
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
};

pub const EDGE: usize = 128;
const MAX_SIDE: usize = 8192;
pub const MAX_PIXELS: usize = 3840 * 2160;
// ceil(w / edge) * ceil(h / edge) <= (w / edge + 1) * (h / edge + 1).
const MAX_TILES: usize = MAX_PIXELS.div_ceil(EDGE * EDGE) + 2 * MAX_SIDE.div_ceil(EDGE) + 1;
pub const MAX_DISPLAYS: usize = 8;
// Avoid converting continuous, high-entropy motion into a large lossless stream.
const MAX_BATCH_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHANGED_BYTES: usize = 64 * 1024;
static GENERATION: AtomicU64 = AtomicU64::new(1);
pub(crate) fn next_generation() -> u64 {
    GENERATION.fetch_add(1, Ordering::Relaxed)
}
pub(crate) mod regions;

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
    b.blocks.iter().map(|t| if t.cache_ref == 0 { t.data.len() } else { 11 }).sum()
}
// validate() has already checked uniqueness and bounds at queue admission.
pub fn covers_surface(update: &DesktopBlocks) -> bool {
    geometry(update.width as usize, update.height as usize)
        .is_ok_and(|(cols, rows)| update.blocks.len() == cols * rows)
}
fn geometry(w: usize, h: usize) -> ResultType<(usize, usize)> {
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || w.checked_mul(h).is_none_or(|n| n > MAX_PIXELS) {
        bail!("desktop block surface exceeds bounds");
    }
    Ok((w.div_ceil(EDGE), h.div_ceil(EDGE)))
}
pub(crate) fn rect(index: usize, w: usize, h: usize) -> ResultType<(usize, usize, usize, usize)> {
    let (cols, rows) = geometry(w, h)?;
    if index >= cols * rows {
        bail!("desktop block index out of bounds");
    }
    let x = index % cols * EDGE;
    let y = index / cols * EDGE;
    Ok((x, y, EDGE.min(w - x), EDGE.min(h - y)))
}

pub(crate) fn valid_interaction(b: &DesktopBlocks, generation: u64) -> bool {
    b.generation == generation && b.pts >= 0 && !b.region_stream && b.transaction == 0
        && b.copies.is_empty() && b.blocks.len() == 1 && b.blocks[0].compressed
        && b.blocks[0].version == b.pts as u64 + 1 && validate_batch(b, 4096).is_ok()
}

pub fn validate(update: &DesktopBlocks) -> ResultType<()> {
    if update.cache_tiles && !update.copies.is_empty() {
        bail!("desktop copy cannot carry a cache transaction");
    }
    if !update.copies.is_empty() { return regions::validate_copies(update); }
    if update.region_stream {
        if update.transaction == 0 {
            bail!("missing desktop region transaction");
        }
        return validate_batch(update, regions::MAX_CREDIT);
    }
    validate_batch(update, MAX_BATCH_BYTES)
}

fn validate_batch(update: &DesktopBlocks, byte_limit: usize) -> ResultType<()> {
    if update.cache_tiles && (!update.region_stream || !(1..=regions::MAX_TRANSACTION).contains(&update.transaction)) {
        bail!("invalid desktop cache transaction");
    }
    let (w, h) = (update.width as usize, update.height as usize);
    let (cols, rows) = geometry(w, h)?;
    if update.generation == 0 || update.blocks.is_empty() || update.blocks.len() > cols * rows {
        bail!("invalid desktop block batch");
    }
    let mut seen = [0u64; MAX_TILES.div_ceil(64)];
    let mut total = if update.cache_tiles { 64 + 48 * update.blocks.len() } else { 0 };
    for block in &update.blocks {
        let index = block.index as usize;
        let (_, _, tw, th) = rect(index, w, h)?;
        let row = &mut seen[index / 64];
        let bit = 1u64 << (index % 64);
        if *row & bit != 0
            || block.version == 0
            || (block.cache_ref == 0) == block.data.is_empty()
            || (block.cache_ref != 0 && (!update.cache_tiles || block.compressed))
            || block.data.len() > tw * th * 4
        {
            bail!("invalid desktop block metadata");
        }
        *row |= bit;
        total += if block.cache_ref == 0 { block.data.len() } else { 11 };
        if total > byte_limit {
            bail!("desktop block batch byte limit");
        }
    }
    Ok(())
}

pub fn repair_request(vf: &VideoFrame, initialized: bool) -> Option<Message> {
    let update = blocks(vf)?;
    if update.region_stream { return None; }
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
    previous_bgra: bool,
    last_capture: Option<u64>,
    candidates: Vec<bool>,
    encoded_sizes: Vec<usize>,
    surface_bytes: usize,
    raw: Vec<u8>,
    compressed: Vec<u8>,
    pub region_stream: bool,
    // Auto mode can only start a new lossless surface if its complete
    // baseline fits one transaction. Motion video remains the fallback.
    pub(crate) first_region_credit: Option<usize>,
}
impl Encoder {
    pub fn new(width: usize, height: usize) -> Option<Self> {
        geometry(width, height).ok()?;
        Some(Self {
            generation: next_generation(),
            version: 0,
            width,
            height,
            previous: Vec::new(),
            previous_bgra: false,
            last_capture: None,
            candidates: vec![true; width.div_ceil(EDGE) * height.div_ceil(EDGE)],
            encoded_sizes: vec![0; width.div_ceil(EDGE) * height.div_ceil(EDGE)],
            surface_bytes: 0,
            raw: Vec::new(),
            compressed: Vec::new(),
            region_stream: false,
            first_region_credit: None,
        })
    }
    // None means use the existing encoder instead; no partial update has escaped.
    pub fn encode(&mut self, rgba: Vec<u8>, pts: i64) -> ResultType<Option<DesktopBlocks>> {
        self.encode_pixels(&rgba, self.width * 4, false, None, pts)
    }

    pub(crate) fn has_baseline(&self) -> bool {
        !self.previous.is_empty()
    }

    pub fn encode_pixels(&mut self, data: &[u8], pitch: usize, bgra: bool,
        regions: Option<&scrap::CaptureRegions>, pts: i64) -> ResultType<Option<DesktopBlocks>> {
        self.encode_tiles(data, pitch, bgra, regions, pts, None, None)
    }

    /// Emit a self-contained idle repair without allocating a comparison image.
    #[cfg(all(windows, feature = "vram"))]
    pub fn snapshot_bgra(
        mut self, data: &[u8], pitch: usize, pts: i64, byte_limit: usize,
    ) -> ResultType<Option<DesktopBlocks>> {
        self.encode_tiles(data, pitch, true, None, pts, Some(byte_limit), None)
    }

    #[cfg(all(windows, feature = "vram"))]
    pub(crate) fn idle_regions_bgra(
        mut self, data: &[u8], pitch: usize, pts: i64, byte_limit: usize, busy: &dyn Fn() -> bool,
    ) -> ResultType<Option<DesktopBlocks>> {
        self.region_stream = true;
        self.encode_tiles(data, pitch, true, None, pts, Some(byte_limit), Some(busy))
    }

    fn encode_tiles(&mut self, data: &[u8], pitch: usize, bgra: bool,
        regions: Option<&scrap::CaptureRegions>, pts: i64, snapshot_limit: Option<usize>,
        busy: Option<&dyn Fn() -> bool>) -> ResultType<Option<DesktopBlocks>> {
        if pitch < self.width * 4 || pitch > i32::MAX as usize || pitch.checked_mul(self.height).is_none_or(|size| size > data.len()) {
            bail!("invalid desktop pixel buffer");
        }
        let fresh = self.previous.is_empty() || bgra != self.previous_bgra;
        let cols = self.width.div_ceil(EDGE);
        let rects = regions.filter(|r| !fresh && self.last_capture == Some(r.sequence.wrapping_sub(1)))
            .and_then(|r| r.rects.as_deref());
        self.candidates.fill(rects.is_none());
        if let Some(rects) = rects {
            for &[left, top, right, bottom] in rects {
                if left >= right || top >= bottom || right > self.width || bottom > self.height {
                    self.candidates.fill(true);
                    break;
                }
                for row in top / EDGE..bottom.div_ceil(EDGE) {
                    self.candidates[row * cols + left / EDGE..row * cols + right.div_ceil(EDGE)].fill(true);
                }
            }
        }
        self.version = self
            .version
            .checked_add(1)
            .ok_or_else(|| anyhow!("desktop version exhausted"))?;
        let mut update = DesktopBlocks {
            generation: self.generation,
            region_stream: self.region_stream,
            width: self.width as _,
            height: self.height as _,
            pts,
            ..Default::default()
        };
        let mut total = 0;
        // All tiles, including unchanged-looking ones, must be present on a
        // fresh canvas. Reserve their wire headers before compressing any of
        // them. Never enqueue the whole 2 MiB legacy message on a slow link.
        let baseline_limit = self.first_region_credit.map(|credit| {
            credit.saturating_sub(64 + 48 * self.candidates.len())
        });
        if baseline_limit.is_some_and(|limit| limit < self.candidates.len()) {
            return Ok(None);
        }
        let surface_limit = if self.region_stream { regions::MAX_SURFACE_BYTES } else { MAX_BATCH_BYTES };
        let surface_limit = snapshot_limit.map_or(surface_limit, |limit| limit.min(surface_limit));
        let change_limit = if self.region_stream { regions::MAX_CREDIT * 2 } else { MAX_CHANGED_BYTES };
        let mut surface_bytes = self.surface_bytes;
        for (index, &candidate) in self.candidates.iter().enumerate() {
            if !candidate { continue; }
            if index % 8 == 0 && busy.is_some_and(|check| check()) {
                return Ok(None);
            }
            let (x, y, w, h) = rect(index, self.width, self.height)?;
            let changed = fresh
                || (y..y + h).any(|row| {
                    let start = (row * self.width + x) * 4;
                    let src = row * pitch + x * 4;
                    data[src..src + w * 4] != self.previous[start..start + w * 4]
                });
            if !changed {
                continue;
            }
            let stride = w * 4;
            let src = &data[y * pitch + x * 4..];
            if bgra {
                // Crop and swap R/B in one libyuv pass using the platform SIMD path.
                self.raw.resize(stride * h, 0);
                // SAFETY: pitch and surface length were checked above, rect bounds each
                // source row, and the disjoint destination has exactly h rows of stride bytes.
                let result = unsafe {
                    scrap::ABGRToARGB(src.as_ptr(), pitch as _, self.raw.as_mut_ptr(),
                        stride as _, w as _, h as _)
                };
                if result != 0 {
                    bail!("desktop block conversion failed");
                }
            } else {
                self.raw.clear();
                self.raw.reserve_exact(stride * h);
                for row in src.chunks(pitch).take(h) {
                    self.raw.extend_from_slice(&row[..stride]);
                }
            }
            compress::compress_into(&self.raw, &mut self.compressed);
            let use_compressed = !self.compressed.is_empty() && self.compressed.len() < self.raw.len();
            let len = if use_compressed { self.compressed.len() } else { self.raw.len() };
            surface_bytes = surface_bytes - self.encoded_sizes[index] + len;
            total += len;
            if total > surface_limit || (!fresh && total > change_limit)
                || baseline_limit.is_some_and(|limit| total > limit) {
                return Ok(None);
            }
            update.blocks.push(DesktopBlock {
                index: index as _,
                version: self.version,
                // A repair cache can keep hundreds of blocks alive. Do not pin a
                // 64 KiB compression buffer for a few hundred bytes of text.
                data: if !use_compressed {
                    std::mem::take(&mut self.raw).into()
                } else if len >= self.compressed.capacity() / 2 {
                    std::mem::take(&mut self.compressed).into()
                } else {
                    hbb_common::bytes::Bytes::copy_from_slice(&self.compressed)
                },
                compressed: use_compressed,
                ..Default::default()
            });
        }
        if surface_bytes > surface_limit {
            return Ok(None);
        }
        if snapshot_limit.is_some() { return Ok(Some(update)); }
        if self.first_region_credit.take().is_some() {
            self.region_stream = true;
            update.region_stream = true;
        }
        self.previous.resize(self.width * self.height * 4, 0);
        for tile in &update.blocks {
            let index = tile.index as usize;
            self.encoded_sizes[index] = tile.data.len();
            let (x, y, w, h) = rect(index, self.width, self.height)?;
            for row in y..y+h {
                let dest = (row * self.width + x) * 4;
                let src = row * pitch + x * 4;
                self.previous[dest..dest + w*4].copy_from_slice(&data[src..src + w*4]);
            }
        }
        self.surface_bytes = surface_bytes;
        self.last_capture = regions.map(|r| r.sequence);
        self.previous_bgra = bgra;
        Ok(Some(update))
    }
}

// Merge only before a message is handed to the ordered transport. Keeping every
// unchanged pending block is essential: dropping a whole old batch loses pixels.
pub fn merge(older: &mut DesktopBlocks, newer: &DesktopBlocks) -> ResultType<usize> {
    validate(newer)?;
    merge_validated(older, newer)
}

fn merge_validated(older: &mut DesktopBlocks, newer: &DesktopBlocks) -> ResultType<usize> {
    if older.region_stream || newer.region_stream {
        bail!("acknowledged region transactions must retain their boundaries");
    }
    if newer.generation < older.generation {
        return Ok(bytes(older));
    }
    if newer.generation != older.generation {
        *older = newer.clone();
        return Ok(bytes(older));
    }
    if (older.width, older.height) != (newer.width, newer.height) {
        bail!("desktop geometry changed within generation");
    }
    // The encoder emits tiles in raster order. A typical cursor or text update
    // changes one tile in the full repair cache; keep the other tiles in place.
    let (cols, rows) = geometry(older.width as usize, older.height as usize)?;
    let mut slots = [u16::MAX; MAX_TILES];
    let positions = &mut slots[..cols * rows];
    let mut total = 0;
    for (i, tile) in older.blocks.iter().enumerate() {
        let slot = positions
            .get_mut(tile.index as usize)
            .ok_or_else(|| anyhow!("desktop block index out of bounds"))?;
        *slot = i as u16;
        total += tile.data.len();
    }
    for tile in &newer.blocks {
        let i = usize::from(positions[tile.index as usize]);
        if i < older.blocks.len() {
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
        let i = usize::from(positions[tile.index as usize]);
        if i < older.blocks.len() {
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
    Ok(total)
}

#[derive(Default)]
pub struct Pending {
    surfaces: HashMap<i32, DesktopBlocks>,
    latest: HashMap<i32, DesktopBlocks>,
    pub(crate) regions: regions::Sender,
}
impl Pending {
    pub(crate) fn push_region(&mut self, display: i32, update: &DesktopBlocks, credit: usize) -> ResultType<bool> {
        let wake = self.regions.push(display, update, credit)?;
        self.surfaces.remove(&display);
        self.latest.remove(&display);
        Ok(wake)
    }

    // True requests one wake token. Additional changes replace data behind it.
    pub fn push(&mut self, display: i32, update: &DesktopBlocks) -> ResultType<bool> {
        if display < 0 || display as usize >= MAX_DISPLAYS {
            bail!("desktop display exceeds bounds");
        }
        validate(update)?;
        self.regions.forget(display);
        if let Some(latest) = self.latest.get_mut(&display) {
            merge_validated(latest, update)?;
        } else {
            self.latest.insert(display, update.clone());
        }
        if let Some(old) = self.surfaces.get_mut(&display) {
            let new_generation = old.generation < update.generation;
            merge_validated(old, update)?;
            Ok(new_generation)
        } else {
            self.surfaces.insert(display, update.clone());
            Ok(true)
        }
    }
    pub fn forget(&mut self, display: i32) {
        self.regions.forget(display);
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

fn put_tile(image: &mut [u8], width: usize, (x, y, w, h): (usize, usize, usize, usize), raw: &[u8]) {
    for (row, pixels) in raw.chunks_exact(w * 4).take(h).enumerate() {
        let start = ((y + row) * width + x) * 4;
        image[start..start + pixels.len()].copy_from_slice(pixels);
    }
}

pub struct Decoder {
    generation: u64,
    history: regions::History,
    assembling: bool,
    versions: Vec<u64>,
    image: scrap::ImageRgb,
    copy_pixels: Vec<u8>,
    #[cfg(all(windows, feature = "vram", feature = "flutter"))]
    gpu_copies: Vec<([usize; 4], [usize; 2])>,
    #[cfg(all(windows, feature = "vram", feature = "flutter"))]
    changed: Vec<[usize; 4]>,
}

impl Default for Decoder {
    fn default() -> Self {
        Self {
            generation: 0,
            history: Default::default(),
            assembling: false,
            versions: Vec::new(),
            image: scrap::ImageRgb::new(scrap::ImageFormat::ABGR, 1),
            copy_pixels: Vec::new(),
            #[cfg(all(windows, feature = "vram", feature = "flutter"))]
            gpu_copies: Vec::new(),
            #[cfg(all(windows, feature = "vram", feature = "flutter"))]
            changed: Vec::new(),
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
        if self.active() {
            *self = Self::default();
        }
    }

    pub fn image(&self) -> &scrap::ImageRgb {
        &self.image
    }

    #[cfg(all(windows, feature = "vram", feature = "flutter"))]
    pub fn canvas_update(&self) -> (u64, &[[usize; 4]]) {
        (self.generation, &self.changed)
    }

    #[cfg(all(windows, feature = "vram", feature = "flutter"))]
    pub fn canvas_copies(&self) -> &[([usize; 4], [usize; 2])] {
        &self.gpu_copies
    }

    pub fn apply(&mut self, update: &DesktopBlocks) -> ResultType<bool> {
        validate(update)?;
        if !update.copies.is_empty() { return regions::apply_copies(self, update); }
        let (w, h) = (update.width as usize, update.height as usize);
        let (cols, rows) = geometry(w, h)?;
        if update.generation < self.generation {
            return Ok(false);
        }
        let fresh = update.generation != self.generation;
        if !fresh && (w, h) != (self.image.w, self.image.h) {
            bail!("desktop geometry changed within generation");
        }
        // validate() guarantees unique in-range indices. An incomplete region
        // transaction starts on a blank surface and cannot expose the old pixels.
        if fresh && !update.region_stream && update.blocks.len() != cols * rows {
            bail!("new desktop surface is incomplete");
        }
        // Retries can arrive after a later transaction evicts their source.
        // Never resolve or commit these a second time.
        if update.cache_tiles && !fresh && self.history.duplicate(update.transaction) {
            return Ok(false);
        }
        let expanded = if update.cache_tiles && update.blocks.iter().any(|t| t.cache_ref != 0) {
            Some(self.history.expand(update, fresh)?)
        } else {
            None
        };
        let tiles = &expanded.as_ref().unwrap_or(update).blocks;
        // A fresh surface is private until the last tile succeeds. Scatter into it
        // immediately, reusing one tile of scratch. For deltas stage only the changed
        // compressed pixels, so a bad last block cannot partially modify the display.
        let mut next = fresh.then(|| vec![0; w * h * 4]);
        let mut scratch = std::mem::take(&mut self.copy_pixels);
        let mut used = 0;
        let mut deltas = Vec::with_capacity(if fresh { 0 } else { update.blocks.len() });
        for tile in tiles {
            let index = tile.index as usize;
            if !fresh && tile.version <= self.versions[index] {
                continue;
            }
            let area @ (_, _, tw, th) = rect(index, w, h)?;
            let expected = tw * th * 4;
            let raw = if tile.compressed {
                let end = used + expected;
                if scratch.len() < end {
                    scratch.resize(end, 0);
                }
                let dst = &mut scratch[used..end];
                if compress::decompress_into(&tile.data, dst)? != expected {
                    bail!("invalid desktop block pixel count");
                }
                &dst[..]
            } else {
                if tile.data.len() != expected {
                    bail!("invalid desktop block pixel count");
                }
                tile.data.as_ref()
            };
            if let Some(image) = &mut next {
                put_tile(image, w, area, raw);
            } else {
                deltas.push((tile, area, used));
                if tile.compressed { used += expected; }
            }
        }
        let changed = fresh || !deltas.is_empty();
        #[cfg(all(windows, feature = "vram", feature = "flutter"))]
        if changed {
            self.changed.clear();
            self.gpu_copies.clear();
        }
        if let Some(image) = next {
            self.generation = update.generation;
            self.history = Default::default();
            self.assembling = update.cache_tiles && update.blocks.len() < cols * rows;
            self.image.w = w;
            self.image.h = h;
            self.image.raw = image;
            self.versions.clear();
            self.versions.resize(cols * rows, 0);
            for tile in &update.blocks {
                self.versions[tile.index as usize] = tile.version;
            }
            #[cfg(all(windows, feature = "vram", feature = "flutter"))]
            self.changed.push([0, 0, w, h]);
        } else {
            for (tile, area, offset) in deltas {
                let raw = if tile.compressed {
                    &scratch[offset..offset + area.2 * area.3 * 4]
                } else {
                    tile.data.as_ref()
                };
                put_tile(&mut self.image.raw, w, area, raw);
                self.versions[tile.index as usize] = tile.version;
                #[cfg(all(windows, feature = "vram", feature = "flutter"))]
                self.changed.push([area.0, area.1, area.0 + area.2, area.1 + area.3]);
            }
        }
        // Large updates are rare. Do not retain a full decoded desktop between deltas.
        if scratch.capacity() <= MAX_BATCH_BYTES {
            self.copy_pixels = scratch;
        }
        if update.cache_tiles {
            self.history.commit(update, false);
        }
        if self.assembling {
            // Keep the current video visible while a new lossless surface arrives.
            // Acknowledge each valid transaction, but only publish complete pixels.
            if self.versions.contains(&0) {
                return Ok(false);
            }
            self.assembling = false;
            // A decoder reset can leave a GPU canvas with the same generation.
            // Earlier chunks were never submitted, so upload the entire surface.
            #[cfg(all(windows, feature = "vram", feature = "flutter"))]
            {
                self.changed.clear();
                self.changed.push([0, 0, w, h]);
            }
        }
        Ok(changed)
    }
}

#[cfg(test)]
#[path = "desktop_blocks/office_traces.rs"]
mod office_traces;

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(all(windows, feature = "vram"))]
    #[test]
    fn still_bgra_snapshot_preserves_one_pixel_text_edges_and_row_padding() {
        let (w, h) = (385, 259);
        let pitch = w * 4 + 12;
        let mut bgra = vec![0x77; h * pitch];
        let mut rgb = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let [r, g, b] = if (x + y / 17) % 2 == 0 { [245, 15, 25] } else { [18, 75, 235] };
                let at = y * pitch + x * 4;
                bgra[at..at + 4].copy_from_slice(&[b, g, r, 255]);
                rgb.extend_from_slice(&[r, g, b, 255]);
            }
        }
        let snapshot = Encoder::new(w, h).unwrap().snapshot_bgra(&bgra, pitch, 123, MAX_BATCH_BYTES).unwrap().unwrap();
        let size = bytes(&snapshot);
        for limit in [size - 1, size] {
            let bounded = Encoder::new(w, h).unwrap().snapshot_bgra(&bgra, pitch, 123, limit).unwrap();
            assert_eq!(bounded.is_some(), limit == size);
        }
        assert!(covers_surface(&snapshot));
        let mut decoder = Decoder::default();
        assert!(decoder.apply(&snapshot).unwrap());
        assert_eq!(decoder.image().raw, rgb);
        assert!(decoder.copy_pixels.capacity() <= EDGE * EDGE * 4);
    }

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
        bad.generation += 1;
        assert!(dec.apply(&bad).is_err());
        assert_eq!(dec.image().raw, before);
        assert_eq!(dec.generation, initial.generation);
        assert_eq!(dec.versions, vec![1, 1]);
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
