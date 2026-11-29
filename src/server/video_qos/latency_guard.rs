use super::*;

mod jitter;

const SEVERE_REPLY_MS: u32 = 2000;
const SEVERE_STALL_MS: u128 = 4000;
const STEP_INTERVAL: Duration = Duration::from_secs(1);
const MAX_STEPS: u8 = 4;

// Ordered desktop pictures stay on the wire until the decoder receives them.
// Only timely receipts for actual picture data demonstrate headroom for a higher rate.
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
    last_picture: Option<Instant>,
    clean_since: Option<Instant>,
    clean_pictures: u32,
    last_brake: Option<Instant>,
    /// Minimum send-to-decoder-handoff time, the receiver-side baseline.
    handoff: RttCalculator,
}

impl Default for DesktopDelivery {
    fn default() -> Self {
        Self {
            limit: BR_SPEED,
            last_picture: None,
            clean_since: None,
            clean_pictures: 0,
            last_brake: None,
            handoff: Default::default(),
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

    fn observe(&mut self, now: Instant, bytes: usize, elapsed: Duration, applied: f32) {
        if bytes < 1024 {
            return;
        }
        if self.idle(now) {
            // A gap ends the current evidence episode. Steps must not be earned from
            // samples on both sides of it, but the rate the path proved is kept.
            self.clean_since = None;
            self.clean_pictures = 0;
        }
        self.last_picture = Some(now);
        let handoff_ms = elapsed.as_millis().min(u32::MAX as u128) as u32;
        self.handoff.update(handoff_ms);
        let baseline = self.handoff.get_rtt().unwrap_or(handoff_ms);
        let extra = Duration::from_millis(handoff_ms.saturating_sub(baseline) as u64);
        if extra <= Duration::from_millis(5) {
            self.clean_pictures = self.clean_pictures.saturating_add(1);
            let since = *self.clean_since.get_or_insert(now);
            if self.clean_pictures >= 8 && now.saturating_duration_since(since) >= Duration::from_secs(1) {
                // A lower motion or multi-viewer cap may be the rate that actually succeeded.
                self.limit = self.limit.max((applied.min(self.limit) * BOOST_STEP).min(BR_MAX));
                self.clean_pictures = 0;
                self.clean_since = None;
            }
        } else {
            self.clean_since = None;
            self.clean_pictures = 0;
            if extra >= Duration::from_millis(20) && self.last_brake.is_none_or(|last|
                now.saturating_duration_since(last) >= Duration::from_millis(250)) {
                self.limit = (self.limit.min(applied) * VALVE_FACTOR).max(BR_MIN_HIGH_RESOLUTION);
                self.last_brake = Some(now);
            }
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
    pub(super) fn guard_severe_delay(&mut self, now: Instant, delay: u32, excess: u32) {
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

    pub fn desktop_receipt(&mut self, id: i32, bytes: usize, elapsed: Duration) {
        let now = self.now();
        let Some(user) = self.users.get_mut(&id) else { return; };
        if let Some(delivery) = user.desktop_delivery.as_mut() {
            delivery.observe(now, bytes, elapsed, self.last_ratio);
        }
    }

    pub fn live_desktop_quality(&self, requested: f32) -> f32 {
        self.users.values().filter_map(|user| user.desktop_delivery.as_ref())
            .fold(requested, |quality, delivery| quality.min(delivery.cap()))
    }

    pub(super) fn qf_guard_stall(&mut self, id: i32, elapsed: u128) {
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
