//! Bounds ordered KCP/WebRTC/Nearlink video across transport flushes. Negotiated live desktop
//! updates use local first-transmission pacing and never enter this receipt window.
//! Two small pictures can overlap at startup. A large picture waits for its receipt;
//! a slow decoder, a large keyframe or a delay spike closes the extra slots.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const INITIAL_PICTURES: usize = 2;
const MAX_PICTURES: usize = 5;
const SMALL_FLIGHT_BYTES: usize = 16 * 1024;
const RTT_SAMPLES: usize = 4;
const MAX_STEADY_RTT: Duration = Duration::from_millis(125);
const MAX_RTT_SPREAD: Duration = Duration::from_millis(25);
const IDLE_RESET: Duration = Duration::from_millis(500);

struct Picture {
    display: usize,
    bytes: usize,
    sent: Instant,
    capture_released: bool,
}

#[derive(Default)]
pub(super) struct Window {
    pictures: VecDeque<Picture>,
    receipt_times: VecDeque<Duration>,
    last_receipt: Option<Instant>,
}

pub(super) struct Receipt {
    pub wake_display: Option<usize>,
    pub bytes: usize,
    pub elapsed: Duration,
}

impl Window {
    pub fn can_send(&self) -> bool {
        let count = self.pictures.len();
        // A large screen change on the ordered stream must drain before the next
        // picture, including during startup and after idle.
        let in_flight_bytes: usize = self.pictures.iter()
            .map(|picture| picture.bytes.min(SMALL_FLIGHT_BYTES))
            .sum();
        if in_flight_bytes >= SMALL_FLIGHT_BYTES {
            return false;
        }
        if count < INITIAL_PICTURES {
            return true;
        }
        if count >= MAX_PICTURES || self.receipt_times.len() != RTT_SAMPLES {
            return false;
        }
        let shortest = *self.receipt_times.iter().min().unwrap();
        let longest = *self.receipt_times.iter().max().unwrap();
        if longest - shortest > MAX_RTT_SPREAD {
            return false;
        }
        // The shortest clean receipt sets the flight needed for 60 Hz. A delayed
        // receipt must never grant additional capacity on its own.
        let pictures_per_rtt = (shortest.as_micros() * 60 / 1_000_000) as usize;
        count <= pictures_per_rtt
    }

    pub fn try_send(&mut self, display: usize, bytes: usize, now: Instant) -> bool {
        if self.pictures.is_empty()
            && self.last_receipt.is_some_and(|last| now.saturating_duration_since(last) >= IDLE_RESET)
        {
            self.receipt_times.clear();
        }
        if !self.can_send() {
            return false;
        }
        self.pictures.push_back(Picture { display, bytes, sent: now, capture_released: false });
        true
    }

    // Capture can advance before a receipt if the transport has room for another
    // picture. Remember which capture we released so its receipt can't release it again.
    pub fn release_capture_if_ready(&mut self) -> Option<usize> {
        if !self.can_send() {
            return None;
        }
        let waiting = self.pictures.iter_mut().find(|picture| !picture.capture_released)?;
        waiting.capture_released = true;
        Some(waiting.display)
    }

    // Receipts carry no display ID. Retire one picture in wire order and return
    // the display whose capture may advance. A newly freed slot can release a
    // waiting capture from another display.
    pub fn acknowledge(&mut self, now: Instant) -> Option<Receipt> {
        let picture = self.pictures.pop_front()?;
        let elapsed = now.saturating_duration_since(picture.sent);
        self.last_receipt = Some(now);
        if elapsed > MAX_STEADY_RTT || picture.bytes >= SMALL_FLIGHT_BYTES {
            self.receipt_times.clear();
        } else if !self.pictures.is_empty() || !self.receipt_times.is_empty() {
            if self.receipt_times.len() == RTT_SAMPLES {
                self.receipt_times.pop_front();
            }
            self.receipt_times.push_back(elapsed);
        }
        let wake_display = if picture.capture_released {
            self.release_capture_if_ready()
        } else {
            Some(picture.display)
        };
        Some(Receipt { wake_display, bytes: picture.bytes, elapsed })
    }

