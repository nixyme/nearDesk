use super::*;
use std::convert::TryInto;

#[tokio::test]
async fn only_unacknowledged_independent_frames_of_one_display_can_be_replaced() {
    let (link, _peer) = loopback_link();
    let link = Arc::new(link);
    for (first, next, skips) in [(Some(0), Some(0), true), (Some(1), Some(0), false),
                                 (None, Some(0), false), (Some(0), None, false)] {
        let mut sender = Sender::new(link.clone(), CancellationToken::new());
        sender.lane = TrafficLane::Video as u8;
        let budget = SendBudget::new(2048, 2);
        for display in [first, next] {
            let mut frame = budget.reserve(100).await.frame(Bytes::from(vec![3; 100]));
            frame.replaceable_display = display;
            sender.handle(ToSender::Frame(frame));
            sender.pace_burst(8);
        }
        assert_eq!(sender.flight.len(), if skips { 1 } else { 2 });
        assert_eq!(sender.flight.back().unwrap().data_kind & 15 == KIND_REPLACE_VIDEO, skips);
        sender.on_ack(1, Vec::new());
        assert_eq!(sender.flight.len(), 1);
        sender.on_ack(2, Vec::new());
        assert!(sender.flight.is_empty());
        assert_eq!(budget.available_bytes(), 2048);
    }
}

#[tokio::test]
async fn legacy_peer_delivers_mixed_classes_on_the_original_sequence() {
    let (a, b) = loopback_link();
    let sender = NearlinkStream::open_with_service_slice(a, READ_SLICE).unwrap();
    let mut peer = NearlinkStream::open(b).unwrap();
    for class in [TrafficLane::Video, TrafficLane::Control, TrafficLane::Audio, TrafficLane::Bulk] {
        let bytes = Bytes::from(vec![class as u8; 100]);
        sender.write_frame(bytes.clone(), false, class, None).await.unwrap();
        assert_eq!(peer.next_timeout(3000).await.unwrap().unwrap(), bytes);
    }
    assert!(!sender.lanes_ready.load(Ordering::Acquire));
}

