use super::*;

fn measured(now: Instant, work: u64, period: u64) -> Budget {
    let mut budget = Budget::default();
    for _ in 0..8 {
        budget.observe(
            now,
            Duration::from_millis(work),
            Some(Duration::from_millis(period)),
        );
    }
    budget
}

#[test]
fn only_fresh_confirmed_delivery_permits_extra_work() {
    let now = Instant::now();
    let mut feedback = Feedback::default();
    assert!(feedback.ready_at(now).is_none());
    for step in 0..3 {
        feedback.observe(now + Duration::from_secs(step), 5, 15);
        assert_eq!(
            feedback.ready_at(now + Duration::from_secs(step)).is_some(),
            step == 2
        );
    }
    assert!(feedback.ready_at(now + Duration::from_secs(6)).is_none());
    feedback.observe(now + Duration::from_secs(6), 0, 15);
    assert!(feedback.ready_at(now + Duration::from_secs(6)).is_none());
}

#[test]
fn stable_slow_wan_is_not_congestion() {
    let now = Instant::now();
    let mut feedback = Feedback::default();
    for seconds in [0, 5, 10] {
        feedback.observe(now + Duration::from_secs(seconds), 0, 4000);
    }
    assert!(feedback.ready_at(now + Duration::from_secs(15)).is_some());
    assert!(!feedback.pressured(now + Duration::from_secs(15)));
    feedback.observe(now + Duration::from_secs(15), 50, 4000);
    assert!(feedback.ready_at(now + Duration::from_secs(15)).is_none());
    assert!(feedback.pressured(now + Duration::from_secs(15)));
}

#[test]
fn stalls_and_jitter_invalidate_clean_evidence() {
    let now = Instant::now();
    let mut feedback = Feedback::default();
    for _ in 0..3 {
        feedback.observe(now, 0, 10);
    }
    feedback.stalled();
    assert!(feedback.ready_at(now).is_none());
    assert!(feedback.pressured(now));
    feedback.observe(now, 25, 10);
    assert!(!feedback.pressured(now));
    assert!(feedback.ready_at(now).is_none());
    assert!(!feedback.pressured(now + Duration::from_secs(10)));
}

#[test]
fn growth_needs_new_feedback_after_each_probe() {
    let now = Instant::now();
    let mut budget = measured(now, 2, 16);
    assert_eq!(budget.boost(now, Some(now), false, false), 0.1);
    for ms in [1, 500, 1000, 2000] {
        let t = now + Duration::from_millis(ms);
        budget.observe(t, Duration::from_millis(2), None);
        assert_eq!(budget.boost(t, Some(now), false, false), 0.1);
    }
    let t = now + Duration::from_secs(2);
    assert_eq!(budget.boost(t, Some(t), false, false), 0.2);
    for step in 3..=20 {
        let t = now + Duration::from_secs(step);
        budget.observe(t, Duration::from_millis(2), None);
        assert!(budget.boost(t, Some(t), false, false) <= 1.0);
    }
    assert_eq!(budget.steps, 10);
}

#[test]
fn compute_and_delivery_matrix_never_spends_missing_resources() {
    let now = Instant::now();
    for fast_cpu in [false, true] {
        for fast_delivery in [false, true] {
            let mut budget = measured(now, if fast_cpu { 2 } else { 20 }, 16);
            let gain = budget.boost(now, fast_delivery.then_some(now), false, false);
            assert_eq!(gain > 0.0, fast_cpu && fast_delivery);
        }
    }
    let mut deceptive = measured(now, 10, 200);
    assert_eq!(
        deceptive.boost(now, Some(now), false, false),
        0.0,
        "network backpressure is not permission for slow encoding"
    );
    let mut high_refresh = measured(now, 2, 2);
    assert_eq!(high_refresh.boost(now, Some(now), false, false), 0.0);
}

#[test]
fn overload_withdraws_immediately_and_recovery_has_cooldown() {
    let now = Instant::now();
    let mut budget = measured(now, 2, 16);
    assert!(budget.boost(now, Some(now), false, false) > 0.0);
    budget.observe(now, Duration::from_millis(9), None);
    assert_eq!(budget.boost(now, Some(now), false, false), 0.0);
    for ms in [100, 1000, 3000, 4999] {
        let t = now + Duration::from_millis(ms);
        for _ in 0..8 {
            budget.observe(t, Duration::from_millis(2), None);
        }
        assert_eq!(budget.boost(t, Some(t), false, false), 0.0);
    }
    let t = now + Duration::from_secs(5);
    budget.observe(t, Duration::from_millis(2), None);
    assert_eq!(budget.boost(t, Some(t), false, false), 0.1);
}

#[test]
fn interaction_freezes_growth_without_erasing_proven_quality() {
    let now = Instant::now();
    let mut budget = measured(now, 2, 16);
    assert_eq!(budget.boost(now, Some(now), false, true), 0.0);
    assert_eq!(budget.boost(now, Some(now), false, false), 0.1);
    let t = now + Duration::from_secs(1);
    assert_eq!(budget.boost(t, Some(t), false, true), 0.1);
    assert_eq!(
        budget.boost(t, Some(t), true, true),
        0.0,
        "actual pressure still wins during interaction"
    );
}

#[test]
fn idle_refinement_probes_gradually_and_waits_for_delivery() {
    let now = Instant::now();
    let mut budget = measured(now, 4, 16);
    assert_eq!(budget.refinement(now, now), Some(0.1));
    assert_eq!(
        budget.refinement(now + Duration::from_millis(50), now),
        None
    );
    let t = now + Duration::from_secs(1);
    assert_eq!(budget.refinement(t, t), Some(0.2));
    assert_eq!(
        budget.refinement(now + Duration::from_secs(5), t),
        None,
        "stale compute evidence needs an ordinary frame first"
    );
}

#[test]
fn spare_encode_time_brings_forward_static_detail_without_raising_motion_quality() {
    let start = Instant::now();
    let mut budget = measured(start, 2, 16);
    for probe in 1..=5u8 {
        let now = start + PROBE_INTERVAL * u32::from(probe - 1);
        budget.observe(now, Duration::from_millis(2), Some(Duration::from_millis(16)));
        assert_eq!(budget.refinement(now, now), Some(f32::from(probe * 2) / 10.0));
        assert_eq!(budget.refinement(now, now), None);
        assert_eq!(budget.boost(now, Some(now), false, false), f32::from(probe) / 10.0);
    }
    let now = start + PROBE_INTERVAL * 5;
    budget.observe(now, Duration::from_millis(9), Some(Duration::from_millis(16)));
    assert_eq!(budget.refinement(now, now), None);
}
