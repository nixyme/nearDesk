use std::time::{Duration, Instant};

const LOCAL_FRESH: Duration = Duration::from_secs(4);
const PROBE_INTERVAL: Duration = Duration::from_secs(1);
const RETRY_INTERVAL: Duration = Duration::from_secs(5);
const MAX_STEPS: u8 = 10;

#[derive(Debug, Clone, Default)]
pub(super) struct Feedback {
    at: Option<Instant>,
    fresh_for: Duration,
    clean: u8,
    pressure: bool,
}

impl Feedback {
    pub(super) fn observe(&mut self, now: Instant, excess_ms: u32, baseline_ms: u32) {
        if self
            .at
            .is_none_or(|at| now.saturating_duration_since(at) > self.fresh_for)
        {
            self.clean = 0;
        }
        self.at = Some(now);
        // Stable WAN latency is not queue growth. Allow its next probe to return.
        self.fresh_for = Duration::from_millis(3000 + 2 * u64::from(baseline_ms));
        self.pressure = excess_ms >= 40;
        self.clean = if excess_ms < 20 {
            self.clean.saturating_add(1).min(3)
        } else {
            0
        };
    }

    pub(super) fn stalled(&mut self) {
        self.clean = 0;
        self.pressure = true;
    }

    pub(super) fn ready_at(&self, now: Instant) -> Option<Instant> {
        self.at.filter(|at| {
            self.clean >= 3
                && !self.pressure
                && now.saturating_duration_since(*at) <= self.fresh_for
        })
    }

    pub(super) fn pressured(&self, now: Instant) -> bool {
        self.pressure
            && self
                .at
                .is_some_and(|at| now.saturating_duration_since(at) <= self.fresh_for)
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct Budget {
    cost_ms: f32,
    load: f32,
    samples: u8,
    measured_at: Option<Instant>,
    steps: u8,
    raised_at: Option<Instant>,
    refined_at: Option<Instant>,
    retry_at: Option<Instant>,
}

impl Budget {
    pub(super) fn observe(&mut self, now: Instant, work: Duration, period: Option<Duration>) {
        let ms = work.as_secs_f32() * 1000.0;
        // An observed slow cadence may be network backpressure. It must not
        // grant a similarly long encode budget and harm input response.
        let budget = period
            .map(|p| p.as_secs_f32() * 1000.0)
            .unwrap_or(12.0)
            .clamp(0.1, 12.0);
        if self
            .measured_at
            .is_none_or(|at| now.saturating_duration_since(at) > LOCAL_FRESH)
        {
            self.samples = 0;
        }
        if self.samples == 0 {
            self.cost_ms = ms;
            self.load = ms / budget;
        } else {
            self.cost_ms = self.cost_ms * 0.8 + ms * 0.2;
            self.load = self.load * 0.8 + ms / budget * 0.2;
        }
        self.samples = self.samples.saturating_add(1).min(8);
        self.measured_at = Some(now);
        if ms > 8.0 || ms / budget > 0.85 {
            self.withdraw(now);
            self.retry_at = Some(now + RETRY_INTERVAL);
        }
    }

    fn withdraw(&mut self, now: Instant) {
        if self.steps > 0 {
            self.retry_at = Some(now + RETRY_INTERVAL);
        }
        self.steps = 0;
        self.raised_at = None;
    }

    fn can_refine(&self, now: Instant) -> bool {
        // Idle displays can probe again through their ordinary watchdog frame.
        self.samples > 0
            && self.cost_ms <= 8.0
            && self.load <= 0.75
            && self.retry_at.is_none_or(|at| now >= at)
            && self
                .measured_at
                .is_some_and(|at| now.saturating_duration_since(at) <= LOCAL_FRESH)
    }

    fn probe(&mut self, now: Instant, feedback: Instant, pause: bool, samples: u8) {
        let can_probe = !pause
            && self.samples >= samples
            && self.load < 0.55
            && self.cost_ms < 6.0
            && self.raised_at.is_none_or(|at| {
                now.saturating_duration_since(at) >= PROBE_INTERVAL && feedback > at
            });
        if can_probe && self.steps < MAX_STEPS {
            self.steps += 1;
            self.raised_at = Some(now);
        }
    }

    pub(super) fn boost(
        &mut self,
        now: Instant,
        fresh_feedback: Option<Instant>,
        blocked: bool,
        pause: bool,
    ) -> f32 {
        if blocked || fresh_feedback.is_none() || !self.can_refine(now) {
            self.withdraw(now);
            return 0.0;
        }
        if let Some(reply) = fresh_feedback {
            self.probe(now, reply, pause, 8);
        }
        f32::from(self.steps) / f32::from(MAX_STEPS)
    }

    pub(super) fn admit_repair(&mut self, now: Instant, feedback: Instant) -> bool {
        if self.refined_at.is_some_and(|at| feedback <= at) {
            return false;
        }
        self.refined_at = Some(now);
        true
    }

    pub(super) fn refinement(&mut self, now: Instant, feedback: Instant) -> Option<f32> {
        if !self.can_refine(now) || !self.admit_repair(now, feedback) {
            return None;
        }
        // Active frames and required buffered output never use this gate.
        // Optional encodes need new delivery feedback before adding more work.
        self.probe(now, feedback, false, 1);
        // A still picture can spend the spare encode time on detail. Keep the
        // motion budget at its proven level when the next real frame arrives.
        let steps = if self.compression_headroom(now) {
            (self.steps * 2).min(MAX_STEPS)
        } else {
            self.steps
        };
        Some(f32::from(steps) / f32::from(MAX_STEPS))
    }

    pub(super) fn compression_headroom(&self, now: Instant) -> bool {
        self.can_refine(now) && self.samples >= 8 && self.cost_ms < 4.0 && self.load < 0.25
    }
}

#[cfg(test)]
#[path = "resources_tests.rs"]
mod tests;
