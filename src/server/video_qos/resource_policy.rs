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
        let blocked = self.guarded_desktop();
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
        if self.input_active() {
            return None;
        }
        if !self.displays.get(name)?.support_changing_quality {
            return None;
        }
        let feedback = self.resource_feedback_at()?;
        if self.guarded_desktop() {
            // A historical motion limit can persist for minutes. Three fresh
            // clean replies confirm that the queue drained. Spend each new
            // confirmation at most once, without raising the motion budget.
            let now = self.now();
            if self.users.values().any(|u| u.desktop_delivery.is_none())
                || !self.displays.get_mut(name)?.resource_budget.admit_repair(now, feedback)
            {
                return None;
            }
            return Some(scrap::performance::STATIC_QUALITY);
        }
        Some(self.ratio().max(quality).max(scrap::performance::STATIC_QUALITY))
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
