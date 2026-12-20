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
// A tiny idle update does not pay for transmitting a full motion picture.
// Only trust the size-specific floor on a fast path with little queue growth.
const MAX_OVERLAP_RTT: Duration = Duration::from_millis(70);
const FAST_SEND: Duration = Duration::from_millis(10);
const MAX_MOTION_RTT: Duration = Duration::from_millis(50);
const MAX_MOTION_SPREAD: Duration = Duration::from_millis(5);
const IDLE_RESET: Duration = Duration::from_millis(500);

struct Picture {
    display: usize,
    bytes: usize,
    sent: Instant,
    capture_released: bool,
    fast_transmission: bool,
    prepared: bool,
    overlapped: bool,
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
    large_minima: [Duration; BASELINE_BUCKETS],
}

impl RttBaseline {
    fn new(now: Instant) -> Self {
        Self {
            bucket_start: now,
            index: 0,
            minima: [Duration::MAX; BASELINE_BUCKETS],
            large_minima: [Duration::MAX; BASELINE_BUCKETS],
        }
    }

    fn observe(&mut self, now: Instant, rtt: Duration, bytes: usize) {
        let seconds = now.saturating_duration_since(self.bucket_start).as_secs();
        if seconds != 0 {
            self.bucket_start += Duration::from_secs(seconds);
            for _ in 0..seconds.min(BASELINE_BUCKETS as u64) {
                self.index = (self.index + 1) % BASELINE_BUCKETS;
                self.minima[self.index] = Duration::MAX;
                self.large_minima[self.index] = Duration::MAX;
            }
        }
        self.minima[self.index] = self.minima[self.index].min(rtt);
        if bytes >= SMALL_FLIGHT_BYTES {
            self.large_minima[self.index] = self.large_minima[self.index].min(rtt);
        }
    }

