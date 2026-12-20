//! The prefix is disposable. It never owns a decoder receipt or a recorder frame.
use super::VideoHandler;
use base::message_proto::{video_frame::Union, DesktopBlocks, VideoFrame};
use scrap::dxgi::desktop_canvas::PreviewCanvas;
use std::{
    ffi::c_void,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Interaction {
    base: Option<(u64, i64)>,
    canvas: PreviewCanvas,
    rgba: Vec<u8>,
    pub deadline: Option<Instant>,
    retry: Option<Instant>,
}

pub(super) fn identity(v: &VideoFrame) -> Option<(u64, i64)> {
    if v.feedback_generation == 0 || v.latest_desktop {
        return None;
    }
    let (Union::H264s(f) | Union::H265s(f)) = v.union.as_ref()? else {
        return None;
    };
    Some((v.feedback_generation, f.frames.last()?.pts))
}

impl Interaction {
    pub fn finish(&mut self, base: Option<(u64, i64)>, restore: impl FnOnce(*mut c_void)) {
        if self.deadline.take().is_some() {
            if base.is_none() {
                if let Some(original) = self.canvas.original() {
                    restore(original);
                }
            }
            self.canvas.release_original();
        }
        self.base = base;
    }

    fn unpack(&mut self, b: &DesktopBlocks, w: usize, h: usize) -> Option<[usize; 4]> {
        let (generation, pts) = self.base?;
        if self.deadline.is_some()
            || b.pts <= pts
            || b.width as usize != w
            || b.height as usize != h
            || !crate::desktop_blocks::valid_interaction(b, generation)
        {
            return None;
        }
        let tile = b.blocks.first()?;
        let (x, y, tw, th) = crate::desktop_blocks::rect(tile.index as usize, w, h).ok()?;
        self.rgba.resize(tw * th * 4, 0);
        let len = hbb_common::compress::decompress_into(&tile.data, &mut self.rgba).ok()?;
        (len == self.rgba.len()).then_some([x, y, tw, th])
    }

    pub fn render(&mut self, b: &DesktopBlocks, handler: &VideoHandler) -> Option<*mut c_void> {
        let now = Instant::now();
        if handler.record || handler.pixelbuffer_only || self.retry.is_some_and(|t| t > now) {
            return None;
        }
        let t = &handler.texture;
        let area = self.unpack(b, t.w, t.h)?;
        // Only a successful texture submission sets base. Decoder calls and reset
        // invalidate it on this thread before accepting another prefix.
        match unsafe { self.canvas.overlay(t.texture, [t.w, t.h], area, &self.rgba) } {
            Ok(texture) => {
                self.deadline = Some(now + Duration::from_millis(100));
                Some(texture)
            }
            Err(_) => {
                self.retry = Some(now + Duration::from_secs(5));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_exact_pixels_only_on_current_surface() {
        let mut state = Interaction::default();
        let pixels = vec![7u8; 64 * 64 * 4];
        let mut b = DesktopBlocks {
            width: 192,
            height: 192,
            generation: 3,
            pts: 40,
            blocks: vec![base::message_proto::DesktopBlock {
                index: 3,
                version: 41,
                compressed: true,
                data: hbb_common::compress::compress(&pixels).into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        for base in [None, Some((2, 39)), Some((3, 40)), Some((3, 41))] {
            state.base = base;
            assert!(state.unpack(&b, 192, 192).is_none());
        }
        state.base = Some((3, 39));
        assert!(state.unpack(&b, 192, 193).is_none());
        assert_eq!(state.unpack(&b, 192, 192), Some([128, 128, 64, 64]));
        assert_eq!(state.rgba, pixels);
        b.blocks[0].data = hbb_common::compress::compress(&pixels[1..]).into();
        assert!(state.unpack(&b, 192, 192).is_none());
        b.blocks[0].data = vec![1; 4097].into();
        assert!(!crate::desktop_blocks::valid_interaction(&b, 3));
    }
}
