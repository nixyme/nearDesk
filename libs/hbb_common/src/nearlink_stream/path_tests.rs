//! nearDesk fork. Only network conditions are simulated. Both ends use the
//! production desktop sender, reliability state, path probes and reader.
use super::*;
use std::sync::{mpsc as sync, Mutex, Weak};

#[derive(Default)]
struct Wire {
    blackhole: AtomicBool,
    small_only: AtomicBool,
    hold_video: AtomicBool,
    dropped: AtomicU64,
    controls: AtomicU64,
    video: AtomicU64,
    offered: AtomicU64,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum Capacity {
    Unlimited,
    Shared24,
    Independent11,
}

struct Bottleneck {
    capacity: Capacity,
    epoch: Instant,
    next_us: Mutex<[u64; 2]>,
}

impl Bottleneck {
    fn new(capacity: Capacity) -> Self {
        Self {
            capacity,
            epoch: Instant::now(),
            next_us: Mutex::new([0; 2]),
        }
    }

    fn admit(&self, direction: usize, bytes: usize) -> Option<Instant> {
        const PERIOD: u64 = 400_000;
        // A shared last hop stalls for 45 ms every 400 ms. Independent
        // links use continuous service and each has room for a 48 KiB burst
        // (36 ms at 11 Mbit/s), so dropping only starts on sustained overload.
        let (mbps, queue_us, active) = match self.capacity {
            Capacity::Shared24 => (24, 25_000, PERIOD - 45_000),
            Capacity::Independent11 => (11, 100_000, PERIOD),
            Capacity::Unlimited => unreachable!(),
        };
        let time = self.epoch.elapsed().as_micros() as u64;
        let available = time / PERIOD * active + (time % PERIOD).min(active);
        let mut next = self.next_us.lock().unwrap();
        let done = next[direction].max(available) + (bytes as u64 * 8).div_ceil(mbps);
        if done > available + queue_us {
            return None;
        }
        next[direction] = done;
        Some(self.epoch + Duration::from_micros(done / active * PERIOD + done % active))
    }
}

struct Endpoint {
    wire: Arc<Wire>,
    tx: sync::SyncSender<(Instant, Vec<u8>)>,
    rx: Mutex<sync::Receiver<Vec<u8>>>,
    delay: Duration,
    loss: u64,
    sequence: AtomicU64,
    bottleneck: Option<Arc<Bottleneck>>,
    direction: usize,
}

impl PacketLink for Endpoint {
    fn send(&self, bytes: &[u8]) -> Result<(), String> {
        self.wire
            .offered
            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
        if bytes.len() >= SEGMENT_HEADER && bytes[0] & 15 == KIND_DATA {
            match bytes[0] >> 4 {
                0 => {
                    self.wire.controls.fetch_add(1, Ordering::Relaxed);
                }
                2 => {
                    self.wire.video.fetch_add(1, Ordering::Relaxed);
                }
                _ => (),
            }
        }
        // Independent deterministic sequences in each direction, including
        // probes, ACKs and retransmits. A blackhole also drops probes.
        let n = self.sequence.fetch_add(1, Ordering::Relaxed);
        let mut x = n.wrapping_mul(0x9e3779b97f4a7c15);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        if self.wire.blackhole.load(Ordering::Relaxed)
            || (bytes.len() > 512 && self.wire.small_only.load(Ordering::Relaxed))
            || (bytes.first() == Some(&(KIND_DATA | (TrafficLane::Video as u8) << 4))
                && self.wire.hold_video.load(Ordering::Relaxed))
            || (x ^ (x >> 27)) % 100 < self.loss
        {
            self.wire.dropped.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        let departure = if let Some(queue) = &self.bottleneck {
            let Some(due) = queue.admit(self.direction, bytes.len()) else {
                self.wire.dropped.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            };
            due
        } else {
            Instant::now()
        };
        self.tx
            .try_send((departure + self.delay, bytes.to_vec()))
            .map_err(|e| e.to_string())
    }

    fn recv(&self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        Ok(self.rx.lock().unwrap().recv_timeout(timeout).ok())
    }

    fn local_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 0))
    }

    fn metrics(&self) -> nearlink_engine::LinkMetrics {
        nearlink_engine::LinkMetrics {
            rtt_ms: Some(self.delay.as_millis() as u32 * 2),
            ..Default::default()
        }
    }
}

