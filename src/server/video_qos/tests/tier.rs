//! 默认帧率策略的行为证明：默认目标就是最高档 60Hz，与分辨率和内容无关；
//! 静止零流量由采集层保证（不在此处测试）；网络确认阶梯与显式 custom-fps
//! 优先级保持原语义。

use super::*;

#[test]
fn default_viewer_reaches_60_on_a_clean_link() {
    // No display reports, no content assumptions: the default ceiling is the
    // high tier and the network ladder climbs a clean viewer to it.
    let mut qos = VideoQoS::default();
    qos.advance_ms(2000);
    qos.users.insert(1, UserData::default());
    let mut seconds = 0;
    while qos.fps() < FPS_TIER_HIGH {
        qos.advance_ms(1000);
        qos.user_network_delay(1, 10);
        seconds += 1;
        assert!(seconds < 60, "growth stalled at {}", qos.fps());
    }
    assert_eq!(qos.fps(), FPS_TIER_HIGH);
}

#[test]
fn quiet_content_keeps_the_default_cap() {
    // The cap is not content-driven: a fully static screen keeps the 60Hz
    // ceiling (nothing is sent anyway), so the next change starts from it.
    let mut qos = VideoQoS::default();
    qos.advance_ms(2000);
    qos.users.insert(1, UserData::default());
    qos.new_display("quiet".to_owned());
    for _ in 0..10 {
        qos.advance_ms(1000);
        qos.user_network_delay(1, 10);
        qos.update_display_data("quiet", 0);
    }
    assert_eq!(qos.fps(), FPS_TIER_HIGH);
}

#[test]
fn explicit_lower_custom_fps_still_wins() {
    let mut qos = VideoQoS::default();
    qos.advance_ms(2000);
    qos.users.insert(1, UserData::default());
    qos.user_custom_fps(1, FPS);
    for _ in 0..30 {
        qos.advance_ms(1000);
        qos.user_network_delay(1, 10);
    }
    assert_eq!(qos.fps(), FPS, "an explicit 30 is honored, never lifted");
}

#[test]
fn explicit_higher_custom_fps_survives_everything() {
    let mut qos = VideoQoS::default();
    qos.advance_ms(2000);
    qos.users.insert(1, UserData::default());
    qos.user_custom_fps(1, MAX_FPS);
    for _ in 0..40 {
        qos.advance_ms(1000);
        qos.user_network_delay(1, 10);
    }
    assert_eq!(qos.fps(), MAX_FPS, "custom 120 is reachable and kept");
}

#[test]
fn congested_viewer_keeps_the_stream_below_the_cap() {
    let mut qos = VideoQoS::default();
    qos.advance_ms(2000);
    qos.users.insert(1, UserData::default());
    qos.users.insert(2, UserData::default());
    // Viewer 1 clean and fast; viewer 2's probe never comes back.
    for _ in 0..30 {
        qos.advance_ms(1000);
        qos.user_network_delay(1, 10);
        qos.user_delay_response_elapsed(2, 3001);
    }
    assert!(
        qos.fps() < FPS_TIER_HIGH,
        "the slowest viewer governs, not the default cap: {}",
        qos.fps()
    );
}

#[test]
fn comparison_frame_rate_vs_upstream_default() {
    // 基准对比：干净网络下，原版默认（固定 30 上限）vs 本版（默认最高档）。
    let mut upstream = VideoQoS::default();
    upstream.advance_ms(2000);
    upstream.users.insert(
        1,
        UserData {
            custom_fps: Some(FPS), // the old fixed default
            ..Default::default()
        },
    );
    let mut modified = VideoQoS::default();
    modified.advance_ms(2000);
    modified.users.insert(1, UserData::default());

    let mut up_sum = 0u32;
    let mut mod_sum = 0u32;
    const SECONDS: u32 = 60;
    for _ in 0..SECONDS {
        upstream.advance_ms(1000);
        upstream.user_network_delay(1, 10);
        modified.advance_ms(1000);
        modified.user_network_delay(1, 10);
        up_sum += upstream.fps();
        mod_sum += modified.fps();
    }
    let up_avg = up_sum as f64 / SECONDS as f64;
    let mod_avg = mod_sum as f64 / SECONDS as f64;
    println!("原版默认: 稳态 {} fps, 平均 {up_avg:.1} fps", FPS);
    println!("本版默认: 稳态 {} fps, 平均 {mod_avg:.1} fps", FPS_TIER_HIGH);
    assert_eq!(upstream.fps(), FPS);
    assert_eq!(modified.fps(), FPS_TIER_HIGH);
    assert!(mod_avg > up_avg * 1.5);
}
