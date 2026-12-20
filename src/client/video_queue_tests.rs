use super::*;
use base::message_proto::{message, EncodedVideoFrame, Message, TestDelay};
use hbb_common::{
    protobuf::Message as _, sodiumoxide::crypto::secretbox, tcp::FramedStream, tokio, Stream,
};
use std::{
    sync::{mpsc, Arc},
    thread,
};

fn frame(pts: i64, key: bool) -> VideoFrame {
    let mut vf = VideoFrame::new();
    vf.set_vp9s(EncodedVideoFrames {
        frames: vec![EncodedVideoFrame {
            data: vec![pts as u8; 16].into(),
            key,
            pts,
            ..Default::default()
        }],
        ..Default::default()
    });
    vf
}

fn take(queue: &VideoQueue) -> VideoFrame {
    match queue.recv().unwrap() {
        MediaData::VideoFrame(vf) => *vf,
        _ => panic!("expected video"),
    }
}

#[test]
fn interaction_feedback_is_disposable_and_never_retires_a_picture() {
    let prefix = || MediaData::Interaction(Box::default());
    let q = VideoQueue::new(false);
    assert!(q.send(prefix()).is_ok());
    assert!(matches!(q.recv(), Ok(MediaData::Interaction(_))));
    assert_eq!(q.ordered_position(), 0);
    assert!(q.send(prefix()).is_ok());
    q.push_frame(frame(2, false));
    assert!(q.send(prefix()).is_ok());
    assert_eq!(take(&q), frame(2, false));
    assert_eq!(q.ordered_position(), 1);
    assert!(q.send(MediaData::RecordScreen(true)).is_ok());
    assert!(matches!(q.recv(), Ok(MediaData::RecordScreen(true))));
    assert!(q.send(prefix()).is_ok());
    assert!(q.state.lock().unwrap().items.is_empty());
    let mut other = frame(3, false);
    other.feedback_generation = 1;
    assert!(!can_batch(&frame(2, false), &other));
}

fn pts(vf: &VideoFrame) -> Vec<i64> {
    packets(vf).unwrap().frames.iter().map(|p| p.pts).collect()
}

#[test]
fn latest_desktop_replacement_respects_reset_and_recording() {
    let queue = VideoQueue::default();
    let push = |pts| {
        let mut vf = frame(pts, true);
        vf.latest_desktop = true;
        assert!(!queue.push_frame(vf));
    };
    push(1);
    push(2);
    queue.send(MediaData::Reset).ok().unwrap();
    push(3);
    push(4);
    queue.send(MediaData::RecordScreen(true)).ok().unwrap();
    push(5);
    push(6);
    queue.send(MediaData::RecordScreen(false)).ok().unwrap();
    push(7);
    push(8);
    assert_eq!(pts(&take(&queue)), [2]);
    assert!(matches!(queue.recv().unwrap(), MediaData::Reset));
    assert_eq!(pts(&take(&queue)), [4]);
    assert!(matches!(queue.recv().unwrap(), MediaData::RecordScreen(true)));
    for expected in [5, 6] {
        assert_eq!(pts(&take(&queue)), [expected]);
    }
    assert!(matches!(queue.recv().unwrap(), MediaData::RecordScreen(false)));
    assert_eq!(pts(&take(&queue)), [8]);
    assert_eq!(queue.state.lock().unwrap().bytes, 0);
}

#[test]
fn idle_queue_delivers_immediately_without_waiting_for_a_batch() {
    let queue = VideoQueue::default();
    assert!(!queue.push_frame(frame(1, true)));
    assert_eq!(pts(&take(&queue)), [1]);
    assert_eq!(queue.len(), 0);
}

#[test]
fn software_batch_preserves_every_reference_packet_and_is_bounded() {
    let queue = VideoQueue::default();
    for i in 0..6 {
        assert!(!queue.push_frame(frame(i, i == 0)));
    }
    assert_eq!(pts(&take(&queue)), [0, 1, 2, 3]);
    assert_eq!(pts(&take(&queue)), [4, 5]);
    assert_eq!(queue.len(), 0);
    assert_eq!(queue.state.lock().unwrap().bytes, 0);
}

