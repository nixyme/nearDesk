use super::*;
use base::message_proto::{video_frame, VideoFrame};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

pub(super) fn usable_adapter(luid: Option<i64>) -> Option<i64> {
    luid.filter(|&id| id != 0)
}

#[derive(Default)]
pub(crate) struct FailedDisplays(HashSet<usize>);

impl FailedDisplays {
    pub(crate) fn contains(&self, display: usize) -> bool {
        self.0.contains(&display)
    }

    fn insert(&mut self, display: usize, multi: bool) -> bool {
        self.0.insert(if multi { display } else { 0 })
    }
}

#[cfg(windows)]
pub(super) fn pixel_texture_failed(id: SessionID, display: usize) {
    let Some(session) = sessions::get_session_by_session_id(&id) else {
        return;
    };
    let multi = {
        let mut views = session.ui_handler.session_handlers.write().unwrap();
        let Some(view) = views.get_mut(&id) else {
            return;
        };
        let multi = view.renderer.is_support_multi_ui_session;
        if !view.direct_pixels.insert(display, multi) {
            return;
        }
        multi
    };
    // Both external texture types require a live Flutter graphics device. A
    // failed pixel registration must not keep routing decoded pixels to it.
    session
        .lc
        .write()
        .unwrap()
        .gpu_texture_fallback
        .insert(display, multi);
    log::warn!("Pixel texture unavailable for display {display}, using direct RGBA");
    session.refresh_video(display as i32);
}

pub(crate) fn texture_failed(id: SessionID, display: usize) {
    let Some(session) = sessions::get_session_by_session_id(&id) else {
        return;
    };
    let multi = {
        let views = session.ui_handler.session_handlers.read().unwrap();
        let Some(view) = views.get(&id) else {
            return;
        };
        view.renderer.is_support_multi_ui_session
    };
    let newly_failed = session
        .lc
        .write()
        .unwrap()
        .gpu_texture_fallback
        .insert(display, multi);
    if newly_failed {
        log::warn!("GPU texture unavailable for display {display}; recover through pixel output");
        session.refresh_video(display as i32);
    }
}

#[derive(Default)]
pub(crate) struct Recovery {
    pub(crate) pixelbuffer_only: bool,
    last_refresh: Option<Instant>,
}

impl Recovery {
    // A decoder built halfway through a reference chain cannot decode its
    // predictions. Do not let those frames blacklist an otherwise usable codec.
    pub(crate) fn prepare(&mut self, vf: &mut VideoFrame, failed: bool, recording: bool) -> bool {
        if !failed || self.pixelbuffer_only {
            return true;
        }
        use video_frame::Union::*;
        let Some(Vp8s(frames) | Vp9s(frames) | Av1s(frames) | H264s(frames) | H265s(frames)) =
            &mut vf.union
        else {
            return false;
        };
        let Some(key) = frames.frames.iter().position(|p| p.key) else {
            return false;
        };
        if recording && key != 0 {
            return false;
        }
        frames.frames.drain(..key);
        self.pixelbuffer_only = true;
        true
    }

