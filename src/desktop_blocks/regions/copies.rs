use super::{
    super::{geometry, rect, Decoder, EDGE},
    Surface,
};
use base::message_proto::{DesktopBlocks, DesktopRegionCopy};
use hbb_common::{bail, ResultType};

pub(super) const MAX_COPIES: usize = 8;

// Search only neighboring tiles. Matching the actual lossless payload and format
// proves pixel equality without assuming a scroll distance from the input event.
pub(super) fn plan(surface: &Surface, update: &DesktopBlocks) -> Vec<DesktopRegionCopy> {
    if surface.flight.is_some()
        || !surface.due.is_empty()
        || update.blocks.is_empty()
        || update.blocks.len() > MAX_COPIES
        || super::super::bytes(update) + 64 + 48 * update.blocks.len() > surface.credit
    {
        return Vec::new();
    }
    let w = surface.width as usize;
    let h = surface.height as usize;
    let cols = w.div_ceil(EDGE);
    let mut copies = Vec::with_capacity(update.blocks.len());
    for tile in &update.blocks {
        let index = tile.index as usize;
        let prior = &surface.latest[index];
        if tile.version <= prior.version || tile.data.len() < 96 {
            return Vec::new();
        }
        let Ok((_, _, tw, th)) = rect(index, w, h) else {
            return Vec::new();
        };
        let col = index % cols;
        let row = index / cols;
        let candidates = [
            (0isize, -1isize),
            (0, 1),
            (-1, 0),
            (1, 0),
            (0, -2),
            (0, 2),
            (-2, 0),
            (2, 0),
        ];
        let source = candidates.iter().find_map(|&(dx, dy)| {
            let sx = col.checked_add_signed(dx)?;
            let sy = row.checked_add_signed(dy)?;
            if sx >= cols || sy >= h.div_ceil(EDGE) {
                return None;
            }
            let src = &surface.latest[sy * cols + sx];
            let (_, _, sw, sh) = rect(src.index as usize, w, h).ok()?;
            ((sw, sh) == (tw, th) && src.compressed == tile.compressed && src.data == tile.data)
                .then_some(src)
        });
        let Some(source) = source else {
            return Vec::new();
        };
        copies.push(DesktopRegionCopy {
            source: source.index,
            source_version: source.version,
            target: tile.index,
            base_version: prior.version,
            version: tile.version,
            ..Default::default()
        });
    }
    copies
}

pub(crate) fn validate_copies(update: &DesktopBlocks) -> ResultType<()> {
    if !update.region_stream
        || update.generation == 0
        || update.transaction == 0
        || !update.blocks.is_empty()
        || update.copies.is_empty()
        || update.copies.len() > MAX_COPIES
    {
        bail!("invalid desktop copy transaction");
    }
    let (w, h) = (update.width as usize, update.height as usize);
    geometry(w, h)?;
    for (i, copy) in update.copies.iter().enumerate() {
        let (_, _, sw, sh) = rect(copy.source as usize, w, h)?;
        let (_, _, tw, th) = rect(copy.target as usize, w, h)?;
        if (sw, sh) != (tw, th)
            || copy.source == copy.target
            || copy.source_version == 0
            || copy.base_version == 0
            || copy.version <= copy.base_version
            || update.copies[..i].iter().any(|c| c.target == copy.target)
        {
            bail!("invalid desktop copy dependency");
        }
    }
    Ok(())
}

pub(crate) fn apply_copies(decoder: &mut Decoder, update: &DesktopBlocks) -> ResultType<bool> {
    if update.generation < decoder.generation {
        return Ok(false);
    }
    let (w, h) = (decoder.image.w, decoder.image.h);
    if decoder.assembling
        || decoder.generation != update.generation
        || (w, h) != (update.width as usize, update.height as usize)
    {
        bail!("desktop copy surface is unavailable");
    }
    if update
        .copies
        .iter()
        .all(|c| decoder.versions[c.target as usize] >= c.version)
    {
        return Ok(false);
    }
    if update.copies.iter().any(|c| {
        decoder.versions[c.target as usize] != c.base_version
            || decoder.versions[c.source as usize] != c.source_version
    }) {
        bail!("desktop copy base changed");
    }
    // All sources refer to the pre-transaction canvas, including cycles.
    // Prepare the row spans and snapshot each source before writing any target.
    let mut spans = Vec::with_capacity(update.copies.len());
    decoder.copy_pixels.clear();
    for copy in &update.copies {
        let (sx, sy, width, height) = rect(copy.source as usize, w, h)?;
        let (tx, ty, _, _) = rect(copy.target as usize, w, h)?;
        let start = decoder.copy_pixels.len();
        for y in sy..sy + height {
            let src = (y * w + sx) * 4;
            decoder
                .copy_pixels
                .extend_from_slice(&decoder.image.raw[src..src + width * 4]);
        }
        spans.push((sx, sy, tx, ty, width, height, start));
    }
    #[cfg(all(windows, feature = "flutter", feature = "vram"))]
    {
        decoder.changed.clear();
        decoder.gpu_copies.clear();
    }
    for (copy, (sx, sy, tx, ty, width, height, start)) in update.copies.iter().zip(spans) {
        for row in 0..height {
            let dst = ((ty + row) * w + tx) * 4;
            let src = start + row * width * 4;
            decoder.image.raw[dst..dst + width * 4]
                .copy_from_slice(&decoder.copy_pixels[src..src + width * 4]);
        }
        #[cfg(all(windows, feature = "flutter", feature = "vram"))]
        decoder
            .gpu_copies
            .push(([sx, sy, sx + width, sy + height], [tx, ty]));
        #[cfg(not(all(windows, feature = "flutter", feature = "vram")))]
        let _ = (sx, sy);
        decoder.versions[copy.target as usize] = copy.version;
    }
    Ok(true)
}
