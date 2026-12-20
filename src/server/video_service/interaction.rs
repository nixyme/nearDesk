//! One optional, lossless tile at a recent input location. The ordered H.26x
//! stream still encodes every pixel and owns all reference and receipt state.
use crate::desktop_blocks::{self, EDGE};
use base::message_proto::{video_frame::Union, DesktopBlock, DesktopBlocks, VideoFrame};
use hbb_common::{bytes::Bytes, compress};
use scrap::dxgi::cached_texture::{CachedTexture, InteractionReadback};
use scrap::TraitPixelBuffer;
use std::{
    ffi::c_void,
    sync::Mutex,
    time::{Duration, Instant},
};

const MAX_AGE: Duration = Duration::from_millis(180);
const MIN_INTERVAL: Duration = Duration::from_millis(33);
const MIN_VIDEO: usize = 16 * 1024;
const MAX_TILE: usize = 4096;

#[derive(Clone, Copy)]
pub(super) enum Target {
    Pointer,
    Caret,
}

static LAST_INPUT: Mutex<Option<(Instant, Target)>> = Mutex::new(None);

pub(super) fn note(target: Target) {
    if let Ok(mut last) = LAST_INPUT.try_lock() {
        *last = Some((Instant::now(), target));
    }
}

fn caret() -> Option<(i32, i32)> {
    use winapi::{
        shared::windef::POINT,
        um::winuser::{ClientToScreen, GetGUIThreadInfo, GUITHREADINFO},
    };
    unsafe {
        let mut gui: GUITHREADINFO = std::mem::zeroed();
        gui.cbSize = std::mem::size_of::<GUITHREADINFO>() as _;
        if GetGUIThreadInfo(0, &mut gui) == 0 || gui.hwndCaret.is_null() {
            return None;
        }
        let mut pt = POINT {
            x: gui.rcCaret.left,
            y: gui.rcCaret.top,
        };
        (ClientToScreen(gui.hwndCaret, &mut pt) != 0).then_some((pt.x, pt.y))
    }
}

#[derive(Clone, Copy)]
struct Tile {
    index: usize,
    rect: (usize, usize, usize, usize),
}

#[derive(Clone, Copy)]
enum Source {
    Readback,
    Pixels,
}

pub(super) struct Feedback {
    origin: (i32, i32),
    size: (usize, usize),
    generation: u64,
    consumed: Instant,
    last_attempt: Option<Instant>,
    previous_pts: Option<i64>,
    pending: Option<(i64, Instant, Tile, Source)>,
    readback: InteractionReadback,
    rgba: Vec<u8>,
    compressed: Vec<u8>,
}

impl Feedback {
    pub(super) fn new(origin: (i32, i32), size: (usize, usize)) -> Option<Self> {
        desktop_blocks::rect(0, size.0, size.1).ok()?;
        Some(Self {
            origin,
            size,
            generation: desktop_blocks::next_generation(),
            consumed: Instant::now(),
            last_attempt: None,
            previous_pts: None,
            pending: None,
            readback: Default::default(),
            rgba: Vec::new(),
            compressed: Vec::new(),
        })
    }

    pub(super) fn cancel(&mut self) {
        self.pending = None;
    }

    fn tile(&self, position: (i32, i32)) -> Option<Tile> {
        let x = usize::try_from(position.0.checked_sub(self.origin.0)?).ok()?;
        let y = usize::try_from(position.1.checked_sub(self.origin.1)?).ok()?;
        let (w, h) = self.size;
        if x >= w || y >= h {
            return None;
        }
        let index = y / EDGE * w.div_ceil(EDGE) + x / EDGE;
        Some(Tile {
            index,
            rect: desktop_blocks::rect(index, w, h).ok()?,
        })
    }

    fn due(&self, event: Instant, now: Instant) -> bool {
        event > self.consumed
            && event <= now
            && now.duration_since(event) <= MAX_AGE
            && self
                .last_attempt
                .is_none_or(|last| now.saturating_duration_since(last) >= MIN_INTERVAL)
    }

    fn request(&mut self, pts: i64, now: Instant) -> Option<(Instant, Tile)> {
        self.cancel();
        if self.previous_pts.is_none_or(|last| pts <= last) {
            return None;
        }
        let (event, target) = LAST_INPUT.try_lock().ok().and_then(|last| *last)?;
        if !self.due(event, now) {
            return None;
        }
        self.last_attempt = Some(now);
        let point = match target {
            Target::Pointer => crate::platform::get_cursor_pos(),
            Target::Caret => caret().or_else(crate::platform::get_cursor_pos),
        };
        Some((event, self.tile(point?)?))
    }

