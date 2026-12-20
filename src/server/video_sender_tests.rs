use super::*;
use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames, KeyEvent, Misc, VideoFrame};
use hbb_common::{sodiumoxide::crypto::secretbox, tcp::FramedStream};

fn tcp_pair(secured: bool) -> (Stream, Stream) {
    let (host, viewer) = tokio::io::duplex(128);
    let address = "127.0.0.1:21118".parse().unwrap();
    let mut host = Stream::Tcp(FramedStream::from(host, address));
    let mut viewer = Stream::Tcp(FramedStream::from(viewer, address));
    if secured {
        let key = secretbox::Key([42; secretbox::KEYBYTES]);
        host.set_key(key.clone());
        viewer.set_key(key);
    }
    host.set_send_timeout(2000);
    (host, viewer)
}

fn video(key: bool, pts: i64) -> Arc<Message> {
    let mut frame = VideoFrame::new();
    frame.set_h264s(EncodedVideoFrames {
        frames: vec![EncodedVideoFrame {
            data: vec![pts as u8; 512 * 1024].into(),
            key,
            pts,
            ..Default::default()
        }],
        ..Default::default()
    });
    let mut message = Message::new();
    message.set_video_frame(frame);
    Arc::new(message)
}

fn input(down: bool) -> Message {
    let mut message = Message::new();
    message.set_key_event(KeyEvent {
        down,
        ..Default::default()
    });
    message
}

fn feedback_frame(pts: i64) -> Arc<Message> {
    use base::message_proto::{DesktopBlock, DesktopBlocks};
    let mut message = video(false, 42);
    let vf = Arc::make_mut(&mut message).mut_video_frame();
    vf.feedback_generation = 12;
    vf.interaction = Some(DesktopBlocks {
        generation: 12, width: 3840, height: 2160, pts,
        blocks: vec![DesktopBlock { version: pts as u64 + 1, compressed: true,
            data: hbb_common::compress::compress(&[17; 128*128*4]).into(), ..Default::default() }],
        ..Default::default()
    }).into();
    message
}

#[tokio::test]
async fn interaction_feedback_precedes_intact_encrypted_frame_and_consumes_no_receipt() {
    ordered_feedback(tcp_pair(true)).await;
}

#[tokio::test]
async fn legacy_nearlink_interaction_and_full_frame_stay_ordered() {
    time::timeout(Duration::from_secs(5), ordered_feedback(nearlink_pair())).await.unwrap();
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "wire timing only, optional raw HEVC access unit in NEARDESK_TEST_HEVC"]
async fn constrained_encrypted_interaction_arrival() {
    use hbb_common::tokio::io::{AsyncReadExt, AsyncWriteExt};
    use std::time::Instant;
    let raw = std::env::var_os("NEARDESK_TEST_HEVC").map(|path| std::fs::read(path).unwrap())
        .unwrap_or_else(|| vec![42;512 * 1024]);
    let block = std::env::var_os("NEARDESK_TEST_TILE").map(|path| std::fs::read(path).unwrap())
        .unwrap_or_else(|| hbb_common::compress::compress(&[17;128*128*4]));
    let mut samples = [Vec::new(), Vec::new(), Vec::new()];
    for trial in 0..20 {
        for preview in [trial % 2 == 0, trial % 2 != 0] {
            let mut frame = feedback_frame(42);
            let vf = Arc::make_mut(&mut frame).mut_video_frame();
            vf.set_h265s(EncodedVideoFrames { frames: vec![EncodedVideoFrame {
                pts:42, data:raw.clone().into(), ..Default::default()
            }], ..Default::default() });
            vf.interaction.as_mut().unwrap().blocks[0].data = block.clone().into();
            let mut plain = frame.clone();
            let expected = take_interaction(&mut plain, true).unwrap().write_to_bytes().unwrap();
            let complete = plain.write_to_bytes().unwrap();
            let addr = "127.0.0.1:1".parse().unwrap();
            let (source,mut uplink) = tokio::io::duplex(1024*1024);
            let (mut downlink,sink) = tokio::io::duplex(1024*1024);
            let mut host = Stream::Tcp(FramedStream::from(source,addr));
            let mut viewer = Stream::Tcp(FramedStream::from(sink,addr));
            let key = secretbox::gen_key();
            host.set_key(key.clone());
            viewer.set_key(key);
            let mut sender = VideoSender::default();
            let start = Instant::now();
            sender.start(&mut host, if preview {frame} else {plain}).await.unwrap();
            assert!(matches!(sender.next(&mut host).await, Event::Sent(Ok(()))));
            drop(host);
            let pipe = tokio::task::spawn_blocking(move || {
                tokio::runtime::Handle::current().block_on(async move {
                    let mut timer = hbb_common::windows_timer::SessionTimer::new();
                    let mut buf = [0;4096];
                    let mut due = Instant::now() + Duration::from_millis(15);
                    loop {
                        let n = uplink.read(&mut buf).await.unwrap();
                        if n == 0 { break; }
                        due += Duration::from_nanos(n as u64 * 200); // 40 Mbit/s
                        timer.sleep(due.saturating_duration_since(Instant::now()));
                        downlink.write_all(&buf[..n]).await.unwrap();
                    }
                });
            });
            if preview {
                let bytes = viewer.next().await.unwrap().unwrap();
                samples[1].push(start.elapsed().as_micros());
                assert_eq!(bytes.as_ref(),expected);
            }
            let bytes = viewer.next().await.unwrap().unwrap();
            samples[if preview {2} else {0}].push(start.elapsed().as_micros());
            assert_eq!(bytes.as_ref(),complete);
            pipe.await.unwrap();
        }
    }
    for (label, mut values) in ["baseline", "tile", "intact_frame"].into_iter().zip(samples) {
        values.sort_unstable();
        eprintln!("{label} frame={} tile={} n=20 arrival_us p50={} p95={}",raw.len(),block.len(),values[9],values[18]);
    }
}

