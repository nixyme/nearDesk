//! Opt-in live check. Use the regular client login and decoder, with no input,
//! clipboard, snapshots or recording. Only timing and frame counters leave the loop.
use super::*;
use hbb_common::config::{PeerConfig, APP_NAME};
use std::time::Instant;

// Read the same 24-bit optical counter as the composed-frame benchmark. Only
// the counter and timestamps are retained, never the desktop around it.
fn counter(rgb: &scrap::ImageRgb) -> Option<u32> {
    if rgb.w < 296 || rgb.h < 32 {
        return None;
    }
    let stride = rgb.raw.len() / rgb.h;
    let sample = |x: usize, y: usize| {
        let i = (8 + y) * stride + (8 + x) * 4;
        rgb.raw.get(i..i + 3)
    };
    let red = sample(72, 2)?;
    let green = sample(216, 2)?;
    if red[1] > 100 || red[0].max(red[2]) < 150 || green[1] < 150 {
        return None;
    }
    let mut id = 0u32;
    for bit in 0..24 {
        let x = bit * 12 + 6;
        let a = sample(x, 8)?[1];
        let b = sample(x, 18)?[1];
        if a.abs_diff(b) < 100 {
            return None;
        }
        id = (id << 1) | u32::from(a > b);
    }
    Some(id)
}

