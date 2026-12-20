use super::*;

fn session() -> VideoQoS {
    let mut qos = VideoQoS::quality_first();
    qos.test_now = Some(Instant::now());
    qos.on_connection_open(1);
    for name in ["fast", "slow"] {
        qos.new_display(name.into());
        qos.set_support_changing_quality(name, true);
    }
    qos
}

fn feed(qos: &mut VideoQoS, id: i32, delay: u32) {
    for _ in 0..3 {
        qos.user_network_delay(id, delay);
    }
    for _ in 0..8 {
        qos.qf_report_encode(
            "fast",
            Duration::from_millis(2),
            Some(Duration::from_millis(16)),
        );
        qos.qf_report_encode(
            "slow",
            Duration::from_millis(20),
            Some(Duration::from_millis(100)),
        );
    }
}

#[test]
fn displays_adapt_independently_on_lan_and_wan() {
    for baseline in [1, 80, 250, 500] {
        let mut qos = session();
        feed(&mut qos, 1, baseline);
        // The base now carries the upward probe; the slow display only lacks the
        // extra compute boost, so compare against the session base, not BR_BEST.
        let base = qos.ratio();
        assert!(qos.qf_quality_for_display("fast") > base);
        assert_eq!(qos.qf_quality_for_display("slow"), base);
        assert_eq!(qos.spf(), Duration::ZERO);
    }
}

#[test]
fn unknown_or_congested_viewer_blocks_extra_quality_until_departure() {
    let mut qos = session();
    feed(&mut qos, 1, 10);
    assert!(qos.qf_quality_for_display("fast") > BR_BEST);
    qos.on_connection_open(2);
    let base = qos.ratio();
    assert_eq!(qos.qf_quality_for_display("fast"), base);
    feed(&mut qos, 2, 20);
    qos.user_network_delay(2, 100);
    assert!(qos.qf_static_quality("fast", BR_BEST).is_none());
    qos.on_connection_close(2);
    qos.advance_ms(5001);
    feed(&mut qos, 1, 10);
    assert!(qos.qf_quality_for_display("fast") > BR_BEST);
}

#[test]
fn pressure_withdraws_only_enhancement_before_emergency_valve() {
    let mut qos = session();
    feed(&mut qos, 1, 10);
    assert!(qos.qf_quality_for_display("fast") > BR_BEST);
    qos.user_network_delay(1, 70);
    assert_eq!(qos.qf_quality_for_display("fast"), BR_BEST);
    assert_eq!(qos.valve_steps, 0);
    assert_eq!(qos.spf(), Duration::ZERO);
}

#[test]
fn outstanding_probe_checks_use_each_viewers_baseline() {
    let mut qos = session();
    feed(&mut qos, 1, 200);
    qos.user_delay_response_elapsed(1, 230);
    assert!(qos.qf_quality_for_display("fast") > BR_BEST);
    qos.user_delay_response_elapsed(1, 250);
    assert_eq!(qos.qf_quality_for_display("fast"), BR_BEST);
}

#[test]
fn compression_spends_spare_compute_only_with_current_pressure() {
    let mut qos = session();
    feed(&mut qos, 1, 10);
    assert_eq!(qos.qf_compression_speed("fast", 6, 6, 0.1, 2.0), 6);
    qos.user_network_delay(1, 70);
    assert_eq!(qos.qf_compression_speed("fast", 7, 6, 0.1, 2.0), 6);
    assert_eq!(qos.qf_compression_speed("fast", 7, 6, 0.1, 2.0), 6);
    assert_eq!(qos.qf_compression_speed("slow", 6, 6, 0.1, 2.0), 6);
    assert_eq!(qos.qf_compression_speed("fast", 5, 6, 0.9, 10.0), 7);
    qos.input_activity.note();
    assert_eq!(qos.qf_compression_speed("fast", 5, 5, 0.1, 2.0), 7);
}

#[test]
fn input_pauses_new_probes_and_static_work() {
    let mut qos = session();
    feed(&mut qos, 1, 10);
    let quality = qos.qf_quality_for_display("fast");
    qos.input_activity.note();
    qos.advance_ms(1000);
    feed(&mut qos, 1, 10);
    assert_eq!(qos.qf_quality_for_display("fast"), quality);
    assert!(qos.qf_static_quality("fast", quality).is_none());
}

#[test]
fn unsupported_manual_and_legacy_paths_keep_their_bounds() {
    let mut qos = session();
    feed(&mut qos, 1, 10);
    qos.set_support_changing_quality("fast", false);
    assert_eq!(qos.qf_quality_for_display("fast"), BR_BEST);
    assert!(qos.qf_static_quality("fast", BR_BEST).is_none());
    qos.set_support_changing_quality("fast", true);
    qos.user_image_quality(1, 200 << 8);
    assert_eq!(qos.qf_quality_for_display("fast"), 4.0);
    assert_eq!(qos.qf_static_quality("fast", 4.0), Some(4.0));
    let mut legacy = VideoQoS::default();
    let before = legacy.ratio();
    legacy.qf_report_encode("fast", Duration::from_secs(1), None);
    assert_eq!(legacy.qf_quality_for_display("fast"), before);
    assert_eq!(legacy.qf_compression_speed("fast", 6, 6, 1.0, 100.0), 6);
    assert_eq!(legacy.qf_static_quality("fast", 0.5), Some(2.0));
}