    pub(crate) fn refresh_due(&mut self, now: Instant) -> bool {
        if self
            .last_refresh
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1))
        {
            return false;
        }
        self.last_refresh = Some(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames};

    fn frame(keys: &[bool], h265: bool) -> VideoFrame {
        let frames = EncodedVideoFrames {
            frames: keys
                .iter()
                .enumerate()
                .map(|(i, key)| EncodedVideoFrame {
                    key: *key,
                    pts: i as i64,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        VideoFrame {
            union: Some(if h265 {
                video_frame::Union::H265s(frames)
            } else {
                video_frame::Union::H264s(frames)
            }),
            ..Default::default()
        }
    }

    #[test]
    fn a_failed_output_is_isolated_to_its_connection_and_display() {
        let mut first = FailedDisplays::default();
        let second = FailedDisplays::default();
        assert!(first.insert(2, true));
        assert!(!first.insert(2, true));
        assert!(first.contains(2));
        assert!(!first.contains(0));
        assert!(!second.contains(2));
    }

    #[test]
    fn legacy_monitor_maps_to_its_single_stream() {
        let mut displays = FailedDisplays::default();
        assert!(displays.insert(3, false));
        assert!(displays.contains(0));
        assert!(!displays.contains(3));
    }

    #[test]
    fn healthy_output_keeps_hardware_and_predictions() {
        let mut recovery = Recovery::default();
        assert!(recovery.prepare(&mut frame(&[false], false), false, false));
        assert!(!recovery.pixelbuffer_only);
    }

    #[test]
    fn failed_output_waits_for_key_then_accepts_predictions() {
        for h265 in [false, true] {
            let mut recovery = Recovery::default();
            for _ in 0..100 {
                assert!(!recovery.prepare(&mut frame(&[false], h265), true, false));
            }
            assert!(!recovery.pixelbuffer_only);
            assert!(recovery.prepare(&mut frame(&[true], h265), true, false));
            assert!(recovery.pixelbuffer_only);
            assert!(recovery.prepare(&mut frame(&[false], h265), true, false));
        }
    }

    #[test]
    fn batched_predictions_before_key_do_not_reach_new_decoder() {
        let mut recovery = Recovery::default();
        let mut vf = frame(&[false, false, true, false], false);
        assert!(recovery.prepare(&mut vf, true, false));
        let Some(video_frame::Union::H264s(frames)) = vf.union else {
            panic!()
        };
        assert_eq!(
            frames.frames.iter().map(|p| p.pts).collect::<Vec<_>>(),
            vec![2, 3]
        );
    }

    #[test]
    fn recording_keeps_predictions_before_a_batched_key() {
        let mut recovery = Recovery::default();
        let mut vf = frame(&[false, true, false], false);
        let original = vf.clone();
        assert!(!recovery.prepare(&mut vf, true, true));
        assert_eq!(vf, original);
        assert!(!recovery.pixelbuffer_only);
        assert!(recovery.prepare(&mut frame(&[true, false], false), true, true));
    }

    #[test]
    fn missing_frame_payload_cannot_finish_recovery() {
        let mut recovery = Recovery::default();
        assert!(!recovery.prepare(&mut VideoFrame::default(), true, false));
        assert!(!recovery.prepare(&mut frame(&[], false), true, false));
        assert!(!recovery.pixelbuffer_only);
    }

    #[test]
    fn refresh_retries_are_bounded_without_capping_frames() {
        let mut recovery = Recovery::default();
        let now = Instant::now();
        assert!(recovery.refresh_due(now));
        assert!(!recovery.refresh_due(now + Duration::from_millis(999)));
        assert!(recovery.refresh_due(now + Duration::from_secs(1)));
    }

    #[test]
    fn missing_adapter_and_zero_luid_use_direct_pixels_without_disabling_valid_adapters() {
        assert_eq!(usable_adapter(None), None);
        assert_eq!(usable_adapter(Some(0)), None);
        assert_eq!(usable_adapter(Some(42)), Some(42));
        assert_eq!(usable_adapter(Some(i64::MIN)), Some(i64::MIN));
    }

    #[test]
    #[cfg(windows)]
    fn pixel_failure_switches_only_the_affected_visible_single_screen() {
        let mut view = SessionHandler::default();
        view.renderer.is_support_multi_ui_session = true;
        assert!(!view.needs_direct_pixels(2, true));
        assert!(view.direct_pixels.insert(2, true));
        assert!(view.needs_direct_pixels(2, true));
        assert!(!view.needs_direct_pixels(0, true));
        assert!(view.needs_direct_pixels(0, false));
        assert!(!SessionHandler::default().needs_direct_pixels(2, true));
        view.render_suspended = true;
        assert!(!view.needs_direct_pixels(2, true));
        view.render_suspended = false;
        view.displays = vec![0, 2];
        assert!(!view.needs_direct_pixels(2, false));
    }

    #[test]
    #[cfg(windows)]
    fn failed_pixel_registration_delivers_rgba_without_claiming_a_gpu_frame() {
        let handler = FlutterHandler::default();
        handler.update_use_texture_render(true);
        let mut view = SessionHandler::default();
        view.renderer.is_support_multi_ui_session = true;
        view.displays.push(0);
        let id = SessionID::new_v4();
        handler.session_handlers.write().unwrap().insert(id, view);
        let rgba = scrap::ImageRgb::new(scrap::ImageFormat::ABGR, 1);
        assert!(!handler.submit_rgba_to_textures(0, &rgba));
        handler
            .session_handlers
            .write()
            .unwrap()
            .get_mut(&id)
            .unwrap()
            .direct_pixels
            .insert(0, true);
        assert!(handler.submit_rgba_to_textures(0, &rgba));
        assert!(!handler.desktop_gpu_ready(0));
        assert!(!handler.submit_rgba_to_textures(1, &rgba));
        handler.set_view_visible(&id, false);
        assert!(!handler.submit_rgba_to_textures(0, &rgba));
        handler.set_view_visible(&id, true);
        assert!(handler.submit_rgba_to_textures(0, &rgba));
    }

    #[test]
    fn missing_pixel_submit_symbol_does_not_report_a_presented_frame() {
        let mut renderer = VideoRenderer::default();
        renderer.on_rgba_func = None;
        renderer.register_pixelbuffer_texture(0, 1);
        let rgba = scrap::ImageRgb::new(scrap::ImageFormat::ABGR, 1);
        assert!(!renderer.on_rgba(0, &rgba));
        assert_eq!(
            renderer.map_display_sessions.read().unwrap()[&0]
                .notify_render_type
                .load(Ordering::Relaxed),
            0
        );
    }

    #[test]
    fn missing_gpu_submit_symbol_does_not_report_a_presented_frame() {
        let mut renderer = VideoRenderer::default();
        renderer.on_texture_func = None;
        renderer.register_gpu_output(0, 1);
        assert!(!renderer.on_texture(0, std::ptr::null_mut()));
        assert_eq!(
            renderer.map_display_sessions.read().unwrap()[&0]
                .notify_render_type
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }
}
