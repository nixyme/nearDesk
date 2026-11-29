use super::*;

#[test]
fn mandatory_frames_and_watchdog_survive_enhancement_pressure() {
    for required in [false, true] {
        for watchdog in [false, true] {
            let plan = static_encode_plan(&StaticAction::Refresh, required, None, watchdog);
            assert_eq!(matches!(plan, StaticEncode::Plain), required || watchdog);
        }
    }
    assert!(matches!(
        static_encode_plan(&StaticAction::Burst, false, None, false),
        StaticEncode::Plain
    ));
    assert!(matches!(
        static_encode_plan(&StaticAction::Nothing, false, Some(2.0), true),
        StaticEncode::Skip
    ));
    assert!(matches!(
        static_encode_plan(&StaticAction::Nothing, true, None, false),
        StaticEncode::Plain
    ));
    assert!(
        matches!(static_encode_plan(&StaticAction::Refresh, false, Some(1.55), false), StaticEncode::Enhance(q) if q == 1.55)
    );
}

#[test]
fn desktop_drag_uses_motion_quality_through_the_final_repaint() {
    let mut motion = WindowMotion::default();
    let begin = Instant::now();
    assert_eq!(motion.quality(begin, 8.0), 8.0);
    motion.observe(begin, || true);
    assert_eq!(motion.quality(begin, 8.0), scrap::codec::BR_SPEED);
    assert_eq!(motion.quality(begin, 0.1), 0.1);
    motion.observe(begin + Duration::from_millis(5), || panic!("too soon to poll Windows again"));
    let last = begin + Duration::from_secs(40);
    motion.observe(last, || true);
    let repaint = last + Duration::from_millis(50);
    motion.observe(repaint, || false);
    assert_eq!(motion.quality(repaint, 8.0), scrap::codec::BR_SPEED);
    let end = last + Duration::from_millis(250);
    assert!(motion.observe(end, || false));
    assert_eq!(motion.quality(end, 8.0), 8.0);
    assert!(!motion.observe(end + Duration::from_secs(1), || false));
}

#[test]
fn new_subscriber_restarts_before_optional_refresh_can_be_deferred() {
    let sp = GenericService::new("r12-new-viewer-test".into(), true);
    let state = StaticRefreshState {
        live_desktop: false,
        quality_retry_at: None,
        window_motion: Default::default(),
        episode_refreshes: 60,
        last_refresh_bytes: 1,
        last_refresh: Instant::now(),
        interval: Duration::from_secs(3),
        pending_frame: false,
        latest_desktop: None,
    };
    assert!(matches!(
        plan_static_encode(&sp, &StaticAction::Nothing, false, 1.5, &state).unwrap(),
        StaticEncode::Skip
    ));
    sp.on_subscribe(ConnInner::new(12344, None, None));
    assert!(matches!(
        plan_static_encode(&sp, &StaticAction::Nothing, true, 1.5, &state).unwrap(),
        StaticEncode::Plain
    ));
    sp.on_subscribe(ConnInner::new(12345, None, None));
    let err = plan_static_encode(&sp, &StaticAction::Nothing, false, 1.5, &state)
        .err()
        .unwrap();
    assert_eq!(err.to_string(), "SWITCH");
}
#[test]
fn large_damage_limits_the_first_repaint_and_sustained_window_moves() {
    use scrap::DesktopDamage::{LargeMove, LargeRedraw, Other};
    let mut motion = WindowMotion::default();
    let start = Instant::now();
    assert!(!motion.on_picture(start, Other));
    let wake = start + Duration::from_millis(260);
    assert!(motion.on_picture(wake, LargeRedraw));
    assert_eq!(motion.quality(wake, 3.0), scrap::codec::BR_SPEED);
    // Continuous redraw alone can be video playback. It must not renew the cap.
    for i in 1..=20 {
        assert!(!motion.on_picture(wake + Duration::from_millis(i * 16), LargeRedraw));
    }
    let playing = wake + Duration::from_millis(320);
    assert_eq!(motion.quality(playing, 3.0), 3.0);
    assert!(motion.on_picture(playing, LargeMove));
    let end = playing + Duration::from_millis(220);
    assert!(motion.on_picture(end, LargeMove));
    assert_eq!(motion.quality(end + Duration::from_millis(200), 0.25), 0.25);
    assert_eq!(motion.quality(end + Duration::from_millis(250), 3.0), 3.0);
}