    #[cfg(test)]
    pub(super) fn received(&mut self, now: Instant) -> Option<usize> {
        self.acknowledge(now)?.wake_display
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_credit_and_receipts_release_each_capture_once() {
        let mut now = Instant::now();
        let mut window = Window::default();
        for i in 0..1_000 {
            // First capture advances while its small picture is in flight.
            assert!(window.try_send(i, 1024, now));
            assert_eq!(window.release_capture_if_ready(), Some(i));
            assert_eq!(window.release_capture_if_ready(), None);
            if i % 2 == 0 {
                // A slow or large second picture closes the byte window. An
                // earlier receipt must not release this one until it can drain.
                assert!(window.try_send(i + 1, SMALL_FLIGHT_BYTES, now));
                assert_eq!(window.release_capture_if_ready(), None);
                now += Duration::from_millis(40);
                assert_eq!(window.received(now), None);
                assert_eq!(window.received(now), Some(i + 1));
            } else {
                now += Duration::from_millis(20);
                assert_eq!(window.received(now), None);
            }
            assert_eq!(window.received(now), None);
        }
    }

    #[test]
    fn a_freed_slot_releases_the_waiting_display() {
        let now = Instant::now();
        let mut window = Window::default();
        assert!(window.try_send(3, 1024, now));
        assert_eq!(window.release_capture_if_ready(), Some(3));
        assert!(window.try_send(7, 1024, now));
        assert_eq!(window.release_capture_if_ready(), None);
        assert_eq!(window.received(now + Duration::from_millis(25)), Some(7));
        assert_eq!(window.received(now + Duration::from_millis(26)), None);
    }

    #[test]
    fn delayed_receiver_bounds_every_admission_and_resumes_one_at_a_time() {
        let now = Instant::now();
        let mut window = Window::default();
        assert!(window.try_send(0, 1024, now));
        assert!(window.can_send()); // Capture may overlap the first network round trip.
        assert!(window.try_send(0, 1024, now));
        for _ in 0..1000 {
            assert!(!window.can_send());
            assert!(!window.try_send(0, 1024, now));
        }
        for _ in 0..1000 {
            assert_eq!(window.received(now), Some(0));
            assert!(window.try_send(0, 1024, now));
            assert!(!window.try_send(0, 1024, now));
        }
        assert_eq!(window.received(now), Some(0));
        assert_eq!(window.received(now), Some(0));
        assert_eq!(window.received(now), None);
    }

    #[test]
    fn receipts_follow_wire_order_across_display_changes() {
        let now = Instant::now();
        let mut window = Window::default();
        assert!(window.try_send(3, 1024, now));
        assert!(window.try_send(7, 1024, now));
        assert_eq!(window.received(now), Some(3));
        assert!(window.try_send(9, 1024, now));
        assert_eq!(window.received(now), Some(7));
        assert_eq!(window.received(now), Some(9));
        assert_eq!(window.received(now), None);
    }

    #[test]
    fn unsolicited_receipts_do_not_build_future_credit() {
        let now = Instant::now();
        let mut window = Window::default();
        for _ in 0..1000 {
            assert_eq!(window.received(now), None);
        }
        assert!(window.try_send(0, 1024, now));
        assert!(window.try_send(0, 1024, now));
        assert!(!window.try_send(0, 1024, now));
    }

    fn warm_window(window: &mut Window, base: Instant) -> Instant {
        let mut now = base;
        for _ in 0..2 {
            assert!(window.try_send(0, 1024, now));
            assert!(window.try_send(0, 1024, now));
            now += Duration::from_millis(70);
            assert_eq!(window.received(now), Some(0));
            assert_eq!(window.received(now), Some(0));
        }
        now
    }

    #[test]
    fn steady_hotspot_delivers_motion_without_waiting_after_every_second_picture() {
        let base = Instant::now();
        let mut window = Window::default();
        let mut receipts = VecDeque::new();
        let mut sent = 0;
        for ms in 0..1_000 {
            let now = base + Duration::from_millis(ms);
            while receipts.front() == Some(&ms) {
                assert_eq!(window.received(now), Some(0));
                receipts.pop_front();
            }
            if ms % 17 == 0 && window.try_send(0, 1024, now) {
                receipts.push_back(ms + 56);
                sent += 1;
                assert!(receipts.len() <= 4);
            }
        }
        // Two fixed slots at this source cadence and RTT deliver only 30 pictures.
        assert!(sent >= 54, "delivered {sent} pictures");
    }

    #[test]
    fn late_receipt_drains_expanded_window_and_preserves_display_order() {
        let mut window = Window::default();
        let sent = warm_window(&mut window, Instant::now());
        for display in 0..MAX_PICTURES {
            assert!(window.try_send(display, 1024, sent));
        }
        assert!(!window.try_send(9, 1024, sent));
        let late = sent + Duration::from_millis(465);
        for display in 0..MAX_PICTURES {
            assert_eq!(window.received(late), Some(display));
            assert_eq!(window.can_send(), MAX_PICTURES - display - 1 < INITIAL_PICTURES);
        }
    }

    #[test]
    fn a_large_first_picture_must_drain_before_another_picture_is_sent() {
        let mut window = Window::default();
        let now = Instant::now();
        assert!(window.try_send(0, 8 * SMALL_FLIGHT_BYTES, now));
        assert!(!window.try_send(1, 1024, now));
        assert_eq!(window.received(now + Duration::from_millis(20)), Some(0));
        assert!(window.try_send(1, 1024, now + Duration::from_millis(21)));
    }

    #[test]
    fn extra_credit_is_byte_bounded_and_expires_after_idle() {
        let mut window = Window::default();
        let now = warm_window(&mut window, Instant::now());
        assert!(window.try_send(0, 1024, now));
        assert!(window.try_send(0, SMALL_FLIGHT_BYTES - 1024, now));
        assert!(!window.can_send());
        assert_eq!(window.received(now + Duration::from_millis(70)), Some(0));
        assert_eq!(window.received(now + Duration::from_millis(70)), Some(0));
        let restart = now + Duration::from_secs(1);
        assert!(window.try_send(1, 1024, restart));
        assert!(window.try_send(1, 1024, restart));
        assert!(!window.can_send());
    }

    #[test]
    fn uneven_receipts_do_not_increase_credit() {
        let mut window = Window::default();
        let now = warm_window(&mut window, Instant::now());
        assert!(window.try_send(0, 1024, now));
        assert!(window.try_send(0, 1024, now));
        let jitter = now + Duration::from_millis(105);
        assert_eq!(window.received(jitter), Some(0));
        assert!(window.try_send(0, 1024, jitter));
        assert!(!window.can_send());
    }
}
