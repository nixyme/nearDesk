//! Windows capture fallback timing. No-frame polls are not failure counts:
//! cursor-only updates can complete immediately on an otherwise idle desktop.

use std::time::{Duration, Instant};

const FIRST_FRAME_GRACE: Duration = Duration::from_secs(2);
// A transient failure to allocate a device during login need not cost ten
// seconds of software encoding. Only the first retry gets this short delay.
const STARTUP_RETRY: Duration = Duration::from_secs(1);
const GDI_RETRY_INTERVAL: Duration = Duration::from_secs(10);

pub(super) struct CaptureFallback {
    first_frame_deadline: Option<Instant>,
    retry_at: Option<Instant>,
    started_on_gdi: bool,
    #[cfg(all(windows, feature = "vram"))]
    probe: Option<(i64, Instant, std::sync::mpsc::Receiver<bool>)>,
}

// Process-wide, including across monitor changes and reconnects. A driver
// stuck in device creation must not leave a new blocked thread every retry.
#[cfg(all(windows, feature = "vram"))]
fn start_probe(luid: i64) -> Option<std::sync::mpsc::Receiver<bool>> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static BUSY: AtomicBool = AtomicBool::new(false);
    struct Lease;
    impl Drop for Lease {
        fn drop(&mut self) { BUSY.store(false, Ordering::Release); }
    }
    if BUSY.swap(true, Ordering::Acquire) { return None; }
    let lease = Lease;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new().name("dxgi-device-check".into()).spawn(move || {
        let ready = scrap::dxgi::probe_capture_device(luid);
        drop(lease);
        let _ = tx.send(ready);
    }).ok()?;
    Some(rx)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DxgiStart {
    CaptureOnly,
    RecoverGdiEncoder,
}

impl CaptureFallback {
    pub(super) fn new(now: Instant, is_gdi: bool) -> Self {
        let mut state = Self {
            first_frame_deadline: None,
            retry_at: None,
            started_on_gdi: is_gdi,
            #[cfg(all(windows, feature = "vram"))]
            probe: None,
        };
        if is_gdi {
            state.retry_at = Some(now + STARTUP_RETRY);
        } else {
            state.begin_dxgi_attempt(now);
        }
        state
    }

    pub(super) fn begin_dxgi_attempt(&mut self, now: Instant) {
        #[cfg(all(windows, feature = "vram"))]
        { self.probe = None; }
        self.first_frame_deadline = Some(now + FIRST_FRAME_GRACE);
        self.retry_at = None;
    }

    pub(super) fn first_frame_expired(&self, now: Instant) -> bool {
        self.first_frame_deadline.is_some_and(|at| now >= at)
    }

    pub(super) fn on_dxgi_frame(&mut self) -> Option<DxgiStart> {
        self.first_frame_deadline.take()?;
        // Only startup GDI affected encoder selection. A later capture-only
        // fallback must not reopen a failed or explicitly disabled encoder.
        Some(if std::mem::take(&mut self.started_on_gdi) {
            DxgiStart::RecoverGdiEncoder
        } else {
            DxgiStart::CaptureOnly
        })
    }

    pub(super) fn on_gdi(&mut self, now: Instant) {
        self.first_frame_deadline = None;
        self.retry_at = Some(now + GDI_RETRY_INTERVAL);
    }

    pub(super) fn retry_due(&self, now: Instant) -> bool {
        self.retry_at.is_some_and(|at| now >= at)
    }

    #[cfg(all(windows, feature = "vram"))]
    pub(super) fn device_ready(&mut self, now: Instant, adapter: Option<i64>) -> bool {
        use std::sync::mpsc::TryRecvError;
        let Some(luid) = adapter else { return true };
        match &self.probe {
            Some((id, deadline, rx)) if *id == luid && now < *deadline => match rx.try_recv() {
                Ok(true) => { self.probe = None; return true; }
                Err(TryRecvError::Empty) => return false,
                _ => {}
            },
            None => {
                if let Some(rx) = start_probe(luid) {
                    self.probe = Some((luid, now + FIRST_FRAME_GRACE, rx));
                    return false;
                }
            }
            _ => {}
        }
        self.probe = None;
        self.on_gdi(now);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(windows, feature = "vram"))]
    #[test]
    fn failed_device_retry_never_blocks_or_accepts_a_stale_result() {
        let now = Instant::now();
        let mut state = CaptureFallback::new(now, true);
        assert!(state.device_ready(now, None));
        for (adapter, result, expired, ready) in [
            (1, true, false, true), (2, true, false, false),
            (1, true, true, false), (1, false, false, false),
        ] {
            let (tx, rx) = std::sync::mpsc::channel();
            state.probe = Some((1, now + FIRST_FRAME_GRACE, rx));
            assert!(!state.device_ready(now, Some(1)));
            assert!(state.probe.is_some());
            tx.send(result).unwrap();
            let poll = if expired { now + FIRST_FRAME_GRACE } else { now };
            assert_eq!(state.device_ready(poll, Some(adapter)), ready);
            assert!(state.probe.is_none());
            if !ready {
                assert!(!state.retry_due(poll));
                assert!(state.retry_due(poll + GDI_RETRY_INTERVAL));
            }
        }
    }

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
        assert_eq!(state.on_dxgi_frame(), Some(DxgiStart::CaptureOnly));
        assert_eq!(state.on_dxgi_frame(), None);
        assert!(!state.first_frame_expired(start + Duration::from_secs(3600)));
        assert!(!state.retry_due(start + Duration::from_secs(3600)));
    }

    #[test]
    fn gdi_retries_even_when_no_changed_frames_are_delivered() {
        let start = Instant::now();
        let mut state = CaptureFallback::new(start, true);
        assert!(!state.first_frame_expired(start + Duration::from_secs(3600)));
        let retry = start + STARTUP_RETRY;
        assert!(!state.retry_due(retry - Duration::from_millis(1)));
        assert!(state.retry_due(retry));
        state.on_gdi(retry);
        assert!(!state.retry_due(retry + STARTUP_RETRY));
        assert!(state.retry_due(retry + GDI_RETRY_INTERVAL));
    }

    #[test]
    fn startup_gdi_rechecks_the_encoder_once_after_a_working_retry() {
        let start = Instant::now();
        let mut state = CaptureFallback::new(start, true);
        let retry = start + STARTUP_RETRY;
        state.begin_dxgi_attempt(retry);
        state.on_gdi(retry + FIRST_FRAME_GRACE);
        assert_eq!(state.on_dxgi_frame(), None);
        let retry = retry + FIRST_FRAME_GRACE + GDI_RETRY_INTERVAL;
        state.begin_dxgi_attempt(retry);
        assert_eq!(state.on_dxgi_frame(), Some(DxgiStart::RecoverGdiEncoder));
        assert!(!state.first_frame_expired(retry + Duration::from_secs(3600)));
        assert_eq!(state.on_dxgi_frame(), None);
        state.on_gdi(retry);
        state.begin_dxgi_attempt(retry + GDI_RETRY_INTERVAL);
        assert_eq!(state.on_dxgi_frame(), Some(DxgiStart::CaptureOnly));
    }

    #[test]
    fn an_initial_dxgi_timeout_does_not_own_the_encoder_exclusion() {
        let start = Instant::now();
        let mut state = CaptureFallback::new(start, false);
        state.on_gdi(start + FIRST_FRAME_GRACE);
        state.begin_dxgi_attempt(start + FIRST_FRAME_GRACE + GDI_RETRY_INTERVAL);
        assert_eq!(state.on_dxgi_frame(), Some(DxgiStart::CaptureOnly));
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
