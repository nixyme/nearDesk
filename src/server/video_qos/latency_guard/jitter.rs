use super::*;

const BAD_EXCESS_MS: u32 = 80;
const CLEAN_EXCESS_MS: u32 = 30;
const HISTORY_MASK: u8 = 0b11_1111;
const CONFIRM: u32 = 3;
const URGENT_EXCESS_MS: u32 = 300;
const RECOVERY_FACTOR: f32 = 1.05;
const STEP_INTERVAL: Duration = Duration::from_secs(2);
const CLEAN_RECOVERY_TIME: Duration = Duration::from_secs(15);
const STALE_AFTER: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Default)]
pub(super) struct Guard {
    history: u8,
    limit: Option<f32>,
    clean: u8,
    clean_since: Option<Instant>,
    observed_at: Option<Instant>,
    changed_at: Option<Instant>,
}

impl Guard {
    // A receipt-paced desktop has stronger evidence than delay probes alone.
    // Only follow a step earned at the cap, never free a second step with it.
    pub(super) fn proven_delivery(&mut self, now: Instant, applied: f32, next: f32) {
        let Some(limit) = self.limit else { return };
        if applied < limit || next <= limit || self.clean < VALVE_GOOD_RECOVERY as u8
            || self.changed_at.is_some_and(|at| now.saturating_duration_since(at) < super::RECOVERY_WINDOW)
        {
            return;
        }
        let raised = next.min(limit * super::RECOVERY_STEP);
        self.limit = (raised < BR_BEST).then_some(raised);
        self.changed_at = self.limit.map(|_| now);
        self.clean = 0;
        self.clean_since = None;
        self.history = 0;
    }

    pub(super) fn observe(&mut self, now: Instant, delay: u32, excess: u32) {
        if self
            .observed_at
            .is_some_and(|at| now.saturating_duration_since(at) > STALE_AFTER)
        {
            self.history = 0;
            self.clean = 0;
            self.clean_since = None;
        }
        self.observed_at = Some(now);
        // Seconds of delay have their own stronger protection in the parent guard.
        if delay >= SEVERE_REPLY_MS {
            self.history = 0;
            self.clean = 0;
            self.clean_since = None;
            return;
        }
        let bad = excess >= BAD_EXCESS_MS;
        self.history = ((self.history << 1) | u8::from(bad)) & HISTORY_MASK;
        self.clean = if excess < CLEAN_EXCESS_MS {
            self.clean_since.get_or_insert(now);
            self.clean.saturating_add(1)
        } else {
            self.clean_since = None;
            0
        };
        if excess >= URGENT_EXCESS_MS || (bad && self.history.count_ones() >= CONFIRM) {
            if self
                .changed_at
                .is_none_or(|at| now.saturating_duration_since(at) >= STEP_INTERVAL)
            {
                let factor = if excess >= URGENT_EXCESS_MS { 0.5 } else { 0.75 };
                self.limit = Some((self.limit.unwrap_or(BR_BEST) * factor).max(BR_MIN_HIGH_RESOLUTION));
                self.changed_at = Some(now);
                self.history = 0;
                self.clean = 0;
                self.clean_since = None;
            }
        } else if self.clean >= VALVE_GOOD_RECOVERY as u8
            && self
                .clean_since
                .is_some_and(|at| now.saturating_duration_since(at) >= CLEAN_RECOVERY_TIME)
            && self
                .changed_at
                .is_none_or(|at| now.saturating_duration_since(at) >= STEP_INTERVAL)
        {
            // A few clean replies only show that the last backlog drained. Wait for
            // sustained stability before probing upward into the same bottleneck.
            self.limit = self.limit.and_then(|limit| {
                let next = limit * RECOVERY_FACTOR;
                (next < BR_BEST).then_some(next)
            });
            self.clean = 0;
            self.clean_since = None;
            self.history = 0;
            self.changed_at = self.limit.map(|_| now);
        }
    }

    pub(super) fn cap(&self) -> Option<f32> {
        self.limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(qos: &mut VideoQoS, id: i32, delay: u32) {
        qos.advance_ms(1000);
        qos.user_network_delay(id, delay);
        assert_eq!(qos.spf(), Duration::ZERO);
    }

    #[test]
    fn repeated_subsecond_swings_reduce_quality_without_capping_frames() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        for delay in [19, 230, 19, 310, 19] {
            sample(&mut qos, 1, delay);
        }
        assert_eq!(qos.ratio(), BR_BEST);
        sample(&mut qos, 1, 280);
        assert_eq!(qos.ratio(), BR_BEST * 0.75);
        for delay in [19, 230, 19, 310, 19, 280] {
            sample(&mut qos, 1, delay);
        }
        assert_eq!(qos.ratio(), BR_BEST * 0.75 * 0.75);
    }