    /// The texture must be the active DXGI capture on the current thread.
    pub(super) unsafe fn queue(
        &mut self,
        previous: &CachedTexture,
        texture: *mut c_void,
        rotation: usize,
        pts: i64,
        now: Instant,
    ) {
        let Some((event, tile)) = self.request(pts, now) else {
            return;
        };
        if self
            .readback
            .queue(previous, texture, rotation, self.size, tile.rect)
            .is_ok()
        {
            self.pending = Some((pts, event, tile, Source::Readback));
        }
    }

    // RAM-backed hardware encoders already have the desktop in BGRA. Crop just
    // the requested tile before YUV conversion, without copying a second screen.
    pub(super) fn queue_pixels(&mut self, pixels: &impl TraitPixelBuffer, pts: i64, now: Instant) {
        let Some((event, tile)) = self.request(pts, now) else { return };
        if self.crop(pixels, tile) {
            self.pending = Some((pts, event, tile, Source::Pixels));
        }
    }

    fn crop(&mut self, pixels: &impl TraitPixelBuffer, tile: Tile) -> bool {
        let (width, height) = self.size;
        if pixels.pixfmt() != scrap::Pixfmt::BGRA || (pixels.width(), pixels.height()) != self.size {
            return false;
        }
        let Some(&pitch) = pixels.stride().first() else { return false };
        let bytes = pixels.data();
        if pitch < width * 4 || pitch.checked_mul(height).is_none_or(|n| n > bytes.len()) {
            return false;
        }
        let (x, y, w, h) = tile.rect;
        convert(&bytes[y * pitch + x * 4..], pitch, w, h, &mut self.rgba)
    }

    pub(super) fn attach(&mut self, vf: &mut VideoFrame, pts: i64) {
        let pending = self.pending.take();
        let Some(Union::H264s(packets) | Union::H265s(packets)) = &vf.union else {
            return;
        };
        vf.feedback_generation = self.generation;
        let Some(packet) = packets.frames.last() else {
            return;
        };
        let prior = self.previous_pts.replace(packet.pts);
        let Some((captured, event, tile, source)) = pending else {
            return;
        };
        if pts != captured
            || packet.pts != pts
            || prior.is_none_or(|last| pts <= last)
            || packet.data.len() < MIN_VIDEO
            || event.elapsed() > MAX_AGE
            || vf.latest_desktop
        {
            return;
        }
        let (_, _, w, h) = tile.rect;
        let rgba = &mut self.rgba;
        let ready = match source {
            Source::Readback => self.readback.try_changed(|bgra, pitch| convert(bgra, pitch, w, h, rgba)) == Some(true),
            Source::Pixels => true,
        };
        if ready {
            self.consumed = event;
            if let Some(block) = self.compress_tile(tile.index, pts) {
                vf.interaction = Some(block).into();
            }
        }
    }

    fn compress_tile(&mut self, index: usize, pts: i64) -> Option<DesktopBlocks> {
        compress::compress_into(&self.rgba, &mut self.compressed);
        if self.compressed.is_empty()
            || self.compressed.len() > MAX_TILE
            || self.compressed.len() >= self.rgba.len()
        {
            return None;
        }
        Some(DesktopBlocks {
            width: self.size.0 as _,
            height: self.size.1 as _,
            generation: self.generation,
            pts,
            blocks: vec![DesktopBlock {
                index: index as _,
                version: pts as u64 + 1,
                data: Bytes::copy_from_slice(&self.compressed),
                compressed: true,
                ..Default::default()
            }],
            ..Default::default()
        })
    }
}

