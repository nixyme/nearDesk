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
fn new_subscriber_restarts_before_optional_refresh_can_be_deferred() {
    let sp = GenericService::new("r12-new-viewer-test".into(), true);
    let state = StaticRefreshState {
        episode_refreshes: 60,
        last_refresh_bytes: 1,
        last_refresh: Instant::now(),
        interval: Duration::from_secs(3),
        pending_frame: false,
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