fn pipe() -> (
    sync::SyncSender<(Instant, Vec<u8>)>,
    Mutex<sync::Receiver<Vec<u8>>>,
) {
    let (tx, outgoing) = sync::sync_channel::<(Instant, Vec<u8>)>(2048);
    let (incoming, rx) = sync::sync_channel(2048);
    std::thread::spawn(move || {
        #[cfg(windows)]
        let mut timer = windows_timer::SessionTimer::new();
        for (due, bytes) in outgoing {
            let wait = due.saturating_duration_since(Instant::now());
            #[cfg(windows)]
            timer.sleep(wait);
            #[cfg(not(windows))]
            std::thread::sleep(wait);
            if incoming.send(bytes).is_err() {
                break;
            }
        }
    });
    (tx, Mutex::new(rx))
}

fn link(
    wire: &Arc<Wire>,
    path: u64,
    loss: u64,
    queue: Option<Arc<Bottleneck>>,
) -> (Endpoint, Endpoint) {
    let (ab, b) = pipe();
    let (ba, a) = pipe();
    let endpoint = |tx, rx, direction| Endpoint {
        wire: wire.clone(),
        tx,
        rx,
        delay: Duration::from_millis(15),
        loss,
        sequence: AtomicU64::new(1 + path * 100_000 + direction as u64 * 50_000),
        bottleneck: queue.clone(),
        direction,
    };
    (endpoint(ab, a, 0), endpoint(ba, b, 1))
}

type Stream = NearlinkStream<Endpoint>;

struct Pair {
    sender: Stream,
    receiver: Stream,
    wires: [Arc<Wire>; 2],
    endpoints: Vec<Weak<Endpoint>>,
}

async fn wait_for(mut ready: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("transport condition timed out");
}

impl Pair {
    async fn open(dual: bool, loss: u64, capacity: Capacity) -> Self {
        let wires = [Arc::new(Wire::default()), Arc::new(Wire::default())];
        let shared = (capacity == Capacity::Shared24).then(|| Arc::new(Bottleneck::new(capacity)));
        let queue = || match capacity {
            Capacity::Independent11 => Some(Arc::new(Bottleneck::new(capacity))),
            _ => shared.clone(),
        };
        let (a, b) = link(&wires[0], 0, loss, queue());
        let open = |endpoint| {
            NearlinkStream::open_with_service_slice(endpoint, Duration::from_millis(3)).unwrap()
        };
        let (sender, receiver) = (open(a), open(b));
        sender.desktop_pacing.store(true, Ordering::Release);
        let mut endpoints = vec![
            Arc::downgrade(sender.link()),
            Arc::downgrade(receiver.link()),
        ];
        if dual {
            let (a, b) = link(&wires[1], 1, loss, queue());
            for (stream, path) in [(&sender, a), (&receiver, b)] {
                let path = Arc::new(path);
                endpoints.push(Arc::downgrade(&path));
                assert!(stream.paths.attach(1, path));
            }
        }
        wait_for(|| {
            [&sender, &receiver].iter().all(|s| {
                s.lanes_ready.load(Ordering::Acquire)
                    && (!dual || s.paths.has_secondary(Instant::now()))
            })
        })
        .await;
        Self {
            sender,
            receiver,
            wires,
            endpoints,
        }
    }

    async fn finish(self) {
        wait_for(|| self.sender.queued_bytes() == 0).await;
        let Pair {
            sender,
            mut receiver,
            endpoints,
            ..
        } = self;
        // A lost FIN is legal under injected loss. Check for late duplicate
        // application deliveries before cancelling both ends explicitly.
        assert!(
            tokio::time::timeout(Duration::from_millis(100), receiver.rx.recv())
                .await
                .is_err()
        );
        drop((sender, receiver));
        wait_for(|| endpoints.iter().all(|link| link.strong_count() == 0)).await;
    }
}

