//! Windows capture fallback timing. No-frame polls are not failure counts:
//! cursor-only updates can complete immediately on an otherwise idle desktop.

use std::time::{Duration, Instant};

const FIRST_FRAME_GRACE: Duration = Duration::from_secs(2);
const GDI_RETRY_INTERVAL: Duration = Duration::from_secs(10);

pub(super) struct CaptureFallback {
    first_frame_deadline: Option<Instant>,
    retry_at: Option<Instant>,
}

impl CaptureFallback {
    pub(super) fn new(now: Instant, is_gdi: bool) -> Self {
        let mut state = Self {
            first_frame_deadline: None,
            retry_at: None,
        };
        if is_gdi {
            state.on_gdi(now);
        } else {
            state.begin_dxgi_attempt(now);
        }
        state
    }

    pub(super) fn begin_dxgi_attempt(&mut self, now: Instant) {
        self.first_frame_deadline = Some(now + FIRST_FRAME_GRACE);
        self.retry_at = None;
    }

    pub(super) fn first_frame_expired(&self, now: Instant) -> bool {
        self.first_frame_deadline.is_some_and(|at| now >= at)
    }

    pub(super) fn on_dxgi_frame(&mut self) -> bool {
        self.retry_at = None;
        self.first_frame_deadline.take().is_some()
    }

    pub(super) fn on_gdi(&mut self, now: Instant) {
        self.first_frame_deadline = None;
        self.retry_at = Some(now + GDI_RETRY_INTERVAL);
    }

    pub(super) fn retry_due(&self, now: Instant) -> bool {
        self.retry_at.is_some_and(|at| now >= at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_only_polls_cannot_exhaust_the_first_frame_grace() {
        let start = Instant::now();
        let state = CaptureFallback::new(start, false);
        // The previous count-based fallback fired on the fourth poll (~40 ms).
        for millis in 0..2000 {
            assert!(!state.first_frame_expired(start + Duration::from_millis(millis)));
        }
        assert!(state.first_frame_expired(start + FIRST_FRAME_GRACE));
    }

    #[test]
    fn a_working_dxgi_capture_may_idle_indefinitely() {
        let start = Instant::now();
        let mut state = CaptureFallback::new(start, false);
        assert!(state.on_dxgi_frame());
        assert!(!state.on_dxgi_frame());
        assert!(!state.first_frame_expired(start + Duration::from_secs(3600)));
        assert!(!state.retry_due(start + Duration::from_secs(3600)));
    }

    #[test]
    fn gdi_retries_even_when_no_changed_frames_are_delivered() {
        let start = Instant::now();
        let state = CaptureFallback::new(start, true);
        assert!(!state.first_frame_expired(start + Duration::from_secs(3600)));
        assert!(!state.retry_due(start + GDI_RETRY_INTERVAL - Duration::from_millis(1)));
        assert!(state.retry_due(start + GDI_RETRY_INTERVAL));
    }

    #[test]
    fn each_retry_gets_a_fresh_grace_and_backoff() {
        let start = Instant::now();
        let mut state = CaptureFallback::new(start, false);
        let fallback = start + FIRST_FRAME_GRACE;
        state.on_gdi(fallback);
        let retry = fallback + GDI_RETRY_INTERVAL;
        assert!(state.retry_due(retry));
        state.begin_dxgi_attempt(retry);
        assert!(!state.retry_due(retry));
        assert!(!state.first_frame_expired(retry + Duration::from_millis(40)));
        assert!(state.first_frame_expired(retry + FIRST_FRAME_GRACE));
        state.on_gdi(retry + FIRST_FRAME_GRACE);
        assert!(!state.retry_due(retry + FIRST_FRAME_GRACE));
        assert!(state.retry_due(retry + FIRST_FRAME_GRACE + GDI_RETRY_INTERVAL));
    }
}