#[test]
fn reset_and_record_commands_keep_their_position_between_frames() {
    let queue = VideoQueue::default();
    queue.push_frame(frame(1, true));
    assert!(queue.send(MediaData::Reset).is_ok());
    queue.push_frame(frame(2, true));
    assert!(queue.send(MediaData::RecordScreen(true)).is_ok());
    queue.push_frame(frame(3, false));
    queue.push_frame(frame(4, false));
    assert_eq!(pts(&take(&queue)), [1]);
    assert!(matches!(queue.recv().unwrap(), MediaData::Reset));
    assert_eq!(pts(&take(&queue)), [2]);
    assert!(matches!(
        queue.recv().unwrap(),
        MediaData::RecordScreen(true)
    ));
    assert_eq!(pts(&take(&queue)), [3]);
    assert_eq!(pts(&take(&queue)), [4]);
}

#[test]
fn batch_never_crosses_a_codec_or_display_boundary() {
    let queue = VideoQueue::default();
    queue.push_frame(frame(1, true));
    let mut different_display = frame(2, true);
    different_display.display = 1;
    queue.push_frame(different_display);
    let mut h264 = frame(3, true);
    let data = packets(&h264).unwrap().clone();
    h264.set_h264s(data);
    queue.push_frame(h264);
    let mut hevc = frame(4, true);
    hevc.set_h265s(packets(&hevc).unwrap().clone());
    queue.push_frame(hevc);
    for expected in [1, 2, 3, 4] {
        assert_eq!(pts(&take(&queue)), [expected]);
    }
}

#[test]
fn overload_discards_the_broken_chain_and_requests_one_refresh() {
    let queue = VideoQueue::default();
    let now = Instant::now();
    for i in 0..MAX_PENDING_FRAMES {
        assert!(!queue.push_at(frame(i as _, i == 0), now));
    }
    assert!(queue.push_at(frame(MAX_PENDING_FRAMES as _, false), now));
    assert_eq!(queue.len(), 0);
    for i in (MAX_PENDING_FRAMES + 1)..200 {
        assert!(!queue.push_at(frame(i as _, false), now));
    }
    assert_eq!(queue.len(), 0);
    assert!(!queue.push_at(frame(200, true), now));
    assert!(!queue.push_at(frame(201, false), now));
    assert_eq!(pts(&take(&queue)), [200, 201]);
    assert!(!queue.refresh_due());
}

#[test]
fn an_arriving_keyframe_replaces_an_overloaded_chain_without_another_request() {
    let queue = VideoQueue::default();
    let now = Instant::now();
    for i in 0..MAX_PENDING_FRAMES {
        queue.push_at(frame(i as _, i == 0), now);
    }
    assert!(!queue.push_at(frame(MAX_PENDING_FRAMES as _, true), now));
    assert_eq!(pts(&take(&queue)), [MAX_PENDING_FRAMES as i64]);
    assert!(!queue.refresh_due());
}

#[test]
fn recovery_removes_predictions_before_the_first_key_in_a_message() {
    let queue = VideoQueue::default();
    queue.discard();
    let mut mixed = frame(1, false);
    if let Some(video_frame::Union::Vp9s(f)) = &mut mixed.union {
        f.frames
            .extend(packets(&frame(2, true)).unwrap().frames.clone());
        f.frames
            .extend(packets(&frame(3, false)).unwrap().frames.clone());
    }
    assert!(!queue.push_frame(mixed));
    assert_eq!(pts(&take(&queue)), [2, 3]);
}

#[test]
fn overdue_prefix_retires_up_to_an_intact_keyframe_without_another_refresh() {
    let queue = VideoQueue::default();
    let now = Instant::now();
    queue.push_at(frame(1, true), now);
    queue.push_at(frame(2, false), now);
    let old = queue.ordered_position();
    let recent = now + MAX_QUEUE_AGE / 2;
    queue.push_at(frame(3, true), recent);
    let key = queue.ordered_position();
    queue.push_at(frame(4, false), recent);
    assert!(!queue.push_at(frame(5, false), now + MAX_QUEUE_AGE));
    assert!(queue.receipt_ready(old));
    assert!(!queue.receipt_ready(key));
    assert_eq!(pts(&take(&queue)), [3, 4, 5]);
    assert_eq!(queue.state.lock().unwrap().bytes, 0);
    assert!(queue.receipt_ready(queue.ordered_position()));
}

