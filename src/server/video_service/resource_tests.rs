use super::*;

#[cfg(all(windows, feature = "vram"))]
#[test]
fn idle_readback_retries_are_bounded_and_never_spin() {
    let start = Instant::now();
    let mut state = IdleDetail::Waiting(start);
    let mut now = start + Duration::from_millis(600);
    for delay in [80, 160] {
        state.defer_readback(now);
        assert!(!state.due(now));
        now += Duration::from_millis(delay);
        assert!(state.due(now));
    }
    state.defer_readback(now);
    assert!(!state.due(now + Duration::from_secs(60)));
}

#[test]
fn static_quality_is_reused_and_restored_before_plain_frames() {
    use scrap::{codec::EncoderApi, EncodeYuvFormat};
    use std::{cell::RefCell, rc::Rc};

    #[derive(Default)]
    struct Calls {
        qualities: Vec<f32>,
        static_frame: bool,
        reject: Option<f32>,
        fixed_quality: bool,
    }
    struct RecordingEncoder(Rc<RefCell<Calls>>);
    impl EncoderApi for RecordingEncoder {
        fn set_quality(&mut self, target: f32) -> ResultType<()> {
            let mut calls = self.0.borrow_mut();
            calls.qualities.push(target);
            if calls.reject == Some(target) {
                bail!("driver rejected quality");
            }
            Ok(())
        }
        fn set_static_frame(&mut self, value: bool) { self.0.borrow_mut().static_frame = value; }
        fn support_changing_quality(&self) -> bool { !self.0.borrow().fixed_quality }
        fn new(_: EncoderCfg, _: bool) -> ResultType<Self> { unreachable!() }
        fn encode_to_message(&mut self, _: EncodeInput, _: i64) -> ResultType<VideoFrame> { unreachable!() }
        fn yuvfmt(&self) -> EncodeYuvFormat { unreachable!() }
        #[cfg(feature = "vram")]
        fn input_texture(&self) -> bool { unreachable!() }
        fn bitrate(&self) -> u32 { unreachable!() }
        fn latency_free(&self) -> bool { unreachable!() }
        fn is_hardware(&self) -> bool { unreachable!() }
        fn disable(&self) { unreachable!() }
    }

    let calls = Rc::new(RefCell::new(Calls::default()));
    let mut encoder = Encoder { codec: Box::new(RecordingEncoder(calls.clone())) };
    let mut setting = EncoderQuality::new(1.0);
    for _ in 0..5 {
        with_resource_quality(&mut encoder, &mut setting, 1.0, &StaticEncode::Enhance(2.0), |_| {
            assert!(calls.borrow().static_frame);
        });
        assert!(!calls.borrow().static_frame);
    }
    assert_eq!(calls.borrow().qualities, [2.0]);
    let final_pass = StaticEncode::Enhance(scrap::performance::STATIC_QUALITY);
    assert_eq!(final_pass.convergence_bytes(&encoder, setting.applied, 42), 42);
    assert!(setting.apply(&mut encoder, 1.0));
    assert_eq!(calls.borrow().qualities, [2.0, 1.0]);

    calls.borrow_mut().reject = Some(3.0);
    for _ in 0..5 {
        with_resource_quality(&mut encoder, &mut setting, 1.0, &StaticEncode::Enhance(3.0), |_| ());
    }
    assert_eq!(setting.applied, 1.0);
    assert_eq!(final_pass.convergence_bytes(&encoder, setting.applied, 42), 0);
    assert_eq!(calls.borrow().qualities, [2.0, 1.0, 3.0]);
    calls.borrow_mut().reject = None;
    setting.retry = Some((3.0, Instant::now()));
    let failed = with_resource_quality(&mut encoder, &mut setting, 1.0, &StaticEncode::Enhance(3.0), |_| -> ResultType<()> {
        bail!("frame failed")
    });
    assert!(failed.is_err());
    assert!(!calls.borrow().static_frame);
    assert_eq!(setting.applied, 3.0);

    calls.borrow_mut().reject = Some(1.5);
    let delivered = with_resource_quality(&mut encoder, &mut setting, 1.5, &StaticEncode::Plain, |_| {
        !calls.borrow().static_frame
    });
    assert!(delivered);
    assert_eq!(setting.applied, 3.0);
    calls.borrow_mut().reject = None;
    setting.retry = Some((1.5, Instant::now()));
    with_resource_quality(&mut encoder, &mut setting, 1.5, &StaticEncode::Plain, |_| {
        assert!(!calls.borrow().static_frame);
    });
    assert_eq!(setting.applied, 1.5);
    assert_eq!(calls.borrow().qualities, [2.0, 1.0, 3.0, 3.0, 1.5, 1.5]);
    calls.borrow_mut().fixed_quality = true;
    assert_eq!(final_pass.convergence_bytes(&encoder, setting.applied, 42), 42);
    calls.borrow_mut().fixed_quality = false;
    calls.borrow_mut().reject = Some(3.0);
    assert!(!setting.apply(&mut encoder, 3.0));
    assert!(!setting.apply(&mut encoder, 3.1));
    assert!(setting.apply(&mut encoder, 1.0));
}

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
    assert_eq!(motion.quality(begin, 8.0), scrap::codec::BR_BEST);
    assert_eq!(motion.quality(begin, scrap::codec::BR_BEST), scrap::codec::BR_BEST);
    assert_eq!(motion.quality(begin, 0.75), 0.75);
    assert_eq!(motion.quality(begin, 0.1), 0.1);
    motion.observe(begin + Duration::from_millis(5), || panic!("too soon to poll Windows again"));
    let last = begin + Duration::from_secs(40);
    motion.observe(last, || true);
    let repaint = last + Duration::from_millis(50);
    motion.observe(repaint, || false);
    assert_eq!(motion.quality(repaint, 8.0), scrap::codec::BR_BEST);
    let end = last + Duration::from_millis(250);
    assert!(motion.observe(end, || false));
    assert_eq!(motion.quality(end, 8.0), 8.0);
    assert!(!motion.observe(end + Duration::from_secs(1), || false));
}