async fn ordered_feedback((mut host, mut viewer): (Stream, Stream)) {
    let mut sender = VideoSender::default();
    let mut full = feedback_frame(42);
    sender.start(&mut host, full.clone()).await.unwrap();
    let expected = Arc::make_mut(&mut full).mut_video_frame().interaction.take().unwrap();
    let (sent, ()) = tokio::join!(sender.next(&mut host), async {
        let prefix = Message::parse_from_bytes(&viewer.next().await.unwrap().unwrap()).unwrap();
        assert!(prefix.video_frame().union.is_none());
        assert_eq!(prefix.video_frame().interaction.as_ref(), Some(&expected));
        assert_eq!(viewer.next().await.unwrap().unwrap().as_ref(), full.write_to_bytes().unwrap());
    });
    assert!(matches!(sent, Event::Sent(Ok(()))));
    assert!(sender.is_idle());
    sender.start(&mut host, full.clone()).await.unwrap();
    if sender.is_idle() {
        assert_eq!(viewer.next().await.unwrap().unwrap().as_ref(), full.write_to_bytes().unwrap());
    } else {
        flush_video(&mut sender, &mut host, &mut viewer, &full).await;
    }
}

#[test]
fn interaction_feedback_stale_or_unsecured_never_changes_video() {
    for (pts, secured) in [(41, true), (42, false)] {
        let mut frame = feedback_frame(pts);
        assert!(take_interaction(&mut frame, secured).is_none());
        assert!(frame.video_frame().interaction.is_none());
        assert_eq!(frame.video_frame().union, video(false, 42).video_frame().union);
    }
}

async fn receive_input(sender: &mut VideoSender, host: &mut Stream, expected: &Message) {
    let Event::Received(Some(Ok(bytes))) = time::timeout(Duration::from_secs(1), sender.next(host))
        .await
        .unwrap()
    else {
        panic!("input must be received while the video write is blocked");
    };
    assert_eq!(bytes.as_ref(), expected.write_to_bytes().unwrap());
}

async fn flush_video(
    sender: &mut VideoSender,
    host: &mut Stream,
    viewer: &mut Stream,
    expected: &Message,
) {
    let result = time::timeout(Duration::from_secs(5), async {
        tokio::join!(sender.next(host), viewer.next())
    })
    .await
    .unwrap();
    assert!(matches!(result.0, Event::Sent(Ok(()))));
    assert_eq!(
        result.1.unwrap().unwrap().as_ref(),
        expected.write_to_bytes().unwrap()
    );
    assert!(sender.is_idle());
}

#[tokio::test]
async fn device_session_receives_encrypted_input_during_and_after_a_video_write() {
    let (mut host, mut viewer) = tcp_pair(false);
    let (Stream::Tcp(h), Stream::Tcp(v)) = (&mut host, &mut viewer) else { unreachable!() };
    let (keys, frames) = (secretbox::gen_key(), secretbox::gen_key());
    h.set_session_keys(keys.clone(), frames.clone());
    v.set_session_keys(frames, keys);
    let mut sender = VideoSender::default();
    let frame = video(true, 1);
    sender.start(&mut host, frame.clone()).await.unwrap();
    viewer.send(&input(true)).await.unwrap();
    receive_input(&mut sender, &mut host, &input(true)).await;
    flush_video(&mut sender, &mut host, &mut viewer, &frame).await;
    viewer.send(&input(false)).await.unwrap();
    receive_input(&mut sender, &mut host, &input(false)).await;
}