#[test]
fn valid_h26x_restart_keeps_the_recent_prediction_chain_on_the_same_display_only() {
    for hevc in [false, true] {
        let sample = if hevc {
            &include_bytes!("../../libs/hwcodec/src/res/720p.h265")[..]
        } else {
            &include_bytes!("../../libs/hwcodec/src/res/720p.h264")[..]
        };
        for same_display in [true, false] {
            let queue = VideoQueue::default();
            let now = Instant::now();
            let make = |pts, key, display| {
                let mut vf = frame(pts, key);
                vf.display = display;
                let mut coded = packets(&vf).unwrap().clone();
                if key { coded.frames[0].data = sample.to_vec().into(); }
                if hevc { vf.set_h265s(coded); } else { vf.set_h264s(coded); }
                vf
            };
            queue.push_at(make(1, false, 0), now);
            let recent = now + MAX_QUEUE_AGE / 2;
            queue.push_at(make(2, true, 0), recent);
            queue.push_at(make(3, false, 0), recent);
            let refresh = queue.push_at(make(4, false, if same_display { 0 } else { 1 }), now + MAX_QUEUE_AGE);
            assert_eq!(refresh, !same_display);
            if same_display {
                assert_eq!(queue.len(), 3);
                assert_eq!(pts(&take(&queue))[0], 2);
            } else {
                assert_eq!(queue.len(), 0);
            }
        }
    }
}

#[test]
fn backlog_recovery_cannot_cross_a_command_or_trust_a_bare_h26x_key_flag() {
    for reset in [false, true] {
        let queue = VideoQueue::default();
        let now = Instant::now();
        let make = |pts, key| {
            let mut vf = frame(pts, key);
            if !reset { vf.set_h265s(packets(&vf).unwrap().clone()); }
            vf
        };
        queue.push_at(make(1, true), now);
        if reset { queue.send(MediaData::Reset).unwrap(); }
        queue.push_at(make(2, true), now + MAX_QUEUE_AGE / 2);
        assert!(queue.push_at(make(3, false), now + MAX_QUEUE_AGE));
        assert_eq!(queue.len(), 0);
        if reset { assert!(matches!(queue.recv(), Ok(MediaData::Reset))); }
    }
}

#[test]
fn age_limit_recovers_even_when_frame_count_is_small() {
    let queue = VideoQueue::default();
    let now = Instant::now();
    queue.push_at(frame(1, true), now);
    assert!(queue.push_at(frame(2, false), now + MAX_QUEUE_AGE));
    assert_eq!(queue.len(), 0);
}

#[test]
fn byte_limit_bounds_backlog_but_allows_one_large_native_frame() {
    let queue = VideoQueue::default();
    let now = Instant::now();
    let mut large = frame(1, true);
    if let Some(video_frame::Union::Vp9s(f)) = &mut large.union {
        f.frames[0].data = vec![0; MAX_PENDING_BYTES + 1].into();
    }
    assert!(!queue.push_at(large, now));
    assert_eq!(queue.len(), 1);
    assert!(queue.push_at(frame(2, false), now));
    assert_eq!(queue.state.lock().unwrap().bytes, 0);
}

#[test]
fn refresh_retry_remains_available_when_the_peer_becomes_static() {
    let mut state = State {
        awaiting_key: true,
        ..Default::default()
    };
    let now = Instant::now();
    assert!(state.refresh_due(now));
    assert!(!state.refresh_due(now + REFRESH_RETRY / 2));
    assert!(state.refresh_due(now + REFRESH_RETRY));
    state.awaiting_key = false;
    assert!(!state.refresh_due(now + REFRESH_RETRY * 2));
}

#[test]
fn recording_keeps_in_budget_frames_without_pausing_network_reads() {
    let queue = VideoQueue::default();
    let now = Instant::now();
    assert!(queue.send(MediaData::RecordScreen(true)).is_ok());
    queue.push_at(frame(1, true), now);
    queue.push_at(frame(2, false), now + Duration::from_millis(2));
    assert!(queue.send(MediaData::RecordScreen(false)).is_ok());
    assert!(matches!(
        queue.recv().unwrap(),
        MediaData::RecordScreen(true)
    ));
    assert_eq!(pts(&take(&queue)), [1]);
    assert_eq!(pts(&take(&queue)), [2]);
    assert!(matches!(
        queue.recv().unwrap(),
        MediaData::RecordScreen(false)
    ));
}

