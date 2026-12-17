//! Bounds ordered KCP/WebRTC/Nearlink video across transport flushes. Negotiated live desktop
//! updates use local first-transmission pacing and never enter this receipt window.
//! A cold path starts conservatively. Steady receipts grow its byte budget from
//! measured delivery rate and minimum RTT. A queue spike returns it to startup.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const INITIAL_PICTURES: usize = 2;
const MAX_PICTURES: usize = 12;
const SMALL_FLIGHT_BYTES: usize = 16 * 1024;
const MAX_FLIGHT_BYTES: usize = 2 * 1024 * 1024;
const RTT_SAMPLES: usize = 4;
const BASELINE_BUCKETS: usize = 6;
const MAX_STEADY_RTT: Duration = Duration::from_millis(125);
const MAX_RTT_SPREAD: Duration = Duration::from_millis(25);
const IDLE_RESET: Duration = Duration::from_millis(500);

struct Picture {
    display: usize,
    bytes: usize,
    sent: Instant,
    capture_released: bool,
}

struct Sample {
    sent: Instant,
    received: Instant,
    bytes: usize,
    rtt: Duration,
}

// A sample lives for 5–6 seconds. No allocations or per-frame timestamps are needed.
struct RttBaseline {
    bucket_start: Instant,
    index: usize,
    minima: [Duration; BASELINE_BUCKETS],
}

impl RttBaseline {
    fn new(now: Instant) -> Self {
        Self { bucket_start: now, index: 0, minima: [Duration::MAX; BASELINE_BUCKETS] }
    }

    fn observe(&mut self, now: Instant, rtt: Duration) {
        let seconds = now.saturating_duration_since(self.bucket_start).as_secs();
        if seconds != 0 {
            self.bucket_start += Duration::from_secs(seconds);
            for _ in 0..seconds.min(BASELINE_BUCKETS as u64) {
                self.index = (self.index + 1) % BASELINE_BUCKETS;
                self.minima[self.index] = Duration::MAX;
            }
        }
        self.minima[self.index] = self.minima[self.index].min(rtt);
    }

    fn shortest(&self) -> Duration {
        self.minima.iter().copied().min().unwrap_or(Duration::MAX)
    }
}

pub(super) struct Window {
    pictures: VecDeque<Picture>,
    samples: VecDeque<Sample>,
    last_receipt: Option<Instant>,
    baseline_rtt: Option<RttBaseline>,
    target_fps: u32,
    byte_limit: usize,
    picture_limit: usize,
}

pub(super) struct Receipt {
    pub wake_display: Option<usize>,
    pub bytes: usize,
    pub elapsed: Duration,
}

impl Window {
    pub fn new(target_fps: u32) -> Self {
        Self {
            pictures: VecDeque::new(),
            samples: VecDeque::with_capacity(RTT_SAMPLES),
            last_receipt: None,
            baseline_rtt: None,
            target_fps: target_fps.max(1),
            byte_limit: SMALL_FLIGHT_BYTES,
            picture_limit: INITIAL_PICTURES,
        }
    }

    pub fn set_target_fps(&mut self, fps: u32) {
        let fps = fps.max(1);
        if self.target_fps != fps {
            self.target_fps = fps;
            self.update_limits();
        }
    }

    fn update_limits(&mut self) {
        self.byte_limit = SMALL_FLIGHT_BYTES;
        self.picture_limit = INITIAL_PICTURES;
        if self.samples.len() < RTT_SAMPLES { return; }
        let Some(shortest) = self.baseline_rtt.as_ref().map(RttBaseline::shortest) else { return; };
        let longest = self.samples.iter().map(|s| s.rtt).max().unwrap();
        if shortest.is_zero() || longest.saturating_sub(shortest) > MAX_RTT_SPREAD { return; }
        let first = &self.samples[0];
        let last = &self.samples[RTT_SAMPLES - 1];
        // ACK coalescing must not make the path look faster than the sender.
        let interval = last.received.saturating_duration_since(first.received)
            .max(last.sent.saturating_duration_since(first.sent));
        if interval.is_zero() { return; }
        let bytes: u128 = self.samples.iter().skip(1).map(|s| s.bytes as u128).sum();
        let bdp = bytes * shortest.as_nanos() / interval.as_nanos();
        // One measured picture of headroom lets a formerly stop-and-wait path probe for capacity.
        let next = bytes / (RTT_SAMPLES - 1) as u128;
        self.byte_limit = (bdp + next).clamp(SMALL_FLIGHT_BYTES as u128, MAX_FLIGHT_BYTES as u128) as usize;
        self.picture_limit = ((shortest.as_micros() * u128::from(self.target_fps) / 1_000_000) as usize + 1)
            .clamp(INITIAL_PICTURES, MAX_PICTURES);
    }

    pub fn can_send(&self) -> bool {
        self.pictures.len() < self.picture_limit && self.pictures.iter()
            .map(|picture| picture.bytes.min(MAX_FLIGHT_BYTES)).sum::<usize>() < self.byte_limit
    }