#[test]
fn every_viewer_must_answer_after_each_quality_probe() {
    let mut qos = session();
    qos.on_connection_open(2);
    feed(&mut qos, 1, 10);
    feed(&mut qos, 2, 100);
    let initial = qos.qf_quality_for_display("fast");
    qos.advance_ms(1000);
    feed(&mut qos, 1, 10);
    assert_eq!(qos.qf_quality_for_display("fast"), initial);
    feed(&mut qos, 2, 100);
    assert!(qos.qf_quality_for_display("fast") > initial);
}

#[test]
fn a_still_screen_is_repaired_to_the_static_floor_even_without_spare_compute() {
    // Clean delivery, but a slow encoder: the extra budget is withdrawn, and the
    // still picture still gets the static repair floor immediately.
    let mut qos = session();
    for _ in 0..3 {
        qos.user_network_delay(1, 10);
    }
    for _ in 0..8 {
        qos.qf_report_encode(
            "fast",
            Duration::from_millis(20),
            Some(Duration::from_millis(16)),
        );
    }
    let base = qos.ratio();
    let target = qos
        .qf_static_quality("fast", base)
        .expect("a clean path must repair a still picture");
    assert!(
        target >= scrap::performance::STATIC_QUALITY,
        "static repair fell below the floor: {target}"
    );
}

#[test]
fn an_explicit_lower_quality_caps_the_static_repair_at_its_floor() {
    // Choosing Low (or any explicit setting other than Best) is a bandwidth cap.
    // The probe refuses it, and the still-picture repair must not climb toward the
    // probe ceiling; the static floor itself still applies.
    let mut qos = session();
    qos.store_bitrate(12_545);
    qos.user_image_quality(1, ImageQuality::Low.value());
    feed(&mut qos, 1, 10);
    let base = qos.ratio();
    let target = qos
        .qf_static_quality("fast", base)
        .expect("the static floor still applies to an explicit choice");
    assert_eq!(target, scrap::performance::STATIC_QUALITY);
}

#[test]
fn a_still_screen_cannot_earn_upward_probe_steps() {
    // Refresh frames of a still picture are tiny; a clean delay over them says
    // nothing about the capacity that a moving picture needs.
    let mut qos = session();
    qos.store_bitrate(12_545);
    qos.qf_report_cadence(16, 30);
    for _ in 0..12 {
        qos.user_network_delay(1, 10);
    }
    assert_eq!(
        qos.ratio(),
        BR_BEST,
        "a still screen must not raise the motion rate"
    );
}

#[test]
fn a_moving_screen_lets_the_static_repair_spend_its_proven_rate() {
    let mut qos = session();
    qos.store_bitrate(12_545);
    for _ in 0..12 {
        qos.qf_report_cadence(60, 0);
        qos.user_network_delay(1, 10);
    }
    let proven = qos.ratio();
    assert!(proven > BR_BEST, "a moving clean path probes upward: {proven}");
    let target = qos
        .qf_static_quality("fast", proven)
        .expect("a clean path must repair a still picture");
    assert!(
        target <= proven + f32::EPSILON,
        "the repair exceeded the motion-proven rate: target {target}, proven {proven}"
    );
    assert!(target >= scrap::performance::STATIC_QUALITY);
}

#[test]
fn a_drained_desktop_repairs_between_probes_without_reopening_motion() {
    let mut qos = session();
    qos.enable_desktop_receipts(1);
    qos.start_desktop_budget(7680, 2160, scrap::CodecFormat::H265);
    for delay in [20, 489, 348] {
        qos.advance_ms(1000);
        qos.user_network_delay(1, delay);
    }
    let cap = qos.ratio();
    let motion = qos.live_desktop_quality(cap);
    assert!(cap < BR_BEST);
    for second in 1..=3 {
        qos.advance_ms(1000);
        qos.user_network_delay(1, 20);
        let target = qos.qf_static_quality("fast", motion);
        assert_eq!(target, (second == 3).then_some(scrap::performance::STATIC_QUALITY));
        assert_eq!(qos.qf_static_quality("fast", motion), None);
    }
    assert_eq!(qos.ratio(), cap);
    assert_eq!(qos.live_desktop_quality(cap), motion);
    qos.on_connection_open(2);
    qos.enable_desktop_receipts(2);
    qos.advance_ms(1000);
    qos.user_network_delay(1, 20);
    assert_eq!(qos.qf_static_quality("fast", motion), None);
    feed(&mut qos, 2, 40);
    assert!(qos.qf_static_quality("fast", motion).is_some());
    qos.advance_ms(1000);
    qos.user_network_delay(1, 20);
    assert_eq!(qos.qf_static_quality("fast", motion), None);
    qos.user_network_delay(2, 40);
    qos.desktop_backlog(1);
    assert_eq!(qos.qf_static_quality("fast", motion), None);
    feed(&mut qos, 1, 20);
    qos.advance_ms(4000);
    assert_eq!(qos.qf_static_quality("fast", motion), None);
}

#[test]
fn still_desktop_reaches_full_quality_without_raising_the_motion_rate() {
    let mut qos = session();
    qos.enable_desktop_receipts(1);
    feed(&mut qos, 1, 10);
    let motion = qos.live_desktop_quality(8.0);
    assert!(motion < scrap::performance::STATIC_QUALITY);
    let still = qos.qf_static_quality("fast", motion).unwrap();
    assert!(still >= scrap::performance::STATIC_QUALITY);
    assert_eq!(scrap::performance::refinement_quantizer(still), 0);
    assert_eq!(qos.live_desktop_quality(8.0), motion);
}