#[tokio::test]
async fn new_holes_skip_the_repeat_delay_without_resending_old_or_unsent_chunks() {
    let (endpoint, _peer) = link(&Arc::new(Wire::default()), 0, 0, None);
    let mut sender = Sender::new(Arc::new(endpoint), CancellationToken::new());
    sender.desktop_pacing.store(true, Ordering::Relaxed);
    sender.lane = TrafficLane::Video as u8;
    let size = 12 * SEND_CHUNK;
    let budget = SendBudget::new(size, 1);
    let frame = budget
        .reserve(size as u32)
        .await
        .frame(Bytes::from(vec![0; size]));
    sender.handle(ToSender::Frame(frame));
    assert_eq!(sender.pace_burst(6), 6);
    sender.on_ack(0, vec![(0, vec![0x40, 0x20])]);
    assert_eq!(sender.pace_large_repairs(1), 1);
    sender.on_ack(0, vec![(0, vec![0x44, 0x20])]);
    assert_eq!(sender.flight[0].repair, [5]);
    assert_eq!(sender.pace_large_repairs(1), 1);
    assert_eq!(sender.pace_burst(6), 6);
    sender.on_ack(0, vec![(0, vec![0x40, 0x20])]);
    assert_eq!(sender.flight[0].repair, [10]);
    assert_eq!(sender.pace_large_repairs(1), 1);
    sender.on_ack(0, vec![(0, vec![0x44, 0x20])]);
    assert!(sender.flight[0].repair.is_empty());
    sender.flight[0].last_bitmap_retx = Instant::now() - Duration::from_millis(32);
    sender.on_ack(0, vec![(0, vec![0x44, 0x20])]);
    assert_eq!(sender.flight[0].repair, [1, 5, 10]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blackholed_primary_fails_over_and_recovers_without_double_delivery() {
    let mut pair = Pair::open(true, 0, Capacity::Unlimited).await;
    let control = Bytes::from_static(b"mouse down");
    pair.sender.send_bytes(control.clone()).await.unwrap();
    assert_eq!(
        pair.receiver.next_timeout(3000).await.unwrap().unwrap(),
        control
    );
    assert!(pair
        .wires
        .iter()
        .all(|wire| wire.controls.load(Ordering::Relaxed) > 0));
    let failed = pair.sender.paths.best_id();
    let wire = &pair.wires[failed];
    wire.blackhole.store(true, Ordering::Relaxed);
    for seq in 0..4 {
        let bytes = Bytes::from(vec![seq; 65_537]);
        pair.sender
            .write_frame(bytes.clone(), false, TrafficLane::Video, None)
            .await
            .unwrap();
        assert_eq!(
            pair.receiver.next_timeout(5000).await.unwrap().unwrap(),
            bytes
        );
    }
    wait_for(|| {
        pair.sender.paths.best_id() == 1 - failed
            && !pair.sender.paths.has_secondary(Instant::now())
    })
    .await;
    assert!(wire.dropped.load(Ordering::Relaxed) > 0);
    assert!(pair.wires[1 - failed].video.load(Ordering::Relaxed) > 0);
    wire.blackhole.store(false, Ordering::Relaxed);
    wait_for(|| pair.sender.paths.has_secondary(Instant::now())).await;
    pair.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disposable_preview_overtakes_a_missing_picture_without_abandoning_it() {
    let mut pair = Pair::open(true, 0, Capacity::Unlimited).await;
    wait_for(|| pair.sender.preview_ready.load(Ordering::Acquire)).await;
    for path in &pair.wires {
        path.hold_video.store(true, Ordering::Relaxed);
    }
    let picture = payload(3, true);
    pair.sender
        .write_frame(picture.clone(), true, TrafficLane::Video, None)
        .await
        .unwrap();
    let preview = Bytes::from_static(b"disposable preview");
    pair.sender
        .write_lane(preview.clone(), false, PREVIEW, None)
        .await
        .unwrap();
    assert_eq!(
        pair.receiver.next_timeout(1000).await.unwrap().unwrap(),
        preview
    );
    for path in &pair.wires {
        path.hold_video.store(false, Ordering::Relaxed);
    }
    assert_eq!(
        pair.receiver.next_timeout(3000).await.unwrap().unwrap(),
        picture
    );
    pair.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn video_survives_a_path_that_only_passes_small_datagrams() {
    let mut pair = Pair::open(true, 0, Capacity::Unlimited).await;
    let failed = pair.sender.paths.best_id();
    pair.wires[failed].small_only.store(true, Ordering::Release);
    for i in 0..15 {
        let data = payload(i, true);
        pair.sender
            .write_frame(data.clone(), false, TrafficLane::Video, None)
            .await
            .unwrap();
        assert_eq!(
            pair.receiver.next_timeout(3000).await.unwrap().unwrap(),
            data
        );
    }
    assert!(pair.wires[failed].dropped.load(Ordering::Relaxed) > 0);
    assert!(pair.wires[1 - failed].video.load(Ordering::Relaxed) > 0);
    pair.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dual_path_loss_repairs_fragmented_frames_exactly_once() {
    let mut pair = Pair::open(true, 5, Capacity::Unlimited).await;
    for seq in 0..8 {
        let data: Vec<u8> = (0..48_137).map(|n| (n * 17 + seq) as u8).collect();
        let expected = Bytes::from(data);
        pair.sender
            .write_frame(expected.clone(), false, TrafficLane::Video, None)
            .await
            .unwrap();
        assert_eq!(
            pair.receiver.next_timeout(5000).await.unwrap().unwrap(),
            expected
        );
    }
    assert!(pair
        .wires
        .iter()
        .any(|wire| wire.dropped.load(Ordering::Relaxed) > 0));
    pair.finish().await;
}

const SAMPLES: usize = 240;
const VIDEO_EVERY: usize = 3;
const VIDEO_BYTES: usize = 48 * 1024;

fn payload(seq: usize, video: bool) -> Bytes {
    let mut bytes = vec![seq as u8; if video { VIDEO_BYTES } else { 24 }];
    bytes[0] = u8::from(video);
    Bytes::from(bytes)
}

// Use one monotonic schedule on every platform. The default Windows tick
// may be 15.6 ms, which would underload the simulated queue by a third.
fn cadence() -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel(SAMPLES);
    std::thread::spawn(move || {
        #[cfg(windows)]
        let mut timer = windows_timer::SessionTimer::new();
        let epoch = Instant::now();
        for i in 0..SAMPLES {
            let due = epoch + Duration::from_millis(10 * i as u64);
            let wait = due.saturating_duration_since(Instant::now());
            #[cfg(windows)]
            timer.sleep(wait);
            #[cfg(not(windows))]
            std::thread::sleep(wait);
            if tx.try_send(()).is_err() {
                break;
            }
        }
    });
    rx
}

async fn measure(dual: bool, loss: u64, outage_ms: u64, capacity: Capacity) {
    let mut pair = Pair::open(dual, loss, capacity).await;
    if capacity == Capacity::Independent11 {
        // Measure sustained capacity after both routes have had a chance
        // to collect ten 25 ms probes, separately from cold-start tests.
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let sender = &pair.sender;
    let receiver = &mut pair.receiver;
    let wires = &pair.wires;
    let offered = || {
        wires
            .iter()
            .map(|w| w.offered.load(Ordering::Relaxed))
            .sum::<u64>()
    };
    let initial_bytes = offered();
    let send = async {
        let mut starts = Vec::with_capacity(SAMPLES);
        let mut video_starts = Vec::with_capacity(SAMPLES / VIDEO_EVERY);
        let mut pace = cadence();
        for seq in 0..SAMPLES {
            pace.recv().await.expect("sample clock stopped");
            starts.push(Instant::now());
            sender
                .write_frame(payload(seq, false), false, TrafficLane::Control, None)
                .await
                .unwrap();
            if seq % VIDEO_EVERY == 0 {
                video_starts.push(Instant::now());
                sender
                    .write_frame(
                        payload(seq / VIDEO_EVERY, true),
                        false,
                        TrafficLane::Video,
                        None,
                    )
                    .await
                    .unwrap();
            }
        }
        (starts, video_starts)
    };
    let outage = async {
        if outage_ms > 0 {
            tokio::time::sleep(Duration::from_millis(800)).await;
            let failed = sender.paths.best_id();
            let original = &wires[failed];
            original.blackhole.store(true, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(outage_ms)).await;
            original.blackhole.store(false, Ordering::Relaxed);
            return Some(failed);
        }
        None
    };
    let receive = async {
        let mut arrivals = Vec::with_capacity(SAMPLES);
        let mut video = Vec::with_capacity(SAMPLES / VIDEO_EVERY);
        while arrivals.len() < SAMPLES || video.len() < SAMPLES / VIDEO_EVERY {
            let data = receiver.next_timeout(5000).await.unwrap().unwrap();
            let now = Instant::now();
            if data[0] == 0 {
                assert_eq!(data, payload(arrivals.len(), false));
                arrivals.push(now);
            } else {
                assert_eq!(data, payload(video.len(), true));
                video.push(now);
            }
        }
        (arrivals, video)
    };
    let ((starts, video_starts), (arrivals, video), failed) =
        tokio::time::timeout(Duration::from_secs(20), async {
            tokio::join!(send, receive, outage)
        })
        .await
        .expect("simulated WAN did not drain");
    let span = starts.last().unwrap().duration_since(starts[0]);
    let end = starts[0] + Duration::from_millis(10 * SAMPLES as u64);
    let delivered = video.iter().filter(|&&time| time <= end).count();
    let video_span = video.last().unwrap().duration_since(starts[0]);
    let video_mbps = (video.len() * VIDEO_BYTES * 8) as f64 / video_span.as_secs_f64() / 1e6;
    let offered_bytes = offered() - initial_bytes;
    let throughput = offered_bytes as f64 * 8.0 / starts[0].elapsed().as_secs_f64() / 1e6;
    let latency = |sent: Vec<Instant>, received: Vec<Instant>| {
        assert_eq!(sent.len(), received.len());
        let mut times: Vec<_> = sent
            .into_iter()
            .zip(received)
            .map(|(s, r)| r.duration_since(s).as_micros())
            .collect();
        times.sort_unstable();
        [50, 95, 99, 100].map(|p| times[(times.len() * p).div_ceil(100) - 1])
    };
    let [p50, p95, p99, max] = latency(starts, arrivals);
    let video_p95 = latency(video_starts, video)[1];
    let counts = |wire: &Wire| {
        (
            wire.controls.load(Ordering::Relaxed),
            wire.video.load(Ordering::Relaxed),
            wire.dropped.load(Ordering::Relaxed),
        )
    };
    println!("sim_rtt_ms=30 loss_pct={} outage_ms={} failed={:?} capacity={:?} paths={} n={} send_span_ms={} input_us_p50={} p95={} p99={} max={} video_us_p95={} video_by_2400ms={} last_video_ms={} video_goodput_mbps={:.3} offered_bytes={} offered_mbps={:.3} (control,video,drops)={:?}/{:?}",
        loss, outage_ms, failed, capacity, 1 + usize::from(dual), SAMPLES, span.as_millis(), p50, p95, p99, max,
        video_p95, delivered, video_span.as_millis(), video_mbps, offered_bytes, throughput, counts(&pair.wires[0]), counts(&pair.wires[1]));
    pair.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "timed WAN simulation; run alone with --ignored --nocapture"]
async fn multipath_benchmark() {
    for (loss, outage_ms, capacity) in [
        (0, 0, Capacity::Unlimited),
        (5, 0, Capacity::Unlimited),
        (0, 200, Capacity::Unlimited),
        (0, 0, Capacity::Shared24),
    ] {
        for dual in [false, true] {
            measure(dual, loss, outage_ms, capacity).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "independent WAN links; run alone with --ignored --nocapture"]
async fn multipath_benchmark_independent_capacity() {
    for dual in [false, true] {
        measure(dual, 0, 0, Capacity::Independent11).await;
    }
}
