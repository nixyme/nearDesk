use super::*;

#[test]
fn uncapped_from_first_frame_through_congestion_and_reconnect() {
    // The frame interval stays zero through everything. The ratio floor now
    // carries the latency valve: sustained excess or a long-outstanding probe
    // brakes the ratio (never below BR_SPEED), and closing the session resets
    // it, so a reconnect starts from the full floor again.
    let mut qos = VideoQoS::quality_first();
    for id in [1, 2] {
        qos.on_connection_open(id);
        qos.user_custom_fps(id, 30);
        qos.user_auto_adjust_fps(id, 5);
        for delay in [10, 800, 1500, 3000] {
            qos.user_network_delay(id, delay);
            qos.user_delay_response_elapsed(id, delay as u128 + 3000);
            assert_eq!(qos.spf(), Duration::ZERO);
            let ratio = qos.ratio();
            assert!(ratio <= BR_BEST && ratio >= BR_SPEED, "{ratio}");
        }
        // this journey ends fully braked (stall at 4.5 s engaged the emergency)
        assert_eq!(qos.ratio(), BR_SPEED);
    }
    qos.on_connection_close(1);
    qos.on_connection_close(2);
    assert_eq!(qos.spf(), Duration::ZERO);
    assert_eq!(qos.ratio(), BR_BEST, "closing the session resets the valve");
}

#[test]
fn latency_valve_brakes_ratio_but_never_the_interval() {
    let mut qos = VideoQoS::quality_first();
    qos.on_connection_open(1);
    for _ in 0..3 {
        qos.user_network_delay(1, 10);
    }
    assert_eq!(qos.ratio(), BR_BEST);
    // Isolated moderate spikes are forgiven; a 300 ms excess now triggers
    // the urgent jitter guard, which has separate gradual-recovery coverage.
    qos.user_network_delay(1, 250);
    qos.user_network_delay(1, 10);
    qos.user_network_delay(1, 270);
    assert_eq!(qos.ratio(), BR_BEST, "isolated moderate spikes never brake");
    // sustained confirmed excess steps down, floored at BR_SPEED
    for _ in 0..6 {
        qos.user_network_delay(1, 5000);
    }
    let braked = qos.ratio();
    assert!(braked < BR_BEST && braked >= BR_SPEED, "{braked}");
    assert_eq!(qos.spf(), Duration::ZERO, "braking never re-paces capture");
    // clean replies recover one step at a time back to the full floor
    for _ in 0..5 {
        qos.user_network_delay(1, 10);
    }
    assert!(qos.ratio() > braked, "first recovery step");
    for _ in 0..5 {
        qos.user_network_delay(1, 10);
    }
    assert_eq!(qos.ratio(), BR_BEST, "full recovery");
}

#[test]
fn latency_valve_emergency_on_long_stalled_probe() {
    let mut qos = VideoQoS::quality_first();
    qos.on_connection_open(1);
    for _ in 0..3 {
        qos.user_network_delay(1, 10);
    }
    qos.user_delay_response_elapsed(1, 3000);
    assert_eq!(qos.ratio(), BR_BEST, "3 s outstanding is not an emergency");
    qos.user_delay_response_elapsed(1, 4500);
    assert!(qos.ratio() < BR_BEST && qos.ratio() >= BR_SPEED);
    assert_eq!(qos.spf(), Duration::ZERO);
}

#[test]
fn latency_valve_ignores_a_stable_subsecond_rtt() {
    // A constant high RTT relearns the baseline: zero excess is not queue
    // growth, so the quality floor holds exactly as before.
    let mut qos = VideoQoS::quality_first();
    qos.on_connection_open(1);
    for _ in 0..20 {
        qos.user_network_delay(1, 500);
    }
    assert_eq!(qos.ratio(), BR_BEST);
}

#[test]
fn healthy_feedback_preserves_requested_quality() {
    let mut qos = VideoQoS::quality_first();
    qos.on_connection_open(1);
    qos.new_display("screen".into());
    qos.set_support_changing_quality("screen", true);
    qos.user_image_quality(1, ImageQuality::Low.value());
    for _ in 0..20 {
        qos.advance_ms(4000);
        qos.user_network_delay(1, 500);
        qos.update_display_data("screen", 360);
        assert_eq!(qos.spf(), Duration::ZERO);
        assert_eq!(qos.ratio(), BR_BEST);
    }
    qos.user_image_quality(1, 200 << 8);
    assert_eq!(qos.ratio(), 4.0, "higher manual quality is preserved");
}

