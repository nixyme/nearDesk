use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

#[derive(Default)]
pub(super) struct FrameCounter(AtomicUsize);

impl FrameCounter {
    pub(super) fn record(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    /// Each decoded frame belongs to exactly one reporting interval.
    pub(super) fn take_fps(&self, elapsed: Duration) -> i32 {
        let frames = self.0.swap(0, Ordering::Relaxed);
        (frames as f64 / elapsed.as_secs_f64()).round() as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduler_jitter_preserves_one_fps_and_sixty_fps() {
        let count = FrameCounter::default();
        for ms in [991, 1_009] {
            count.record();
            assert_eq!(count.take_fps(Duration::from_millis(ms)), 1);
        }
        for _ in 0..60 {
            count.record();
        }
        assert_eq!(count.take_fps(Duration::from_millis(1_003)), 60);
        assert_eq!(count.take_fps(Duration::from_secs(1)), 0);
    }

    #[test]
    fn sampling_during_decode_accounts_for_every_frame_once() {
        let count = FrameCounter::default();
        let mut sum = 0;
        std::thread::scope(|scope| {
            let producer = scope.spawn(|| {
                for _ in 0..20_000 {
                    count.record();
                }
            });
            while !producer.is_finished() {
                sum += count.take_fps(Duration::from_secs(1));
                std::thread::yield_now();
            }
        });
        sum += count.take_fps(Duration::from_secs(1));
        assert_eq!(sum, 20_000);
    }
}
