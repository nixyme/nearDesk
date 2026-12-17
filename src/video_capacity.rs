//! Recent processing capacity, not the number of changed desktop frames.
//!
//! A three-second window estimates a sustainable rate for the current workload
//! from P90 busy time. Capture-event waits are excluded; encode, copy, dispatch
//! backpressure, transport flush and decode/UI handoff are included by their
//! owners. This is not a bandwidth test or a guarantee for more complex content.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub const WINDOW: Duration = Duration::from_secs(3);
const MIN_SAMPLES: usize = 6;

#[derive(Default)]
pub struct WorkWindow {
    samples: VecDeque<(Instant, Duration)>,
}

impl WorkWindow {
    pub fn observe(&mut self, now: Instant, busy: Duration) {
        self.prune(now);
        self.samples
            .push_back((now, busy.max(Duration::from_micros(1))));
        // Bound storage even for malformed or unexpectedly fast producers.
        while self.samples.len() > 1024 {
            self.samples.pop_front();
        }
    }

    fn prune(&mut self, now: Instant) {
        while self
            .samples
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= WINDOW)
        {
            self.samples.pop_front();
        }
    }

    pub fn fps(&mut self, now: Instant) -> Option<u32> {
        self.prune(now);
        if self.samples.len() < MIN_SAMPLES {
            return None;
        }
        let mut costs: Vec<_> = self.samples.iter().map(|(_, d)| d.as_micros()).collect();
        let index = (costs.len() * 9).div_ceil(10) - 1;
        costs.select_nth_unstable(index);
        Some((1_000_000 / costs[index].max(1)).min(u32::MAX as u128) as u32)
    }
}

// Keep the best arrival relative to the sender clock in each half-second
// bucket. The first packet of a burst can itself have been delayed.
const TRANSIT_BUCKETS: usize = 6;

/// Relative PTS/arrival drift needs no cross-machine clock synchronization.
/// A rising transit queue makes the observed delivery rate a conservative bound
/// until the recent congestion episode ages out. Silence alone is not congestion.
#[derive(Default)]
pub struct TransitWindow {
    minima: [Option<(Instant, i64)>; TRANSIT_BUCKETS],
    current: usize,
    bucket_start: Option<Instant>,
    last: Option<(Instant, i64)>,
    congested_at: Option<Instant>,
}

impl TransitWindow {
    pub fn observe(&mut self, now: Instant, pts: i64) {
        if let Some((at, previous)) = self.last {
            if now < at || now.duration_since(at) >= WINDOW || pts < previous {
                *self = Self::default();
            } else if pts == previous {
                return;
            }
        }
        self.last = Some((now, pts));
        let bucket = WINDOW / TRANSIT_BUCKETS as u32;
        let start = self.bucket_start.get_or_insert(now);
        let steps = (now.duration_since(*start).as_nanos() / bucket.as_nanos()) as usize;
        for _ in 0..steps.min(TRANSIT_BUCKETS) {
            self.current = (self.current + 1) % TRANSIT_BUCKETS;
            self.minima[self.current] = None;
        }
        *start += bucket * steps as u32;
        let growth = |&(at, first): &(Instant, i64)| {
            now.duration_since(at).as_millis() as i64 - pts.saturating_sub(first)
        };
        let best = &mut self.minima[self.current];
        if best.as_ref().is_none_or(|sample| growth(sample) < 0) {
            *best = self.last;
        }
        if self.minima.iter().flatten().any(|sample| growth(sample) > 50) {
            self.congested_at = Some(now);
        }
    }

    pub fn congested(&self, now: Instant) -> bool {
        self.congested_at
            .is_some_and(|at| now.saturating_duration_since(at) < WINDOW)
    }
}

pub fn estimate(
    host: Option<u32>,
    decode: Option<u32>,
    delivered: u32,
    congested: bool,
) -> Option<u32> {
    let fps = host?.min(decode?);
    Some(if congested { fps.min(delivered) } else { fps })
}