fn convert(bgra: &[u8], pitch: usize, w: usize, h: usize, rgba: &mut Vec<u8>) -> bool {
    if !(1..=EDGE).contains(&w)
        || !(1..=EDGE).contains(&h)
        || pitch > i32::MAX as usize
        || pitch < w * 4
        || pitch.checked_mul(h - 1).and_then(|n| n.checked_add(w * 4)).is_none_or(|n| n > bgra.len())
    {
        return false;
    }
    rgba.resize(w * h * 4, 0);
    // The final row of an offset crop need not include trailing stride padding.
    unsafe {
        scrap::ABGRToARGB(
            bgra.as_ptr(),
            pitch as _,
            rgba.as_mut_ptr(),
            (w * 4) as _,
            w as _,
            h as _,
        ) == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames};

    #[test]
    fn interaction_clips_edges_and_ignores_old_input() {
        assert!(Feedback::new((0, 0), (3840, 2161)).is_none());
        let mut f = Feedback::new((-100, 100), (3840, 2160)).unwrap();
        let last = f.tile((3739, 2259)).unwrap();
        assert_eq!(last.rect, (3712, 2048, 128, 112));
        assert_eq!(last.index, 509);
        assert!(f.tile((3740, 100)).is_none());
        assert!(f.tile((-101, 100)).is_none());
        assert!(f.tile((-100, 2260)).is_none());
        assert!(f.tile((i32::MAX, 100)).is_none());
        let event = f.consumed + Duration::from_millis(1);
        assert!(!f.due(f.consumed, event));
        assert!(!f.due(event, f.consumed));
        assert!(f.due(event, event + MAX_AGE));
        assert!(!f.due(event, event + MAX_AGE + Duration::from_millis(1)));
        f.last_attempt = Some(event);
        assert!(!f.due(event, event));
        assert!(f.due(event, event + MIN_INTERVAL));
        f.consumed = event;
        assert!(!f.due(event, event + MIN_INTERVAL));
    }

    #[test]
    fn interaction_preserves_bgra_pixels_and_rejects_large_payloads() {
        let mut f = Feedback::new((0, 0), (320, 256)).unwrap();
        let mut pixels = vec![0u8; 512 * 128];
        for row in pixels.chunks_exact_mut(512) {
            for px in row[..256].chunks_exact_mut(4) {
                px.copy_from_slice(&[11, 22, 33, 255]);
            }
        }
        assert!(!convert(&pixels, 255, 64, 128, &mut f.rgba));
        assert!(!convert(&pixels[..127 * 512 + 255], 512, 64, 128, &mut f.rgba));
        assert!(convert(&pixels, 512, 64, 128, &mut f.rgba));
        let update = f.compress_tile(5, 7).unwrap();
        assert!(desktop_blocks::valid_interaction(&update, f.generation));
        let block = &update.blocks[0];
        assert_eq!(block.version, 8);
        assert_eq!(
            compress::decompress(&block.data),
            [33, 22, 11, 255].repeat(64 * 128)
        );
        let mut random = 0xcafebabeu32;
        for b in &mut f.rgba {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            *b = random as _;
        }
        assert!(f.compress_tile(5, 8).is_none());
    }

    #[test]
    fn offset_pixel_crop_is_lossless_and_attaches_only_to_its_picture() {
        let mut f = Feedback::new((0, 0), (320, 216)).unwrap();
        let tile = f.tile((319, 215)).unwrap();
        assert_eq!(tile.rect, (256, 128, 64, 88));
        let mut bytes = vec![0; 1296 * 216];
        for row in bytes.chunks_exact_mut(1296).skip(128) {
            for px in row[1024..1280].chunks_exact_mut(4) {
                px.copy_from_slice(&[2, 7, 13, 255]);
            }
        }
        assert!(!f.crop(&scrap::PixelBuffer::with_BGRA(&bytes[..1024], 320, 216), tile));
        assert!(!f.crop(&scrap::PixelBuffer::with_BGRA(&bytes, 322, 216), tile));
        assert!(!f.crop(&scrap::PixelBuffer::new(&bytes, scrap::Pixfmt::RGBA, 320, 216), tile));
        assert!(f.crop(&scrap::PixelBuffer::with_BGRA(&bytes, 320, 216), tile));
        let mut v = VideoFrame::new();
        let payload = Bytes::from(vec![3; MIN_VIDEO]);
        for pts in 1..=4 {
            v.set_h265s(EncodedVideoFrames {
                frames: vec![EncodedVideoFrame { pts, data: payload.clone(), ..Default::default() }],
                ..Default::default()
            });
            if pts == 2 || pts == 4 {
                f.pending = Some((2, Instant::now(), tile, Source::Pixels));
            }
            f.attach(&mut v, pts);
            assert_eq!(v.interaction.is_some(), pts == 2);
            if let Some(b) = v.interaction.take() {
                assert!(desktop_blocks::valid_interaction(&b, f.generation));
                assert_eq!(b.blocks[0].index as usize, tile.index);
                assert_eq!(compress::decompress(&b.blocks[0].data), [13, 7, 2, 255].repeat(64 * 88));
            }
            assert_eq!(v.h265s().frames[0].data, payload);
        }
    }

    #[test]
    fn interaction_generation_follows_first_and_static_frames() {
        let mut f = Feedback::new((0, 0), (128, 128)).unwrap();
        assert_ne!(
            f.generation,
            Feedback::new((0, 0), (128, 128)).unwrap().generation
        );
        let mut video = VideoFrame::new();
        for pts in [1, 2] {
            video.set_h265s(EncodedVideoFrames {
                frames: vec![EncodedVideoFrame {
                    pts,
                    ..Default::default()
                }],
                ..Default::default()
            });
            f.attach(&mut video, pts);
            assert_eq!(video.feedback_generation, f.generation);
            assert_eq!(f.previous_pts, Some(pts));
            assert!(video.interaction.is_none());
        }
        f.pending = Some((3, Instant::now(), f.tile((0, 0)).unwrap(), Source::Readback));
        f.attach(&mut video, 4);
        assert!(f.pending.is_none());
        assert!(video.interaction.is_none());
    }
}