    #[test]
    fn isolated_spikes_and_stable_wan_do_not_lower_quality() {
        for samples in [vec![350; 60], [19, 250, 19, 19, 19, 19, 19, 19].repeat(10)] {
            let mut qos = VideoQoS::quality_first();
            qos.on_connection_open(1);
            for delay in samples {
                sample(&mut qos, 1, delay);
            }
            assert_eq!(qos.ratio(), BR_BEST);
        }
    }

    #[test]
    fn recovery_needs_clean_feedback_from_the_affected_viewer() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        qos.on_connection_open(2);
        for delay in [19, 200, 19, 200, 19, 200] {
            sample(&mut qos, 1, delay);
        }
        for _ in 0..10 {
            sample(&mut qos, 2, 19);
        }
        assert_eq!(qos.ratio(), BR_BEST * 0.75);
        for _ in 0..15 {
            sample(&mut qos, 1, 19);
        }
        assert_eq!(qos.ratio(), BR_BEST * 0.75);
        sample(&mut qos, 1, 19);
        assert_eq!(qos.ratio(), BR_BEST * 0.75 * RECOVERY_FACTOR);
    }

    #[test]
    fn disconnected_slow_viewer_releases_its_cap() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        qos.on_connection_open(2);
        for delay in [19, 200, 19, 200, 19, 200] {
            sample(&mut qos, 1, delay);
        }
        qos.on_connection_close(1);
        assert_eq!(qos.ratio(), BR_BEST);
    }

    #[test]
    fn moderate_excess_cannot_masquerade_as_clean_recovery() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        for delay in [19, 200, 19, 200, 19, 200] {
            sample(&mut qos, 1, delay);
        }
        for _ in 0..8 {
            sample(&mut qos, 1, 69);
        }
        assert_eq!(qos.ratio(), BR_BEST * 0.75);
    }

    #[test]
    fn stale_spikes_and_burst_feedback_do_not_spend_extra_steps() {
        let now = Instant::now();
        let mut guard = Guard::default();
        guard.observe(now, 200, 181);
        guard.observe(now, 200, 181);
        guard.observe(now + STALE_AFTER + Duration::from_secs(1), 200, 181);
        assert!(guard.cap().is_none());
        for _ in 0..100 {
            guard.observe(now + STALE_AFTER + Duration::from_secs(2), 200, 181);
        }
        assert_eq!(guard.cap(), Some(BR_BEST * 0.75));
    }

    #[test]
    fn jitter_guard_blocks_enhancement_and_static_refinement() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        qos.new_display("screen".into());
        qos.set_support_changing_quality("screen", true);
        for delay in [19, 200, 19, 200, 19, 200] {
            sample(&mut qos, 1, delay);
        }
        qos.qf_report_encode("screen", Duration::from_millis(1), None);
        assert!(qos.qf_quality_for_display("screen") <= BR_BEST * 0.75);
        assert!(qos.qf_static_quality("screen", BR_SPEED).is_none());
    }

    #[test]
    fn nine_hundred_ms_queue_brakes_on_first_feedback_without_a_frame_cap() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        sample(&mut qos, 1, 20);
        sample(&mut qos, 1, 900);
        assert_eq!(qos.ratio(), BR_BEST * 0.5);
        for _ in 0..16 {
            sample(&mut qos, 1, 20);
        }
        assert_eq!(qos.ratio(), BR_BEST * 0.5 * RECOVERY_FACTOR);
        sample(&mut qos, 1, 900);
        // A response burst cannot spend another reduction within the cooldown.
        sample(&mut qos, 1, 900);
        assert!(qos.ratio() < BR_BEST * 0.5);
    }

    #[test]
    fn clean_recovery_probes_capacity_in_small_steps_and_eventually_releases_cap() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        sample(&mut qos, 1, 20);
        sample(&mut qos, 1, 900);
        let mut previous = qos.ratio();
        for _ in 0..300 {
            sample(&mut qos, 1, 20);
            let current = qos.ratio();
            assert!(current >= previous);
            assert!(current <= previous * RECOVERY_FACTOR + 0.0001);
            previous = current;
        }
        assert_eq!(qos.ratio(), BR_BEST);
    }

    #[test]
    fn constrained_link_drains_backlog_without_repeated_large_recovery_bursts() {
        let mut qos = VideoQoS::quality_first();
        qos.on_connection_open(1);
        sample(&mut qos, 1, 20);
        // Fluid queue model: requested bitrate / link capacity determines queue
        // growth. This checks controller stability, not measured device latency.
        let mut queue_ms = 0.0_f32;
        let mut late_queues = Vec::new();
        for second in 0..180 {
            let capacity = if second < 60 { 0.65 } else { 0.4 } * BR_BEST;
            queue_ms = (queue_ms + 1000.0 * (qos.ratio() / capacity - 1.0)).max(0.0);
            sample(&mut qos, 1, 20 + queue_ms as u32);
            if second > 75 {
                late_queues.push(queue_ms as u32);
            }
        }
        late_queues.sort_unstable();
        assert!(late_queues[late_queues.len() * 95 / 100] < 200, "{late_queues:?}");
        assert!(late_queues.last().copied().unwrap() < 400, "{late_queues:?}");
    }

    #[test]
    fn recovery_requires_sustained_clean_time_not_just_five_replies() {
        let now = Instant::now();
        let mut guard = Guard::default();
        guard.observe(now, 900, 880);
        let reduced = guard.cap();
        for second in 1..=15 {
            guard.observe(now + Duration::from_secs(second), 20, 0);
            assert_eq!(guard.cap(), reduced, "premature recovery at {second}s");
        }
        guard.observe(now + Duration::from_secs(16), 20, 0);
        assert_eq!(guard.cap(), reduced.map(|v| v * RECOVERY_FACTOR));
    }

    #[test]
    fn moderate_queue_growth_restarts_the_clean_recovery_interval() {
        let now = Instant::now();
        let mut guard = Guard::default();
        guard.observe(now, 900, 880);
        let reduced = guard.cap();
        for second in 1..=14 {
            guard.observe(now + Duration::from_secs(second), 20, 0);
        }
        guard.observe(now + Duration::from_secs(15), 70, 50);
        for second in 16..=30 {
            guard.observe(now + Duration::from_secs(second), 20, 0);
            assert_eq!(guard.cap(), reduced);
        }
        guard.observe(now + Duration::from_secs(31), 20, 0);
        assert_eq!(guard.cap(), reduced.map(|v| v * RECOVERY_FACTOR));
    }

    #[test]
    fn missing_or_burst_feedback_cannot_prove_sustained_recovery() {
        let now = Instant::now();
        let mut guard = Guard::default();
        guard.observe(now, 900, 880);
        let reduced = guard.cap();
        for _ in 0..100 {
            guard.observe(now + Duration::from_secs(1), 20, 0);
        }
        assert_eq!(guard.cap(), reduced);
        for second in 20..=34 {
            guard.observe(now + Duration::from_secs(second), 20, 0);
            assert_eq!(guard.cap(), reduced);
        }
        guard.observe(now + Duration::from_secs(35), 20, 0);
        assert_eq!(guard.cap(), reduced.map(|v| v * RECOVERY_FACTOR));
    }

    #[test]
    fn sustained_motion_on_a_constrained_link_keeps_recovery_spikes_infrequent() {
        let mut outcomes = Vec::new();
        for capacity_fraction in [0.25, 0.4, 0.65] {
            let mut qos = VideoQoS::quality_first();
            qos.on_connection_open(1);
            sample(&mut qos, 1, 20);
            let capacity = BR_BEST * capacity_fraction;
            let mut queue_ms = 0.0_f32;
            let mut delayed_seconds = 0;
            let mut total_ratio = 0.0_f32;
            // Continuous motion, fixed link capacity: no desktop idle interval can
            // drain the queue for us. This is a controller model, not a WAN test.
            for second in 0..660 {
                queue_ms = (queue_ms + 1000.0 * (qos.ratio() / capacity - 1.0)).max(0.0);
                sample(&mut qos, 1, 20 + queue_ms as u32);
                if second >= 60 {
                    delayed_seconds += usize::from(queue_ms > 80.0);
                    total_ratio += qos.ratio();
                }
            }
            println!(
                "motion model capacity={capacity_fraction} delayed_seconds={delayed_seconds}/600 mean_budget_fraction={:.3}",
                total_ratio / (600.0 * capacity)
            );
            outcomes.push((capacity_fraction, delayed_seconds, total_ratio / (600.0 * capacity)));
        }
        for (capacity, delayed_seconds, mean_budget) in outcomes {
            assert!(delayed_seconds <= 50, "capacity={capacity}: {delayed_seconds}");
            assert!(mean_budget > 0.7, "capacity={capacity}: {mean_budget}");
        }
    }
}
