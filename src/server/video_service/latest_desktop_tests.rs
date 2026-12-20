use super::*;
use crate::client::{video_queue::VideoQueue, MediaData};
use hbb_common::{
    nearlink_engine::{Identity, Link, SessionId},
    nearlink_stream::NearlinkStream,
    protobuf::Message as _,
    tokio, Stream,
};
use scrap::{GoogleImage, VpxDecoder, VpxDecoderConfig};

#[test]
fn h26x_desktop_preserves_predictions_and_receipts_on_fresh_and_reused_links() {
    use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames};

    for codec in [CodecFormat::H264, CodecFormat::H265] {
        for peer_latest in [true, false] {
            let service = GenericService::new("h26x-delivery-test".into(), false);
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut sub = ConnInner::new(1, None, Some(tx));
            sub.supports_latest_desktop = peer_latest;
            service.on_subscribe(sub);
            let latest = resource_policy::supports_latest_encoding(codec)
                && service.all_support_latest_desktop();
            assert!(!latest, "link reuse must not change H.26x encoding mode");
            let mut qos = VideoQoS::quality_first();
            qos.on_connection_open(1);
            qos.enable_desktop_receipts(1);
            assert_eq!(qos.live_desktop_quality(8.0), scrap::codec::BR_SPEED);

            // A keyframe followed by dependent pictures must stay ordered even
            // when the peer can replace independent pictures from another codec.
            for pts in 0..3 {
                let packets = EncodedVideoFrames {
                    frames: vec![EncodedVideoFrame {
                        pts,
                        key: pts == 0,
                        data: vec![1; 2048].into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                };
                let mut frame = VideoFrame::new();
                frame.latest_desktop = latest;
                if codec == CodecFormat::H264 { frame.set_h264s(packets); }
                else { frame.set_h265s(packets); }
                let mut message = Message::new();
                message.set_video_frame(frame);
                service.send_video_frame(message);
            }
            for pts in 0..3 {
                let item = rx.try_recv().unwrap();
                assert!(item.needs_receipt());
                let (_, message) = item.take();
                assert_eq!(crate::video_instrument::message_frame_pts(&message), vec![pts]);
            }
            assert!(rx.try_recv().is_err());
        }
    }
}

#[tokio::test]
async fn latest_desktop_drag_finishes_on_the_last_pixels_without_viewer_receipts() {
    // Leave the peer's stream reader stopped through five sends, then stall its decoder
    // through five arrivals. Each capture group ends before the writer takes its slot.
    let a = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let b = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let peer_addr = b.local_addr().unwrap();
    let timeout = Duration::from_secs(5);
    let accepting =
        std::thread::spawn(move || Link::accept(b, &Identity::generate(), timeout).unwrap());
    let link = Link::handshake(
        a,
        peer_addr,
        &Identity::generate(),
        timeout,
        SessionId::random(),
    )
    .unwrap();
    let peer = accepting.join().unwrap();
    let mut host = Stream::Nearlink(NearlinkStream::open(link).unwrap());
    let mut writer = crate::server::video_sender::VideoSender::default();

    let (width, height) = (160usize, 96usize);
    let mut encoder = Encoder::new(
        EncoderCfg::VPX(VpxEncoderConfig {
            width: width as _,
            height: height as _,
            quality: scrap::performance::STATIC_QUALITY,
            codec: VpxVideoCodecId::VP9,
            keyframe_interval: Some(1),
        }),
        true,
    )
    .unwrap();
    let fmt = encoder.yuvfmt();
    let mut pixels = vec![128u8; height * fmt.stride[2] + fmt.v];
    let service = GenericService::new("latest-desktop-test".into(), false);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut sub = ConnInner::new(1, None, Some(tx));
    sub.supports_latest_desktop = true;
    service.on_subscribe(sub);
    assert!(service.all_support_latest_desktop());
    let mut headers = crate::latest_desktop::CodecHeaders::default();
    let (mut failures, mut first) = (0, true);
    let recorder = Arc::new(Mutex::new(None));
    let mut control = Message::new();
    control.set_test_delay(Default::default());
    for batch in 0..5 {
        for n in 1..=8 {
            let pts = batch * 8 + n;
            for y in 0..height {
                pixels[y * fmt.stride[0]..y * fmt.stride[0] + width].fill(16 + pts as u8 * 4);
            }
            handle_one_frame(
                0,
                &service,
                EncodeInput::YUV(&pixels),
                pts,
                &mut encoder,
                recorder.clone(),
                &mut failures,
                &mut first,
                width,
                height,
                Some(&mut headers),
                #[cfg(all(windows, feature = "vram"))]
                None,
            )
            .unwrap();
        }
        let (_, picture) = rx.try_recv().unwrap().take();
        assert!(rx.try_recv().is_err(), "one pending picture per display");
        writer.start(&mut host, picture).await.unwrap();
        assert!(writer.can_start_other(true));
        assert!(!writer.can_start_video(false));
        if batch == 2 {
            writer
                .start(&mut host, Arc::new(control.clone()))
                .await
                .unwrap();
        }
        while !writer.is_idle() {
            let sent = tokio::time::timeout(timeout, writer.next(&mut host))
                .await
                .unwrap();
            assert!(matches!(
                sent,
                crate::server::video_sender::Event::Sent(Ok(()))
            ));
        }
    }

    let mut viewer = NearlinkStream::open(peer).unwrap();
    let queue = VideoQueue::default();
    let mut batch = 0;
    let mut controls = 0;
    for _ in 0..6 {
        let bytes = viewer.next_timeout(5000).await.unwrap().unwrap();
        let message = Message::parse_from_bytes(&bytes).unwrap();
        if message == control {
            controls += 1;
            continue;
        }
        batch += 1;
        let Some(message::Union::VideoFrame(vf)) = message.union else {
            panic!("expected picture")
        };
        assert!(vf.latest_desktop);
        let Some(video_frame::Union::Vp9s(p)) = &vf.union else {
            panic!("expected VP9")
        };
        assert_eq!(p.frames[0].pts, batch * 8);
        assert!(!queue.push_frame(vf));
        assert_eq!(queue.len(), 1);
    }
    assert_eq!((batch, controls), (5, 1));
    let MediaData::VideoFrame(last) = queue.recv().unwrap() else {
        panic!("expected last picture")
    };
    let Some(video_frame::Union::Vp9s(p)) = last.union else {
        panic!("expected VP9")
    };
    let mut decoder = VpxDecoder::new(VpxDecoderConfig {
        codec: VpxVideoCodecId::VP9,
    })
    .unwrap();
    let mut count = 0;
    for packet in &p.frames {
        for image in decoder.decode(&packet.data).unwrap() {
            for y in 0..height {
                let row = unsafe {
                    std::slice::from_raw_parts(
                        image.planes()[0].add(y * image.stride()[0] as usize),
                        width,
                    )
                };
                assert_eq!(row, &pixels[y * fmt.stride[0]..y * fmt.stride[0] + width]);
            }
            count += 1;
        }
    }
    assert_eq!(count, 1);
    service.on_subscribe(ConnInner::new(2, None, None));
    assert!(!service.all_support_latest_desktop());
    service.on_unsubscribe(2);
    assert!(service.all_support_latest_desktop());
}