    pub fn try_send(&mut self, display: usize, bytes: usize, now: Instant) -> bool {
        if self.pictures.is_empty()
            && self.last_receipt.is_some_and(|last| now.saturating_duration_since(last) >= IDLE_RESET)
        {
            self.samples.clear();
            self.baseline_rtt = None;
            self.update_limits();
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
        if elapsed.is_zero() || elapsed > MAX_STEADY_RTT {
            self.samples.clear();
        } else {
            self.baseline_rtt.get_or_insert_with(|| RttBaseline::new(now)).observe(now, elapsed);
            if self.samples.len() == RTT_SAMPLES { self.samples.pop_front(); }
            self.samples.push_back(Sample { sent: picture.sent, received: now, bytes: picture.bytes, rtt: elapsed });
        }
        self.update_limits();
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
impl Default for Window {
    fn default() -> Self { Self::new(60) }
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
    fn zero_rtt_receipts_after_a_timed_receipt_keep_a_valid_window() {
        let mut window = Window::default();
        let start = Instant::now();
        assert!(window.try_send(0, 80_000, start));
        window.acknowledge(start + Duration::from_millis(20)).unwrap();
        for ms in 21..25 {
            let tick = start + Duration::from_millis(ms);
            assert!(window.try_send(0, 80_000, tick));
            assert_eq!(window.acknowledge(tick).unwrap().bytes, 80_000);
        }
        assert_eq!(window.byte_limit, SMALL_FLIGHT_BYTES);
        assert!(window.can_send());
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
        let limit = window.picture_limit;
        assert_eq!(limit, 5);
        for display in 0..limit {
            assert!(window.try_send(display, 1024, sent));
        }
        assert!(!window.try_send(9, 1024, sent));
        let late = sent + Duration::from_millis(465);
        for display in 0..limit {
            assert_eq!(window.received(late), Some(display));
            assert_eq!(window.can_send(), limit - display - 1 < INITIAL_PICTURES);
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

    #[test]
    fn large_motion_frames_recover_after_a_fast_idle_sample() {
        let start = Instant::now();
        let mut window = Window::new(60);
        assert!(window.try_send(0, 512, start));
        window.acknowledge(start + Duration::from_millis(10)).unwrap();
        let mut receipts = VecDeque::new();
        let mut frame_times = Vec::new();
        for ms in 17..12_000 {
            let now = start + Duration::from_millis(ms);
            if receipts.front() == Some(&ms) {
                window.acknowledge(now).unwrap();
                receipts.pop_front();
            }
            if ms % 17 == 0 && window.try_send(0, 100 * 1024, now) {
                receipts.push_back(ms + 40);
                if ms >= 10_000 { frame_times.push(ms); }
            }
            assert!(receipts.len() <= 3, "excess buffering");
        }
        let gap = frame_times.windows(2).map(|pair| pair[1] - pair[0]).max().unwrap();
        println!("frames_in_last_2s={} max_send_gap_ms={gap}", frame_times.len());
        assert!(frame_times.len() >= 110 && gap <= 34, "motion stayed in stop-and-wait");
    }

    #[test]
    fn live_display_rate_reaches_the_receipt_window_without_a_capture_timer() {
        use crate::server::video_qos::VideoQoS;

        fn motion(hz: u32) -> (usize, u64) {
            let mut window = Window::new(hz);
            let start = Instant::now();
            let mut acks = VecDeque::new();
            let mut sent = 0;
            let mut last = 0;
            let mut gap = 0;
            for ms in 0..2000 {
                let now = start + Duration::from_millis(ms);
                while acks.front() == Some(&ms) {
                    window.acknowledge(now).unwrap();
                    acks.pop_front();
                }
                if ms % 17 == 0 && window.try_send(0, 32 * 1024, now) {
                    acks.push_back(ms + 41);
                    if ms >= 1000 {
                        sent += 1;
                        gap = gap.max(ms - last);
                    }
                    last = ms;
                }
                assert!(acks.len() <= 3);
            }
            // A delayed receiver must still collapse the window.
            window.acknowledge(start + Duration::from_millis(2400)).unwrap();
            assert_eq!((window.picture_limit, window.byte_limit), (INITIAL_PICTURES, SMALL_FLIGHT_BYTES));
            (sent, gap)
        }

        let mut qos = VideoQoS::quality_first();
        let fallback = qos.fps();
        qos.new_display("monitor0".into());
        qos.report_capture_rate("monitor0", 119);
        assert_eq!(qos.spf(), Duration::ZERO);
        let baseline = motion(fallback);
        let active = motion(qos.fps());
        println!("motion (frames in second 2, longest gap ms): {baseline:?} -> {active:?}");
        assert!(active.0 > baseline.0 && active.0 >= 58 && active.1 == 17);
        qos.new_display("monitor1".into());
        qos.report_capture_rate("monitor1", 60);
        assert_eq!(qos.fps(), 119);
        qos.remove_display("monitor0");
        assert_eq!(qos.fps(), 60);
        qos.remove_display("monitor1");
        assert_eq!(qos.fps(), fallback);
    }

    #[test]
    fn calibrated_paths_pipeline_motion_frames_and_shrink_on_delay() {
        for rtt in [30u64, 55] {
            for bytes in [50, 100, 150].map(|kb| kb * 1024) {
                let start = Instant::now();
                let mut window = Window::new(60);
                let mut acks = VecDeque::new();
                let mut sent_after_warmup = 0;
                for ms in 0..2000 {
                    let now = start + Duration::from_millis(ms);
                    while acks.front() == Some(&ms) {
                        window.acknowledge(now).unwrap();
                        acks.pop_front();
                    }
                    if ms % 17 == 0 && window.try_send(0, bytes, now) {
                        acks.push_back(ms + rtt);
                        if ms >= 1000 { sent_after_warmup += 1; }
                    }
                }
                assert!(sent_after_warmup >= 54, "{rtt}ms {bytes}B: {sent_after_warmup} frames");
                assert!(window.byte_limit > bytes);
                assert!(window.picture_limit >= 2);
                window.set_target_fps(24);
                assert_eq!(window.picture_limit, INITIAL_PICTURES);
                window.set_target_fps(120);
                assert!(window.picture_limit >= 4);
                window.acknowledge(start + Duration::from_millis(2300)).unwrap();
                assert_eq!(window.picture_limit, INITIAL_PICTURES);
                assert_eq!(window.byte_limit, SMALL_FLIGHT_BYTES);
            }
        }
    }
}
