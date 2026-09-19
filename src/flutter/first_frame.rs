use super::*;
use std::sync::Mutex;

// Only failed submissions touch this state; steady-state rendering has no extra lock.
#[derive(Clone, Default)]
pub(super) struct PendingFrames(Arc<Mutex<Vec<(usize, RenderType)>>>);

impl PendingFrames {
    pub(super) fn defer(&self, display: usize, kind: RenderType) {
        let mut pending = self.0.lock().unwrap();
        if !pending.contains(&(display, kind)) {
            pending.push((display, kind));
        }
    }

    fn take(&self, display: usize, kind: RenderType, multi: bool) -> bool {
        let mut pending = self.0.lock().unwrap();
        let before = pending.len();
        pending.retain(|(d, k)| *k != kind || (multi && *d != display));
        before != pending.len()
    }
}

impl SessionHandler {
    fn refresh_after_texture_ready(&self, display: usize, kind: RenderType) -> bool {
        self.renderer
            .pending_frames
            .take(display, kind, self.renderer.is_support_multi_ui_session)
            && !self.render_suspended
    }
}

pub(super) fn texture_ready(id: SessionID, display: usize, kind: RenderType) {
    let Some(session) = sessions::get_session_by_session_id(&id) else {
        return;
    };
    let refresh = session
        .ui_handler
        .session_handlers
        .read()
        .unwrap()
        .get(&id)
        .is_some_and(|view| view.refresh_after_texture_ready(display, kind));
    if refresh {
        log::debug!("Request fresh frame after texture became ready for display {display}");
        // No renderer/view lock is held while queuing the control message.
        session.refresh_video(display as i32);
    }
}

#[cfg(test)]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod tests {
    use super::*;

    fn view() -> SessionHandler {
        let mut view = SessionHandler::default();
        view.renderer.is_support_multi_ui_session = true;
        view
    }

    #[test]
    fn early_pixels_request_one_frame_after_late_registration() {
        let view = view();
        let rgba = scrap::ImageRgb::new(scrap::ImageFormat::ARGB, 1);
        for _ in 0..8 {
            assert!(!view.renderer.on_rgba(2, &rgba));
        }
        view.renderer.register_pixelbuffer_texture(2, 1);
        assert!(view.refresh_after_texture_ready(2, RenderType::PixelBuffer));
        assert!(!view.refresh_after_texture_ready(2, RenderType::PixelBuffer));
    }

    #[test]
    fn size_known_before_texture_is_also_recoverable() {
        let mut view = view();
        view.renderer.set_size(1, 1920, 1080);
        let rgba = scrap::ImageRgb::new(scrap::ImageFormat::ARGB, 1);
        assert!(!view.renderer.on_rgba(1, &rgba));
        view.renderer.register_pixelbuffer_texture(1, 1);
        assert!(view.refresh_after_texture_ready(1, RenderType::PixelBuffer));
    }

    #[test]
    fn timely_registration_does_not_restart_the_remote_encoder() {
        let view = view();
        view.renderer.register_pixelbuffer_texture(0, 1);
        assert!(!view.refresh_after_texture_ready(0, RenderType::PixelBuffer));
    }

    #[test]
    fn one_display_does_not_consume_another_displays_recovery() {
        let view = view();
        view.renderer
            .pending_frames
            .defer(2, RenderType::PixelBuffer);
        assert!(!view.refresh_after_texture_ready(0, RenderType::PixelBuffer));
        assert!(view.refresh_after_texture_ready(2, RenderType::PixelBuffer));
    }

    #[test]
    fn hidden_tabs_leave_refresh_to_visibility_resume() {
        let mut view = view();
        view.render_suspended = true;
        view.renderer
            .pending_frames
            .defer(0, RenderType::PixelBuffer);
        assert!(!view.refresh_after_texture_ready(0, RenderType::PixelBuffer));
        view.render_suspended = false;
        assert!(!view.refresh_after_texture_ready(0, RenderType::PixelBuffer));
    }

    #[test]
    fn legacy_display_zero_recovers_the_current_monitor() {
        let view = SessionHandler::default();
        view.renderer
            .pending_frames
            .defer(0, RenderType::PixelBuffer);
        assert!(view.refresh_after_texture_ready(2, RenderType::PixelBuffer));
    }

    #[cfg(feature = "vram")]
    #[test]
    fn late_gpu_output_is_not_consumed_by_pixel_texture_registration() {
        let view = view();
        assert!(!view.renderer.on_texture(1, std::ptr::null_mut()));
        view.renderer.register_pixelbuffer_texture(1, 1);
        assert!(!view.refresh_after_texture_ready(1, RenderType::PixelBuffer));
        view.renderer.register_gpu_output(1, 1);
        assert!(view.refresh_after_texture_ready(1, RenderType::Texture));
        assert!(!view.refresh_after_texture_ready(1, RenderType::Texture));
    }
}