#[tokio::test]
async fn encrypted_video_backpressure_does_not_block_key_down_or_key_up() {
    let (mut host, mut viewer) = tcp_pair(true);
    let mut sender = VideoSender::default();
    let video = video(true, 1);
    sender.start(&mut host, video.clone()).await.unwrap();
    // Fill the 128-byte wire and leave the rest of the 512 KiB frame pending.
    assert!(
        time::timeout(Duration::from_millis(5), sender.next(&mut host))
            .await
            .is_err()
    );
    assert!(!sender.is_idle());
    for down in [true, false] {
        let key = input(down);
        viewer.send(&key).await.unwrap();
        receive_input(&mut sender, &mut host, &key).await;
        assert!(!sender.is_idle());
    }
    flush_video(&mut sender, &mut host, &mut viewer, &video).await;
}

#[tokio::test]
async fn queued_clipboard_backpressure_does_not_block_key_up_after_video() {
    let (mut host, mut viewer) = tcp_pair(true);
    let mut sender = VideoSender::default();
    let picture = video(true, 1);
    sender.start(&mut host, picture.clone()).await.unwrap();
    flush_video(&mut sender, &mut host, &mut viewer, &picture).await;
    let mut clipboard = Message::new();
    clipboard.set_clipboard(base::message_proto::Clipboard {
        content: vec![42; 512 * 1024].into(),
        ..Default::default()
    });
    let clipboard = Arc::new(clipboard);
    sender.start(&mut host, clipboard.clone()).await.unwrap();
    assert!(time::timeout(Duration::from_millis(5), sender.next(&mut host)).await.is_err());
    viewer.send(&input(false)).await.unwrap();
    receive_input(&mut sender, &mut host, &input(false)).await;
    flush_video(&mut sender, &mut host, &mut viewer, &clipboard).await;
}

#[tokio::test]
async fn cancelled_receive_preserves_partial_video_and_cipher_sequence() {
    let (mut host, mut viewer) = tcp_pair(true);
    let mut sender = VideoSender::default();
    for pts in 1..=3 {
        let video = video(pts == 1, pts);
        sender.start(&mut host, video.clone()).await.unwrap();
        for _ in 0..3 {
            assert!(
                time::timeout(Duration::from_millis(1), sender.next(&mut host))
                    .await
                    .is_err()
            );
        }
        flush_video(&mut sender, &mut host, &mut viewer, &video).await;
    }
    let mut control = Message::new();
    control.set_misc(Misc::new());
    let (sent, received) = tokio::join!(host.send(&control), viewer.next());
    sent.unwrap();
    assert_eq!(
        received.unwrap().unwrap().as_ref(),
        control.write_to_bytes().unwrap()
    );
}

#[tokio::test]
async fn second_video_cannot_add_backlog_or_consume_a_cipher_nonce() {
    let (mut host, mut viewer) = tcp_pair(true);
    let mut sender = VideoSender::default();
    let first = video(true, 1);
    let second = video(false, 2);
    sender.start(&mut host, first.clone()).await.unwrap();
    assert!(sender.start(&mut host, second.clone()).await.is_err());
    flush_video(&mut sender, &mut host, &mut viewer, &first).await;
    sender.start(&mut host, second.clone()).await.unwrap();
    flush_video(&mut sender, &mut host, &mut viewer, &second).await;
}

#[tokio::test]
async fn ordinary_send_after_pending_video_keeps_wire_order() {
    let (mut host, mut viewer) = tcp_pair(true);
    let mut sender = VideoSender::default();
    let video = video(true, 1);
    let control = input(false);
    sender.start(&mut host, video.clone()).await.unwrap();
    let (sent, received) = time::timeout(Duration::from_secs(5), async {
        tokio::join!(host.send(&control), async {
            (viewer.next().await, viewer.next().await)
        })
    })
    .await
    .unwrap();
    sent.unwrap();
    assert_eq!(
        received.0.unwrap().unwrap().as_ref(),
        video.write_to_bytes().unwrap()
    );
    assert_eq!(
        received.1.unwrap().unwrap().as_ref(),
        control.write_to_bytes().unwrap()
    );
    assert!(matches!(sender.next(&mut host).await, Event::Sent(Ok(()))));
}