#[test]
fn a_display_added_during_recording_preserves_its_first_frames_and_drains_on_close() {
    let queue = VideoQueue::new(true);
    let now = Instant::now();
    queue.push_at(frame(1, true), now);
    queue.push_at(frame(2, false), now + Duration::from_millis(2));
    assert!(queue.send(MediaData::RecordScreen(false)).is_ok());
    queue.push_at(frame(3, false), now + Duration::from_millis(3));
    queue.close();
    assert_eq!(pts(&take(&queue)), [1]);
    assert_eq!(pts(&take(&queue)), [2]);
    assert!(matches!(
        queue.recv().unwrap(),
        MediaData::RecordScreen(false)
    ));
    assert!(queue.recv().is_err());
    assert_eq!(queue.state.lock().unwrap().bytes, 0);
}

#[test]
fn an_overloaded_display_does_not_discard_another_displays_reference_chain() {
    let queues = [VideoQueue::default(), VideoQueue::default()];
    let now = Instant::now();
    queues[1].push_at(frame(1, true), now);
    for i in 0..MAX_PENDING_FRAMES {
        queues[0].push_at(frame(i as _, i == 0), now);
    }
    assert!(queues[0].push_at(frame(100, false), now));
    queues[1].push_at(frame(2, false), now);
    assert_eq!(pts(&take(&queues[1])), [1, 2]);
    assert!(!queues[1].refresh_due());
}

#[test]
fn discard_preserves_decoder_commands_and_close_wakes_the_worker() {
    let queue = Arc::new(VideoQueue::default());
    queue.push_frame(frame(1, true));
    assert!(queue.send(MediaData::Reset).is_ok());
    queue.discard();
    queue.push_frame(frame(2, true));
    assert!(matches!(queue.recv().unwrap(), MediaData::Reset));
    assert_eq!(pts(&take(&queue)), [2]);
    let (tx, rx) = mpsc::channel();
    let worker_queue = queue.clone();
    let worker = thread::spawn(move || {
        tx.send(worker_queue.recv().is_err()).unwrap();
    });
    queue.close();
    assert!(rx.recv_timeout(Duration::from_secs(1)).unwrap());
    worker.join().unwrap();
    assert!(queue.send(MediaData::Reset).is_err());
    assert!(!queue.push_frame(frame(3, true)));
    assert_eq!(queue.len(), 0);
}