const SAMPLES: usize = 160;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_lane_accept_promotes_early_media_after_delivery() {
    struct Capture(nearlink_engine::Link, std::sync::mpsc::Sender<(u8, u8)>);
    impl PacketLink for Capture {
        fn send(&self, data: &[u8]) -> Result<(), String> {
            if data.len() >= 10 && data[0] & 15 == KIND_DATA {
                let _ = self.1.send((data[0] >> 4, *data.last().unwrap()));
            }
            PacketLink::send(&self.0, data)
        }
        fn recv(&self, timeout: Duration) -> Result<Option<Vec<u8>>, String> { PacketLink::recv(&self.0, timeout) }
        fn local_addr(&self) -> SocketAddr { self.0.local_addr() }
        fn metrics(&self) -> nearlink_engine::LinkMetrics { self.0.metrics() }
    }
    let (a, b, _proxy) = delayed_link(5, 0, Duration::from_millis(8));
    let (events, seen) = std::sync::mpsc::channel();
    let sender = NearlinkStream::open_with_service_slice(Capture(a, events), READ_SLICE).unwrap();
    for (class, tag) in [(TrafficLane::Video, 11), (TrafficLane::Audio, 12)] {
        sender.write_frame(Bytes::from(vec![tag]), false, class, None).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut receiver = NearlinkStream::open_with_service_slice(b, READ_SLICE).unwrap();
    for tag in [11, 12] {
        assert_eq!(&receiver.next_timeout(4000).await.unwrap().unwrap()[..], &[tag]);
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        while !sender.lanes_ready.load(Ordering::Acquire) || sender.budget.available_bytes() != SEND_BUFFER_BYTES {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }).await.expect("legacy frames acknowledged");
    for (class, tag) in [(TrafficLane::Audio, 21), (TrafficLane::Video, 22), (TrafficLane::Control, 20)] {
        sender.write_frame(Bytes::from(vec![tag]), true, class, None).await.unwrap();
    }
    let packets: Vec<_> = seen.try_iter().collect();
    for pair in [(0, 11), (0, 12), (0, 20), (1, 21), (2, 22)] {
        assert!(packets.contains(&pair), "missing {:?} in {:?}", pair, packets);
    }
}

async fn measured_link(loss: u32, loaded: bool) -> [(usize, u64); 2] {
    let (a, b, _proxy) = delayed_link(loss, 0, Duration::from_millis(15));
    let sender = NearlinkStream::open_with_service_slice(a, READ_SLICE).unwrap();
    let mut receiver = NearlinkStream::open_with_service_slice(b, READ_SLICE).unwrap();
    sender.desktop_pacing.store(true, Ordering::Relaxed);
    tokio::time::timeout(Duration::from_secs(2), async {
        while !sender.lanes_ready.load(Ordering::Acquire) || !receiver.lanes_ready.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("capability exchange");
    let epoch = Instant::now();
    let probes = async {
        let mut pace = tokio::time::interval(Duration::from_millis(20));
        pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        for seq in 0..SAMPLES {
            pace.tick().await;
            for class in [TrafficLane::Control, TrafficLane::Audio] {
                let mut sample = vec![class as u8; if class == TrafficLane::Audio { 240 } else { 16 }];
                sample[1..5].copy_from_slice(&(seq as u32).to_be_bytes());
                sample[5..13].copy_from_slice(&(epoch.elapsed().as_micros() as u64).to_be_bytes());
                sender.write_frame(sample.into(), false, class, None).await.unwrap();
            }
        }
    };
    let upload = async {
        if loaded {
            let mut pace = tokio::time::interval(Duration::from_millis(80));
            pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            for seq in 0..SAMPLES / 4 {
                pace.tick().await;
                for (class, len) in [(TrafficLane::Video, 100 * 1024), (TrafficLane::Bulk, 64 * 1024)] {
                    let mut block = vec![class as u8; len];
                    block[1] = seq as u8;
                    sender.write_frame(block.into(), false, class, None).await.unwrap();
                }
            }
        }
    };
    let collect = async {
        let mut latency = [Vec::new(), Vec::new()];
        let mut seen = [None; 2];
        let mut blocks = [0, 0];
        loop {
            let done = latency[0].len() == SAMPLES && (!loaded || blocks == [SAMPLES / 4; 2]);
            let next = receiver.next_timeout(if done { 250 } else { 5000 }).await;
            let Some(next) = next else { assert!(done, "reliable traffic did not drain"); break };
            let data = next.unwrap();
            let class = usize::from(data[0]);
            if class < 2 {
                let seq = u32::from_be_bytes(data[1..5].try_into().unwrap());
                assert!(seen[class].is_none_or(|last| seq > last));
                seen[class] = Some(seq);
                let sent = u64::from_be_bytes(data[5..13].try_into().unwrap());
                latency[class].push(epoch.elapsed().as_micros() as u64 - sent);
            } else {
                assert_eq!(data.len(), if class == 2 { 100 * 1024 } else { 64 * 1024 });
                assert_eq!(usize::from(data[1]), blocks[class - 2]);
                assert!(data[2..].iter().all(|&v| usize::from(v) == class));
                blocks[class - 2] += 1;
            }
        }
        latency.map(|mut values| {
            values.sort_unstable();
            (values.len(), values[(values.len() * 95).div_ceil(100) - 1])
        })
    };
    let (_, _, metrics) = tokio::join!(probes, upload, collect);
    metrics
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "timed loss simulation; run separately from CPU-intensive tests"]
async fn input_and_audio_p95_with_concurrent_video_and_file_upload() {
    let mut within_target = true;
    for loss in [1, 2, 5] {
        let baseline = measured_link(loss, false).await;
        let loaded = measured_link(loss, true).await;
        for (class, (before, after)) in ["input", "audio"].iter().zip(baseline.iter().zip(loaded)) {
            let delta = after.1 as i64 - before.1 as i64;
            println!("loss={}% rtt_ms=30 {} baseline={}/{} p95_us={} loaded={}/{} p95_us={} delta_us={}",
                loss, class, before.0, SAMPLES, before.1, after.0, SAMPLES, after.1, delta);
            within_target &= delta <= 5000;
        }
    }
    assert!(within_target, "P95 increase above 5 ms");
}
