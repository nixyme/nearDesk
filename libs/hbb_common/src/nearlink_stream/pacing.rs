use super::{Instant, SENDER_TICK};

// Cover a coarse Windows wakeup, but discard older debt after e.g. suspend.
const MAX_CATCH_UP_TICKS: u32 = 16;

#[derive(Default)]
pub(super) struct PacingClock {
    last: Option<Instant>,
}

impl PacingClock {
    pub(super) fn ticks(&mut self, now: Instant) -> usize {
        let Some(last) = &mut self.last else {
            self.last = Some(now);
            return 1;
        };
        let elapsed = now.saturating_duration_since(*last);
        let whole_ticks = elapsed.as_nanos() / SENDER_TICK.as_nanos();
        let ticks = whole_ticks.min(u128::from(MAX_CATCH_UP_TICKS)) as u32;
        if whole_ticks > u128::from(MAX_CATCH_UP_TICKS) {
            *last = now;
        } else {
            *last += SENDER_TICK * ticks;
        }
        ticks as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn delayed_wakes_keep_the_rate_without_unbounded_catch_up() {
        let start = Instant::now();
        let mut clock = PacingClock::default();
        assert_eq!(clock.ticks(start), 1);
        for step in 1..=20 {
            assert_eq!(clock.ticks(start + Duration::from_millis(step * 15)), 15);
        }
        let wake = start + Duration::from_secs(10);
        assert_eq!(clock.ticks(wake), MAX_CATCH_UP_TICKS as usize);
        assert_eq!(clock.ticks(wake), 0);
        assert_eq!(clock.ticks(wake + Duration::from_micros(900)), 0);
        assert_eq!(clock.ticks(wake + Duration::from_micros(1600)), 1);
        assert_eq!(clock.ticks(wake + Duration::from_micros(2100)), 1);
    }
}