#[tokio::test]
async fn stalled_decoder_does_not_hide_control_messages_in_an_encrypted_stream() {
    let (host, viewer) = tokio::io::duplex(128);
    let addr = "127.0.0.1:21118".parse().unwrap();
    let mut host = Stream::Tcp(FramedStream::from(host, addr));
    let mut viewer = Stream::Tcp(FramedStream::from(viewer, addr));
    let key = secretbox::Key([43; secretbox::KEYBYTES]);
    host.set_key(key.clone());
    viewer.set_key(key);
    let sender = tokio::spawn(async move {
        for i in 0..40 {
            let mut msg = Message::new();
            msg.set_video_frame(frame(i, i == 0));
            host.send(&msg).await.unwrap();
        }
        let mut msg = Message::new();
        msg.set_test_delay(TestDelay {
            time: 1234,
            ..Default::default()
        });
        host.send(&msg).await.unwrap();
    });
    let queue = VideoQueue::default();
    let receive = async {
        loop {
            let bytes = viewer.next().await.unwrap().unwrap();
            match Message::parse_from_bytes(&bytes).unwrap().union {
                Some(message::Union::VideoFrame(vf)) => {
                    queue.push_frame(vf);
                }
                Some(message::Union::TestDelay(delay)) => {
                    assert_eq!(delay.time, 1234);
                    break;
                }
                _ => panic!("unexpected message"),
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(2), receive)
        .await
        .unwrap();
    sender.await.unwrap();
    assert!(queue.len() <= MAX_PENDING_FRAMES);
}

#[test]
fn actual_vp9_batch_decodes_the_latest_picture_identically_to_sequential_decode() {
    use scrap::{
        codec::{Decoder, Encoder, EncoderCfg},
        CodecFormat, EncodeInput, ImageFormat, ImageRgb, ImageTexture, VpxEncoderConfig,
        VpxVideoCodecId,
    };
    let mut encoder = Encoder::new(
        EncoderCfg::VPX(VpxEncoderConfig {
            width: 96,
            height: 64,
            quality: scrap::performance::STATIC_QUALITY,
            codec: VpxVideoCodecId::VP9,
            keyframe_interval: None,
        }),
        true,
    )
    .unwrap();
    let fmt = encoder.yuvfmt();
    let mut source = vec![128u8; 64 * fmt.stride[2] + fmt.v];
    let mut frames = Vec::new();
    for i in 0..4 {
        for y in 0..64 {
            for x in 0..96 {
                source[y * fmt.stride[0] + x] = ((x * 3 + y * 7 + i * 21) % 220 + 16) as u8;
            }
        }
        frames.push(
            encoder
                .encode_to_message(EncodeInput::YUV(&source), (i * 100) as _)
                .unwrap(),
        );
    }
    assert!(packets(&frames[0]).unwrap().frames.iter().any(|p| p.key));
    assert!(frames[1..]
        .iter()
        .flat_map(|vf| &packets(vf).unwrap().frames)
        .all(|p| !p.key));
    let queue = VideoQueue::default();
    let now = Instant::now();
    for vf in &frames {
        assert!(!queue.push_at(vf.clone(), now));
    }
    let batched = take(&queue);
    assert_eq!(
        packets(&batched).unwrap().frames.len(),
        frames
            .iter()
            .map(|v| packets(v).unwrap().frames.len())
            .sum::<usize>()
    );
    let decode = |input: &[VideoFrame]| {
        let mut decoder = Decoder::new(CodecFormat::VP9, None);
        let mut rgb = ImageRgb::new(ImageFormat::ARGB, 64);
        let mut texture = ImageTexture::default();
        for vf in input {
            assert!(decoder
                .handle_video_frame(
                    vf.union.as_ref().unwrap(),
                    &mut rgb,
                    &mut texture,
                    &mut true,
                    &mut None
                )
                .unwrap());
        }
        rgb.raw
    };
    let expected = decode(&frames);
    assert_eq!(expected, decode(&[batched]));
    queue.discard();
    assert!(!queue.push_frame(frames[2].clone()));
    assert_eq!(queue.len(), 0);
    for vf in &frames {
        assert!(!queue.push_at(vf.clone(), now));
    }
    let recovered = take(&queue);
    assert_eq!(
        expected,
        decode(&[frames[0].clone(), frames[1].clone(), recovered])
    );
}

#[test]
fn intact_tcp_burst_keeps_the_reference_chain_without_requesting_a_refresh() {
    let queue = VideoQueue::default();
    let now = Instant::now();
    // Replays the observed arrival burst, independently of the capacity constant.
    for pts in 0..11 {
        assert!(!queue.push_at(frame(pts, pts == 0), now));
    }
    let mut decoded = Vec::new();
    while queue.len() > 0 {
        decoded.extend(pts(&take(&queue)));
    }
    assert_eq!(decoded, (0..11).collect::<Vec<_>>());
    assert!(!queue.refresh_due());
}

#[test]
fn decoder_reset_and_reference_loss_clear_a_held_idle_estimate() {
    let active = Some(crate::video_capacity::CaptureState { generation: 1, idle: false });
    let idle = Some(crate::video_capacity::CaptureState { generation: 1, idle: true });
    for reset in [false, true] {
        let queue = VideoQueue::default();
        for _ in 0..6 { queue.record_capacity(Duration::from_millis(5), false); }
        assert_eq!(queue.estimated_capacity(Some(60), 60, active).fps, Some(60));
        assert_eq!(queue.estimated_capacity(None, 0, idle).fps, Some(60));
        if reset { queue.send(MediaData::Reset).unwrap(); } else { queue.discard(); }
        assert_eq!(queue.estimated_capacity(None, 0, idle).fps, None);
    }
}

#[test]
fn congested_transit_cannot_keep_a_high_idle_estimate() {
    let queue = VideoQueue::default();
    for _ in 0..6 { queue.record_capacity(Duration::from_millis(5), false); }
    let active = Some(crate::video_capacity::CaptureState { generation: 1, idle: false });
    let idle = Some(crate::video_capacity::CaptureState { generation: 1, idle: true });
    assert_eq!(queue.estimated_capacity(Some(60), 60, active).fps, Some(60));
    let now = Instant::now();
    queue.state.lock().unwrap().transit.observe(now - Duration::from_millis(200), 0);
    queue.state.lock().unwrap().transit.observe(now, 100);
    let reading = queue.estimated_capacity(Some(60), 12, idle);
    assert_eq!(reading.fps, Some(12));
    assert_eq!(reading.idle_age_seconds, None);
    queue.send(MediaData::Reset).unwrap();
    assert!(!queue.state.lock().unwrap().transit.congested(now));
}

#[cfg(all(windows, feature = "hwcodec"))]
#[test]
fn h26x_backlog_preserves_reference_order_without_presenting_every_old_frame() {
    for set_codec in [VideoFrame::set_h264s, VideoFrame::set_h265s] {
        let queue = VideoQueue::default();
        let now = Instant::now();
        for i in 0..6 {
            let mut vf = frame(i, i == 0);
            let data = packets(&vf).unwrap().clone();
            set_codec(&mut vf, data);
            assert!(!queue.push_at(vf, now));
        }
        assert_eq!(pts(&take(&queue)), [0, 1, 2, 3]);
        assert_eq!(pts(&take(&queue)), [4, 5]);
        assert_eq!(queue.len(), 0);
        assert_eq!(queue.state.lock().unwrap().bytes, 0);
    }
}

#[cfg(all(windows, feature = "hwcodec"))]
#[test]
fn h26x_recording_and_reset_boundaries_do_not_merge_frames() {
    for set_codec in [VideoFrame::set_h264s, VideoFrame::set_h265s] {
        let queue = VideoQueue::default();
        let h26x = |i| {
            let mut vf = frame(i, i == 0);
            let data = packets(&vf).unwrap().clone();
            set_codec(&mut vf, data);
            vf
        };
        queue.push_frame(h26x(0));
        queue.send(MediaData::Reset).unwrap();
        queue.push_frame(h26x(1));
        queue.send(MediaData::RecordScreen(true)).unwrap();
        queue.push_frame(h26x(2));
        queue.push_frame(h26x(3));
        queue.send(MediaData::RecordScreen(false)).unwrap();
        queue.push_frame(h26x(4));
        queue.push_frame(h26x(5));
        assert_eq!(pts(&take(&queue)), [0]);
        assert!(matches!(queue.recv().unwrap(), MediaData::Reset));
        assert_eq!(pts(&take(&queue)), [1]);
        assert!(matches!(queue.recv().unwrap(), MediaData::RecordScreen(true)));
        assert_eq!(pts(&take(&queue)), [2]);
        assert_eq!(pts(&take(&queue)), [3]);
        assert!(matches!(queue.recv().unwrap(), MediaData::RecordScreen(false)));
        assert_eq!(pts(&take(&queue)), [4, 5]);
    }
}

#[test]
fn recording_overload_reports_failure_without_stopping_control_reads() {
    let queue = VideoQueue::new(true);
    let now = Instant::now();
    queue.push_at(frame(1, true), now);
    assert!(queue.push_at(frame(2, false), now + MAX_QUEUE_AGE));
    assert!(queue.take_recording_failure());
    assert!(!queue.take_recording_failure());
    assert!(matches!(queue.recv().unwrap(), MediaData::RecordScreen(false)));
    queue.push_at(frame(3, true), now + MAX_QUEUE_AGE);
    assert_eq!(pts(&take(&queue)), [3]);
}

#[test]
fn block_updates_coalesce_in_the_real_decode_queue_without_losing_pixels() {
    let queue = VideoQueue::default();
    let mut encoder = crate::desktop_blocks::Encoder::new(256,128).unwrap();
    let mut pixels = vec![0;256*128*4];
    for n in 0..100 {
        pixels[(n % 256)*4] = n as u8;
        let mut frame = VideoFrame::new();
        frame.set_desktop_blocks(encoder.encode(pixels.clone(),n as i64).unwrap().unwrap());
        assert!(!queue.push_frame(frame));
    }
    assert_eq!(queue.len(),1);
    let queued = queue.state.lock().unwrap().bytes;
    let frame = take(&queue);
    assert_eq!(payload_bytes(&frame), queued);
    assert_eq!(queue.state.lock().unwrap().bytes, 0);
    let mut decoder = crate::desktop_blocks::Decoder::default();
    decoder.apply(crate::desktop_blocks::blocks(&frame).unwrap()).unwrap();
    assert_eq!(decoder.image().raw, pixels);
}

#[test]
fn desktop_updates_for_distinct_displays_cannot_merge() {
    let queue = VideoQueue::default();
    let mut encoder = crate::desktop_blocks::Encoder::new(4, 4).unwrap();
    for display in [0, 1] {
        let mut vf = VideoFrame::new();
        vf.display = display;
        vf.set_desktop_blocks(encoder.encode(vec![display as u8; 64], 0).unwrap().unwrap());
        assert!(!queue.push_frame(vf));
    }
    assert_eq!(queue.len(), 2);
    assert_eq!(take(&queue).display, 0);
    assert_eq!(take(&queue).display, 1);
}

#[test]
fn losing_a_queued_tile_requires_a_complete_surface_before_resuming() {
    let queue = VideoQueue::default();
    let now = Instant::now();
    let mut encoder = crate::desktop_blocks::Encoder::new(256, 128).unwrap();
    let mut decoder = crate::desktop_blocks::Decoder::default();
    let mut pixels = vec![0; 256 * 128 * 4];
    let mut frame = |pixels: &[u8], pts| {
        let mut vf = VideoFrame::new();
        vf.set_desktop_blocks(encoder.encode(pixels.to_vec(), pts).unwrap().unwrap());
        vf
    };
    let initial = frame(&pixels, 1);
    decoder.apply(crate::desktop_blocks::blocks(&initial).unwrap()).unwrap();
    pixels[0] = 11;
    let first = frame(&pixels, 2);
    assert!(!queue.push_at(first.clone(), now));
    queue.send(MediaData::Reset).unwrap();
    pixels[128 * 4] = 22;
    let second = frame(&pixels, 3);
    assert!(queue.push_at(second.clone(), now + MAX_QUEUE_AGE));
    assert_eq!(queue.len(), 0);
    assert!(matches!(queue.recv().unwrap(), MediaData::Reset));

    let mut full = crate::desktop_blocks::blocks(&first).unwrap().clone();
    crate::desktop_blocks::merge(&mut full, crate::desktop_blocks::blocks(&second).unwrap()).unwrap();
    let mut repair = VideoFrame::new();
    repair.set_desktop_blocks(full);
    assert!(!queue.push_at(repair, now + MAX_QUEUE_AGE));
    decoder.apply(crate::desktop_blocks::blocks(&take(&queue)).unwrap()).unwrap();
    assert_eq!(decoder.image().raw, pixels);
}

#[cfg(all(windows, feature = "vram", feature = "flutter"))]
#[test]
#[ignore = "wall-clock measurement on an idle Windows desktop"]
fn presentation_wait_benchmark() {
    let queue = VideoQueue::default();
    let mut wait = PresentWait::new();
    for us in [2_000, 4_167, 8_333] {
        let mut elapsed = Vec::new();
        for _ in 0..100 {
            let start = Instant::now();
            assert!(!queue.ready_before(start + Duration::from_micros(us), &mut wait));
            elapsed.push(start.elapsed().as_micros());
        }
        elapsed.sort_unstable();
        println!("presentation wait {us} us: median={} us p95={} us", elapsed[49], elapsed[94]);
    }
}

#[cfg(all(windows, feature = "vram", feature = "flutter"))]
#[test]
fn presentation_wait_wakes_on_command_and_close() {
    let queue = Arc::new(VideoQueue::default());
    let producer = queue.clone();
    let sender = thread::spawn(move || {
        thread::sleep(Duration::from_millis(10));
        producer.send(MediaData::RecordScreen(true)).unwrap();
    });
    let mut wait = PresentWait::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    assert!(queue.ready_before(deadline, &mut wait));
    assert!(matches!(queue.recv(), Ok(MediaData::RecordScreen(true))));
    sender.join().unwrap();
    let producer = queue.clone();
    let closer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(10));
        producer.close();
    });
    assert!(queue.ready_before(deadline, &mut wait));
    assert!(queue.recv().is_err());
    closer.join().unwrap();
    assert!(Instant::now() < deadline);
}