/// Capture confirms inactivity; a missing packet alone cannot do so.
#[derive(Clone, Copy)]
pub struct CaptureState {
    pub generation: u64,
    pub idle: bool,
}

#[derive(Default)]
struct CaptureActivity {
    last_poll: Option<Instant>,
    idle_since: Option<Instant>,
}

impl CaptureActivity {
    fn poll(&mut self, now: Instant, idle: bool) {
        self.last_poll = Some(now);
        if idle {
            self.idle_since.get_or_insert(now);
        } else {
            self.idle_since = None;
        }
    }

    fn idle(&self, now: Instant) -> Option<bool> {
        self.last_poll.filter(|at| now.saturating_duration_since(*at) < WINDOW)?;
        Some(self.idle_since.is_some_and(|at| {
            now.saturating_duration_since(at) >= Duration::from_millis(300)
        }))
    }
}

#[derive(Default)]
pub struct CapacityReading {
    generation: Option<u64>,
    last: Option<(Instant, u32)>,
    holding_idle: bool,
    resumed_at: Option<Instant>,
}

#[derive(Default)]
pub struct Reading {
    pub fps: Option<u32>,
    /// Age of the last measured estimate, only while capture confirms idle.
    pub idle_age_seconds: Option<u32>,
}

impl CapacityReading {
    pub fn update(
        &mut self,
        now: Instant,
        measured: Option<u32>,
        capture: Option<CaptureState>,
        stalled: bool,
    ) -> Reading {
        let generation = capture.map(|s| s.generation);
        if self.generation != generation {
            *self = Self { generation, ..Self::default() };
        }
        if stalled {
            // A stale high estimate must not survive an interrupted reference chain or queue.
            self.last = None;
            self.holding_idle = false;
            self.resumed_at = None;
            return Reading { fps: measured, ..Reading::default() };
        }
        if capture.is_some_and(|state| state.idle) {
            if !self.holding_idle {
                let brief_change = self.resumed_at
                    .is_some_and(|at| now.saturating_duration_since(at) < WINDOW);
                self.last = self.last.filter(|(at, _)| brief_change
                    || now.saturating_duration_since(*at) < WINDOW);
            }
            self.holding_idle = true;
            self.resumed_at = None;
            return Reading {
                fps: self.last.map(|(_, fps)| fps),
                idle_age_seconds: Some(self.last.map_or(0, |(at, _)| {
                    now.saturating_duration_since(at).as_secs().min(u32::MAX as u64) as u32
                })),
            };
        }
        if self.holding_idle {
            // A brief update may not supply enough work samples. Keep the aged
            // idle value privately for one window; never show it as a live rate.
            self.resumed_at = Some(now);
        }
        if self.resumed_at.is_some_and(|at| now.saturating_duration_since(at) >= WINDOW) {
            self.last = None;
            self.resumed_at = None;
        }
        self.holding_idle = false;
        if let Some(fps) = measured {
            self.last = Some((now, fps));
            self.resumed_at = None;
        }
        Reading { fps: measured, ..Reading::default() }
    }
}

#[cfg(not(target_os = "ios"))]
pub mod host {
    use super::*;
    use std::{
        collections::HashMap,
        sync::{atomic::{AtomicU64, Ordering}, Mutex, OnceLock},
    };

    struct Source {
        owner: Instant,
        ceiling: u32,
        work: WorkWindow,
        generation: u64,
        activity: CaptureActivity,
        configuration: Option<(u32, bool, Duration)>,
    }

