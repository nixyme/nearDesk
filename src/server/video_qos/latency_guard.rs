use super::*;
use scrap::CodecFormat;

mod jitter;

const SEVERE_REPLY_MS: u32 = 2000;
const SEVERE_STALL_MS: u128 = 4000;
const STEP_INTERVAL: Duration = Duration::from_secs(1);
const MAX_STEPS: u8 = 4;
const STARTUP_KBPS: f32 = 8_000.0;
const DESKTOP_STALL_MS: u32 = 900;
const RECOVERY_WINDOW: Duration = Duration::from_secs(5);
const RECOVERY_STEP: f32 = 1.10;
const CLEAN_RECEIPTS: u32 = 8;
const SNAPSHOT_MS: u64 = 50;

enum Pressure {
    Jitter,
    Stall,
    PictureBacklog,
}

// A quality ratio belongs to an encoder, while a delivery limit belongs to
// the path. In particular, 4K VP9's base is 8 Mbps and HEVC's is 38 Mbps.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DesktopRate {
    width: u32,
    height: u32,
    codec: CodecFormat,
}

impl DesktopRate {
    fn base(self) -> u32 {
        if self.hardware() {
            scrap::codec::base_bitrate_hw(self.width, self.height)
        } else {
            scrap::codec::base_bitrate(self.width, self.height)
        }.max(1)
    }

    fn hardware(self) -> bool {
        matches!(self.codec, CodecFormat::H264 | CodecFormat::H265)
    }

    fn kbps(self, ratio: f32) -> u32 {
        #[cfg(feature = "hwcodec")]
        if self.hardware() {
            return scrap::hwcodec::HwRamEncoder::calc_bitrate(
                self.width as _, self.height as _, ratio, self.codec == CodecFormat::H264,
            );
        }
        (self.base() as f32 * ratio) as u32
    }

    fn ratio_for(self, kbps: u32) -> f32 {
        let ratio = (kbps as f32 / self.base() as f32).min(BR_MAX);
        if !self.hardware() {
            // Crossing BR_BEST selects constant quantizer mode. Require fresh
            // delivery evidence before allowing that on the software path.
            return ratio.min(BR_BEST - f32::EPSILON);
        }
        // H.264 and HEVC add different, nonlinear overhead. Invert the actual
        // encoder function only on a codec switch, never on the capture path.
        let (mut low, mut high) = (0.0, ratio);
        for _ in 0..24 {
            let mid = (low + high) * 0.5;
            if self.kbps(mid) > kbps { high = mid; } else { low = mid; }
        }
        low
    }
}

// Ordered desktop pictures stay on the wire until the decoder receives them.
// Older TCP viewers have no picture receipts. Their ordered delay probes only
// demonstrate headroom while the desktop is actually sending motion.
//
// A receipt measures the whole send-to-decoder-handoff path: the network round trip
// plus whatever the receiver needs before it can take the picture (transport handoff,
// queue admission, decoder wake-up). Comparing it with the QoS path RTT therefore
// counts a constant receiver cost as congestion. On a fast link the excess then never
// falls under the clean threshold, the learned rate never climbs, and every jitter
// spike ratchets it down — a permanently soft picture on an idle wire. Track the
// handoff's own floor instead, with the same follow-down/learn-up rule as the delay
// probe: a clean receipt is one at (or within 5 ms of) the best handoff this session
// recently achieved, and growth above that floor is the queue signal.
//
// An idle gap does not shrink the proved rate. The path did not become slower while
// the screen was still, and receipts still brake the next real picture if it did.
#[derive(Debug, Clone)]
pub(super) struct DesktopDelivery {
    rate: Option<DesktopRate>,
    limit: f32,
    congestion_floor: f32,
    last_picture: Option<Instant>,
    clean_since: Option<Instant>,
    clean_samples: u32,
    late_receipt: bool,
    steady_receipts: bool,
    last_brake: Option<Instant>,
    /// Recent delivery of a large picture can prove more capacity than the motion target.
    snapshot_sample: Option<(Instant, usize)>,
    /// Minimum send-to-decoder-handoff time, the receiver-side baseline.
    handoff: Option<RttCalculator>,
}

impl Default for DesktopDelivery {
    fn default() -> Self {
        Self {
            rate: None,
            limit: BR_SPEED,
            congestion_floor: BR_MIN_HIGH_RESOLUTION,
            last_picture: None,
            clean_since: None,
            clean_samples: 0,
            late_receipt: false,
            steady_receipts: false,
            last_brake: None,
            snapshot_sample: None,
            handoff: Some(RttCalculator::default()),
        }
    }
}

impl DesktopDelivery {
    fn limit_for(&self, rate: DesktopRate, applied: f32, best: bool) -> f32 {
        if self.rate == Some(rate) {
            return self.limit;
        }
        let startup = STARTUP_KBPS / rate.base() as f32;
        if self.last_picture.is_none() && self.last_brake.is_none() {
            // For a viewer requesting Best with per-picture feedback, start
            // at the requested hardware quality up to the 1080p rate tier.
            // Higher tiers, software CQ and probe-only paths still ramp up.
            if best && rate.hardware() && self.handoff.is_some() && startup >= 1.0 {
                return BR_BEST;
            }
            return startup.clamp(BR_MIN_HIGH_RESOLUTION, BR_SPEED);
        }
        if let Some(old) = self.rate {
            if old.hardware() != rate.hardware() || (old.hardware() && old.codec != rate.codec) {
                return rate.ratio_for(old.kbps(self.limit.min(applied)));
            }
        }
        // A monitor resize retains the existing quality floor policy.
        let floor = (startup * VALVE_FACTOR).min(BR_MIN_HIGH_RESOLUTION);
        if floor != self.congestion_floor { self.limit.max(floor) } else { self.limit }
    }

