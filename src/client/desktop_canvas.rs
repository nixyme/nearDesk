use crate::desktop_blocks::Decoder;
use scrap::dxgi::desktop_canvas::DesktopCanvas;
use std::{ffi::c_void, time::{Duration, Instant}};

#[derive(Default)]
pub(super) struct Canvas {
    active: Option<(u64, i64, DesktopCanvas)>,
    retry: Option<Instant>,
}

impl Canvas {
    pub(super) fn current(&self, generation: u64) -> Option<*mut c_void> {
        self.active.as_ref().filter(|(g, _, _)| *g == generation).map(|(_, _, t)| t.texture())
    }

    pub(super) fn update(&mut self, decoder: &Decoder, luid: Option<i64>) -> Option<*mut c_void> {
        let Some(luid) = luid else {
            self.active = None;
            return None;
        };
        if self.retry.is_some_and(|retry| Instant::now() < retry) { return None; }
        let (generation, changes) = decoder.canvas_update();
        let pixels = decoder.image();
        let full = [[0, 0, pixels.w, pixels.h]];
        let result = (|| {
            let mut regions = changes;
            if !self.active.as_ref().is_some_and(|(g, adapter, _)| (*g,*adapter) == (generation,luid)) {
                self.active = Some((generation, luid, DesktopCanvas::new(luid, pixels.w, pixels.h)?));
                regions = &full;
            } else if !decoder.canvas_copies().is_empty() {
                let texture = &mut self.active.as_mut().ok_or(std::io::ErrorKind::NotConnected)?.2;
                return texture.copy_tiles(decoder.canvas_copies());
            }
            self.active.as_mut().ok_or(std::io::ErrorKind::NotConnected)?.2.upload(&pixels.raw, regions)
        })();
        match result {
            Ok(texture) => { self.retry = None; Some(texture) }
            Err(error) => {
                hbb_common::log::debug!("desktop canvas unavailable: {error}");
                self.active = None;
                self.retry = Some(Instant::now() + Duration::from_secs(5));
                None
            }
        }
    }
}
