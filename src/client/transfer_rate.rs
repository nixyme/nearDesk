use hbb_common::tokio::time::Instant;

pub(super) struct JobRate {
    started: Instant,
    initial_bytes: u64,
    sampled: Instant,
    pub sampled_bytes: u64,
    pub queued_upload: Option<(u64, i32, u64)>,
}

impl JobRate {
    pub fn ready(&self, now: Instant) -> bool {
        now.duration_since(self.sampled) >= std::time::Duration::from_secs(1)
    }

    pub fn new(now: Instant, bytes: u64) -> Self {
        Self {
            started: now,
            initial_bytes: bytes,
            sampled: now,
            sampled_bytes: bytes,
            queued_upload: None,
        }
    }

    pub fn sample(&mut self, now: Instant, bytes: u64) -> f64 {
        let elapsed = now.duration_since(self.sampled).as_secs_f64();
        let delta = bytes.saturating_sub(self.sampled_bytes);
        self.sampled = now;
        self.sampled_bytes = bytes;
        if elapsed > 0.0 {
            delta as f64 / elapsed
        } else {
            0.0
        }
    }

    pub fn average(&self, now: Instant, bytes: u64) -> Option<f64> {
        let elapsed = now.duration_since(self.started).as_secs_f64();
        let delta = bytes.saturating_sub(self.initial_bytes);
        (elapsed > 0.0 && delta > 0).then(|| delta as f64 / elapsed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn quick_upload_reports_an_average_through_receiver_ack() {
        let start = Instant::now();
        let mut meter = JobRate::new(start, 4096);
        assert_eq!(
            meter.sample(start + Duration::from_millis(100), 5120),
            10240.0
        );
        assert_eq!(meter.sample(start + Duration::from_millis(1100), 5120), 0.0);
        assert_eq!(
            meter.average(start + Duration::from_secs(2), 5120),
            Some(512.0)
        );
        assert_eq!(meter.average(start + Duration::from_secs(2), 4096), None);
    }
}