    fn next_generation() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    fn sources() -> &'static Mutex<HashMap<usize, Source>> {
        static SOURCES: OnceLock<Mutex<HashMap<usize, Source>>> = OnceLock::new();
        SOURCES.get_or_init(Default::default)
    }

    pub struct Capture {
        display: usize,
        owner: Instant,
    }

    impl Capture {
        pub fn new(display: usize) -> Self {
            let owner = Instant::now();
            sources().lock().unwrap().insert(
                display,
                Source {
                    owner,
                    ceiling: 0,
                    work: WorkWindow::default(),
                    generation: next_generation(),
                    activity: CaptureActivity::default(),
                    configuration: None,
                },
            );
            Self { display, owner }
        }

        pub fn poll(&self, idle: bool, configuration: (u32, bool, Duration)) {
            let mut all = sources().lock().unwrap();
            if let Some(source) = all.get_mut(&self.display).filter(|s| s.owner == self.owner) {
                if source.configuration.is_some_and(|previous| previous != configuration) {
                    source.generation = next_generation();
                    source.work = WorkWindow::default();
                    source.activity = CaptureActivity::default();
                }
                source.configuration = Some(configuration);
                source.activity.poll(Instant::now(), idle);
            }
        }

        pub fn observe(&self, busy: Duration, ceiling: u32) {
            let mut all = sources().lock().unwrap();
            if let Some(source) = all.get_mut(&self.display).filter(|s| s.owner == self.owner) {
                source.ceiling = ceiling;
                source.work.observe(Instant::now(), busy);
            }
        }
    }

    impl Drop for Capture {
        fn drop(&mut self) {
            let mut all = sources().lock().unwrap();
            if all
                .get(&self.display)
                .is_some_and(|s| s.owner == self.owner)
            {
                all.remove(&self.display);
            }
        }
    }

    pub fn states(now: Instant) -> HashMap<i32, CaptureState> {
        sources().lock().unwrap().iter().filter_map(|(&display, source)| {
            Some((display as i32, CaptureState {
                generation: source.generation,
                idle: source.activity.idle(now)?,
            }))
        }).collect()
    }

    pub fn fps(display: usize, now: Instant) -> Option<u32> {
        let mut all = sources().lock().unwrap();
        let source = all.get_mut(&display)?;
        if source.ceiling == 0 {
            return None;
        }
        source.work.fps(now).map(|fps| fps.min(source.ceiling))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture(generation: u64, idle: bool) -> Option<CaptureState> {
        Some(CaptureState { generation, idle })
    }

    #[test]
    fn confirmed_idle_preserves_last_estimate_with_age_not_a_peak() {
        let now = Instant::now();
        let mut reading = CapacityReading::default();
        reading.update(now, Some(60), capture(1, false), false);
        reading.update(now + Duration::from_secs(1), Some(42), capture(1, false), false);
        let idle = reading.update(now + Duration::from_secs(2), Some(32), capture(1, true), false);
        assert_eq!(idle.fps, Some(42));
        assert_eq!(idle.idle_age_seconds, Some(1));
        let idle = reading.update(now + Duration::from_secs(30), None, capture(1, true), false);
        assert_eq!(idle.fps, Some(42));
        assert_eq!(idle.idle_age_seconds, Some(29));
        let resumed = reading.update(now + Duration::from_secs(31), None, capture(1, false), false);
        assert_eq!(resumed.fps, None);
        assert_eq!(resumed.idle_age_seconds, None);
        assert_eq!(reading.update(now + Duration::from_secs(32), Some(25), capture(1, false), false).fps, Some(25));
    }

    #[test]
    fn idle_without_a_recent_estimate_does_not_invent_one() {
        let now = Instant::now();
        let mut reading = CapacityReading::default();
        let idle = reading.update(now, Some(60), capture(1, true), false);
        assert_eq!(idle.fps, None);
        assert_eq!(idle.idle_age_seconds, Some(0));
        reading.update(now, Some(50), capture(1, false), false);
        assert_eq!(reading.update(now + WINDOW, None, capture(1, true), false).fps, None);
    }

    #[test]
    fn brief_changes_between_idle_periods_preserve_the_aged_estimate() {
        let now = Instant::now();
        let mut reading = CapacityReading::default();
        reading.update(now, Some(45), capture(1, false), false);
        assert_eq!(reading.update(now + Duration::from_secs(1), None, capture(1, true), false).fps, Some(45));
        for second in [10, 20, 30] {
            let active = reading.update(now + Duration::from_secs(second), None, capture(1, false), false);
            assert_eq!(active.fps, None);
            assert_eq!(active.idle_age_seconds, None);
            let idle = reading.update(now + Duration::from_secs(second + 1), None, capture(1, true), false);
            assert_eq!(idle.fps, Some(45));
            assert_eq!(idle.idle_age_seconds, Some((second + 1) as u32));
        }
    }

    #[test]
    fn resumed_motion_must_remeasure_and_cannot_keep_the_old_idle_value() {
        let now = Instant::now();
        for stop_after in [3, 4] {
            let mut reading = CapacityReading::default();
            reading.update(now, Some(45), capture(1, false), false);
            reading.update(now + Duration::from_secs(1), None, capture(1, true), false);
            for second in 10..10 + stop_after {
                let active = reading.update(now + Duration::from_secs(second), None, capture(1, false), false);
                assert_eq!(active.fps, None);
            }
            assert_eq!(reading.update(now + Duration::from_secs(10 + stop_after), None, capture(1, true), false).fps, None);
        }
        let mut reading = CapacityReading::default();
        reading.update(now, Some(45), capture(1, false), false);
        reading.update(now + Duration::from_secs(1), None, capture(1, true), false);
        reading.update(now + Duration::from_secs(10), Some(25), capture(1, false), false);
        let idle = reading.update(now + Duration::from_secs(11), None, capture(1, true), false);
        assert_eq!(idle.fps, Some(25));
        assert_eq!(idle.idle_age_seconds, Some(1));
    }

    #[test]
    fn stale_heartbeat_capture_restart_and_queue_pressure_revoke_idle_estimate() {
        let now = Instant::now();
        for condition in 0..3 {
            let mut reading = CapacityReading::default();
            reading.update(now, Some(60), capture(1, false), false);
            assert_eq!(reading.update(now, None, capture(1, true), false).fps, Some(60));
            let state = match condition { 0 => None, 1 => capture(2, true), _ => capture(1, true) };
            assert_eq!(reading.update(now + Duration::from_secs(1), None, state, condition == 2).fps, None);
            assert_eq!(reading.update(now + Duration::from_secs(2), None, capture(1, true), false).fps, None);
        }
    }

    #[test]
    fn old_peers_keep_live_estimates_but_cannot_claim_idle() {
        let now = Instant::now();
        let mut reading = CapacityReading::default();
        let live = reading.update(now, Some(50), None, false);
        assert_eq!(live.fps, Some(50));
        assert_eq!(live.idle_age_seconds, None);
        assert_eq!(reading.update(now + WINDOW, None, None, false).fps, None);
    }

    #[test]
    fn idle_requires_capture_polls_not_silence_and_expires_if_capture_stalls() {
        let now = Instant::now();
        let mut activity = CaptureActivity::default();
        assert_eq!(activity.idle(now), None);
        activity.poll(now, true);
        assert_eq!(activity.idle(now), Some(false));
        assert_eq!(activity.idle(now + Duration::from_millis(300)), Some(true));
        assert_eq!(activity.idle(now + WINDOW), None);
        activity.poll(now + WINDOW, false);
        assert_eq!(activity.idle(now + WINDOW), Some(false));
    }

    #[test]
    fn quality_and_capture_backend_change_invalidate_the_sample_generation() {
        let capture = host::Capture::new(98766);
        capture.poll(false, (1, false, Duration::ZERO));
        let generation = host::states(Instant::now())[&98766].generation;
        for _ in 0..6 { capture.observe(Duration::from_millis(10), 60); }
        assert_eq!(host::fps(98766, Instant::now()), Some(60));
        capture.poll(true, (2, false, Duration::ZERO));
        assert_ne!(host::states(Instant::now())[&98766].generation, generation);
        assert_eq!(host::fps(98766, Instant::now()), None);
    }

    #[test]
    fn replacement_capture_owns_samples_and_old_drop_cannot_clear_it() {
        let old = host::Capture::new(98765);
        for _ in 0..6 {
            old.observe(Duration::from_millis(5), 120);
        }
        assert_eq!(host::fps(98765, Instant::now()), Some(120));
        let current = host::Capture::new(98765);
        assert_eq!(host::fps(98765, Instant::now()), None);
        drop(old);
        for _ in 0..6 {
            current.observe(Duration::from_millis(20), 60);
        }
        assert_eq!(host::fps(98765, Instant::now()), Some(50));
        drop(current);
        assert_eq!(host::fps(98765, Instant::now()), None);
    }

    #[test]
    fn idle_wait_does_not_reduce_processing_capacity() {
        let start = Instant::now();
        for cadence in [17, 45, 200] {
            let mut window = WorkWindow::default();
            for i in 0..12 {
                window.observe(
                    start + Duration::from_millis(i * cadence),
                    Duration::from_millis(10),
                );
            }
            assert_eq!(
                window.fps(start + Duration::from_millis(11 * cadence)),
                Some(100)
            );
        }
    }

    #[test]
    fn slow_work_replaces_old_capacity_and_silence_expires_it() {
        let start = Instant::now();
        let mut window = WorkWindow::default();
        for i in 0..60 {
            window.observe(
                start + Duration::from_millis(i * 17),
                Duration::from_millis(5),
            );
        }
        for i in 0..60 {
            window.observe(
                start + Duration::from_millis(1000 + i * 40),
                Duration::from_millis(40),
            );
        }
        assert_eq!(window.fps(start + Duration::from_millis(3400)), Some(25));
        assert_eq!(window.fps(start + Duration::from_millis(6400)), None);
    }

    #[test]
    fn needs_recent_samples_and_ignores_a_single_fast_outlier() {
        let now = Instant::now();
        let mut window = WorkWindow::default();
        for _ in 0..5 {
            window.observe(now, Duration::from_millis(20));
        }
        assert_eq!(window.fps(now), None);
        window.observe(now, Duration::from_micros(1));
        assert_eq!(window.fps(now), Some(50));
        assert_eq!(window.fps(now + WINDOW), None);
    }

    #[test]
    fn capacity_is_bounded_by_each_stage_and_unknown_is_not_sixty() {
        assert_eq!(estimate(Some(60), Some(200), 23, false), Some(60));
        assert_eq!(estimate(Some(25), Some(200), 23, false), Some(25));
        assert_eq!(estimate(Some(60), Some(20), 23, false), Some(20));
        assert_eq!(estimate(Some(60), Some(200), 23, true), Some(23));
        assert_eq!(estimate(None, Some(200), 60, false), None);
        assert_eq!(estimate(Some(60), None, 60, false), None);
    }

    #[test]
    fn delayed_first_picture_cannot_mask_a_new_queue_or_poison_a_new_stream() {
        let start = Instant::now();
        let mut transit = TransitWindow::default();
        let at = |ms| start + Duration::from_millis(ms);
        transit.observe(start, 0);
        transit.observe(at(10), 100);
        transit.observe(at(110), 100);
        assert!(!transit.congested(at(110)));
        transit.observe(at(120), 140);
        assert!(transit.congested(at(120)));
        transit.observe(at(121), 1);
        assert!(!transit.congested(at(121)));
        transit.observe(at(3121), 2);
        assert!(!transit.congested(at(3121)));
        transit.observe(at(3122), i64::MIN);
        transit.observe(at(3123), i64::MAX);
        assert!(!transit.congested(at(3123)));
    }

    #[test]
    fn transit_detects_queue_growth_not_static_intervals_or_clock_offsets() {
        let now = Instant::now();
        let mut transit = TransitWindow::default();
        transit.observe(now, 5000);
        transit.observe(now + Duration::from_millis(1000), 6000);
        assert!(!transit.congested(now + Duration::from_millis(1000)));
        transit.observe(now + Duration::from_millis(1200), 6100);
        assert!(transit.congested(now + Duration::from_millis(1200)));
        assert!(!transit.congested(now + Duration::from_millis(4200)));
        transit.observe(now + Duration::from_millis(4300), 0);
        assert!(!transit.congested(now + Duration::from_millis(4300)));
    }
}
