use super::*;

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
    limit: f32,
    congestion_floor: f32,
    last_picture: Option<Instant>,
    clean_since: Option<Instant>,
    clean_samples: u32,
    last_brake: Option<Instant>,
    /// Minimum send-to-decoder-handoff time, the receiver-side baseline.
    handoff: Option<RttCalculator>,
}

impl Default for DesktopDelivery {
    fn default() -> Self {
        Self {
            limit: BR_SPEED,
            congestion_floor: BR_MIN_HIGH_RESOLUTION,
            last_picture: None,
            clean_since: None,
            clean_samples: 0,
            last_brake: None,
            handoff: Some(RttCalculator::default()),
        }
    }
}

impl DesktopDelivery {
    fn idle(&self, now: Instant) -> bool {
        self.last_picture.is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(2))
    }

    fn cap(&self) -> f32 {
        self.limit
    }

    fn reset_clean(&mut self) {
        self.clean_since = None;
        self.clean_samples = 0;
    }

    fn brake(&mut self, now: Instant, applied: f32, stalled: bool) {
        self.reset_clean();
        // A pending probe, its reply and a burst of late pictures can all
        // describe the same queue. Charge it at most once per interval.
        let interval = if self.handoff.is_some() { Duration::from_millis(250) } else { STEP_INTERVAL };
        if self.last_brake.is_some_and(|last| now.saturating_duration_since(last) < interval) {
            return;
        }
        // Don't spend the extra headroom of an ultrawide desktop on one
        // spike. Only repeated congestion can push below the normal floor.
        let repeated = stalled && self.last_brake
            .is_some_and(|last| now.saturating_duration_since(last) < RECOVERY_WINDOW);
        let floor = if repeated { self.congestion_floor } else { BR_MIN_HIGH_RESOLUTION };
        self.limit = (self.limit.min(applied) * VALVE_FACTOR).max(floor.min(self.limit));
        self.last_brake = Some(now);
    }

    fn clean(&mut self, now: Instant, applied: f32) {
        let recovering = self.last_brake.is_some();
        let window = if recovering { RECOVERY_WINDOW } else { STEP_INTERVAL };
        let samples = if self.handoff.is_some() {
            CLEAN_RECEIPTS
        } else if recovering {
            VALVE_GOOD_RECOVERY as u32
        } else {
            2
        };
        self.clean_samples = self.clean_samples.saturating_add(1);
        let since = *self.clean_since.get_or_insert(now);
        if self.clean_samples >= samples && now.saturating_duration_since(since) >= window {
            let factor = if recovering { RECOVERY_STEP } else { BOOST_STEP };
            let next = (applied.min(self.limit) * factor).min(BR_MAX);
            self.limit = self.limit.max(next);
            self.reset_clean();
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
            self.brake(now, applied, true);
        } else if excess >= BOOST_CLEAN_EXCESS_MS || self.idle(now) {
            self.reset_clean();
        } else if self.handoff.is_none() {
            self.clean(now, applied);
        }
    }

    fn observe(&mut self, now: Instant, bytes: usize, elapsed: Duration, applied: f32) {
        let ms = elapsed.as_millis().min(u32::MAX as u128) as u32;
        if ms >= DESKTOP_STALL_MS {
            self.brake(now, applied, true);
            return;
        }
        if bytes < 1024 {
            return;
        }
        if self.idle(now) {
            self.reset_clean();
        }
        self.last_picture = Some(now);
        let Some(handoff) = self.handoff.as_mut() else { return };
        handoff.update(ms);
        match ms.saturating_sub(handoff.get_rtt().unwrap_or(ms)) {
            0..=5 => self.clean(now, applied),
            // Let occasional jitter spend recent progress. Sustained jitter
            // empties the evidence and restarts the clean interval.
            6..=19 => {
                self.clean_samples = self.clean_samples.min(CLEAN_RECEIPTS).saturating_sub(2);
                if self.clean_samples == 0 {
                    self.reset_clean();
                }
            }
            excess => self.brake(now, applied, excess >= DELAY_THRESHOLD_150MS),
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
            if delivery.last_brake.is_some_and(|at| now.saturating_duration_since(at) < RECOVERY_WINDOW) {
                self.resource_feedback.stalled();
            }
        }
        let before = self.latency_guard.cap();
        self.latency_guard.observe(now, delay, excess);
        if self.latency_guard.cap().is_some() {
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

    pub fn start_desktop_budget(&mut self, base_kbps: u32) -> bool {
        let startup = STARTUP_KBPS / base_kbps.max(1) as f32;
        let initial = startup.clamp(BR_MIN_HIGH_RESOLUTION, BR_SPEED);
        // At 7680x2160 the normal minimum consumes an entire startup budget.
        // Keep one real rate cut available, even on a very wide display.
        let floor = (startup * VALVE_FACTOR).min(BR_MIN_HIGH_RESOLUTION);
        let mut active = false;
        for delivery in self.users.values_mut().filter_map(|u| u.desktop_delivery.as_mut()) {
            active = true;
            delivery.congestion_floor = floor;
            delivery.limit = delivery.limit.max(floor);
            if delivery.last_picture.is_none() && delivery.last_brake.is_none() && delivery.limit == BR_SPEED {
                delivery.limit = delivery.limit.min(initial);
            }
        }
        active
    }

    pub fn desktop_backlog(&mut self, id: i32) {
        let now = self.now();
        if let Some(user) = self.users.get_mut(&id) {
            if let Some(delivery) = user.desktop_delivery.as_mut() {
                delivery.brake(now, self.last_ratio, true);
                user.resource_feedback.stalled();
            }
        }
    }

    pub fn desktop_receipt(&mut self, id: i32, bytes: usize, elapsed: Duration) {
        let now = self.now();
        let Some(user) = self.users.get_mut(&id) else { return; };
        if let Some(delivery) = user.desktop_delivery.as_mut() {
            let before = delivery.last_brake;
            delivery.observe(now, bytes, elapsed, self.last_ratio);
            if delivery.last_brake != before {
                user.resource_feedback.stalled();
            }
        }
    }

    pub fn live_desktop_quality(&self, requested: f32) -> f32 {
        self.users.values().filter_map(|user| user.desktop_delivery.as_ref())
            .fold(requested, |quality, delivery| quality.min(delivery.cap()))
    }

    pub(super) fn qf_guard_stall(&mut self, id: i32, elapsed: u128) {
        if elapsed >= u128::from(DESKTOP_STALL_MS) {
            self.desktop_backlog(id);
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
        assert!(qos.start_desktop_budget(scrap::codec::base_bitrate_hw(3840, 2160)));
        let start = qos.live_desktop_quality(BR_BEST);
        assert!((start * 38_000.0 - STARTUP_KBPS).abs() < 1.0);
        qos.report_encoder_bitrate(8_570, start);
        qos
    }

    #[test]
    fn ultrawide_stalls_can_reduce_motion_below_the_normal_floor_then_recover() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        qos.enable_desktop_receipts(1);
        let wide = scrap::codec::base_bitrate_hw(7680, 2160);
        assert!(qos.start_desktop_budget(wide));
        let startup = qos.live_desktop_quality(BR_BEST);
        qos.report_encoder_bitrate(8571, startup);
        for ms in [25, 55, 60, 55] {
            qos.advance_ms(300);
            qos.desktop_receipt(1, 32768, Duration::from_millis(ms));
        }
        assert_eq!(qos.live_desktop_quality(BR_BEST), BR_MIN_HIGH_RESOLUTION);
        qos.advance_ms(6000);
        for ms in [489, 348] {
            qos.desktop_receipt(1, 32768, Duration::from_millis(ms));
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
            qos.desktop_receipt(1, 8192, Duration::from_millis(25));
        }
        let recovered = qos.live_desktop_quality(BR_BEST);
        assert!(recovered > braked && recovered < BR_MIN_HIGH_RESOLUTION);
        // Switching back to a single 4K screen must restore its own quality floor.
        qos.start_desktop_budget(scrap::codec::base_bitrate_hw(3840, 2160));
        assert_eq!(qos.live_desktop_quality(BR_BEST), BR_MIN_HIGH_RESOLUTION);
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
        qos.desktop_receipt(1, 65536, Duration::from_millis(1142));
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
            qos.desktop_receipt(1, 8192, Duration::from_millis(26));
        }
        assert_eq!(qos.live_desktop_quality(BR_BEST), braked * 1.10);
        qos.on_connection_close(1);
        assert!(!qos.start_desktop_budget(38_000));
        assert_eq!(qos.live_desktop_quality(BR_BEST), BR_BEST);
    }

    #[test]
    fn periodic_small_jitter_allows_progress_but_a_persistent_queue_does_not() {
        let mut qos = tcp_session(true);
        let initial = qos.live_desktop_quality(BR_BEST);
        for frame in 0..120 {
            qos.advance_ms(20);
            let ms = if frame % 6 == 5 { 34 } else { 26 };
            qos.desktop_receipt(1, 8192, Duration::from_millis(ms));
        }
        let proved = qos.live_desktop_quality(BR_BEST);
        assert!(proved > initial);
        for frame in 0..120 {
            qos.advance_ms(20);
            let ms = if frame % 3 == 0 { 26 } else { 34 };
            qos.desktop_receipt(1, 8192, Duration::from_millis(ms));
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
            delivery.observe(now, 40, Duration::from_millis(24), 8.0);
            now += Duration::from_millis(20);
        }
        assert_eq!(delivery.cap(), BR_SPEED);
        for _ in 0..180 {
            delivery.observe(now, 8192, Duration::from_millis(26), BR_SPEED);
            now += Duration::from_millis(20);
        }
        assert_eq!(delivery.cap(), BR_SPEED * BOOST_STEP);
        for _ in 0..80 {
            let applied = delivery.cap();
            delivery.observe(now, 8192, Duration::from_millis(25), applied);
            now += Duration::from_millis(20);
        }
        assert!(delivery.cap() > BR_SPEED * BOOST_STEP);
        let proved = delivery.cap();
        let idle = now + Duration::from_secs(3);
        assert_eq!(delivery.cap(), proved, "an idle gap keeps the proved rate");
        delivery.observe(idle, 8192, Duration::from_millis(68), BR_SPEED);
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
            delivery.observe(now, 8192, Duration::from_millis(37), delivery.cap());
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
            delivery.observe(now, 8192, Duration::from_millis(6), delivery.cap());
            now += Duration::from_millis(20);
        }
        let proved = delivery.cap();
        assert!(proved > BR_SPEED);
        for _ in 0..40 {
            delivery.observe(now, 8192, Duration::from_millis(45), delivery.cap());
            now += Duration::from_millis(20);
        }
        assert!(delivery.cap() < proved);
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
