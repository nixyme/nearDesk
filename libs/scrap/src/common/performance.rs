use std::time::{Duration, Instant};

// These are encoder budget units, not capture or delivery rate limits.
pub const REFERENCE_FPS: u32 = 30;
pub const STATIC_QUALITY: f32 = 2.0;

pub fn bitrate_at_rate(base: u32, fps: u32) -> u32 {
    (u64::from(base) * u64::from(fps.max(REFERENCE_FPS)) / u64::from(REFERENCE_FPS))
        .min(i32::MAX as u64 / 1000) as u32
}

// Codec worker counts are independent of capture cadence. A missing or stale
// CPU history must not pin a high-quality session to one worker until reconnect.
pub(crate) fn software_codec_threads(width: u32, height: u32, limit: usize) -> usize {
    #[cfg(test)]
    if let Some(threads) = super::codec_benchmark::thread_override() {
        return threads.clamp(1, 64);
    }
    #[cfg(not(windows))]
    {
        let _ = (width, height, limit);
        crate::codec::codec_thread_num(64)
    }
    #[cfg(windows)]
    {
        use hbb_common::sysinfo::System;
        let logical = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or_else(|_| num_cpus::get());
        let mut system = System::new();
        system.refresh_memory();
        software_threads_for_resources(
            logical,
            num_cpus::get_physical(),
            system.available_memory(),
            width,
            height,
            limit,
        )
    }
}

#[cfg(any(windows, test))]
fn software_threads_for_resources(
    logical: usize,
    physical: usize,
    available_memory: u64,
    width: u32,
    height: u32,
    limit: usize,
) -> usize {
    let cores = logical.min(physical.max(1)).max(1);
    // Decoder dimensions are unknown at construction. Each backend supplies
    // its measured worker budget to avoid oversized pools on multiple displays.
    let work = if width == 0 || height == 0 {
        limit
    } else {
        (u64::from(width) * u64::from(height) / (192 * 1024)).clamp(1, 64) as usize
    };
    // Reserve headroom for codec references, capture and RGB buffers. This is
    // a worker budget, not a claim that each worker allocates this much memory.
    let memory = (available_memory / (256 * 1024 * 1024)).clamp(1, 64) as usize;
    let budget = cores.min(work).min(memory).min(limit).min(64).max(1);
    1usize << (usize::BITS - 1 - budget.leading_zeros())
}

#[derive(Default)]
pub struct FrameCadence {
    last_frame: Option<Instant>,
    period_secs: Option<f64>,
    samples: u32,
}

impl FrameCadence {
    pub fn observe(&mut self, now: Instant) -> Option<Duration> {
        if let Some(last) = self.last_frame.replace(now) {
            let delta = now.saturating_duration_since(last);
            if delta > Duration::from_millis(250) {
                self.period_secs = None;
                self.samples = 0;
            } else if !delta.is_zero() {
                self.period_secs = Some(match self.period_secs {
                    Some(old) => old * 0.875 + delta.as_secs_f64() * 0.125,
                    None => delta.as_secs_f64(),
                });
                self.samples = self.samples.saturating_add(1);
            }
        }
        self.period()
    }

    pub fn period(&self) -> Option<Duration> {
        self.period_secs
            .filter(|_| self.samples >= 4)
            .map(Duration::from_secs_f64)
    }

    pub fn rate(&self) -> Option<u32> {
        self.period()
            .map(|p| (1.0 / p.as_secs_f64()).round().max(1.0) as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_workers_respect_resources_without_startup_history() {
        let ample = 64 * 1024 * 1024 * 1024;
        assert_eq!(
            software_threads_for_resources(32, 16, ample, 1920, 1080, 64),
            8
        );
        assert_eq!(
            software_threads_for_resources(32, 16, ample, 3840, 2160, 64),
            16
        );
        assert_eq!(
            software_threads_for_resources(32, 16, ample, 641, 359, 64),
            1
        );
        assert_eq!(software_threads_for_resources(32, 16, ample, 0, 0, 8), 8);
        assert_eq!(software_threads_for_resources(32, 16, ample, 0, 0, 16), 16);
        for logical in 1..65 {
            for memory in [0, 128 << 20, 512 << 20, 2 << 30, ample] {
                let threads = software_threads_for_resources(logical, 32, memory, 7680, 4320, 64);
                assert!(threads > 0 && threads <= logical && threads <= 32);
                assert!(threads <= (memory / (256 << 20)).max(1) as usize);
            }
        }
        assert_eq!(software_threads_for_resources(0, 0, 0, 0, 0, 0), 1);
    }

    #[test]
    fn actual_cadence_has_no_high_refresh_ceiling() {
        for fps in [30, 60, 144, 240, 360, 500, 1000] {
            let mut cadence = FrameCadence::default();
            let start = Instant::now();
            let period = Duration::from_secs_f64(1.0 / fps as f64);
            for n in 0..20 {
                cadence.observe(start + period * n);
            }
            assert_eq!(cadence.rate(), Some(fps));
        }
    }

    #[test]
    fn idle_and_duplicate_timestamps_do_not_poison_active_load() {
        let mut cadence = FrameCadence::default();
        let start = Instant::now();
        for n in 0..20 {
            cadence.observe(start + Duration::from_millis(10 * n));
        }
        assert_eq!(cadence.rate(), Some(100));
        assert_eq!(cadence.observe(start + Duration::from_secs(10)), None);
        assert_eq!(cadence.observe(start + Duration::from_secs(10)), None);
        for n in 1..6 {
            cadence.observe(start + Duration::from_secs(10) + Duration::from_millis(5 * n));
        }
        assert_eq!(cadence.rate(), Some(200));
    }

    #[test]
    fn high_refresh_retains_the_per_frame_budget() {
        assert_eq!(bitrate_at_rate(15000, 30), 15000);
        assert_eq!(bitrate_at_rate(15000, 60), 30000);
        assert_eq!(bitrate_at_rate(15000, 360), 180000);
        assert_eq!(bitrate_at_rate(15000, 0), 15000);
        assert!(bitrate_at_rate(u32::MAX, u32::MAX) <= i32::MAX as u32 / 1000);
    }
}

// Keep the existing Best and lossless endpoints, with gradual probes between them.
pub fn refinement_quantizer(ratio: f32) -> u32 {
    let remaining = (STATIC_QUALITY - ratio) / (STATIC_QUALITY - crate::codec::BR_BEST);
    (18.0 * remaining.clamp(0.0, 1.0)).round() as u32
}

#[cfg(test)]
#[path = "resource_tests.rs"]
mod resource_tests;