#[tokio::test]
#[ignore = "opens a read-only desktop session to an explicitly selected paired test device"]
async fn paired_first_picture_and_control_rtt() {
    let id = std::env::var("NEARDESK_TEST_CONTACT_ID").expect("select a paired test device");
    assert!((6..=16).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()));
    assert_eq!(
        std::env::var("RUSTDESK_APP_NAME").as_deref(),
        Ok("NearDesk")
    );
    *APP_NAME.write().unwrap() = "NearDesk".into();
    assert!(PeerConfig::exists(&id) && client::has_background_file_credential(&id));
    let key = crate::get_key(false).await;
    let token = LocalConfig::get_option("access_token");
    let mut handler = LoginConfigHandler::default();
    handler.initialize(
        id.clone(),
        ConnType::DEFAULT_CONN,
        None,
        false,
        None,
        None,
        None,
    );
    let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
    let interface = Headless {
        handler: Arc::new(RwLock::new(handler)),
        sender,
        profile: None,
        ssh_peer_pin: None,
        login_detail: Default::default(),
        cancelled: Default::default(),
    };
    let start = Instant::now();
    #[cfg(all(feature = "flutter", feature = "vram"))]
    let prepare = std::env::var("NEARDESK_TEST_NO_WARMUP").as_deref() != Ok("1");
    #[cfg(all(feature = "flutter", feature = "vram"))]
    let mut warmup = if prepare {
        client::decoder_warmup::Warmup::on_dial(&interface.handler.read().unwrap())
    } else {
        None
    };
    let dial = Client::start(&id, &key, &token, ConnType::DEFAULT_CONN, interface.clone());
    // Compare the ordinary path with a fresh direct dial without changing
    // standby policy or consuming the user's existing warm connection.
    let dial = async {
        if std::env::var("NEARDESK_TEST_FRESH").as_deref() == Ok("1") {
            crate::agent_bridge::standby::BACKGROUND
                .scope((), dial)
                .await
        } else {
            dial.await
        }
    };
    let ((mut peer, direct, _, _kcp, route), _) =
        tokio::time::timeout(Duration::from_secs(25), dial)
            .await
            .expect("dial timeout")
            .expect("dial failed");
    assert!(direct && peer.is_secured());
    if let Stream::Nearlink(link) = &peer {
        let family = match link.link().peer_addr().ip() {
            std::net::IpAddr::V6(ip) if ip.segments()[0] & 0xe000 == 0x2000 => "global-v6",
            std::net::IpAddr::V6(_) => "other-v6",
            std::net::IpAddr::V4(ip)
                if ip.is_private() || ip.is_loopback() || ip.is_link_local() =>
            {
                "local-v4"
            }
            std::net::IpAddr::V4(_) => "other-v4",
        };
        println!("desktop-test selected_endpoint={family}");
    } else if let Stream::Tcp(tcp) = &peer {
        if let Some(path) = tcp.network_path() {
            println!("desktop-test standby_path={path}");
        }
    }
    println!(
        "desktop-test direct={} dial_ms={}",
        route.label(),
        start.elapsed().as_millis()
    );
    let mut challenged = false;
    let mut login = None;
    let mut decoder = None;
    let mut frames = 0;
    let mut outputs = 0;
    let motion = std::env::var("NEARDESK_TEST_MOTION").as_deref() == Ok("1");
    let mut counters = Vec::new();
    let mut region_frames = 0usize;
    let mut source_pts = Vec::new();
    let mut nonblack = 0;
    let mut rtts = Vec::new();
    let mut decode_times = Vec::new();
    let mut pending = None;
    // Full refresh is opt-in: it restarts capture even on a completely idle display.
    let refresh = std::env::var("NEARDESK_TEST_REFRESH").as_deref() == Ok("1");
    let mut refresh_sent = None;
    let mut recoveries = 0;
    let mut timer = tokio::time::interval(Duration::from_millis(200));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = interface.cancelled.notified() => panic!("login requires attention"),
            _ = timer.tick() => {
                assert!(start.elapsed() < Duration::from_secs(25), "session timeout");
                let Some(since) = login else { continue };
                let elapsed = Instant::now().duration_since(since);
                if elapsed >= Duration::from_secs(12) { break; }
                if refresh && nonblack > 0 && refresh_sent.is_none() && recoveries < 5
                    && elapsed.as_secs() >= 2 * (recoveries + 1) {
                    refresh_sent = Some(Instant::now());
                    peer.send(&LoginConfigHandler::refresh()).await.unwrap();
                }
                if pending.is_none() {
                    let mut m = Message::new();
                    let tag = rtts.len() as i64 + 1;
                    m.set_test_delay(TestDelay { from_client: true, time: tag, ..Default::default() });
                    pending = Some((tag, Instant::now()));
                    peer.send(&m).await.unwrap();
                }
            }
            data = events.recv() => match data {
                Some(Data::Close) | None => panic!("session closed"),
                Some(Data::Message(m)) => peer.send(&m).await.unwrap(),
                _ => {}
            },
            bytes = peer.next() => {
                let bytes = bytes.expect("peer disconnected").unwrap();
                let received = start.elapsed();
                let msg = Message::parse_from_bytes(&bytes).unwrap();
                match msg.union {
                    Some(message::Union::Hash(hash)) => {
                        assert!(!challenged, "repeated challenge");
                        challenged = true;
                        interface.handler.write().unwrap().configure_read_only_measurement();
                        assert!(interface.handle_hash("", hash, &mut peer).await);
                    }
                    Some(message::Union::LoginResponse(response)) => {
                        let Some(login_response::Union::PeerInfo(info)) = response.union else { panic!("login not accepted") };
                        #[cfg(all(feature = "flutter", feature = "vram"))]
                        if prepare {
                            let early = warmup.is_some();
                            warmup = info.encoding.as_ref().and_then(|encoding| {
                                client::decoder_warmup::Warmup::on_login(warmup.take(), &interface.handler.read().unwrap(), info.current_display, encoding)
                            });
                            println!("desktop-test dial_preparation={early} confirmed={}", warmup.is_some());
                        }
                        login = Some(Instant::now());
                        println!("desktop-test login_ms={}", received.as_millis());
                    }
                    Some(message::Union::TestDelay(delay)) if delay.from_client => {
                        if let Some((tag, sent)) = pending.take() {
                            assert_eq!(delay.time, tag);
                            rtts.push(sent.elapsed().as_micros());
                        }
                    }
                    Some(message::Union::TestDelay(delay)) => interface.handle_test_delay(delay, &mut peer).await,
                    Some(message::Union::VideoFrame(v)) if login.is_some() && v.union.is_some() => {
                        if crate::desktop_blocks::regions::is_frame(&v) { region_frames += 1; continue; }
                        let format = scrap::CodecFormat::from(&v);
                        let handler = decoder.get_or_insert_with(|| {
                            #[cfg(all(feature = "flutter", feature = "vram"))]
                            { client::VideoHandler::first_picture(format, v.display as usize, true, warmup.take()) }
                            #[cfg(not(all(feature = "flutter", feature = "vram")))]
                            { client::VideoHandler::new(format, v.display as usize) }
                        });
                        frames += 1;
                        let mut receipt = Message::new();
                        receipt.mut_misc().set_video_received(true);
                        // Mirror the application's startup barrier. Further receipts
                        // overlap decoding once the initial attempt has completed.
                        if frames > 1 { peer.send(&receipt).await.unwrap(); }
                        let mut pixels = true;
                        let mut chroma = None;
                        let ready = start.elapsed();
                        let output = handler.handle_frame(&v, &mut pixels, &mut chroma);
                        let decoded = start.elapsed();
                        let utc = motion.then(std::time::SystemTime::now);
                        if frames == 1 {
                            peer.send(&receipt).await.unwrap();
                            println!("desktop-test first_key={} received_ms={} setup_us={} decode_us={} chroma={chroma:?} produced={}",
                                crate::latest_desktop::independent_picture(&v), received.as_millis(), (ready-received).as_micros(),
                                (decoded-ready).as_micros(), output.as_ref().is_ok_and(|o| *o));
                        }
                        if output.unwrap_or(false) {
                            outputs += 1;
                            if frames > 1 {
                                decode_times.push((decoded - ready).as_micros());
                            }
                            let rgb = &handler.rgb;
                            if let Some(utc) = utc.filter(|_| pixels) {
                                if let Some(id) = counter(rgb) {
                                    if let Some(frame) = v.h265s().frames.last() {
                                        source_pts.push((id, frame.pts));
                                    }
                                    let utc = utc.duration_since(std::time::UNIX_EPOCH).unwrap();
                                    counters.push((id, decoded.as_micros(), utc.as_nanos() / 100 + 116444736000000000,
                                        (decoded - received).as_micros(), bytes.len()));
                                }
                            }
                            let content = pixels && rgb.raw.chunks_exact(4).step_by(53)
                                .any(|pixel| pixel[..3].iter().any(|&n| n > 12));
                            if content { nonblack += 1; }
                            if content && crate::latest_desktop::independent_picture(&v) {
                                if let Some(sent) = refresh_sent.take() {
                                    recoveries += 1;
                                    println!("desktop-test refresh={recoveries} request_to_keyframe_decode_ms={}",
                                        decoded.saturating_sub(sent.duration_since(start)).as_millis());
                                }
                            }
                            if outputs == 1 || (content && nonblack == 1) {
                                println!("desktop-test codec={format:?} size={}x{} first_arrival_ms={} decoded_ms={} nonblack={content}",
                                    rgb.w, rgb.h, received.as_millis(), decoded.as_millis());
                            }
                        }
                    }
                    Some(message::Union::Misc(m)) if matches!(m.union, Some(misc::Union::CloseReason(_))) => panic!("session closed by peer"),
                    _ => {}
                }
            }
        }
    }
    drop(peer);
    if motion {
        for (id, pts) in source_pts {
            println!("desktop-pts {id},{pts}");
        }
        println!("desktop-test marker_samples={} region_frames={region_frames}", counters.len());
        for (id, us, utc, spent, bytes) in counters {
            println!("desktop-marker {id},{us},{utc},{spent},{bytes}");
        }
    }
    decode_times.sort_unstable();
    let count = decode_times.len();
    if count > 0 {
        println!("desktop-test subsequent_decode_us_p50={} p95={} max={} samples={count}",
            decode_times[count / 2], decode_times[(count * 95).div_ceil(100) - 1], decode_times[count - 1]);
    }
    rtts.sort_unstable();
    let n = rtts.len();
    assert!(n > 0);
    println!("desktop-test frames={frames} outputs={outputs} nonblack={nonblack} probes={n} rtt_us_p50={} p95={} max={}",
        rtts[n / 2], rtts[(n * 95).div_ceil(100) - 1], rtts[n - 1]);
    assert!(nonblack > 0, "no nonblack decoded pixel buffer");
    if refresh {
        assert_eq!(recoveries, 5);
    }
}