#[tokio::test(start_paused = true)]
async fn video_timeout_remains_bounded_while_input_is_readable() {
    let (mut host, mut viewer) = tcp_pair(true);
    host.set_send_timeout(50);
    let mut sender = VideoSender::default();
    sender.start(&mut host, video(true, 1)).await.unwrap();
    for _ in 0..4 {
        viewer.send(&input(false)).await.unwrap();
        receive_input(&mut sender, &mut host, &input(false)).await;
        time::advance(Duration::from_millis(10)).await;
    }
    time::advance(Duration::from_millis(11)).await;
    let Event::Sent(Err(error)) = sender.next(&mut host).await else {
        panic!("send must time out");
    };
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::TimedOut
    );
}

#[tokio::test]
async fn unlimited_send_timeout_is_preserved() {
    let (mut host, mut viewer) = tcp_pair(false);
    host.set_send_timeout(0);
    let mut sender = VideoSender::default();
    let video = video(true, 1);
    sender.start(&mut host, video.clone()).await.unwrap();
    assert!(
        time::timeout(Duration::from_millis(5), sender.next(&mut host))
            .await
            .is_err()
    );
    viewer.send(&input(false)).await.unwrap();
    receive_input(&mut sender, &mut host, &input(false)).await;
    flush_video(&mut sender, &mut host, &mut viewer, &video).await;
}

#[tokio::test]
async fn idle_path_preserves_plain_and_encrypted_messages() {
    for secured in [false, true] {
        let (mut host, mut viewer) = tcp_pair(secured);
        let mut sender = VideoSender::default();
        viewer.send(&input(true)).await.unwrap();
        receive_input(&mut sender, &mut host, &input(true)).await;
        assert!(sender.is_idle());
    }
}

#[tokio::test]
async fn bad_ciphertext_is_rejected_during_a_pending_video_send() {
    let (mut host, mut viewer) = tcp_pair(false);
    host.set_key(secretbox::Key([42; secretbox::KEYBYTES]));
    let mut sender = VideoSender::default();
    sender.start(&mut host, video(true, 1)).await.unwrap();
    viewer.send_raw(vec![7; 32]).await.unwrap();
    assert!(matches!(
        sender.next(&mut host).await,
        Event::Received(Some(Err(_)))
    ));
}

#[tokio::test]
async fn disconnected_peer_does_not_leave_the_writer_waiting() {
    let (mut host, viewer) = tcp_pair(true);
    let mut sender = VideoSender::default();
    sender.start(&mut host, video(true, 1)).await.unwrap();
    drop(viewer);
    let event = time::timeout(Duration::from_secs(1), sender.next(&mut host))
        .await
        .unwrap();
    assert!(matches!(
        event,
        Event::Sent(Err(_)) | Event::Received(None) | Event::Received(Some(Err(_)))
    ));
}