    fn motion_floor(&self, samples: &VecDeque<Sample>, longest: Duration) -> Option<Duration> {
        // A brief pause followed by steady motion must not force stop-and-wait
        // until the small sample expires. Mixed sizes or a persistent delay
        // relative to earlier large frames still close the window immediately.
        if longest > MAX_MOTION_RTT { return None; }
        let largest = samples.iter().map(|s| s.bytes).max()?;
        let floor = SMALL_FLIGHT_BYTES.max(largest.div_ceil(2));
        if samples.iter().any(|s| s.bytes < floor) { return None; }
        // Even small increases are suspect when every picture arrives later.
        if samples.iter().zip(samples.iter().skip(1)).all(|(a, b)| a.rtt < b.rtt) {
            return None;
        }
        let large = *self.large_minima.iter().min()?;
        (longest.checked_sub(large)? <= MAX_MOTION_SPREAD).then_some(large)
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
    delivery: DeliverySamples,
}

// Aggregate on the connection thread. Never log addresses, input, or picture
// contents. A receipt measures transport through decoder handoff, not display.
#[derive(Default)]
struct DeliverySamples {
    elapsed_ms: [u32; 32],
    count: usize,
    bytes: usize,
    overlaps: u32,
    prepared: u32,
}

impl DeliverySamples {
    fn record(&mut self, bytes: usize, elapsed: Duration) {
        let ms = elapsed.as_millis().min(u32::MAX as u128) as u32;
        self.elapsed_ms[self.count] = ms;
        self.bytes = self.bytes.saturating_add(bytes);
        self.count += 1;
        if self.count == self.elapsed_ms.len() {
            self.elapsed_ms.sort_unstable();
            hbb_common::log::info!(
                "desktop handoff count={} bytes={} p50_ms={} p95_ms={} max_ms={} overlapped={} prepared={}",
                self.count, self.bytes, self.elapsed_ms[15], self.elapsed_ms[30], self.elapsed_ms[31], self.overlaps, self.prepared,
            );
            self.count = 0;
            self.bytes = 0;
            self.overlaps = 0;
            self.prepared = 0;
        }
    }
}

pub(super) struct Receipt {
    pub wake_display: Option<usize>,
    pub bytes: usize,
    pub elapsed: Duration,
    pub motion_floor: Option<Duration>,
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
            delivery: DeliverySamples::default(),
        }
    }

    pub fn set_target_fps(&mut self, fps: u32) {
        let fps = fps.max(1);
        if self.target_fps != fps {
            self.target_fps = fps;
            self.update_limits();
        }
    }

    // Return only the motion evidence established by this very window. Never
    // carry it across a mixed-size burst, an idle reset, or a delayed receipt.
    fn update_limits(&mut self) -> Option<Duration> {
        self.byte_limit = SMALL_FLIGHT_BYTES;
        self.picture_limit = INITIAL_PICTURES;
        if self.samples.len() < RTT_SAMPLES { return None; }
        let baseline = self.baseline_rtt.as_ref()?;
        let shortest = *baseline.minima.iter().min()?;
        let longest = self.samples.iter().map(|s| s.rtt).max()?;
        let motion_floor = baseline.motion_floor(&self.samples, longest).filter(|&rtt| rtt > shortest);
        let shortest = if longest.saturating_sub(shortest) > MAX_RTT_SPREAD {
            motion_floor?
        } else { shortest };
        let first = &self.samples[0];
        let last = &self.samples[RTT_SAMPLES - 1];
        // ACK coalescing must not make the path look faster than the sender.
        let interval = last.received.saturating_duration_since(first.received)
            .max(last.sent.saturating_duration_since(first.sent));
        if interval.is_zero() { return None; }
        let bytes: u128 = self.samples.iter().skip(1).map(|s| s.bytes as u128).sum();
        let bdp = bytes * shortest.as_nanos() / interval.as_nanos();
        // One measured picture of headroom lets a formerly stop-and-wait path probe for capacity.
        let next = bytes / (RTT_SAMPLES - 1) as u128;
        self.byte_limit = (bdp + next).clamp(SMALL_FLIGHT_BYTES as u128, MAX_FLIGHT_BYTES as u128) as usize;
        self.picture_limit = ((shortest.as_micros() * u128::from(self.target_fps) / 1_000_000) as usize + 1)
            .clamp(INITIAL_PICTURES, MAX_PICTURES);
        motion_floor
    }

    pub fn can_send(&self) -> bool {
        self.pictures.len() < self.picture_limit && self.pictures.iter()
            .map(|picture| picture.bytes.min(MAX_FLIGHT_BYTES)).sum::<usize>() < self.byte_limit
    }

    // A 17 KiB update used to serialize capture, encoding and the full round
    // trip even after its last fragment had already left the sender. Allow
    // exactly one successor when recent handoffs also show a draining path.
    // Never turn this into persistent byte credit or a higher bitrate estimate.
    fn can_overlap(&self) -> bool {
        self.pictures.len() == 1 && self.pictures[0].fast_transmission
            && self.recent_handoff(self.pictures[0].bytes).is_some()
    }

    fn recent_handoff(&self, bytes: usize) -> Option<Duration> {
        let mut recent = self.samples.iter().rev();
        let last = recent.next()?;
        let previous = recent.next()?;
        let floor = *self.baseline_rtt.as_ref()?.minima.iter().min()?;
        let ceiling = (floor + MAX_RTT_SPREAD).min(MAX_OVERLAP_RTT);
        // Mixed motion need not split evenly between consecutive pictures.
        // Require their full combined cost, and exclude a tiny idle update.
        (last.bytes.min(previous.bytes) >= bytes.div_ceil(3)
            && last.bytes.saturating_add(previous.bytes) >= bytes
            && last.rtt <= ceiling && previous.rtt <= ceiling
            && last.rtt <= previous.rtt + MAX_MOTION_SPREAD).then_some(last.rtt)
    }

    // Two individually small pictures can fill the count or byte limit.
    // Start only the capture if the first receipt is due within one observed
    // frame interval. The encoded result still needs normal wire credit.
    fn small_capture_due(&self, now: Instant, allowance: Duration) -> bool {
        // After an idle reset or a long stall, refill the timing history
        // before predicting another receipt from the current cadence.
        if self.pictures.len() != 2 || self.samples.len() < RTT_SAMPLES { return false; }
        let (first, last) = (&self.pictures[0], &self.pictures[1]);
        if !first.capture_released || last.capture_released || first.display != last.display
            || first.bytes.max(last.bytes) >= SMALL_FLIGHT_BYTES
        { return false; }
        let Some(rtt) = self.recent_handoff(first.bytes.max(last.bytes)) else { return false };
        let interval = last.sent.saturating_duration_since(first.sent).min(MAX_RTT_SPREAD);
        let age = now.saturating_duration_since(first.sent);
        age <= rtt && age + interval + allowance >= rtt
    }

    fn predictive(frame: &base::message_proto::VideoFrame) -> bool {
        use base::message_proto::video_frame::Union;
        matches!(&frame.union, Some(Union::H264s(f) | Union::H265s(f))
            if f.frames.len() == 1 && !f.frames[0].key)
    }

    pub fn measure_transmission(&self, frame: &base::message_proto::VideoFrame, bytes: usize) -> bool {
        if !(1..=2 * SMALL_FLIGHT_BYTES).contains(&bytes) || !Self::predictive(frame) {
            return false;
        }
        bytes >= SMALL_FLIGHT_BYTES
            || self.pictures.back().is_some_and(|p| self.small_capture_due(p.sent, FAST_SEND))
    }

    // An early capture is not an unrestricted byte grant. Hold a keyframe,
    // repair or display switch in the existing queue until ordinary credit.
    fn permits_successor(&self, frame: &base::message_proto::VideoFrame, bytes: usize, now: Instant) -> bool {
        self.pictures.len() == 1 && self.pictures[0].capture_released
            && self.pictures[0].display == frame.display as usize
            && now.saturating_duration_since(self.pictures[0].sent) <= MAX_OVERLAP_RTT
            && (1..=2 * SMALL_FLIGHT_BYTES).contains(&bytes)
            && Self::predictive(frame) && self.can_overlap()
    }

    pub fn accepts_waiting(&self, item: &crate::latest_desktop::VideoItem, now: Instant) -> bool {
        use base::message_proto::message::Union;
        if self.pictures.len() != 1 || !self.pictures[0].fast_transmission { return false; }
        let crate::latest_desktop::VideoItem::Ordered(_, msg) = item else { return false };
        let Some(Union::VideoFrame(frame)) = &msg.union else { return false };
        self.permits_successor(frame, crate::server::video_backlog::encoded_video_bytes(msg), now)
    }

    // The sender serializes whole video writes. If this picture was already
    // acknowledged, its predecessors have also left the FIFO.
    pub fn transmitted(&mut self, now: Instant) -> Option<usize> {
        let picture = self.pictures.back()?;
        if picture.capture_released || now.saturating_duration_since(picture.sent) > FAST_SEND {
            return None;
        }
        if picture.bytes < SMALL_FLIGHT_BYTES {
            if !self.small_capture_due(now, Duration::ZERO) { return None; }
            let picture = self.pictures.back_mut()?;
            picture.capture_released = true;
            picture.prepared = true;
            return Some(picture.display);
        }
        self.pictures.back_mut()?.fast_transmission = true;
        self.release_capture_if_ready()
    }

    pub fn try_send_frame(&mut self, frame: &base::message_proto::VideoFrame, queued: usize, now: Instant) -> bool {
        // Blocks have a separate pending queue. They still occupy the ordered
        // stream until the viewer acknowledges the assembled picture.
        let bytes = crate::desktop_blocks::blocks(frame).map_or(queued, crate::desktop_blocks::bytes);
        let overlapped = !self.can_send();
        if overlapped && !self.permits_successor(frame, bytes, now) { return false; }
        self.track(frame.display as usize, bytes, now, overlapped);
        true
    }

    #[cfg(test)]
    pub fn try_send(&mut self, display: usize, bytes: usize, now: Instant) -> bool {
        if !self.can_send() { return false; }
        self.track(display, bytes, now, false);
        true
    }

    fn track(&mut self, display: usize, bytes: usize, now: Instant, overlapped: bool) {
        if self.pictures.is_empty()
            && self.last_receipt.is_some_and(|last| now.saturating_duration_since(last) >= IDLE_RESET)
        {
            self.samples.clear();
            self.baseline_rtt = None;
            self.update_limits();
        }
        self.pictures.push_back(Picture {
            display, bytes, sent: now, capture_released: false, fast_transmission: false, prepared: false, overlapped,
        });
    }

    // Capture can advance before a receipt if the transport has room for another
    // picture. Remember which capture we released so its receipt can't release it again.
    pub fn release_capture_if_ready(&mut self) -> Option<usize> {
        if !self.can_send() && !self.can_overlap() { return None; }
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
        self.delivery.overlaps += u32::from(picture.overlapped);
        self.delivery.prepared += u32::from(picture.prepared);
        self.delivery.record(picture.bytes, elapsed);
        self.last_receipt = Some(now);
        if elapsed.is_zero() || elapsed > MAX_STEADY_RTT {
            self.samples.clear();
        } else {
            self.baseline_rtt.get_or_insert_with(|| RttBaseline::new(now)).observe(now, elapsed, picture.bytes);
            if self.samples.len() == RTT_SAMPLES { self.samples.pop_front(); }
            self.samples.push_back(Sample { sent: picture.sent, received: now, bytes: picture.bytes, rtt: elapsed });
        }
        let motion_floor = self.update_limits();
        let wake_display = if picture.capture_released {
            self.release_capture_if_ready()
        } else {
            Some(picture.display)
        };
        Some(Receipt { wake_display, bytes: picture.bytes, elapsed, motion_floor })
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

    fn predictive(display: i32) -> base::message_proto::VideoFrame {
        let mut frame = base::message_proto::VideoFrame::new();
        frame.display = display;
        frame.mut_h265s().frames.push(Default::default());
        frame
    }

    #[test]
    fn a_single_picture_needs_medium_predictive_video_to_measure_transmission() {
        use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames, VideoFrame};
        let mut vf = VideoFrame::new();
        let window = Window::default();
        assert!(!window.measure_transmission(&vf, SMALL_FLIGHT_BYTES));
        for key in [false, true] {
            vf.set_h265s(EncodedVideoFrames {
                frames: vec![EncodedVideoFrame { key, ..Default::default() }], ..Default::default()
            });
            for (size, eligible) in [(16383, false), (16384, true), (32768, true), (32769, false)] {
                assert_eq!(window.measure_transmission(&vf, size), !key && eligible);
            }
        }
    }

    #[test]
    fn bounded_overlap_requires_fast_local_send_and_recent_comparable_receipts() {
        for (sizes, first, last, send, expected) in [
            ([20000; 2], 50, 52, 6, true), ([20000; 2], 50, 52, 11, false),
            ([20000; 2], 50, 60, 4, false), ([20000; 2], 80, 79, 6, false),
            ([1000, 20000], 40, 39, 5, false), ([20000; 2], 130, 40, 5, false),
            ([7000, 13000], 42, 44, 5, true), ([13000, 7000], 42, 44, 5, true),
            ([7000, 12000], 42, 44, 5, false), ([6000, 14000], 42, 44, 5, false),
        ] {
            let mut w = Window::new(60);
            let mut now = Instant::now();
            for (prior_bytes, delay) in sizes.into_iter().zip([first, last]) {
                assert!(w.try_send(0, prior_bytes, now));
                now += Duration::from_millis(delay);
                w.acknowledge(now).unwrap();
            }
            assert!(w.try_send(1, 20000, now));
            assert_eq!(w.release_capture_if_ready(), None);
            now += Duration::from_millis(send);
            assert_eq!(w.transmitted(now), expected.then_some(1));
            assert_eq!(w.release_capture_if_ready(), None);
            assert_eq!(w.try_send_frame(&predictive(1), 20000, now), expected);
            assert!(!w.can_send());
            if expected {
                assert_eq!(w.transmitted(now), None);
                assert!(!w.try_send(3, 20000, now));
            }
            now += Duration::from_millis(200);
            assert_eq!(w.received(now), if expected { None } else { Some(1) });
            if expected {
                assert!(!w.can_send());
                assert_eq!(w.received(now), Some(1));
                assert_eq!(w.delivery.overlaps, 1);
            }
            assert!(w.can_send());
            assert_eq!(w.transmitted(now), None);
        }
    }

    #[test]
    fn early_capture_does_not_bypass_credit_for_large_key_changed_or_late_pictures() {
        use base::message_proto::Message;
        use crate::latest_desktop::VideoItem;
        let mut w = Window::new(60);
        let mut now = Instant::now();
        for _ in 0..2 {
            assert!(w.try_send(0, 20000, now));
            now += Duration::from_millis(45);
            w.acknowledge(now).unwrap();
        }
        assert!(w.try_send_frame(&predictive(0), 20000, now));
        assert_eq!(w.transmitted(now + Duration::from_millis(5)), Some(0));
        for (display, key, bytes, age, expected) in [
            (0, true, 20000, 20, false), (1, false, 20000, 25, false),
            (0, false, 32769, 30, false), (0, false, 10000, 40, true),
            (0, false, 20000, 71, false),
        ] {
            let mut msg = Message::new();
            msg.set_video_frame(predictive(display));
            let packet = &mut msg.mut_video_frame().mut_h265s().frames[0];
            packet.key = key;
            packet.data = vec![0; bytes].into();
            let item = VideoItem::Ordered(now.into(), msg.into());
            let at = now + Duration::from_millis(age);
            assert_eq!(w.accepts_waiting(&item, at), expected);
        }
        let mut keyframe = predictive(0);
        keyframe.mut_h265s().frames[0].key = true;
        assert!(!w.try_send_frame(&keyframe, 20000, now + Duration::from_millis(20)));
        now += Duration::from_millis(90);
        assert_eq!(w.received(now), None);
        assert!(w.try_send_frame(&keyframe, 20000, now));
        assert_eq!(w.delivery.overlaps, 0);
    }

    #[test]
    fn small_pair_can_prepare_but_never_send_a_third_picture_without_a_receipt() {
        for (first_delay, gap, send, advance) in [
            (82, 25, 4, true), (82, 10, 5, false), (82, 25, 11, false),
            (82, 55, 4, false), (180, 25, 4, false),
        ] {
            let mut w = Window::new(60);
            let frame = predictive(0);
            let mut now = Instant::now();
            for delay in [first_delay, 50, 50, 50] {
                assert!(w.try_send_frame(&frame, 7000, now));
                now += Duration::from_millis(delay);
                w.acknowledge(now).unwrap();
            }
            assert!(w.try_send_frame(&frame, 7000, now));
            assert_eq!(w.release_capture_if_ready(), Some(0));
            now += Duration::from_millis(gap);
            assert!(w.try_send_frame(&frame, 7000, now));
            assert_eq!(w.release_capture_if_ready(), None);
            if advance { assert!(w.measure_transmission(&frame, 7000)); }
            now += Duration::from_millis(send);
            assert_eq!(w.transmitted(now), advance.then_some(0));
            assert_eq!(w.transmitted(now), None);
            assert!(!w.try_send_frame(&frame, 7000, now));
            now += Duration::from_millis(150);
            assert_eq!(w.received(now), (!advance).then_some(0));
            assert_eq!(w.received(now), None);
            assert_eq!(w.delivery.prepared, u32::from(advance));
            assert!(w.can_send());
        }
    }

    #[test]
    fn ordered_pipeline_under_repeated_jitter() {
        // Same capture/encode, bytes and handoff delays with and without
        // first-transmission feedback. Count receipts, not queue admissions.
        fn simulate(sizes: &[usize], delays: &[u64], measure: bool) -> (usize, usize, u64, usize) {
            let start = Instant::now();
            let mut w = Window::new(60);
            let frame = predictive(0);
            let mut acks = VecDeque::<u64>::new();
            let mut capture = Some(25u64);
            let mut sent = None;
            let (mut frames, mut peak, mut waited) = (0, 0, 0);
            let mut per_second = [0; 60];
            for ms in 0..60_000 {
                let now = start + Duration::from_millis(ms);
                while acks.front() == Some(&ms) {
                    acks.pop_front();
                    per_second[ms as usize / 1000] += 1;
                    if w.received(now).is_some() { assert!(capture.replace(ms + 25).is_none()); }
                }
                if sent == Some(ms) {
                    sent = None;
                    if w.transmitted(now).is_some() { assert!(capture.replace(ms + 25).is_none()); }
                }
                if let Some(ready) = capture.filter(|&at| at <= ms) {
                    let bytes = sizes[frames % sizes.len()];
                    if !w.try_send_frame(&frame, bytes, now) { continue; }
                    waited = waited.max(ms - ready);
                    capture = None;
                    let arrival = ms + delays[frames % delays.len()];
                    acks.push_back(arrival.max(acks.back().copied().unwrap_or(0)));
                    frames += 1;
                    peak = peak.max(acks.len());
                    if w.release_capture_if_ready().is_some() {
                        capture = Some(ms + 25);
                    } else if measure && w.measure_transmission(&frame, bytes) {
                        sent = Some(ms + 5);
                    }
                }
            }
            (frames - acks.len(), peak, waited, *per_second.iter().min().unwrap())
        }
        let jitter = &[46, 48, 50, 49, 47, 48, 45, 82][..];
        let spikes = &[29, 47, 50, 67, 46, 51, 60, 105, 33, 45, 54, 55, 64, 65, 90, 185][..];
        let mixed = &[7000, 13000, 18000, 20000, 19000, 10000][..];
        for sizes in [&[20000][..], &[7000], &[14000], mixed] {
            for delays in [jitter, spikes] {
                let base = simulate(sizes, delays, false);
                let paced = simulate(sizes, delays, true);
                println!("60s ordered {sizes:?} max {}ms (receipts, peak outstanding, max ready wait ms, slowest second): {base:?} -> {paced:?}", delays.last().unwrap());
                assert!(paced.0 > base.0 && paced.1 <= 3 && paced.2 <= 25 && paced.3 >= base.3);
            }
        }
    }

    #[test]
    fn delivery_window_resets_without_changing_picture_credit() {
        let mut window = Window::new(60);
        let start = Instant::now();
        for n in 0..65 {
            let at = start + Duration::from_millis(n * 60);
            assert!(window.try_send(0, 1234, at));
            let receipt = window.acknowledge(at + Duration::from_millis(32 - n % 32)).unwrap();
            assert_eq!(receipt.bytes, 1234);
            assert!(window.can_send());
        }
        assert_eq!(window.delivery.count, 1);
        assert_eq!(window.delivery.bytes, 1234);
        assert_eq!(window.delivery.elapsed_ms[15], 16);
        assert_eq!(window.delivery.elapsed_ms[30], 31);
    }

    #[test]
    fn an_ordered_snapshot_consumes_credit_without_a_video_queue_reservation() {
        use base::message_proto::{DesktopBlock, DesktopBlocks, VideoFrame};
        let mut frame = VideoFrame::new();
        let mut update = DesktopBlocks::new();
        update.blocks.push(DesktopBlock { data: vec![0; 65536].into(), ..Default::default() });
        frame.set_desktop_blocks(update);
        let mut window = Window::default();
        let now = Instant::now();
        assert!(window.try_send_frame(&frame, 0, now));
        assert_eq!(window.release_capture_if_ready(), None);
        let receipt = window.acknowledge(now + Duration::from_millis(24)).unwrap();
        assert_eq!((receipt.bytes, receipt.wake_display), (65536, Some(0)));
    }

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
        let mut first_second = 0;
        for ms in 17..12_000 {
            let now = start + Duration::from_millis(ms);
            if receipts.front() == Some(&ms) {
                window.acknowledge(now).unwrap();
                receipts.pop_front();
            }
            if ms % 17 == 0 && window.try_send(0, 100 * 1024, now) {
                receipts.push_back(ms + 40);
                if ms < 1000 { first_second += 1; }
                if ms >= 10_000 { frame_times.push(ms); }
            }
            assert!(receipts.len() <= 3, "excess buffering");
        }
        let gap = frame_times.windows(2).map(|pair| pair[1] - pair[0]).max().unwrap();
        println!("first_second={first_second} frames_in_last_2s={} max_send_gap_ms={gap}", frame_times.len());
        assert!(first_second > 25, "motion still waits on each receipt after idle");
        assert!(frame_times.len() >= 110 && gap <= 34, "motion stayed in stop-and-wait");
    }

    #[test]
    fn a_fast_idle_sample_only_yields_to_consistent_low_delay_motion() {
        const FRAME: usize = 100 * 1024;
        let start = Instant::now();
        let mut window = Window::new(60);
        let mut now = start;
        let mut sample = |bytes, ms| {
            assert!(window.try_send(0, bytes, now));
            now += Duration::from_millis(ms);
            window.acknowledge(now).unwrap();
            now += Duration::from_millis(1);
            window.byte_limit
        };
        assert_eq!(sample(512, 10), SMALL_FLIGHT_BYTES);
        for bytes in [FRAME, FRAME / 4, FRAME, FRAME, FRAME] {
            assert_eq!(sample(bytes, 40), SMALL_FLIGHT_BYTES, "mixed sizes");
        }
        assert!(sample(FRAME, 40) > FRAME);
        // A stable but newly congested path must still respect the large-picture
        // floor even when all four recent samples show the same higher delay.
        for _ in 0..8 {
            assert_eq!(sample(FRAME, 48), SMALL_FLIGHT_BYTES, "queue inflation");
        }
    }

    #[test]
    fn motion_floor_is_reported_only_while_large_receipts_stay_clean() {
        let mut window = Window::new(60);
        let mut now = Instant::now();
        let mut receipt = |bytes, ms| {
            assert!(window.try_send(0, bytes, now));
            now += Duration::from_millis(ms);
            let receipt = window.acknowledge(now).unwrap();
            assert_eq!(receipt.elapsed, Duration::from_millis(ms));
            receipt.motion_floor
        };
        let frame = 100 * 1024;
        assert_eq!(receipt(2048, 10), None);
        for _ in 1..RTT_SAMPLES { assert_eq!(receipt(frame, 40), None); }
        assert_eq!(receipt(frame, 41), Some(Duration::from_millis(40)));
        assert_eq!(receipt(frame, 42), Some(Duration::from_millis(40)));
        assert_eq!(receipt(frame, 43), None, "steadily increasing delay");
        for _ in 0..RTT_SAMPLES { assert_eq!(receipt(frame, 48), None); }
        assert_eq!(receipt(frame, 300), None);
    }

    #[test]
    fn a_slow_or_growing_queue_does_not_get_motion_credit() {
        for delays in [[60; 4], [36, 39, 42, 45]] {
            let mut window = Window::new(60);
            let mut now = Instant::now();
            assert!(window.try_send(0, 512, now));
            now += Duration::from_millis(10);
            window.acknowledge(now).unwrap();
            for ms in delays {
                assert!(window.try_send(0, 100 * 1024, now));
                now += Duration::from_millis(ms);
                window.acknowledge(now).unwrap();
                assert_eq!(window.byte_limit, SMALL_FLIGHT_BYTES);
            }
        }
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
