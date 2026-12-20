//! nearDesk fork: route datagrams within one reliable stream. The sender still owns the only
//! congestion window and pacing budget, even when all four paths are usable.

use std::time::{Duration, Instant};

pub(super) const PATHS: usize = 4;
const VIDEO_SKEW_US: u32 = 3_000;
const COPY_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) enum Class {
    Control,
    Feedback,
    Video,
    Audio,
    Bulk,
    Ack,
    Repair,
    VideoRepair,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) struct Route {
    pub primary: usize,
    pub duplicate: Option<usize>,
}

#[derive(Default)]
struct Path {
    failed: bool,
    last_reply: Option<Instant>,
    pending_since: Option<Instant>,
    unanswered: u8,
    // Microseconds, bounded on input. Zero means no measurement yet.
    rtt: u32,
    floor: u32,
    latest: u32,
    clean: u8,
    // Keep a proven capacity split across short serialization bursts. Control
    // duplication still backs off at the first sign of a queue.
    stripes: u8,
    busy: u8,
    last_video: Option<Instant>,
    large_lost: u8,
    credit: i64,
}

impl Path {
    // Count actual attempts as well as elapsed time. Idle probing is slower
    // and multiple probes may be in flight on a healthy long-distance route.
    fn missing(&self, now: Instant, attempts: u8) -> bool {
        self.unanswered >= attempts
            && self.pending_since.is_some_and(|first| {
                now.saturating_duration_since(first)
                    >= Duration::from_micros((self.rtt as u64 * 2).max(30_000))
            })
    }

    fn live(&self, now: Instant, original: bool) -> bool {
        !self.failed
            && !self.missing(now, 3)
            && self.last_reply.map_or(original, |last| {
                now.saturating_duration_since(last)
                    < Duration::from_micros((self.rtt as u64 * 3).max(1_000_000))
            })
    }

    fn healthy(&self, now: Instant) -> bool {
        self.clean > 0 && self.live(now, false) && !self.missing(now, 2)
    }

    fn score(&self) -> u32 {
        // React quickly to a rising queue, but require repeated good samples
        // before an unusually short RTT can pull traffic back.
        self.rtt.max(self.latest)
    }
}

#[derive(Default)]
pub(crate) struct Policy {
    paths: [Path; PATHS],
    preferred: usize,
    copy_start: Option<Instant>,
    copied: usize,
    repair_credit: usize,
    repair_copied: usize,
    burst: u8,
    adjusted: Option<Instant>,
}

impl Policy {
    pub(crate) fn reset(&mut self, path: usize) {
        if let Some(p) = self.paths.get_mut(path) {
            *p = Path::default();
        }
    }

    pub(crate) fn failed(&mut self, path: usize, now: Instant) {
        if let Some(p) = self.paths.get_mut(path) {
            p.failed = true;
            p.clean = 0;
            self.preferred = self.best(now);
        }
    }

    pub(crate) fn sent_probe(&mut self, path: usize, now: Instant) {
        if let Some(p) = self.paths.get_mut(path) {
            p.pending_since.get_or_insert(now);
            p.unanswered = p.unanswered.saturating_add(1);
        }
    }