async fn webrtc_pair() -> (Stream, Stream) {
    let mut host = WebRTCStream::new("", false, 20000).await.unwrap();
    let mut viewer = WebRTCStream::new(host.local_endpoint(), false, 20000)
        .await
        .unwrap();
    host.set_remote_endpoint(viewer.local_endpoint())
        .await
        .unwrap();
    let mut host_ice = host.take_local_ice_rx().unwrap();
    let mut viewer_ice = viewer.take_local_ice_rx().unwrap();
    let viewer_ice_target = viewer.clone();
    let host_ice_target = host.clone();
    tokio::spawn(async move {
        while let Some(candidate) = host_ice.recv().await {
            if viewer_ice_target
                .add_remote_ice_candidate(&candidate)
                .await
                .is_err()
            {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Some(candidate) = viewer_ice.recv().await {
            if host_ice_target
                .add_remote_ice_candidate(&candidate)
                .await
                .is_err()
            {
                break;
            }
        }
    });
    host.wait_connected(20000).await.unwrap();
    viewer.wait_connected(20000).await.unwrap();
    (Stream::WebRTC(host), Stream::WebRTC(viewer))
}

#[tokio::test]
async fn webrtc_video_and_input_keep_complete_message_boundaries() {
    let (mut host, mut viewer) = webrtc_pair().await;
    let mut sender = VideoSender::default();
    for pts in 1..=3 {
        let video = video(pts == 1, pts);
        sender.start(&mut host, video.clone()).await.unwrap();
        assert!(!sender.is_idle());
        assert!(sender.start(&mut host, video.clone()).await.is_err());
        let expected = video.write_to_bytes().unwrap();
        time::timeout(Duration::from_secs(10), async {
            let ((), ()) = tokio::join!(
                async {
                    let mut got_input = false;
                    let mut sent_video = false;
                    while !got_input || !sent_video {
                        match sender.next(&mut host).await {
                            Event::Received(Some(Ok(bytes))) => {
                                assert_eq!(bytes.as_ref(), input(false).write_to_bytes().unwrap());
                                got_input = true;
                            }
                            Event::Sent(Ok(())) => sent_video = true,
                            _ => panic!("WebRTC send or receive failed"),
                        }
                    }
                },
                async {
                    viewer.send(&input(false)).await.unwrap();
                    assert_eq!(viewer.next().await.unwrap().unwrap().as_ref(), expected);
                }
            );
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn abandoning_webrtc_send_closes_the_session() {
    let (mut host, mut viewer) = webrtc_pair().await;
    let mut sender = VideoSender::default();
    sender.start(&mut host, video(true, 1)).await.unwrap();
    drop(sender);
    time::timeout(Duration::from_secs(10), async {
        loop {
            match viewer.next().await {
                Some(Ok(_)) => {}
                None | Some(Err(_)) => break,
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn continuous_other_queue_does_not_starve_video_or_reorder_each_queue() {
    use std::collections::VecDeque;

    let (mut host, mut viewer) = tcp_pair(true);
    let mut sender = VideoSender::default();
    let mut other = (0..32)
        .map(|i| Arc::new(input(i % 2 == 0)))
        .collect::<VecDeque<_>>();
    let mut pictures = (1..=3)
        .map(|pts| video(pts == 1, pts))
        .collect::<VecDeque<_>>();
    let mut received_video = Vec::new();
    // Model ready queues, with control chosen first whenever both guards allow it.
    // Video must still progress before the 32 other messages have drained.
    for _ in 0..6 {
        let next = if !other.is_empty() && sender.can_start_other(!pictures.is_empty()) {
            other.pop_front().unwrap()
        } else if !pictures.is_empty() && sender.can_start_video(!other.is_empty()) {
            pictures.pop_front().unwrap()
        } else {
            panic!("ready outbound queues must make progress");
        };
        received_video.push(matches!(
            &next.union,
            Some(base::message_proto::message::Union::VideoFrame(_))
        ));
        sender.start(&mut host, next.clone()).await.unwrap();
        assert!(!sender.can_start_video(false));
        assert!(!sender.can_start_other(false));
        flush_video(&mut sender, &mut host, &mut viewer, &next).await;
    }
    assert_eq!(received_video, [false, true, false, true, false, true]);
    assert_eq!(other.len(), 29);
    assert!(pictures.is_empty());
    // An empty competing queue must never withhold an available message or
    // prevent a receive future from registering its waker.
    assert!(sender.can_start_other(false));
    assert!(sender.can_start_video(false));
}

#[path = "connection/video_receipts.rs"]
mod receipt_window;

#[tokio::test]
async fn encrypted_tcp_flush_waits_for_receipts_without_blocking_input() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let client = tokio::net::TcpStream::connect(address).await.unwrap();
    let (server, _) = listener.accept().await.unwrap();
    let mut host = Stream::Tcp(FramedStream::from(server, address));
    let mut viewer = Stream::Tcp(FramedStream::from(client, address));
    let key = secretbox::gen_key();
    host.set_key(key.clone());
    viewer.set_key(key);
    buffered_write_preserves_receipt_credit((host, viewer)).await;
}

#[tokio::test]
async fn webrtc_flush_cannot_release_receipt_credit_or_block_incoming_input() {
    buffered_write_preserves_receipt_credit(webrtc_pair().await).await;
}

#[tokio::test]
async fn paced_ordered_video_distinguishes_first_send_from_parallel_control() {
    let (mut host, mut viewer) = nearlink_pair();
    let mut sender = VideoSender::default();
    let mut picture = video(false, 37);
    Arc::make_mut(&mut picture).mut_video_frame().mut_h264s().frames[0].data =
        vec![37; 20000].into();
    let control = Arc::new(input(true));
    sender.start_ordered(&mut host, picture.clone(), true).await.unwrap();
    sender.start(&mut host, control.clone()).await.unwrap();
    time::timeout(Duration::from_secs(5), async {
        let mut sent = (0, 0);
        for _ in 0..2 {
            match sender.next(&mut host).await {
                Event::Sent(Ok(())) => sent.0 += 1,
                Event::PictureTransmitted => sent.1 += 1,
                _ => panic!("unexpected send result"),
            }
        }
        assert_eq!(sent, (1, 1));
        assert!(sender.is_idle());
        let mut expected = vec![control.write_to_bytes().unwrap(), picture.write_to_bytes().unwrap()];
        for _ in 0..2 {
            let actual = viewer.next().await.unwrap().unwrap();
            let index = expected.iter().position(|bytes| bytes.as_slice() == actual.as_ref()).unwrap();
            expected.remove(index);
        }
    }).await.unwrap();
}

#[tokio::test]
async fn nearlink_ordered_video_keeps_receiving_while_waiting_for_admission() {
    let (mut host, mut viewer) = nearlink_pair();
    let mut sender = VideoSender::default();
    let picture = video(false, 37);
    sender.start(&mut host, picture.clone()).await.unwrap();
    let Some(Pending::Nearlink(write)) = sender.pending.take() else {
        panic!("ordered video must not wait inside start");
    };
    let (release, blocked) = tokio::sync::oneshot::channel();
    sender.pending = Some(Pending::Nearlink(Box::pin(async move {
        blocked.await?;
        write.await
    })));
    assert!(!sender.can_start_video(false));
    for down in [true, false] {
        viewer.send(&input(down)).await.unwrap();
        receive_input(&mut sender, &mut host, &input(down)).await;
    }
    release.send(()).unwrap();
    flush_video(&mut sender, &mut host, &mut viewer, &picture).await;
}

#[tokio::test]
async fn nearlink_buffered_write_cannot_release_receipt_credit_or_block_incoming_input() {
    buffered_write_preserves_receipt_credit(nearlink_pair()).await;
}

fn nearlink_pair() -> (Stream, Stream) {
    use hbb_common::{nearlink_engine::{Identity, Link, SessionId}, nearlink_stream::NearlinkStream};
    let a = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let b = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = b.local_addr().unwrap();
    let identity_a = Identity::generate();
    let identity_b = Identity::generate();
    let accepting = std::thread::spawn(move || {
        Link::accept(b, &identity_b, Duration::from_secs(5)).unwrap()
    });
    let link_a = Link::handshake(a, address, &identity_a, Duration::from_secs(5), SessionId::random()).unwrap();
    let link_b = accepting.join().unwrap();
    (
        Stream::Nearlink(NearlinkStream::open(link_a).unwrap()),
        Stream::Nearlink(NearlinkStream::open(link_b).unwrap()),
    )
}

async fn buffered_write_preserves_receipt_credit((mut host, mut viewer): (Stream, Stream)) {
    let mut sender = VideoSender::default();
    let mut window = receipt_window::Window::default();
    for pts in 1..=2 {
        let mut message = video(pts == 1, pts);
        Arc::make_mut(&mut message).mut_video_frame().mut_h264s().frames[0].data =
            vec![pts as u8; 1024].into();
        assert!(window.try_send(0, 1024, std::time::Instant::now()));
        time::timeout(Duration::from_secs(5), sender.start(&mut host, message)).await.unwrap().unwrap();
        assert!(matches!(
            time::timeout(Duration::from_secs(5), sender.next(&mut host)).await.unwrap(),
            Event::Sent(Ok(()))
        ));
    }
    // The app has read neither picture even though both writes completed.
    assert!(sender.is_idle());
    assert!(!window.can_send());
    assert!(!window.try_send(0, 1024, std::time::Instant::now()));
    viewer.send(&input(false)).await.unwrap();
    receive_input(&mut sender, &mut host, &input(false)).await;
    assert!(!window.can_send());
    for pts in 1..=2 {
        let bytes = time::timeout(Duration::from_secs(5), viewer.next())
            .await.unwrap().unwrap().unwrap();
        let message = Message::parse_from_bytes(&bytes).unwrap();
        assert_eq!(message.video_frame().h264s().frames[0].pts, pts);
    }
    // One application receipt releases exactly one message, regardless of flushes.
    let mut receipt = Message::new();
    receipt.mut_misc().set_video_received(true);
    viewer.send(&receipt).await.unwrap();
    receive_input(&mut sender, &mut host, &receipt).await;
    assert_eq!(window.received(std::time::Instant::now()), Some(0));
    assert!(window.try_send(0, 1024, std::time::Instant::now()));
    assert!(!window.can_send());
}
