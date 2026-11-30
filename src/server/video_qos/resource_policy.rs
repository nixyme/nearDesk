use super::*;

impl VideoQoS {
    fn resource_feedback_at(&self) -> Option<Instant> {
        if self.users.is_empty() {
            return None;
        }
        let now = self.now();
        self.users.values().try_fold(now, |earliest, user| {
            user.resource_feedback
                .ready_at(now)
                .map(|at| earliest.min(at))
        })
    }

    pub fn qf_report_encode(&mut self, name: &str, work: Duration, period: Option<Duration>) {
        if !self.quality_first {
            return;
        }
        let now = self.now();
        if let Some(display) = self.displays.get_mut(name) {
            display.resource_budget.observe(now, work, period);
        }
    }

    pub fn qf_quality_for_display(&mut self, name: &str) -> f32 {
        let base = self.ratio();
        if !self.quality_first {
            return base;
        }
        let now = self.now();
        let feedback = self.resource_feedback_at();
        let blocked = self.valve_steps > 0 || self.qf_latency_cap().is_some();
        let input = self.input_active();
        let gain = self.displays.get_mut(name).map_or(0.0, |d| {
            d.resource_budget
                .boost(now, feedback, blocked || !d.support_changing_quality, input)
        });
        base + (scrap::performance::STATIC_QUALITY - base).max(0.0) * gain
    }

    pub fn qf_static_quality(&mut self, name: &str, quality: f32) -> Option<f32> {
        if !self.quality_first {
            return Some(scrap::performance::STATIC_QUALITY.max(quality));
        }
        if self.valve_steps > 0 || self.qf_latency_cap().is_some() || self.input_active() {
            return None;
        }
        if !self.displays.get(name)?.support_changing_quality {
            return None;
        }
        // A still picture has the link to itself: repair it at least to the static
        // quality floor immediately, then let the resource budget carry the repair the
        // rest of the way toward the probe ceiling as clean feedback and spare encode
        // time arrive. The valve and the latency cap above still refuse a repair on a
        // congested path, and the delivery receipts brake the next real picture if this
        // burst queued. Before the first encoder report the ceiling stays at the floor,
        // so a cold start cannot ask for an unmeasured rate.
        let base = self.ratio();
        let desired_floor = base
            .max(scrap::performance::STATIC_QUALITY)
            .max(quality);
        // The still-picture repair may spend what a moving picture has already
        // proven: the QoS rate (probe included) is what the path carried with real
        // frames. A theoretical probe ceiling would let a still screen claim
        // capacity that motion has not tested, trading the frame floor for pixels.
        let desired_ceiling = if self.bitrate_store > 0 {
            base
        } else {
            scrap::performance::STATIC_QUALITY
        };
        // A refresh frame only helps when the viewer receives it soon. On a path that
        // just delivered less than the target, a frame encoded for the static floor
        // sits in the queue and the picture stays soft for seconds — the measured
        // "slow to sharpen after stopping" complaint. Cap the repair at what motion
        // actually delivered, never below the motion rate itself.
        let capacity = self.delivered_ratio();
        let bound = |ratio: f32| capacity.map_or(ratio, |cap| ratio.min(cap.max(base)));
        let floor = bound(desired_floor);
        let ceiling = bound(desired_ceiling);
        // An explicit lower or custom image quality is the user's ceiling. The upward
        // probe already refuses it; the still-picture repair must not climb past the
        // chosen rate either, or choosing Low to save bandwidth would still spend the
        // full probe ceiling. The static floor itself still applies.
        let ceiling = match self.explicit_quality() {
            Some(quality) if quality != scrap::codec::Quality::Best => {
                ceiling.min(quality.ratio().max(floor))
            }
            _ => ceiling,
        }
        .max(floor);
        let now = self.now();
        // Every viewer must have confirmed clean delivery before the shared encoder is
        // repaired above the floor; an unmeasured or congested viewer is not a reason to
        // spend extra rate that may queue on its path.
        let feedback = self.resource_feedback_at()?;
        let gain = self
            .displays
            .get_mut(name)?
            .resource_budget
            .refinement(now, feedback)
            .unwrap_or(0.0);
        Some((floor + (ceiling - floor).max(0.0) * gain).min(ceiling))
    }

    pub fn qf_compression_speed(
        &self,
        name: &str,
        current: i32,
        next: i32,
        load: f32,
        work_ms: f32,
    ) -> i32 {
        if !self.quality_first {
            return next;
        }
        if self.input_active() {
            return next.max(7);
        }
        if work_ms > 8.0 || load > 0.75 {
            return next.max(7);
        }
        let now = self.now();
        let pressure = self
            .users
            .values()
            .any(|u| u.resource_feedback.pressured(now));
        let spare_compute = self
            .displays
            .get(name)
            .is_some_and(|d| d.resource_budget.compression_headroom(now));
        if pressure && spare_compute && load < 0.25 && work_ms < 4.0 {
            // libvpx's advertised speed ordering is not monotonic on every
            // build/content mix; the local benchmark showed speed 5 can emit
            // more bytes and take longer than speed 6. Keep the verified
            // realtime range at 6..=8 and let future probes earn a lower floor.
            (current - 1).max(6)
        } else {
            next.max(6)
        }
    }
}

#[cfg(test)]
#[path = "resource_policy_tests.rs"]
mod tests;
