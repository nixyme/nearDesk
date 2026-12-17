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
async fn nearlink_buffered_write_cannot_release_receipt_credit_or_block_incoming_input() {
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
    let pair = (
        Stream::Nearlink(NearlinkStream::open(link_a).unwrap()),
        Stream::Nearlink(NearlinkStream::open(link_b).unwrap()),
    );
    buffered_write_preserves_receipt_credit(pair).await;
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
        // Nearlink accepts the buffered write inside start. TCP and WebRTC complete via Sent.
        if !sender.is_idle() {
            assert!(matches!(
                time::timeout(Duration::from_secs(5), sender.next(&mut host)).await.unwrap(),
                Event::Sent(Ok(()))
            ));
        }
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
