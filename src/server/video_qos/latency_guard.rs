use super::*;

mod jitter;

const SEVERE_REPLY_MS: u32 = 2000;
const SEVERE_STALL_MS: u128 = 4000;
const STEP_INTERVAL: Duration = Duration::from_secs(1);
const MAX_STEPS: u8 = 4;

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