#[test]
fn cadence_valve_defends_the_frame_floor() {
    // P1: delivery below the floor with a saturated loop (no idle ticks) steps
    // the valve down; three consecutive seconds confirm. Static content
    // (idle ticks present) and healthy rates never trigger.
    let mut qos = VideoQoS::quality_first();
    qos.on_connection_open(1);
    assert_eq!(qos.ratio(), BR_BEST);
    for _ in 0..2 {
        qos.qf_report_cadence(6, 0, 0);
        assert_eq!(qos.ratio(), BR_BEST, "two seconds do not confirm");
    }
    qos.qf_report_cadence(6, 0, 0);
    assert!(qos.ratio() < BR_BEST, "third saturated second steps down");
    assert_eq!(qos.spf(), Duration::ZERO);
    // static screen: low sends with idle ticks is the content's own rate
    qos.qf_report_cadence(2, 30, 0);
    assert!(qos.ratio() < BR_BEST, "static does not add steps");
    // healthy rate resets the confirmation counter
    qos.qf_report_cadence(60, 0, 0);
    qos.qf_report_cadence(6, 0, 0);
    qos.qf_report_cadence(6, 0, 0);
    // only two consecutive after the reset: no further step yet
    let before = qos.ratio();
    qos.qf_report_cadence(60, 0, 0);
    assert_eq!(qos.ratio(), before);
}

#[test]
fn input_activity_window_is_bounded() {
    // P0: the interaction window is a short sliding interval; stale input
    // must not hold the encoder in yielding mode forever.
    let mut qos = VideoQoS::quality_first();
    qos.on_connection_open(1);
    assert!(!qos.input_active());
    qos.input_activity.note();
    assert!(qos.input_active());
}

#[test]
fn input_remains_live_during_encoder_work_and_across_viewers() {
    let activity = InputActivity::default();
    let encoder = Mutex::new(VideoQoS::quality_first().with_input_activity(activity.clone()));
    let mut busy = encoder.lock().unwrap();
    busy.on_connection_open(1);
    busy.on_connection_open(2);
    let (done, noted) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            activity.note();
            done.send(()).unwrap();
        });
        noted.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(busy.input_active());
    });
    busy.on_connection_close(1);
    assert!(busy.input_active());
    busy.on_connection_close(2);
    assert!(!activity.active());
    busy.on_connection_open(3);
    activity.note();
    assert!(busy.input_active());
}

#[test]
fn explicit_best_spends_a_clean_links_headroom_but_a_chosen_cap_does_not() {
    // The client sends Best by default. On a fast LAN that choice should let the
    // picture use the spare bandwidth instead of pinning it at BR_BEST; a lower
    // or custom choice is a real ceiling and must never be probed.
    let mut qos = VideoQoS::quality_first();
    qos.on_connection_open(1);
    qos.user_image_quality(1, ImageQuality::Best.value());
    qos.store_bitrate(12_545);
    let start = qos.ratio();
    assert_eq!(start, BR_BEST);
    for _ in 0..30 {
        qos.advance_ms(1000);
        qos.user_network_delay(1, 10);
    }
    assert!(
        qos.ratio() > start,
        "Best must use clean-link headroom, got {}",
        qos.ratio()
    );

    // A custom ratio pins the result even on the same clean path.
    qos.user_image_quality(1, 200 << 8);
    let pinned = qos.ratio();
    for _ in 0..30 {
        qos.advance_ms(1000);
        qos.user_network_delay(1, 10);
    }
    assert_eq!(qos.ratio(), pinned);
}

#[test]
fn an_already_queueing_path_earns_no_upward_step() {
    let mut qos = VideoQoS::quality_first();
    qos.on_connection_open(1);
    qos.user_image_quality(1, ImageQuality::Best.value());
    // Learn the path's floor while no encoder exists, so the probe is off.
    for _ in 0..20 {
        qos.advance_ms(1000);
        qos.user_network_delay(1, 20);
    }
    qos.store_bitrate(12_545);
    let start = qos.ratio();
    for _ in 0..30 {
        qos.advance_ms(1000);
        // A stable 100 ms excess over the learned baseline is a queue, not headroom.
        qos.user_network_delay(1, 120);
    }
    assert!(
        qos.ratio() <= start,
        "a queueing path must not be probed upward, got {}",
        qos.ratio()
    );
}

#[test]
fn a_high_resolution_clean_link_can_use_more_than_the_1080p_ceiling() {
    // A 4K hardware encoder at ratio 1.5 reports about 57 Mbps. The 1080p-1440p
    // 40 Mbps ceiling would pin it below 2.0; the same clarity target needs more bits
    // at 4K, so the ceiling scales with the base rate while the receipts stay the gate.
    let mut qos = VideoQoS::quality_first();
    qos.on_connection_open(1);
    qos.user_image_quality(1, ImageQuality::Best.value());
    qos.store_bitrate(57_000);
    for _ in 0..30 {
        qos.advance_ms(1000);
        qos.user_network_delay(1, 10);
    }
    let ratio = qos.ratio();
    assert!(
        ratio > 2.0,
        "a 4K clean link must be allowed past the 1080p ceiling, got {ratio}"
    );
    assert!(ratio <= 4.0 + f32::EPSILON, "probe exceeded its base multiple: {ratio}");
}