#[cfg(all(windows, feature = "vram"))]
#[test]
fn idle_repair_survives_video_convergence_and_waits_for_a_healthy_link() {
    let start = Instant::now();
    let due = start + Duration::from_millis(600);
    let mut state = StaticRefreshState {
        live_desktop: true,
        detail: IdleDetail::Waiting(start),
        feedback: None,
        encoder_quality: EncoderQuality::new(1.5),
        window_motion: Default::default(),
        episode_refreshes: 1,
        last_refresh_bytes: 512,
        last_refresh: start,
        interval: Duration::from_secs(3),
        pending_frame: false,
        vpx_retry_at: None,
        latest_desktop: Some(Default::default()),
    };
    let refresh = StaticAction::Refresh;
    let unused = || panic!("no quality probe needed");
    assert!(matches!(plan_idle_work(&state, &refresh, false, start, unused), StaticEncode::Skip));
    assert!(matches!(plan_idle_work(&state, &refresh, true, due, unused), StaticEncode::Plain));
    assert!(matches!(plan_idle_work(&state, &refresh, false, due, || None), StaticEncode::Skip));
    state.window_motion.observe(due, || true);
    assert!(matches!(plan_idle_work(&state, &refresh, false, due, unused), StaticEncode::Skip));
    let idle = due + Duration::from_secs(1);
    for action in [&refresh, &StaticAction::Nothing] {
        assert!(matches!(plan_idle_work(&state, action, false, idle, || Some((3.0, 65536))), StaticEncode::Repair(65536)));
    }
    state.latest_desktop = None;
    assert!(matches!(plan_idle_work(&state, &refresh, false, idle, || Some((2.0, 0))),
        StaticEncode::Enhance(2.0)));
    state.detail = IdleDetail::Complete;
    let watchdog = idle + state.interval;
    assert!(matches!(plan_idle_work(&state, &refresh, false, watchdog, unused), StaticEncode::Skip));
    state.on_real_frame();
    assert!(matches!(state.detail, IdleDetail::Disabled));
    state.detail = IdleDetail::Waiting(start);
    state.interval = Duration::ZERO;
    assert!(matches!(plan_idle_work(&state, &StaticAction::Nothing, false, watchdog, unused), StaticEncode::Skip));
}