    fn idle(&self, now: Instant) -> bool {
        self.last_picture.is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(2))
    }

    fn cap(&self) -> f32 {
        self.limit
    }

    fn reset_clean(&mut self) {
        self.clean_since = None;
        self.clean_samples = 0;
        self.steady_receipts = false;
    }

    fn brake(&mut self, now: Instant, applied: f32, pressure: Pressure) {
        self.snapshot_sample = None;
        self.reset_clean();
        // A pending probe, its reply and a burst of late pictures can all
        // describe the same queue. Charge it at most once per interval.
        let interval = if self.handoff.is_some() { Duration::from_millis(250) } else { STEP_INTERVAL };
        if self.last_brake.is_some_and(|last| now.saturating_duration_since(last) < interval) {
            return;
        }
        // Don't spend the extra headroom of an ultrawide desktop on one
        // spike. Only repeated congestion can push below the normal floor.
        let repeated = self.last_brake
            .is_some_and(|last| now.saturating_duration_since(last) < RECOVERY_WINDOW);
        let floor = match pressure {
            // A real queue loss or a ≥900 ms picture at the floor still needs
            // one escape step. Delayed probes alone cannot take that step.
            Pressure::PictureBacklog if repeated && self.limit <= self.congestion_floor => {
                self.congestion_floor * VALVE_FACTOR
            }
            Pressure::Stall | Pressure::PictureBacklog if repeated => self.congestion_floor,
            _ => BR_MIN_HIGH_RESOLUTION,
        };
        self.limit = (self.limit.min(applied) * VALVE_FACTOR).max(floor.min(self.limit));
        self.last_brake = Some(now);
    }

    fn clean(&mut self, now: Instant, applied: f32) {
        let recovering = self.last_brake.is_some();
        // After the initial cooldown only actual decoder handoffs can prove a
        // step faster than the once-a-second TCP delay probes.
        let since = *self.clean_since.get_or_insert(now);
        let window = if recovering && !self.steady_receipts { RECOVERY_WINDOW } else { STEP_INTERVAL };
        let samples = if self.handoff.is_some() {
            CLEAN_RECEIPTS
        } else if recovering {
            VALVE_GOOD_RECOVERY as u32
        } else {
            2
        };
        self.clean_samples = self.clean_samples.saturating_add(1);
        if self.clean_samples >= samples && now.saturating_duration_since(since) >= window {
            let factor = if recovering { RECOVERY_STEP } else { BOOST_STEP };
            let next = (applied.min(self.limit) * factor).min(BR_MAX);
            self.limit = self.limit.max(next);
            self.steady_receipts = self.handoff.is_some();
            self.clean_since = Some(now);
            self.clean_samples = 0;
        }
    }

    pub(super) fn cadence(&mut self, now: Instant, sends: usize, idle_ticks: usize) {
        if self.handoff.is_some() {
            return;
        }
        if sends > DYNAMIC_SCREEN_THRESHOLD && sends > idle_ticks {
            if self.idle(now) {
                self.reset_clean();
            }
            self.last_picture = Some(now);
        } else {
            self.reset_clean();
            self.last_picture = None;
        }
    }

    fn probe(&mut self, now: Instant, delay: u32, excess: u32, applied: f32) {
        if delay >= DESKTOP_STALL_MS || excess >= DELAY_THRESHOLD_150MS {
            self.brake(now, applied, Pressure::Stall);
        } else if excess >= BOOST_CLEAN_EXCESS_MS || self.idle(now) {
            self.reset_clean();
        } else if self.handoff.is_none() {
            self.clean(now, applied);
        }
    }

    fn snapshot_capacity(&self, now: Instant) -> usize {
        self.snapshot_sample
            .filter(|(at, _)| now.saturating_duration_since(*at) < RECOVERY_WINDOW)
            .map_or(0, |(_, bytes)| bytes)
    }

    fn observe(&mut self, now: Instant, bytes: usize, elapsed: Duration, applied: f32, motion_floor: Option<Duration>) {
        let ms = elapsed.as_millis().min(u32::MAX as u128) as u32;
        if ms >= DESKTOP_STALL_MS {
            self.brake(now, applied, Pressure::PictureBacklog);
            return;
        }
        if bytes < 1024 {
            return;
        }
        let from_idle = self.idle(now);
        if from_idle {
            self.late_receipt = false;
            self.reset_clean();
        }
        self.last_picture = Some(now);
        let Some(handoff) = self.handoff.as_mut() else { return };
        handoff.update(ms);
        // Keep the raw sample and the ordinary handoff floor. The same four
        // steady pictures that established receipt credit can explain a size
        // change, but cannot erase a later queue or a stall.
        let floor = handoff.get_rtt().unwrap_or(ms);
        let floor = motion_floor.filter(|&rtt| rtt <= elapsed)
            .map_or(floor, |rtt| floor.max(rtt.as_millis() as u32));
        let excess = ms.saturating_sub(floor);
        let confirmed = std::mem::replace(&mut self.late_receipt, excess >= 20);
        // An isolated redraw or requested keyframe pays serialization once.
        // Keep its actual RTT and late flag, but wait for a second late
        // picture before cutting the motion rate. Stalls bypass this grace.
        if from_idle && bytes >= 16 * 1024 && (20..DELAY_THRESHOLD_150MS).contains(&excess) {
            return;
        }
        match excess {
            0..=5 => {
                self.clean(now, applied);
                if bytes >= 16 * 1024 && !elapsed.is_zero() && elapsed <= Duration::from_millis(SNAPSHOT_MS) {
                    // Include the round trip in the estimate. A small packet or
                    // an old LAN sample must not inflate a slow path's budget.
                    let capacity = (bytes as u128 * u128::from(SNAPSHOT_MS) * 1_000_000
                        / elapsed.as_nanos()).min(usize::MAX as u128) as usize;
                    if capacity >= self.snapshot_capacity(now) {
                        self.snapshot_sample = Some((now, capacity));
                    }
                }
            }
            // Let occasional jitter spend recent progress. Sustained jitter
            // empties the evidence and restarts the clean interval.
            6..=19 => {
                self.clean_samples = self.clean_samples.min(CLEAN_RECEIPTS).saturating_sub(2);
                if self.clean_samples == 0 {
                    self.reset_clean();
                }
            }
            // A single moderately late Wi-Fi receipt is not a growing queue.
            20..=39 if !confirmed => self.reset_clean(),
            _ if excess >= DELAY_THRESHOLD_150MS => self.brake(now, applied, Pressure::Stall),
            _ => self.brake(now, applied, Pressure::Jitter),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct Guard {
    steps: u8,
    last_step: Option<Instant>,
    clean: u8,
    jitter: jitter::Guard,
}

impl Guard {
    fn pressure(&mut self, now: Instant) {
        self.clean = 0;
        if self
            .last_step
            .is_none_or(|last| now.saturating_duration_since(last) >= STEP_INTERVAL)
        {
            self.steps = (self.steps + 1).min(MAX_STEPS);
            self.last_step = Some(now);
        }
    }

    fn observe(&mut self, now: Instant, delay: u32, excess: u32) {
        self.jitter.observe(now, delay, excess);
        // This probe shares the ordered video stream. Even its first sample
        // can include seconds of queued video; it is not a clean path RTT.
        if delay >= SEVERE_REPLY_MS {
            self.pressure(now);
        } else if delay < 1000 && excess < DELAY_THRESHOLD_150MS {
            self.clean = self.clean.saturating_add(1);
            if self.clean >= VALVE_GOOD_RECOVERY as u8 {
                self.steps = self.steps.saturating_sub(1);
                self.clean = 0;
                if self.steps == 0 {
                    self.last_step = None;
                }
            }
        } else {
            self.clean = 0;
        }
    }

    fn cap(&self) -> Option<f32> {
        let severe = (self.steps > 0).then(|| {
            (BR_SPEED * 0.5_f32.powi(i32::from(self.steps) - 1)).max(BR_MIN_HIGH_RESOLUTION)
        });
        match (severe, self.jitter.cap()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

impl UserData {
    pub(super) fn guard_severe_delay(&mut self, now: Instant, delay: u32, excess: u32, applied: f32) {
        if let Some(delivery) = self.desktop_delivery.as_mut() {
            delivery.probe(now, delay, excess, applied);
            if delay >= DESKTOP_STALL_MS {
                self.resource_feedback.stalled();
            }
        }
        let before = self.latency_guard.cap();
        self.latency_guard.observe(now, delay, excess);
        if self.latency_guard.steps > 0 {
            self.resource_feedback.stalled();
        }
        if before != self.latency_guard.cap() {
            log::info!(
                "latency guard: delay {delay} ms, quality cap {:?}",
                self.latency_guard.cap()
            );
        }
    }
}

impl VideoQoS {
    pub fn enable_desktop_receipts(&mut self, id: i32) {
        if let Some(user) = self.users.get_mut(&id) {
            user.desktop_delivery.get_or_insert_with(Default::default);
        }
    }

    pub fn enable_desktop_probes(&mut self, id: i32) {
        if let Some(user) = self.users.get_mut(&id) {
            user.desktop_delivery.get_or_insert_with(|| DesktopDelivery {
                handoff: None,
                ..Default::default()
            });
        }
    }

    // Encoder construction can fail. Project the limit without changing any
    // viewer's history until the selected encoder has actually started.
    pub fn desktop_start_quality(&self, width: u32, height: u32, codec: CodecFormat, requested: f32) -> f32 {
        let rate = DesktopRate { width, height, codec };
        self.users.values().fold(requested, |limit, user| {
            let Some(delivery) = user.desktop_delivery.as_ref() else { return limit };
            let best = matches!(user.quality, Some((_, Quality::Best)));
            limit.min(delivery.limit_for(rate, self.last_ratio, best))
        })
    }

    pub fn start_desktop_budget(&mut self, width: u32, height: u32, codec: CodecFormat) -> bool {
        let rate = DesktopRate { width, height, codec };
        let startup = STARTUP_KBPS / rate.base() as f32;
        // At 7680x2160 the normal minimum consumes an entire startup budget.
        // Keep one real rate cut available, even on a very wide display.
        let floor = (startup * VALVE_FACTOR).min(BR_MIN_HIGH_RESOLUTION);
        let mut active = false;
        for user in self.users.values_mut() {
            let Some(delivery) = user.desktop_delivery.as_mut() else { continue };
            active = true;
            if delivery.rate != Some(rate) {
                let best = matches!(user.quality, Some((_, Quality::Best)));
                delivery.limit = delivery.limit_for(rate, self.last_ratio, best);
                delivery.rate = Some(rate);
                delivery.congestion_floor = floor;
                delivery.reset_clean();
            }
        }
        active
    }

    // A snapshot is one ordered message. Allow one idle capture interval at
    // the motion rate or the rate demonstrated by every viewer's handoffs.
    pub(crate) fn desktop_snapshot_budget(&self) -> usize {
        let now = self.now();
        let motion = (u64::from(self.bitrate_store) * SNAPSHOT_MS / 8) as usize;
        self.users.values().filter_map(|u| u.desktop_delivery.as_ref())
            .map(|d| motion.max(d.snapshot_capacity(now)))
            .min().unwrap_or(usize::MAX)
    }

    // Only pace another optional refinement when the previous one exceeded
    // an entire capture interval. Never block capture waiting for this timer.
    pub(crate) fn refinement_spacing(bytes: usize, budget: usize) -> Duration {
        if budget == 0 || bytes <= budget {
            return Duration::ZERO;
        }
        let ms = (bytes as u128 * u128::from(SNAPSHOT_MS)).div_ceil(budget as u128);
        Duration::from_millis(ms.min(4 * u128::from(SNAPSHOT_MS)) as u64)
    }

    pub fn desktop_backlog(&mut self, id: i32) {
        self.desktop_pressure(id, Pressure::PictureBacklog);
    }

    fn desktop_pressure(&mut self, id: i32, pressure: Pressure) {
        let now = self.now();
        if let Some(user) = self.users.get_mut(&id) {
            if let Some(delivery) = user.desktop_delivery.as_mut() {
                delivery.brake(now, self.last_ratio, pressure);
                user.resource_feedback.stalled();
            }
        }
    }

    pub fn desktop_receipt(&mut self, id: i32, bytes: usize, elapsed: Duration, motion_floor: Option<Duration>) {
        let now = self.now();
        let Some(user) = self.users.get_mut(&id) else { return; };
        if let Some(delivery) = user.desktop_delivery.as_mut() {
            let before = delivery.last_brake;
            let motion_floor = motion_floor.filter(|_| self.valve_steps == 0
                && user.latency_guard.cap().is_none() && !user.resource_feedback.pressured(now));
            delivery.observe(now, bytes, elapsed, self.last_ratio, motion_floor);
            if delivery.last_brake != before {
                user.resource_feedback.stalled();
            } else if delivery.clean_samples >= CLEAN_RECEIPTS && user.resource_feedback.ready_at(now).is_some() {
                user.latency_guard.jitter.proven_delivery(now, self.last_ratio, delivery.limit);
            }
        }
    }

    // Only bound a separate tunnel to this same viewer. Its own cumulative
    // ACKs clock the sender, so a slower path automatically admits less work.
    pub(crate) fn forwarding_window(&self, id: i32) -> usize {
        let Some(user) = self.users.get(&id) else { return usize::MAX };
        let Some(delivery) = &user.desktop_delivery else { return usize::MAX };
        let Some(handoff) = &delivery.handoff else { return usize::MAX };
        let now = self.now();
        if user.latency_guard.cap().is_some() || user.resource_feedback.pressured(now)
            || delivery.late_receipt || delivery.last_brake.is_some_and(|at| now.saturating_duration_since(at) < RECOVERY_WINDOW)
        {
            return 1024;
        }
        match handoff.get_rtt() {
            Some(0..=4) => usize::MAX,
            _ if delivery.idle(now) && user.joined_at.is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(2)) => 16 * 1024,
            _ => 4096,
        }
    }

    pub(crate) fn guarded_desktop(&self) -> bool {
        let now = self.now();
        self.valve_steps > 0 || self.users.values().any(|u| {
            u.latency_guard.cap().is_some() || u.desktop_delivery.as_ref()
                .and_then(|d| d.last_brake)
                .is_some_and(|at| now.saturating_duration_since(at) < RECOVERY_WINDOW)
        })
    }

    pub fn live_desktop_quality(&self, requested: f32) -> f32 {
        self.users.values().filter_map(|user| user.desktop_delivery.as_ref())
            .fold(requested, |quality, delivery| quality.min(delivery.cap()))
    }

    pub(super) fn qf_guard_stall(&mut self, id: i32, elapsed: u128) {
        if elapsed >= u128::from(DESKTOP_STALL_MS) {
            self.desktop_pressure(id, Pressure::Stall);
        }
        if elapsed < SEVERE_STALL_MS {
            return;
        }
        let now = self.now();
        if let Some(user) = self.users.get_mut(&id) {
            let before = user.latency_guard.cap();
            user.latency_guard.pressure(now);
            user.resource_feedback.stalled();
            if before != user.latency_guard.cap() {
                log::info!(
                    "latency guard: probe pending {elapsed} ms, quality cap {:?}",
                    user.latency_guard.cap()
                );
            }
        }
    }

    pub(super) fn qf_latency_cap(&self) -> Option<f32> {
        self.users
            .values()
            .filter_map(|user| user.latency_guard.cap())
            .reduce(f32::min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tcp_session(receipts: bool) -> VideoQoS {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        if receipts {
            qos.enable_desktop_receipts(1);
        } else {
            qos.enable_desktop_probes(1);
        }
        assert!(qos.start_desktop_budget(3840, 2160, CodecFormat::H265));
        let start = qos.live_desktop_quality(BR_BEST);
        assert!((start * 38_000.0 - STARTUP_KBPS).abs() < 1.0);
        qos.report_encoder_bitrate(8_570, start);
        qos
    }

    #[test]
    fn forwarding_tracks_only_its_viewer_and_releases_credit_after_close() {
        let mut qos = tcp_session(true);
        assert_eq!(qos.forwarding_window(9), usize::MAX);
        assert_eq!(qos.forwarding_window(1), 4096);
        qos.desktop_receipt(1, 4096, Duration::from_millis(21), None);
        assert_eq!(qos.forwarding_window(1), 4096);
        qos.desktop_backlog(1);
        assert_eq!(qos.forwarding_window(1), 1024);
        qos.advance_ms(6000);
        assert_eq!(qos.forwarding_window(1), 16384);
        qos.on_connection_close(1);
        assert_eq!(qos.forwarding_window(1), usize::MAX);
        let mut lan = tcp_session(true);
        lan.desktop_receipt(1, 4096, Duration::from_millis(2), None);
        assert_eq!(lan.forwarding_window(1), usize::MAX);
        assert_eq!(tcp_session(false).forwarding_window(1), usize::MAX);
    }

    #[test]
    fn best_on_a_metered_hd_decoder_starts_at_best_and_still_brakes() {
        for codec in [CodecFormat::H264, CodecFormat::H265] {
            let mut qos = VideoQoS::quality_first();
            qos.on_connection_open(1);
            qos.enable_desktop_receipts(1);
            let hd = |q: &VideoQoS| q.desktop_start_quality(1920, 1080, codec, BR_BEST);
            assert_eq!(hd(&qos), BR_SPEED);
            qos.user_image_quality(1, ImageQuality::Best.value());
            assert_eq!(hd(&qos), BR_BEST);
            assert_eq!(qos.desktop_start_quality(1920, 1080, codec, 0.4), 0.4);
            assert_eq!(qos.desktop_start_quality(1920, 1080, CodecFormat::VP9, BR_BEST), BR_SPEED);
            assert!(qos.desktop_start_quality(3840, 2160, codec, BR_BEST) < BR_SPEED);
            qos.on_connection_open(2);
            qos.user_image_quality(2, ImageQuality::Best.value());
            qos.enable_desktop_probes(2);
            assert_eq!(hd(&qos), BR_SPEED);
            qos.on_connection_close(2);
            assert!(qos.start_desktop_budget(1920, 1080, codec));
            assert_eq!(qos.live_desktop_quality(BR_BEST), BR_BEST);
            qos.report_encoder_bitrate(13_000, BR_BEST);
            qos.desktop_backlog(1);
            let braked = hd(&qos);
            assert!(braked < BR_BEST);
            assert!(qos.start_desktop_budget(1920, 1080, codec));
            assert_eq!(qos.live_desktop_quality(BR_BEST), braked);
        }
    }

    #[test]
    fn failed_hevc_setup_leaves_4k_vp9_its_own_startup_budget() {
        for receipts in [false, true] {
            let mut qos = VideoQoS::quality_first();
            qos.on_connection_open(1);
            if receipts { qos.enable_desktop_receipts(1); } else { qos.enable_desktop_probes(1); }
            let hw = qos.desktop_start_quality(3840, 2160, CodecFormat::H265, BR_BEST);
            assert!((hw * 38_000.0 - STARTUP_KBPS).abs() < 1.0);
            // No commit after a failed driver attempt, even across retries.
            let vp9 = qos.desktop_start_quality(3840, 2160, CodecFormat::VP9, BR_BEST);
            assert_eq!(vp9, BR_SPEED);
            assert_eq!(vp9 * 8000.0, 4000.0);
            assert!(qos.start_desktop_budget(3840, 2160, CodecFormat::VP9));
            assert_eq!(qos.live_desktop_quality(BR_BEST), vp9);
            assert_eq!(qos.desktop_start_quality(3840, 2160, CodecFormat::VP9, 0.2), 0.2);
        }
    }

    #[test]
    fn desktop_codec_changes_preserve_braked_kbps_and_allow_clean_recovery() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        qos.enable_desktop_receipts(1);
        qos.start_desktop_budget(3840, 2160, CodecFormat::VP9);
        qos.report_encoder_bitrate(4000, BR_SPEED);
        qos.desktop_backlog(1);
        let limit = qos.live_desktop_quality(BR_BEST);
        assert_eq!(limit, 0.25);
        qos.report_encoder_bitrate(2000, limit);
        let mut kbps = 2000;
        for codec in [CodecFormat::H265, CodecFormat::H264, CodecFormat::VP9] {
            let preview = qos.desktop_start_quality(3840, 2160, codec, BR_BEST);
            let rate = DesktopRate { width: 3840, height: 2160, codec };
            let next = rate.kbps(preview);
            assert!(next <= kbps && next >= kbps - 1, "{codec:?} {next} vs {kbps}");
            for _ in 0..3 {
                assert!(qos.start_desktop_budget(3840, 2160, codec));
                assert_eq!(qos.live_desktop_quality(BR_BEST), preview);
                qos.report_encoder_bitrate(next, preview);
            }
            kbps = next;
        }
        let braked = qos.live_desktop_quality(BR_BEST);
        for frame in 0..120 {
            qos.advance_ms(50);
            qos.desktop_receipt(1, 4096, Duration::from_millis(25), None);
            if frame < 100 { assert_eq!(qos.live_desktop_quality(BR_BEST), braked); }
        }
        assert!(qos.live_desktop_quality(BR_BEST) > braked);
    }

    #[test]
    fn lossless_repair_is_bounded_by_live_delivery_not_static_encoder_quality() {
        let mut qos = tcp_session(true);
        assert_eq!(qos.desktop_snapshot_budget(), 53562);
        qos.report_encoder_bitrate(4478, 0.1);
        assert_eq!(qos.desktop_snapshot_budget(), 27987);
        qos.report_encoder_bitrate(80000, 2.0);
        assert_eq!(qos.desktop_snapshot_budget(), 500000);
        qos.on_connection_close(1);
        assert_eq!(qos.desktop_snapshot_budget(), usize::MAX);
    }

    #[test]
    fn a_fast_snapshot_budget_requires_recent_delivery_to_every_viewer() {
        let mut qos = tcp_session(true);
        qos.desktop_receipt(1, 500_000, Duration::from_millis(10), None);
        assert_eq!(qos.desktop_snapshot_budget(), 2_500_000);
        qos.on_connection_open(2);
        qos.enable_desktop_receipts(2);
        assert_eq!(qos.desktop_snapshot_budget(), 53562);
        qos.on_connection_close(2);
        qos.advance_ms(5000);
        assert_eq!(qos.desktop_snapshot_budget(), 53562);
        qos.desktop_receipt(1, 500_000, Duration::from_millis(10), None);
        qos.desktop_backlog(1);
        assert_eq!(qos.desktop_snapshot_budget(), 53562);
    }

    #[test]
    fn confirmed_4k_backlog_at_the_floor_can_brake_once_more_then_recover() {
        for queue_loss in [false, true] {
            let mut qos = tcp_session(true);
            for _ in 0..3 {
                qos.advance_ms(1000);
                qos.user_delay_response_elapsed(1, 1694);
            }
            assert_eq!(qos.live_desktop_quality(BR_BEST), 0.1);
            qos.report_encoder_bitrate(4478, 0.1);
            for _ in 0..2 {
                qos.advance_ms(1000);
                if queue_loss {
                    qos.desktop_backlog(1);
                } else {
                    qos.desktop_receipt(1, 524_288, Duration::from_millis(1100), None);
                }
                assert_eq!(qos.live_desktop_quality(BR_BEST), 0.05);
                qos.report_encoder_bitrate(2850, 0.05);
            }
            qos.start_desktop_budget(3840, 2160, CodecFormat::H265);
            assert_eq!(qos.live_desktop_quality(BR_BEST), 0.05);
            for _ in 0..110 {
                qos.advance_ms(50);
                qos.desktop_receipt(1, 8192, Duration::from_millis(25), None);
            }
            assert!(qos.live_desktop_quality(BR_BEST) > 0.05);
        }
    }

    #[test]
    fn ultrawide_stalls_can_reduce_motion_below_the_normal_floor_then_recover() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        qos.enable_desktop_receipts(1);
        let wide = scrap::codec::base_bitrate_hw(7680, 2160);
        assert!(qos.start_desktop_budget(7680, 2160, CodecFormat::H265));
        let startup = qos.live_desktop_quality(BR_BEST);
        qos.report_encoder_bitrate(8571, startup);
        for ms in [25, 55, 60, 55] {
            qos.advance_ms(300);
            qos.desktop_receipt(1, 32768, Duration::from_millis(ms), None);
        }
        assert_eq!(qos.live_desktop_quality(BR_BEST), BR_MIN_HIGH_RESOLUTION);
        qos.advance_ms(6000);
        for ms in [489, 348] {
            qos.desktop_receipt(1, 32768, Duration::from_millis(ms), None);
            if ms == 489 {
                assert_eq!(qos.live_desktop_quality(BR_BEST), BR_MIN_HIGH_RESOLUTION);
            }
            qos.advance_ms(500);
        }
        let braked = qos.live_desktop_quality(BR_BEST);
        assert!((braked * wide as f32 - STARTUP_KBPS * VALVE_FACTOR).abs() < 1.0);
        qos.report_encoder_bitrate(4666, braked);
        for _ in 0..60 {
            qos.advance_ms(100);
            qos.desktop_receipt(1, 8192, Duration::from_millis(25), None);
        }
        let recovered = qos.live_desktop_quality(BR_BEST);
        assert!(recovered > braked && recovered < BR_MIN_HIGH_RESOLUTION);
        // Switching back to a single 4K screen must restore its own quality floor.
        qos.start_desktop_budget(3840, 2160, CodecFormat::H265);
        assert_eq!(qos.live_desktop_quality(BR_BEST), BR_MIN_HIGH_RESOLUTION);
    }

    #[test]
    fn infrequent_large_refreshes_do_not_ratchet_down_the_motion_rate() {
        let mut qos = tcp_session(true);
        let initial = qos.live_desktop_quality(BR_BEST);
        qos.desktop_receipt(1, 4096, Duration::from_millis(20), None);
        for _ in 0..4 {
            qos.advance_ms(2010);
            qos.desktop_receipt(1, 96000, Duration::from_millis(110), None);
            assert_eq!(qos.live_desktop_quality(BR_BEST), initial);
        }
        qos.advance_ms(80);
        qos.desktop_receipt(1, 32000, Duration::from_millis(88), None);
        assert!(qos.live_desktop_quality(BR_BEST) < initial);
        let mut stalled = tcp_session(true);
        stalled.desktop_receipt(1, 4096, Duration::from_millis(20), None);
        stalled.advance_ms(3000);
        stalled.desktop_receipt(1, 96000, Duration::from_millis(220), None);
        assert!(stalled.live_desktop_quality(BR_BEST) < initial);
    }

    #[test]
    fn isolated_wifi_jitter_does_not_halve_the_rate_and_clean_motion_recovers() {
        let mut qos = tcp_session(true);
        let initial = qos.live_desktop_quality(BR_BEST);
        for delay in [24, 49, 24, 47] {
            qos.advance_ms(50);
            qos.desktop_receipt(1, 8192, Duration::from_millis(delay), None);
            assert_eq!(qos.live_desktop_quality(BR_BEST), initial);
        }
        qos.advance_ms(50);
        qos.desktop_receipt(1, 8192, Duration::from_millis(50), None);
        let reduced = qos.live_desktop_quality(BR_BEST);
        assert_eq!(reduced, initial * VALVE_FACTOR);
        for frame in 1..=180 {
            let applied = qos.live_desktop_quality(BR_BEST);
            qos.report_encoder_bitrate(5000, applied);
            qos.advance_ms(50);
            qos.desktop_receipt(1, 8192, Duration::from_millis(24), None);
            if frame <= 100 { assert_eq!(qos.live_desktop_quality(BR_BEST), reduced); }
        }
        assert!(qos.live_desktop_quality(BR_BEST) > reduced * 1.4);
    }

    #[test]
    fn receipt_confirmed_motion_can_recover_a_jitter_cap_before_the_probe_only_timeout() {
        let mut qos = tcp_session(true);
        qos.user_network_delay(1, 20);
        for _ in 0..4 {
            qos.advance_ms(2000);
            qos.user_network_delay(1, 410);
        }
        let initial = qos.ratio();
        assert_eq!(initial, BR_MIN_HIGH_RESOLUTION);
        for frame in 1..=240 {
            let target = qos.ratio();
            qos.report_encoder_bitrate(5000, qos.live_desktop_quality(target));
            qos.advance_ms(50);
            qos.desktop_receipt(1, 8192, Duration::from_millis(25), None);
            if frame % 20 == 0 { qos.user_network_delay(1, 20); }
        }
        assert!(qos.ratio() > initial);
        qos.advance_ms(1000);
        qos.user_network_delay(1, 480);
        assert_eq!(qos.ratio(), initial);
    }

    #[test]
    fn laptop_trace_brakes_before_the_first_reply_and_does_not_rebound() {
        for receipts in [false, true] {
            let mut qos = tcp_session(receipts);
            let initial = qos.live_desktop_quality(BR_BEST);
            qos.advance_ms(1000);
            qos.user_delay_response_elapsed(1, 1000);
            let braked = qos.live_desktop_quality(BR_BEST);
            assert!(braked <= initial * 0.5);
            for (dt, delay) in [(1572, 2572), (6000, 2682), (12000, 75), (2000, 1142), (3000, 1665)] {
                qos.advance_ms(dt);
                qos.qf_report_cadence(30, 0);
                qos.user_network_delay(1, delay);
                let target = qos.qf_quality_for_display("screen");
                assert!(qos.live_desktop_quality(target) <= braked);
                assert_eq!(qos.spf(), Duration::ZERO);
            }
            assert_eq!(qos.live_desktop_quality(BR_BEST), BR_MIN_HIGH_RESOLUTION);
        }
    }

    #[test]
    fn old_tcp_viewer_requires_active_motion_and_sustained_recovery() {
        let mut qos = tcp_session(false);
        let initial = qos.live_desktop_quality(BR_BEST);
        let sample = |qos: &mut VideoQoS, sends, idle| {
            qos.advance_ms(1000);
            qos.qf_report_cadence(sends, idle);
            qos.user_network_delay(1, 41);
            qos.live_desktop_quality(BR_BEST)
        };
        for _ in 0..10 {
            assert_eq!(sample(&mut qos, 1, 30), initial);
        }
        assert_eq!(sample(&mut qos, 30, 0), initial);
        assert!(sample(&mut qos, 30, 0) > initial);
        qos.desktop_backlog(1);
        let braked = qos.live_desktop_quality(BR_BEST);
        assert!(braked < initial);
        for _ in 0..5 {
            assert_eq!(sample(&mut qos, 30, 0), braked);
        }
        assert_eq!(sample(&mut qos, 30, 0), braked * 1.10);
    }

    #[test]
    fn slow_receipts_are_not_a_healthy_baseline_or_cured_by_fast_probes() {
        let mut qos = tcp_session(true);
        qos.desktop_receipt(1, 65536, Duration::from_millis(1142), None);
        let braked = qos.live_desktop_quality(BR_BEST);
        assert!(braked < 0.2);
        for _ in 0..10 {
            qos.advance_ms(1000);
            qos.qf_report_cadence(60, 0);
            qos.user_network_delay(1, 15);
        }
        assert_eq!(qos.live_desktop_quality(BR_BEST), braked);
        for _ in 0..101 {
            qos.advance_ms(50);
            qos.desktop_receipt(1, 8192, Duration::from_millis(26), None);
        }
        assert_eq!(qos.live_desktop_quality(BR_BEST), braked * 1.10);
        qos.on_connection_close(1);
        assert!(!qos.start_desktop_budget(3840, 2160, CodecFormat::H265));
        assert_eq!(qos.live_desktop_quality(BR_BEST), BR_BEST);
    }

    #[test]
    fn periodic_small_jitter_allows_progress_but_a_persistent_queue_does_not() {
        let mut qos = tcp_session(true);
        let initial = qos.live_desktop_quality(BR_BEST);
        for frame in 0..120 {
            qos.advance_ms(20);
            let ms = if frame % 6 == 5 { 34 } else { 26 };
            qos.desktop_receipt(1, 8192, Duration::from_millis(ms), None);
        }
        let proved = qos.live_desktop_quality(BR_BEST);
        assert!(proved > initial);
        for frame in 0..120 {
            qos.advance_ms(20);
            let ms = if frame % 3 == 0 { 26 } else { 34 };
            qos.desktop_receipt(1, 8192, Duration::from_millis(ms), None);
        }
        assert_eq!(qos.live_desktop_quality(BR_BEST), proved);
    }

    #[cfg(all(windows, feature = "hwcodec"))]
    #[test]
    fn tcp_motion_on_a_constrained_link_recovers_without_seconds_of_queueing() {
        // One second of continuous 4K HEVC motion per probe. Model the older
        // viewer, for which the host cannot bound flight with decoder receipts.
        let mut qos = tcp_session(false);
        qos.user_network_delay(1, 41);
        let mut queue_ms = 0.0_f32;
        let mut worst = 0.0_f32;
        let mut used = 0.0_f32;
        for second in 0..120 {
            let requested = qos.qf_quality_for_display("screen");
            let applied = qos.live_desktop_quality(requested);
            let kbps = scrap::hwcodec::HwRamEncoder::calc_bitrate(3840, 2160, applied, false);
            let capacity = 12_000.0;
            qos.report_encoder_bitrate(kbps, applied);
            queue_ms = (queue_ms + 1000.0 * (kbps as f32 / capacity - 1.0)).max(0.0);
            worst = worst.max(queue_ms);
            if second >= 20 {
                used += (kbps as f32 / capacity).min(1.0);
            }
            qos.advance_ms(1000);
            qos.qf_report_cadence(30, 0);
            qos.user_network_delay(1, 41 + queue_ms as u32);
        }
        println!("4K HEVC, 12 Mbps model: peak queue {worst:.0} ms, utilization {used:.1}%");
        assert!(worst < 400.0, "{worst}");
        assert!(used >= 65.0, "{used}");
    }

    #[test]
    fn desktop_quality_requires_timely_picture_delivery_at_the_applied_rate() {
        let start = Instant::now();
        let mut delivery = DesktopDelivery::default();
        let mut now = start;
        for _ in 0..100 {
            delivery.observe(now, 40, Duration::from_millis(24), 8.0, None);
            now += Duration::from_millis(20);
        }
        assert_eq!(delivery.cap(), BR_SPEED);
        for _ in 0..180 {
            delivery.observe(now, 8192, Duration::from_millis(26), BR_SPEED, None);
            now += Duration::from_millis(20);
        }
        assert_eq!(delivery.cap(), BR_SPEED * BOOST_STEP);
        for _ in 0..80 {
            let applied = delivery.cap();
            delivery.observe(now, 8192, Duration::from_millis(25), applied, None);
            now += Duration::from_millis(20);
        }
        assert!(delivery.cap() > BR_SPEED * BOOST_STEP);
        let proved = delivery.cap();
        let idle = now + Duration::from_secs(3);
        assert_eq!(delivery.cap(), proved, "an idle gap keeps the proved rate");
        delivery.observe(idle, 8192, Duration::from_millis(68), BR_SPEED, None);
        assert!(delivery.cap() < BR_SPEED);
    }

    // A receiver that costs a constant 15 ms per picture (transport handoff,
    // decoder wake-up) is not a congested path. The old comparison against the
    // QoS path RTT saw that cost as excess and never let the rate climb.
    #[test]
    fn a_constant_handoff_cost_does_not_block_the_quality_climb() {
        let start = Instant::now();
        let mut delivery = DesktopDelivery::default();
        let mut now = start;
        for _ in 0..300 {
            delivery.observe(now, 8192, Duration::from_millis(37), delivery.cap(), None);
            now += Duration::from_millis(20);
        }
        assert!(delivery.cap() > BR_SPEED * BOOST_STEP);
    }

    // A real backlog raises the handoff time above the session's achieved floor,
    // and must still brake the rate even though the floor is learned locally.
    #[test]
    fn queue_growth_above_the_handoff_floor_still_brakes() {
        let start = Instant::now();
        let mut delivery = DesktopDelivery::default();
        let mut now = start;
        for _ in 0..80 {
            delivery.observe(now, 8192, Duration::from_millis(6), delivery.cap(), None);
            now += Duration::from_millis(20);
        }
        let proved = delivery.cap();
        assert!(proved > BR_SPEED);
        for _ in 0..40 {
            delivery.observe(now, 8192, Duration::from_millis(45), delivery.cap(), None);
            now += Duration::from_millis(20);
        }
        assert!(delivery.cap() < proved);
    }

    #[test]
    fn consistent_motion_stops_repeated_braking_until_the_queue_grows() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        qos.enable_desktop_receipts(1);
        qos.start_desktop_budget(1920, 1080, CodecFormat::H265);
        qos.report_encoder_bitrate(4500, BR_SPEED);
        let frame = 100 * 1024;
        let stable = Duration::from_millis(40);
        qos.desktop_receipt(1, 2048, Duration::from_millis(10), None);
        // The first three samples still pay for the uncertainty of a cold path.
        for _ in 0..3 {
            qos.advance_ms(40);
            qos.desktop_receipt(1, frame, stable, None);
        }
        let guarded = qos.live_desktop_quality(BR_BEST);
        assert!(guarded < BR_SPEED);
        for _ in 0..10 {
            qos.advance_ms(40);
            qos.desktop_receipt(1, frame, stable, Some(stable));
        }
        assert_eq!(qos.live_desktop_quality(BR_BEST), guarded);
        for _ in 0..2 {
            qos.advance_ms(48);
            qos.desktop_receipt(1, frame, Duration::from_millis(48), None);
        }
        assert!(qos.live_desktop_quality(BR_BEST) < guarded);
    }

    #[test]
    fn control_pressure_overrides_stable_picture_evidence() {
        let mut qos = tcp_session(true);
        let before = qos.live_desktop_quality(BR_BEST);
        let now = qos.now();
        qos.users.get_mut(&1).unwrap().resource_feedback.observe(now, 60, 10);
        qos.desktop_receipt(1, 2048, Duration::from_millis(10), None);
        let stable = Duration::from_millis(40);
        for _ in 0..2 {
            qos.advance_ms(40);
            qos.desktop_receipt(1, 100 * 1024, stable, Some(stable));
        }
        assert!(qos.live_desktop_quality(BR_BEST) < before);
    }

    #[test]
    fn idle_quality_queries_do_not_change_the_measured_encoder_bitrate() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(7);
        qos.user_image_quality(7, 2000 << 8);
        qos.report_encoder_bitrate(5000, 0.5);
        for _ in 0..20 {
            assert_eq!(qos.ratio(), 4.0);
        }
        qos.enable_desktop_receipts(7);
        assert_eq!(qos.live_desktop_quality(qos.last_ratio * 16.0), BR_SPEED);
    }

    #[test]
    fn a_ten_second_first_reply_is_not_learned_as_healthy() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        qos.new_display("screen".into());
        qos.set_support_changing_quality("screen", true);
        for _ in 0..8 {
            qos.advance_ms(1000);
            qos.user_network_delay(1, 10_000);
            qos.qf_report_encode("screen", Duration::from_millis(1), None);
            assert_eq!(qos.spf(), Duration::ZERO);
            assert!(qos.qf_quality_for_display("screen") <= BR_SPEED);
            assert!(qos.qf_static_quality("screen", BR_SPEED).is_none());
        }
        assert_eq!(qos.ratio(), BR_MIN_HIGH_RESOLUTION);
    }

    #[test]
    fn a_stalled_probe_keeps_braking_below_the_old_low_preset() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        qos.user_network_delay(1, 10);
        let mut previous = BR_BEST;
        for elapsed in [4000, 5000, 6000, 7000] {
            qos.advance_ms(1000);
            qos.user_delay_response_elapsed(1, elapsed);
            let ratio = qos.ratio();
            assert!(ratio < previous);
            assert_eq!(qos.spf(), Duration::ZERO);
            previous = ratio;
        }
        assert_eq!(previous, BR_MIN_HIGH_RESOLUTION);
    }

    #[test]
    fn one_probe_cannot_spend_all_reduction_steps_in_one_tick() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        for _ in 0..20 {
            qos.user_delay_response_elapsed(1, 10_000);
            qos.user_network_delay(1, 10_000);
        }
        assert_eq!(qos.ratio(), BR_SPEED);
    }

    #[test]
    fn weak_viewer_blocks_recovery_until_it_recovers_or_disconnects() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        qos.on_connection_open(2);
        for _ in 0..4 {
            qos.advance_ms(1000);
            qos.user_network_delay(1, 10_000);
        }
        for _ in 0..20 {
            qos.user_network_delay(2, 10);
        }
        assert_eq!(qos.ratio(), BR_MIN_HIGH_RESOLUTION);
        qos.on_connection_close(1);
        assert!(qos.qf_latency_cap().is_none());
        assert!(qos.ratio() >= BR_SPEED);
    }

    #[test]
    fn recovery_is_gradual_and_a_new_stall_cancels_clean_progress() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        for _ in 0..4 {
            qos.advance_ms(1000);
            qos.user_network_delay(1, 10_000);
        }
        for _ in 0..4 {
            qos.user_network_delay(1, 10);
        }
        assert_eq!(qos.ratio(), BR_MIN_HIGH_RESOLUTION);
        qos.advance_ms(1000);
        qos.user_network_delay(1, 10_000);
        for _ in 0..4 {
            qos.user_network_delay(1, 10);
        }
        assert_eq!(qos.ratio(), BR_MIN_HIGH_RESOLUTION);
        qos.user_network_delay(1, 10);
        assert!(qos.ratio() > BR_MIN_HIGH_RESOLUTION);
        assert!(qos.ratio() < BR_SPEED);
        for _ in 0..15 {
            qos.user_network_delay(1, 10);
        }
        assert_eq!(qos.ratio(), BR_BEST);
    }

    #[test]
    fn healthy_wan_and_legacy_mode_keep_their_existing_policy() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        for _ in 0..40 {
            qos.advance_ms(1000);
            qos.user_network_delay(1, 350);
        }
        assert_eq!(qos.ratio(), BR_BEST);
        assert!(qos.qf_latency_cap().is_none());
        let mut legacy = VideoQoS::default();
        legacy.on_connection_open(1);
        legacy.user_network_delay(1, 10_000);
        legacy.user_delay_response_elapsed(1, 10_000);
        assert!(legacy.qf_latency_cap().is_none());
    }
}
