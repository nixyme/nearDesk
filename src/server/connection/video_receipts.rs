//! Bounds native KCP/WebRTC/Nearlink video admission across transport flushes, which only enqueue bytes.
//! Two complete messages may be in flight: capture/encode can overlap one receipt round trip,
//! but a delayed receiver cannot accumulate an unbounded stream inside either transport.

use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Window {
    displays: VecDeque<usize>,
}

impl Window {
    pub fn can_send(&self) -> bool {
        self.displays.len() < 2
    }

    pub fn try_send(&mut self, display: usize) -> bool {
        if !self.can_send() {
            return false;
        }
        self.displays.push_back(display);
        true
    }

    // The receipt has no display field. Reliable ordered delivery lets us associate it
    // with exactly one sent message, even when multiple displays share the connection.
    pub fn received(&mut self) -> Option<usize> {
        self.displays.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_receiver_bounds_every_admission_and_resumes_one_at_a_time() {
        let mut window = Window::default();
        assert!(window.try_send(0));
        assert!(window.can_send()); // Capture may overlap the first network round trip.
        assert!(window.try_send(0));
        for _ in 0..1000 {
            assert!(!window.can_send());
            assert!(!window.try_send(0));
        }
        for _ in 0..1000 {
            assert_eq!(window.received(), Some(0));
            assert!(window.try_send(0));
            assert!(!window.try_send(0));
        }
        assert_eq!(window.received(), Some(0));
        assert_eq!(window.received(), Some(0));
        assert_eq!(window.received(), None);
    }

    #[test]
    fn receipts_follow_wire_order_across_display_changes() {
        let mut window = Window::default();
        assert!(window.try_send(3));
        assert!(window.try_send(7));
        assert_eq!(window.received(), Some(3));
        assert!(window.try_send(9));
        assert_eq!(window.received(), Some(7));
        assert_eq!(window.received(), Some(9));
        assert_eq!(window.received(), None);
    }

    #[test]
    fn unsolicited_receipts_do_not_build_future_credit() {
        let mut window = Window::default();
        for _ in 0..1000 {
            assert_eq!(window.received(), None);
        }
        assert!(window.try_send(0));
        assert!(window.try_send(0));
        assert!(!window.try_send(0));
    }
}
