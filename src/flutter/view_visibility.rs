use super::*;

impl FlutterHandler {
    #[cfg(test)]
    pub(super) fn has_visible_views(&self) -> bool {
        self.session_handlers
            .read()
            .unwrap()
            .values()
            .any(|view| !view.render_suspended)
    }

    pub(super) fn set_view_visible(&self, id: &SessionID, visible: bool) -> Vec<usize> {
        let mut views = self.session_handlers.write().unwrap();
        let Some(view) = views.get_mut(id) else {
            return Vec::new();
        };
        if view.render_suspended == !visible {
            return Vec::new();
        }
        view.render_suspended = !visible;
        if !visible {
            return Vec::new();
        }
        // A desktop can stop changing while its tab is hidden. Ask for a fresh
        // frame on activation instead of presenting a permanently stale texture.
        view.renderer.reset_all_display_render_type();
        if view.displays.is_empty() {
            vec![0]
        } else {
            view.displays.clone()
        }
    }
}

pub(crate) fn set_view_visible(id: SessionID, visible: bool) {
    if let Some(session) = sessions::get_session_by_session_id(&id) {
        let refresh = session.ui_handler.set_view_visible(&id, visible);
        // The handler lock is released before queuing control messages.
        for display in refresh {
            session.refresh_video(display as i32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn views() -> (FlutterHandler, SessionID, SessionID) {
        let handler = FlutterHandler::default();
        let first = SessionID::from_u128(1);
        let second = SessionID::from_u128(2);
        for (id, displays) in [(first, vec![0]), (second, vec![1, 2])] {
            handler.session_handlers.write().unwrap().insert(
                id,
                SessionHandler {
                    displays,
                    ..Default::default()
                },
            );
        }
        (handler, first, second)
    }

    #[test]
    fn hiding_one_window_preserves_other_visible_windows() {
        let (handler, first, second) = views();
        assert!(handler.set_view_visible(&first, false).is_empty());
        assert!(handler.has_visible_views());
        assert!(!handler.session_handlers.read().unwrap()[&second].render_suspended);
        handler.set_view_visible(&second, false);
        assert!(!handler.has_visible_views());
    }

    #[test]
    fn activation_refreshes_only_this_windows_displays_once() {
        let (handler, first, second) = views();
        handler.set_view_visible(&first, false);
        handler.set_view_visible(&second, false);
        assert_eq!(handler.set_view_visible(&second, true), vec![1, 2]);
        assert!(handler.set_view_visible(&second, true).is_empty());
        assert!(handler.session_handlers.read().unwrap()[&first].render_suspended);
        assert_eq!(handler.set_view_visible(&first, true), vec![0]);
    }

    #[test]
    fn closing_a_view_ignores_its_late_visibility_callback() {
        let (handler, first, _) = views();
        handler.session_handlers.write().unwrap().remove(&first);
        assert!(handler.set_view_visible(&first, true).is_empty());
        assert!(handler.has_visible_views());
        assert_eq!(handler.session_handlers.read().unwrap().len(), 1);
    }

    #[test]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn all_hidden_views_leave_pixels_and_decoder_buffers_untouched() {
        let (handler, first, second) = views();
        handler.set_view_visible(&first, false);
        handler.set_view_visible(&second, false);
        let mut frame = scrap::ImageRgb::new(scrap::ImageFormat::ARGB, 1);
        frame.raw = vec![1, 2, 3, 4];
        handler.on_rgba(0, &mut frame);
        assert_eq!(frame.raw, vec![1, 2, 3, 4]);
        assert!(handler.display_rgbas.read().unwrap().is_empty());
    }

    #[test]
    fn legacy_view_with_no_display_list_can_resume() {
        let (handler, first, _) = views();
        handler
            .session_handlers
            .write()
            .unwrap()
            .get_mut(&first)
            .unwrap()
            .displays
            .clear();
        handler.set_view_visible(&first, false);
        assert_eq!(handler.set_view_visible(&first, true), vec![0]);
    }

    #[test]
    fn many_hidden_sessions_do_not_disable_the_visible_admin_view() {
        let handler = FlutterHandler::default();
        for value in 1..=32 {
            let id = SessionID::from_u128(value);
            handler
                .session_handlers
                .write()
                .unwrap()
                .insert(id, Default::default());
            handler.set_view_visible(&id, false);
        }
        assert!(!handler.has_visible_views());
        handler.set_view_visible(&SessionID::from_u128(17), true);
        assert!(handler.has_visible_views());
        assert_eq!(
            handler
                .session_handlers
                .read()
                .unwrap()
                .values()
                .filter(|view| !view.render_suspended)
                .count(),
            1
        );
    }
}
