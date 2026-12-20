use std::time::{Duration, Instant};
use winapi::um::{
    dwmapi::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO},
    profileapi::{QueryPerformanceCounter, QueryPerformanceFrequency},
    winuser::{GetSystemMetrics, SM_CMONITORS},
};

struct RefreshClock {
    anchor: Instant,
    period: Duration,
}

impl RefreshClock {
    fn sample() -> Option<Self> {
        unsafe {
            // DWM's system composition clock cannot identify the active monitor
            // in a mixed-refresh desktop. Keep the native presentation path there.
            if GetSystemMetrics(SM_CMONITORS) != 1 {
                return None;
            }
            let mut info: DWM_TIMING_INFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<DWM_TIMING_INFO>() as _;
            if DwmGetCompositionTimingInfo(std::ptr::null_mut(), &mut info) < 0 {
                return None;
            }
            let mut hz = std::mem::zeroed();
            let mut ticks = std::mem::zeroed();
            if QueryPerformanceFrequency(&mut hz) == 0 || QueryPerformanceCounter(&mut ticks) == 0 {
                return None;
            }
            let now = Instant::now();
            let hz = *hz.QuadPart();
            let ticks = *ticks.QuadPart();
            let period = info.qpcRefreshPeriod;
            let blank = info.qpcVBlank;
            if hz <= 0 || period == 0 || blank == 0 || ticks <= 0 {
                return None;
            }
            let duration = |delta: u64| Duration::from_secs_f64(delta as f64 / hz as f64);
            let period = duration(period);
            if !(Duration::from_millis(2)..=Duration::from_millis(50)).contains(&period) {
                return None;
            }
            let ticks = ticks as u64;
            let age = duration(ticks.abs_diff(blank));
            if age > Duration::from_secs(1) {
                return None;
            }
            let blank_at = if ticks >= blank {
                now.checked_sub(age)?
            } else {
                now.checked_add(age)?
            };
            // Leave a small scheduling lead for the Flutter texture handoff.
            Some(Self {
                anchor: blank_at.checked_sub(Duration::from_millis(1))?,
                period,
            })
        }
    }

    fn next_after(&self, at: Instant) -> Instant {
        let period = self.period.as_nanos() as u64;
        let delay = if at >= self.anchor {
            period - (at.duration_since(self.anchor).as_nanos() % period as u128) as u64
        } else {
            let remainder = (self.anchor.duration_since(at).as_nanos() % period as u128) as u64;
            if remainder == 0 {
                period
            } else {
                remainder
            }
        };
        at + Duration::from_nanos(delay)
    }
}

pub(super) struct Pending {
    pub deadline: Instant,
    pub generation: u64,
    pub use_texture: bool,
    pub pts: Vec<i64>,
}

#[derive(Default)]
pub(super) struct Pacer {
    clock: Option<RefreshClock>,
    sampled: Option<Instant>,
    last: Option<(u64, Instant)>,
    handoff: Duration,
    pub pending: Option<Pending>,
}

impl Pacer {
    // A late timer or a slow texture copy needs more lead on the next refresh.
    // Increase immediately, ease back over subsequent samples, never defer a
    // ready frame past its original deadline. Ignore long pauses and outliers.
    pub fn submitted(&mut self, deadline: Instant, finished: Instant) {
        let cost = finished.saturating_duration_since(deadline);
        if cost <= Duration::from_millis(20) {
            self.handoff = cost.max(self.handoff * 7 / 8).min(Duration::from_millis(3));
        }
    }

    pub fn defer(&mut self, generation: u64, use_texture: bool, pts: &[i64], now: Instant) -> bool {
        let previous = self.last.filter(|(g, _)| *g == generation);
        if previous.is_none_or(|(_, at)| now.duration_since(at) >= Duration::from_millis(50)) {
            self.pending = None;
            self.last = Some((generation, now));
            return false;
        }
        if self
            .sampled
            .is_none_or(|s| now.duration_since(s) >= Duration::from_secs(1))
        {
            self.clock = RefreshClock::sample();
            self.sampled = Some(now);
        }
        let Some(deadline) = self
            .clock
            .as_ref()
            .zip(previous)
            .and_then(|(clock, (_, at))| {
                let extra = self.handoff.min(clock.period / 4);
                clock.next_after(at).checked_sub(extra)
            })
            .filter(|d| *d > now)
        else {
            self.pending = None;
            self.last = Some((generation, now));
            return false;
        };
        // Pixels stay in this decode thread's owned canvas. Only the newest
        // submitted identity is observable if multiple updates share a refresh.
        self.pending = Some(Pending {
            deadline,
            generation,
            use_texture,
            pts: pts.to_vec(),
        });
        true
    }

    pub fn take(&mut self, now: Instant) -> Option<Pending> {
        let pending = self.pending.take()?;
        self.last = Some((pending.generation, now));
        Some(pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_handoff_advances_slow_submissions_within_one_refresh() {
        let at = Instant::now();
        let period = Duration::from_millis(8);
        let mut p = Pacer {
            clock: Some(RefreshClock { anchor: at, period }),
            sampled: Some(at),
            ..Default::default()
        };
        assert!(!p.defer(1, true, &[], at));
        p.submitted(at, at + Duration::from_millis(5));
        assert!(p.defer(1, true, &[], at + Duration::from_millis(2)));
        assert_eq!(p.take(at + period).unwrap().deadline, at + Duration::from_millis(6));
        assert!(!p.defer(1, true, &[], at + Duration::from_millis(15)));
        p.submitted(at, at + Duration::from_secs(2));
        for _ in 0..30 { p.submitted(at, at + Duration::from_micros(50)); }
        assert!(p.handoff < Duration::from_micros(100));
    }

    #[test]
    fn desktop_blocks_pacing_coalesces_a_burst_and_does_not_delay_first_or_idle_update() {
        let at = Instant::now();
        let period = Duration::from_millis(16);
        let clock = RefreshClock { anchor: at, period };
        assert_eq!(
            clock.next_after(at - Duration::from_millis(39)),
            at - period * 2
        );
        let mut pacer = Pacer {
            clock: Some(clock),
            sampled: Some(at),
            ..Default::default()
        };
        assert!(!pacer.defer(1, true, &[1], at));
        assert!(pacer.defer(1, true, &[2], at + Duration::from_millis(1)));
        assert!(pacer.defer(1, true, &[3], at + Duration::from_millis(9)));
        let p = pacer.take(at + period).unwrap();
        assert_eq!(p.pts, vec![3]);
        assert_eq!(p.deadline, at + period);
        assert!(!pacer.defer(1, true, &[4], at + Duration::from_millis(80)));
        assert!(!pacer.defer(2, true, &[5], at + Duration::from_millis(81)));
    }
}