    pub(crate) fn record(&mut self, path: usize, rtt: Duration, now: Instant) {
        let Some(p) = self.paths.get_mut(path) else {
            return;
        };
        let sample = rtt.as_micros().clamp(1, 30_000_000) as u32;
        if !p.live(now, false) {
            *p = Path {
                rtt: sample,
                floor: sample,
                ..Path::default()
            };
        }
        // Slowly age out a previous route's minimum. Persistent queues on
        // both paths must disable striping even if the two RTTs still match.
        p.floor = sample.min(p.floor + (p.floor / 512).max(10));
        p.rtt = (3 * p.rtt + sample) / 4;
        p.latest = sample;
        let queued = sample > p.floor + (p.floor / 8).clamp(2_000, 6_000);
        p.busy = if queued { p.busy.saturating_add(1) } else { 0 };
        if p.missing(now, 2) || sample > p.floor + 30_000 || p.busy >= 5 {
            p.stripes = 0;
        } else if !queued {
            p.stripes = p.stripes.saturating_add(1).min(10);
        }
        p.clean = if queued || p.missing(now, 2) {
            0
        } else {
            p.clean.saturating_add(1)
        };
        p.last_reply = Some(now);
        p.pending_since = None;
        p.unanswered = 0;
        self.preferred = self.best(now);
        // RTT rises under a short burst well before a full receive window is
        // lost. Slow new pictures first and leave input/audio unaffected.
        if self
            .adjusted
            .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_millis(50))
        {
            let burst = self.burst.max(2);
            if self.paths.iter().any(|path| {
                path.live(now, false)
                    && path.busy > 0
                    && path.last_video.is_some_and(|at| {
                        now.saturating_duration_since(at) < Duration::from_millis(300)
                    })
            }) {
                self.burst = (self.video_burst() / 2).max(2) as u8;
                self.adjusted = Some(now);
            } else if self.burst != 0
                && self.adjusted.is_some_and(|last| {
                    now.saturating_duration_since(last) >= Duration::from_millis(250)
                })
            {
                self.burst = (burst + 1).min(8);
                self.adjusted = Some(now);
            }
        }
    }

    pub(crate) fn video_burst(&self) -> usize {
        if self.burst == 0 {
            8
        } else {
            self.burst as usize
        }
    }

    // An echo may still be in flight when the next full-size probe is due.
    // Allow for the initial RTT sample, then track both smoothed and recent RTT.
    pub(super) fn large_probe_timeout(&self, id: usize) -> Duration {
        let path = &self.paths[id];
        if path.last_reply.is_none() {
            return Duration::from_secs(2);
        }
        Duration::from_micros(u64::from(path.score()) * 2).max(Duration::from_millis(250))
    }

    pub(crate) fn large_probe(&mut self, id: usize, received: bool) {
        let path = &mut self.paths[id];
        path.large_lost = if received {
            0
        } else {
            path.large_lost.saturating_add(1)
        };
    }

    pub(crate) fn best(&self, now: Instant) -> usize {
        let current = &self.paths[self.preferred];
        let stable = current.healthy(now);
        // A single fast probe on a recovering path should neither displace
        // a healthy incumbent nor mask a second, consistently faster path.
        self.paths
            .iter()
            .enumerate()
            .filter(|(i, p)| {
                p.live(now, *i == 0) && (!stable || *i == self.preferred || p.clean >= 2)
            })
            .min_by_key(|(i, p)| {
                let uncertain = p.missing(now, 2);
                let penalty = if *i == self.preferred {
                    0
                } else {
                    (current.score() / 10).max(1_000)
                };
                (uncertain, p.score() + penalty, *i != self.preferred)
            })
            .map_or(0, |(i, _)| i)
    }

    fn secondary(&self, primary: usize, now: Instant) -> Option<usize> {
        let score = self.paths[primary].score();
        self.paths
            .iter()
            .enumerate()
            .filter(|(i, p)| {
                *i != primary && p.healthy(now) && p.score() <= score + (score / 2).max(8_000)
            })
            .min_by_key(|(_, p)| p.score())
            .map(|(i, _)| i)
    }

    pub(crate) fn rtt_ms(&self, path: usize) -> Option<u32> {
        let p = self.paths.get(path)?;
        p.last_reply.map(|_| p.rtt.div_ceil(1000))
    }

    pub(crate) fn has_secondary(&self, now: Instant) -> bool {
        let primary = self.best(now);
        self.paths[primary].healthy(now) && self.secondary(primary, now).is_some()
    }

    pub(crate) fn route(&mut self, class: Class, bytes: usize, now: Instant) -> Route {
        self.preferred = self.best(now);
        let primary = self.preferred;
        let mut result = Route {
            primary,
            duplicate: None,
        };
        if class == Class::Video {
            // A second copy of a missing fragment can avoid another full RTT.
            // Earn one byte per 12 original video bytes, banking at most 4 KiB.
            self.repair_credit = (self.repair_credit + bytes / 12).min(4096);
            let mut choice = self.video(bytes, now);
            if self.paths[choice].large_lost >= 2 {
                choice = self.large_path(now, choice);
            }
            self.paths[choice].last_video = Some(now);
            result.primary = choice;
            return result;
        }
        if bytes > 512 && self.paths[primary].large_lost > 0 {
            result.primary = self.large_path(now, primary);
            return result;
        }
        if !self.paths[primary].healthy(now) {
            return result;
        }
        match class {
            Class::Control if bytes <= 512 => (),
            Class::Feedback if bytes <= 1536 => (),
            Class::Ack if bytes <= 128 => (),
            Class::VideoRepair if bytes <= 1536 && self.repair_credit >= bytes => (),
            _ => return result,
        }
        if self.copy_start.map_or(true, |start| {
            now.saturating_duration_since(start) >= COPY_INTERVAL
        }) {
            self.copy_start = Some(now);
            self.copied = 0;
            self.repair_copied = 0;
        }
        if class == Class::VideoRepair {
            // Leave the control budget untouched. Do not feed another congested
            // path or one that only returned tiny echoes.
            if self.repair_copied + bytes <= 4096 {
                result.duplicate = self
                    .secondary(primary, now)
                    .filter(|&id| self.paths[id].large_lost == 0 && self.paths[id].stripes >= 3);
                if result.duplicate.is_some() {
                    self.repair_credit -= bytes;
                    self.repair_copied += bytes;
                }
            }
            return result;
        }
        // Reserve a further 512 bytes per interval for window-opening ACKs.
        let limit = if class == Class::Ack { 4608 } else { 4096 };
        let cost = bytes.max(64);
        if self.copied + cost <= limit {
            result.duplicate = self.secondary(primary, now);
            if result.duplicate.is_some() {
                self.copied += cost;
            }
        }
        result
    }

    fn large_path(&self, now: Instant, fallback: usize) -> usize {
        self.paths
            .iter()
            .enumerate()
            .filter(|(_, p)| p.live(now, false) && p.large_lost == 0)
            .min_by_key(|(_, p)| p.score())
            .map_or(fallback, |(i, _)| i)
    }

    fn video(&mut self, bytes: usize, now: Instant) -> usize {
        let primary = self.preferred;
        let first = &self.paths[primary];
        if first.stripes < 3 || !first.live(now, false) || first.missing(now, 2) {
            return primary;
        }
        let floor = first.floor;
        let rtt = first.rtt;
        let latest = first.latest;
        let mut winner = primary;
        let mut highest = i64::MIN;
        let mut total = 0;
        // Smooth weighted round robin in bytes. A new path starts at 1/8 of
        // the primary's weight and ramps up only on fresh, unqueued replies.
        let bytes = bytes.clamp(1, 65_535) as i64;
        for (i, path) in self.paths.iter_mut().enumerate() {
            let skew = path.floor.abs_diff(floor);
            let weight = if i == primary {
                8
            } else if path.stripes >= 3
                && path.live(now, false)
                && !path.missing(now, 2)
                && skew <= VIDEO_SKEW_US
                && path.latest <= latest + 16_000
                && path.rtt.abs_diff(rtt) <= VIDEO_SKEW_US + 6_000
            {
                (path.stripes - 2).min(8 - (skew / 1_000) as u8)
            } else {
                path.credit = 0;
                continue;
            };
            let increment = bytes * i64::from(weight);
            path.credit += increment;
            total += increment;
            if path.credit > highest {
                highest = path.credit;
                winner = i;
            }
        }
        self.paths[winner].credit -= total;
        winner
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn sample(policy: &mut Policy, now: Instant, rtts: &[u64]) {
        for (path, &rtt) in rtts.iter().enumerate() {
            policy.record(path, ms(rtt), now);
        }
    }

    fn video_counts(policy: &mut Policy, now: Instant, count: usize) -> [usize; PATHS] {
        let mut hits = [0; PATHS];
        for _ in 0..count {
            let route = policy.route(Class::Video, 1081, now);
            assert_eq!(route.duplicate, None);
            hits[route.primary] += 1;
        }
        hits
    }

    #[test]
    fn no_probe_or_one_confirmed_path_keeps_single_link_behavior() {
        let now = Instant::now();
        let mut p = Policy::default();
        p.sent_probe(1, now);
        assert_eq!(p.best(now + ms(10_000)), 0);
        assert!(!p.has_secondary(now));
        assert_eq!(
            p.route(Class::Ack, 1, now),
            Route {
                primary: 0,
                duplicate: None
            }
        );
        p.record(0, ms(10), now);
        assert_eq!(video_counts(&mut p, now, 10), [10, 0, 0, 0]);
        assert!(!p.has_secondary(now));
    }

    #[test]
    fn hard_failure_and_reuse_require_fresh_evidence() {
        let now = Instant::now();
        let mut p = Policy::default();
        sample(&mut p, now, &[9, 12, 15]);
        p.failed(0, now);
        assert_eq!(p.best(now), 1);
        p.sent_probe(0, now);
        p.reset(1);
        assert_eq!(p.route(Class::Repair, 20, now).primary, 2);
        p.record(0, ms(9), now);
        assert_eq!(p.best(now), 2);
        p.record(0, ms(9), now + ms(25));
        assert_eq!(p.best(now + ms(25)), 0);
        assert_eq!(video_counts(&mut p, now + ms(25), 100), [100, 0, 0, 0]);
        p.failed(0, now);
        p.failed(2, now);
        assert_eq!(p.best(now), 0);
        assert!(!p.has_secondary(now));
    }

    #[test]
    fn silence_requires_elapsed_time_and_attempts_at_active_and_idle_cadences() {
        for (cadence, rtt, failover) in [(25, 10, 55), (250, 10, 500), (25, 90, 205)] {
            let now = Instant::now();
            let mut p = Policy::default();
            sample(&mut p, now, &[rtt, rtt + 4]);
            for i in 1..=(failover - 1) / cadence {
                p.sent_probe(0, now + ms(i * cadence));
                p.record(1, ms(rtt + 4), now + ms(i * cadence));
            }
            assert_eq!(p.best(now + ms(failover - 1)), 0);
            if failover % cadence == 0 {
                p.sent_probe(0, now + ms(failover));
                p.record(1, ms(rtt + 4), now + ms(failover));
            }
            assert_eq!(p.best(now + ms(failover)), 1);
            assert!(!p.has_secondary(now + ms(failover)));
            assert_eq!(p.best(now + ms(2_000)), 0);
        }
    }

    #[test]
    fn close_rtt_does_not_flap_and_queued_primary_yields_immediately() {
        let now = Instant::now();
        let mut p = Policy::default();
        for _ in 0..10 {
            sample(&mut p, now, &[20, 19]);
        }
        assert_eq!(p.best(now), 0);
        p.record(0, ms(38), now);
        assert_eq!(p.best(now), 1);
        assert_eq!(
            p.route(Class::Repair, 20, now),
            Route {
                primary: 1,
                duplicate: None
            }
        );
        assert_eq!(video_counts(&mut p, now, 100), [0, 100, 0, 0]);
    }

    #[test]
    fn small_packets_use_only_the_two_best_close_paths() {
        let now = Instant::now();
        let mut p = Policy::default();
        sample(&mut p, now, &[12, 18, 13, 46]);
        for (class, size) in [
            (Class::Control, 512),
            (Class::Feedback, 1536),
            (Class::Ack, 128),
        ] {
            assert_eq!(
                p.route(class, size, now),
                Route {
                    primary: 0,
                    duplicate: Some(2)
                }
            );
            assert_eq!(p.route(class, size + 1, now).duplicate, None);
        }
        for class in [Class::Audio, Class::Bulk, Class::Repair, Class::Video] {
            assert_eq!(p.route(class, 1, now).duplicate, None);
        }
        p.failed(1, now);
        p.failed(2, now);
        assert!(!p.has_secondary(now));
        assert_eq!(p.route(Class::Control, 128, now).duplicate, None);
    }

    #[test]
    fn only_video_earns_bounded_repair_copies_and_never_spends_control_credit() {
        let now = Instant::now();
        let mut p = Policy::default();
        for _ in 0..10 {
            sample(&mut p, now, &[20, 20]);
        }
        assert_eq!(p.route(Class::VideoRepair, 1000, now).duplicate, None);
        video_counts(&mut p, now, 12);
        assert_eq!(p.route(Class::VideoRepair, 1000, now).duplicate, Some(1));
        assert_eq!(p.route(Class::VideoRepair, 1000, now).duplicate, None);
        video_counts(&mut p, now, 100);
        for _ in 0..3 {
            assert_eq!(p.route(Class::VideoRepair, 1000, now).duplicate, Some(1));
        }
        assert_eq!(p.route(Class::VideoRepair, 1000, now).duplicate, None);
        assert_eq!(p.route(Class::Control, 512, now).duplicate, Some(1));
        p.large_probe(1, false);
        assert_eq!(
            p.route(Class::VideoRepair, 1000, now + ms(25)).duplicate,
            None
        );
        p.large_probe(1, true);
        assert_eq!(
            p.route(Class::VideoRepair, 1000, now + ms(25)).duplicate,
            Some(1)
        );
        video_counts(&mut p, now, 20);
        p.record(1, ms(36), now + ms(26));
        assert_eq!(
            p.route(Class::VideoRepair, 1000, now + ms(26)).duplicate,
            None
        );
    }

    #[test]
    fn duplicate_budget_limits_tiny_bursts_and_reserves_acks() {
        let now = Instant::now();
        let mut p = Policy::default();
        sample(&mut p, now, &[1, 2]);
        for _ in 0..64 {
            assert_eq!(p.route(Class::Control, 1, now).duplicate, Some(1));
        }
        assert_eq!(p.route(Class::Control, 1, now).duplicate, None);
        for _ in 0..4 {
            assert_eq!(p.route(Class::Ack, 128, now).duplicate, Some(1));
        }
        assert_eq!(p.route(Class::Ack, 128, now + ms(24)).duplicate, None);
        assert_eq!(p.route(Class::Ack, 128, now + ms(25)).duplicate, Some(1));
    }

    #[test]
    fn striping_ramps_with_clean_probes_and_stops_on_shared_queue_growth() {
        let now = Instant::now();
        let mut p = Policy::default();
        for _ in 0..2 {
            sample(&mut p, now, &[12, 12, 12, 16]);
        }
        assert_eq!(video_counts(&mut p, now, 100), [100, 0, 0, 0]);
        sample(&mut p, now, &[12, 12, 12, 16]);
        assert_eq!(video_counts(&mut p, now, 100), [80, 10, 10, 0]);
        for _ in 0..7 {
            sample(&mut p, now, &[12, 12, 12, 16]);
        }
        assert_eq!(video_counts(&mut p, now, 300), [100, 100, 100, 0]);
        for _ in 0..5 {
            sample(&mut p, now, &[17, 17, 17, 21]);
        }
        let primary = p.best(now);
        assert_eq!(video_counts(&mut p, now, 100)[primary], 100);
        assert!(!p.has_secondary(now));
    }

    #[test]
    fn a_short_serialization_burst_slows_video_without_collapsing_a_proven_split() {
        let now = Instant::now();
        let mut p = Policy::default();
        for _ in 0..10 {
            sample(&mut p, now, &[30, 30]);
        }
        video_counts(&mut p, now, 100);
        sample(&mut p, now, &[42, 42]);
        assert_eq!(p.video_burst(), 4);
        assert_eq!(video_counts(&mut p, now, 100), [50, 50, 0, 0]);
        assert!(!p.has_secondary(now));
        sample(&mut p, now + ms(50), &[40, 40]);
        assert_eq!(p.video_burst(), 2);
        sample(&mut p, now + ms(300), &[30, 30]);
        sample(&mut p, now + ms(550), &[30, 30]);
        assert!(p.video_burst() > 2);
    }

    #[test]
    fn full_size_probe_waits_for_long_round_trips_but_detects_short_path_loss_quickly() {
        let now = Instant::now();
        let mut p = Policy::default();
        assert_eq!(p.large_probe_timeout(0), ms(2000));
        sample(&mut p, now, &[300, 20]);
        assert_eq!(p.large_probe_timeout(0), ms(600));
        assert_eq!(p.large_probe_timeout(1), ms(250));
        p.record(0, ms(440), now);
        assert_eq!(p.large_probe_timeout(0), ms(880));
    }

    #[test]
    fn unused_slow_path_cannot_throttle_video_and_tiny_pongs_do_not_clear_large_loss() {
        let now = Instant::now();
        let mut p = Policy::default();
        for _ in 0..10 {
            sample(&mut p, now, &[20, 70]);
        }
        assert_eq!(video_counts(&mut p, now, 100), [100, 0, 0, 0]);
        p.record(1, ms(90), now);
        assert_eq!(p.video_burst(), 8);
        p.large_probe(0, false);
        p.large_probe(0, false);
        p.record(0, ms(20), now);
        assert_eq!(p.route(Class::Repair, 1060, now).primary, 1);
        assert_eq!(p.route(Class::Video, 1060, now).primary, 1);
        p.large_probe(0, true);
        assert_eq!(p.route(Class::Video, 1060, now).primary, 0);
    }

    #[test]
    fn weights_apply_to_bytes_and_cover_all_four_paths() {
        let now = Instant::now();
        let mut p = Policy::default();
        for _ in 0..10 {
            sample(&mut p, now, &[30, 30, 31, 32]);
        }
        let mut totals = [0usize; PATHS];
        for len in [1081, 89, 1081, 34].iter().copied().cycle().take(2000) {
            totals[p.route(Class::Video, len, now).primary] += len;
        }
        for (i, weight) in [8, 8, 7, 6].iter().copied().enumerate() {
            let expected = totals.iter().sum::<usize>() * weight / 29;
            assert!(totals[i].abs_diff(expected) <= 1081, "{:?}", totals);
        }
    }
}