#[test]
fn oversized_ordered_refinement_waits_only_for_its_own_delivery_budget() {
    let start = Instant::now();
    let mut state = StaticRefreshState {
        live_desktop: true,
        #[cfg(all(windows, feature = "vram"))]
        detail: IdleDetail::Disabled,
        #[cfg(all(windows, feature = "vram"))]
        feedback: None,
        encoder_quality: EncoderQuality::new(1.5),
        window_motion: Default::default(),
        episode_refreshes: 1,
        last_refresh_bytes: 150_000,
        last_refresh: start,
        interval: Duration::from_secs(3),
        pending_frame: false,
        vpx_retry_at: None,
        latest_desktop: None,
    };
    let plan = |state: &StaticRefreshState, ms, budget| {
        plan_idle_work(state, &StaticAction::Refresh, false, start + Duration::from_millis(ms), || Some((8.0, budget)))
    };
    assert!(matches!(plan(&state, 149, 50_000), StaticEncode::Skip));
    assert!(matches!(plan(&state, 150, 50_000), StaticEncode::Enhance(8.0)));
    assert!(matches!(plan(&state, 200, 1), StaticEncode::Enhance(8.0)));
    assert!(matches!(plan(&state, 0, 150_000), StaticEncode::Enhance(8.0)));
    assert!(matches!(plan(&state, 0, 0), StaticEncode::Enhance(8.0)));
    assert!(matches!(plan_idle_work(&state, &StaticAction::Refresh, true, start, || unreachable!()), StaticEncode::Plain));
    state.live_desktop = false;
    assert!(matches!(plan(&state, 0, 1), StaticEncode::Enhance(8.0)));
    state.live_desktop = true;
    state.interval = Duration::from_millis(50);
    assert!(matches!(plan(&state, 50, 1), StaticEncode::Enhance(8.0)));
    state.on_real_frame();
    assert!(matches!(plan(&state, 0, 1), StaticEncode::Enhance(8.0)));
}

#[test]
fn new_subscriber_restarts_before_optional_refresh_can_be_deferred() {
    let sp = GenericService::new("r12-new-viewer-test".into(), true);
    let state = StaticRefreshState {
        live_desktop: false,
        #[cfg(all(windows, feature = "vram"))]
        detail: IdleDetail::Complete,
        #[cfg(all(windows, feature = "vram"))]
        feedback: None,
        encoder_quality: EncoderQuality::new(1.5),
        window_motion: Default::default(),
        episode_refreshes: 60,
        last_refresh_bytes: 1,
        last_refresh: Instant::now(),
        interval: Duration::from_secs(3),
        pending_frame: false,
        vpx_retry_at: None,
        latest_desktop: None,
    };
    assert!(matches!(
        plan_static_encode(&sp, &StaticAction::Nothing, false, 1.5, &state).unwrap(),
        StaticEncode::Skip
    ));
    #[cfg(all(windows, feature = "vram"))]
    {
        let start = Instant::now();
        let waiting = IdleDetail::Waiting(start);
        assert!(!waiting.due(start + Duration::from_millis(599)));
        assert!(waiting.due(start + Duration::from_millis(600)));
        assert!(matches!(plan_static_encode(&sp, &StaticAction::Refresh, false, 1.5, &state).unwrap(),
            StaticEncode::Skip));
        assert!(matches!(plan_static_encode(&sp, &StaticAction::Refresh, true, 1.5, &state).unwrap(),
            StaticEncode::Plain));
    }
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
    assert_eq!(motion.quality(wake, 3.0), scrap::codec::BR_BEST);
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
