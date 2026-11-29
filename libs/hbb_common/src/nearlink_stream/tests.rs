use super::*;

#[tokio::test]
async fn desktop_paces_first_sends_and_repairs_across_standby_blocks() {
    let (link, _peer) = loopback_link();
    let mut sender = Sender::new(Arc::new(link), CancellationToken::new());
    sender.desktop_pacing.store(true, Ordering::Relaxed);
    let chunks = DESKTOP_PACING_BURST * 2;
    let size = chunks * SEND_CHUNK;
    let budget = SendBudget::new(2 * size, 2);
    for _ in 0..2 {
        let frame = budget.reserve(size as u32).await.frame(Bytes::from(vec![0; size]));
        sender.handle(ToSender::Frame(frame));
    }
    for _ in 0..4 {
        assert_eq!(sender.pace(), DESKTOP_PACING_BURST);
    }
    assert_eq!(sender.pace(), 0);

    for frame in &mut sender.flight {
        frame.last_activity = Instant::now() - RTO_CEILING * 2;
    }
    // The first timeout probes each block instead of duplicating both bodies.
    assert_eq!(sender.check_rto(), 2);
    let missing = vec![0xff; chunks.div_ceil(8)];
    sender.on_ack(0, vec![(0, missing.clone()), (1, missing)]);
    assert_eq!(sender.flight[0].repair.len(), chunks);
    assert_eq!(sender.flight[1].repair.len(), chunks);
    assert_eq!(sender.pace_large_repairs(), REPAIR_CHUNKS_PER_TICK);
    sender.on_ack(2, vec![]);
    assert_eq!(sender.pace_large_repairs(), 0);
}

#[tokio::test]
async fn paced_desktop_completes_at_last_first_transmission_before_any_ack() {
    use tokio::sync::oneshot;
    let (link, _peer) = loopback_link();
    let mut sender = Sender::new(Arc::new(link), CancellationToken::new());
    let bytes = SEND_CHUNK * (PACING_BURST + 1);
    let budget = SendBudget::new(bytes, 1);
    let mut frame = budget.reserve(bytes as u32).await.frame(Bytes::from(vec![0; bytes]));
    let (sent, mut completion) = oneshot::channel();
    frame.first_sent = Some(sent);
    sender.handle(ToSender::Frame(frame));
    assert_eq!(sender.pace(), PACING_BURST);
    assert!(matches!(completion.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
    assert_eq!(sender.pace(), 1);
    assert!(completion.try_recv().is_ok());
    assert_eq!(sender.flight.len(), 1, "transport still owns the unacknowledged bytes");
}

#[tokio::test]
async fn moving_frames_to_flight_keeps_budget_until_acknowledged() {
    use futures::FutureExt;
    let (link, _peer) = loopback_link();
    let mut sender = Sender::new(Arc::new(link), CancellationToken::new());
    let budget = SendBudget::new(10, 2);
    let (tx, mut rx) = mpsc::channel(2);
    for _ in 0..2 {
        let frame = budget.reserve(5).await.frame(Bytes::from_static(b"test"));
        tx.send(ToSender::Frame(frame)).await.unwrap();
    }
    assert!(budget.reserve(1).now_or_never().is_none());
    while let Ok(msg) = rx.try_recv() {
        sender.handle(msg);
    }
    // This was the leak: draining the channel must not let a producer grow `flight` forever.
    assert!(budget.reserve(1).now_or_never().is_none());
    sender.on_ack(1, Vec::new());
    let released = budget
        .reserve(5)
        .now_or_never()
        .expect("ACK releases one frame");
    assert!(budget.reserve(1).now_or_never().is_none());
    drop(sender);
    let _remaining = budget
        .reserve(5)
        .now_or_never()
        .expect("close releases flight");
    drop(released);
}

#[tokio::test]
async fn a_silent_peer_backpressures_and_ack_progress_reopens_admission() {
    let (link, peer) = loopback_link();
    let mut a = NearlinkStream::open(link).unwrap();
    for _ in 0..SEND_BUFFER_FRAMES {
        a.send_bytes(Bytes::from_static(b"queued")).await.unwrap();
    }
    a.set_send_timeout(30);
    let err = a
        .send_bytes(Bytes::from_static(b"timed out"))
        .await
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<io::Error>().unwrap().kind(),
        ErrorKind::TimedOut
    );

    let mut b = NearlinkStream::open(peer).unwrap();
    a.set_send_timeout(5_000);
    a.send_bytes(Bytes::from_static(b"after ack"))
        .await
        .expect("ACK wakes admission");
    for _ in 0..SEND_BUFFER_FRAMES {
        assert_eq!(
            &b.next_timeout(5_000).await.unwrap().unwrap()[..],
            b"queued"
        );
    }
    // A timed-out admission must not appear on the wire or consume a sequence number.
    assert_eq!(
        &b.next_timeout(5_000).await.unwrap().unwrap()[..],
        b"after ack"
    );
}

#[tokio::test]
async fn byte_budget_is_reached_before_frame_count_for_large_messages() {
    let (link, _peer) = loopback_link();
    let mut a = NearlinkStream::open(link).unwrap();
    for _ in 0..SEND_BUFFER_BYTES / MAX_FRAME_BYTES {
        a.send_bytes(Bytes::from(vec![0; MAX_FRAME_BYTES - 4]))
            .await
            .unwrap();
    }
    a.set_send_timeout(30);
    assert!(a.send_bytes(Bytes::from_static(b"full")).await.is_err());
    let weak = Arc::downgrade(a.link());
    drop(a);
    wait_for_link_release(weak).await;
}

async fn wait_for_link_release(weak: std::sync::Weak<nearlink_engine::Link>) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while weak.strong_count() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("workers must release the socket after cancellation");
}

#[tokio::test]
async fn idle_close_releases_workers_and_allows_rebinding_the_port() {
    let (link, _peer) = loopback_link();
    let a = NearlinkStream::open(link).unwrap();
    let addr = a.local_addr();
    let weak = Arc::downgrade(a.link());
    drop(a);
    wait_for_link_release(weak).await;
    let _rebound = std::net::UdpSocket::bind(addr).expect("the old socket must be closed");
}

#[tokio::test]
async fn close_cancels_a_receiver_blocked_on_session_delivery() {
    let (link, peer) = loopback_link();
    let mut a = NearlinkStream::open(link).unwrap();
    let b = NearlinkStream::open(peer).unwrap();
    for _ in 0..CHANNEL_DEPTH + 2 {
        a.send_bytes(Bytes::from_static(b"fill receive channel"))
            .await
            .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while b.rx.len() != CHANNEL_DEPTH {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("receive queue becomes full");
    // Model the other worker ending while the stream and its full receive queue still exist.
    let cancel = b.cancel.clone();
    cancel.cancel();
    let weak = Arc::downgrade(b.link());
    tokio::time::timeout(Duration::from_secs(3), async {
        while weak.strong_count() != 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both workers stop even while the stream retains a full queue");
    drop(b);
    wait_for_link_release(weak).await;
}

#[tokio::test]
async fn cancellation_releases_a_writer_waiting_for_budget() {
    let (link, _peer) = loopback_link();
    let mut a = NearlinkStream::open(link).unwrap();
    let _all_bytes = a.budget.reserve(SEND_BUFFER_BYTES as u32).await;
    let cancel = a.cancel.clone();
    let send = a.send_bytes(Bytes::from_static(b"cancelled"));
    tokio::pin!(send);
    assert!(tokio::time::timeout(Duration::from_millis(20), &mut send)
        .await
        .is_err());
    cancel.cancel();
    let err = tokio::time::timeout(Duration::from_secs(1), send)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<io::Error>().unwrap().kind(),
        ErrorKind::NotConnected
    );
}

#[tokio::test]
async fn raw_empty_writes_do_not_create_unacknowledgeable_frames() {
    let (link, peer) = loopback_link();
    let mut a = NearlinkStream::open(link).unwrap();
    let mut b = NearlinkStream::open(peer).unwrap();
    a.set_raw();
    b.set_raw();
    a.send_bytes(Bytes::new()).await.unwrap();
    a.send_bytes(Bytes::from_static(b"raw")).await.unwrap();
    assert_eq!(&b.next_timeout(3_000).await.unwrap().unwrap()[..], b"raw");
}

/// Establishes a nearlink link on loopback, without any signalling: this test is about the
/// transport, and a rendezvous would make it about the rendezvous too.
fn loopback_link() -> (nearlink_engine::Link, nearlink_engine::Link) {
    let a = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let b = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr_b = b.local_addr().unwrap();
    let id_a = nearlink_engine::Identity::generate();
    let id_b = nearlink_engine::Identity::generate();
    let session = nearlink_engine::SessionId::random();

    let accepting = std::thread::spawn(move || {
        nearlink_engine::Link::accept(b, &id_b, Duration::from_secs(5)).expect("accept")
    });
    let link_a =
        nearlink_engine::Link::handshake(a, addr_b, &id_a, Duration::from_secs(5), session)
            .expect("handshake");
    (link_a, accepting.join().unwrap())
}

/// A deterministic forwarder that drops and reorders, so the reliability layer can be tested
/// against the failures it exists for without needing a real bad network.
///
/// One socket sits between the two links: both peers send to it, and it forwards toward the
/// other peer — or drops, or holds one datagram and releases it after the next, swapping their
/// order. The handshake passes through it too, which is fine: the engine retransmits its own
/// control messages.
fn lossy_link(
    drop_pct: u32,
    reorder_pct: u32,
) -> (nearlink_engine::Link, nearlink_engine::Link, CancelOnDrop) {
    let sa = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let sb = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let proxy = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let proxy_addr = proxy.local_addr().unwrap();
    let addr_a = sa.local_addr().unwrap();
    let addr_b = sb.local_addr().unwrap();
    proxy
        .set_read_timeout(Some(Duration::from_millis(5)))
        .unwrap();

    let proxy_lifetime = CancelOnDrop(CancellationToken::new());
    let proxy_cancel = proxy_lifetime.0.clone();
    std::thread::spawn(move || {
        let mut state = 0xdead_beefu64;
        let mut rand = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut held: Option<(std::net::SocketAddr, Vec<u8>)> = None;
        let mut buf = [0u8; 2048];
        while !proxy_cancel.is_cancelled() {
            if let Ok((n, from)) = proxy.recv_from(&mut buf) {
                let out = if from == addr_a { addr_b } else { addr_a };
                if rand() % 100 < drop_pct as u64 {
                    continue;
                }
                let data = buf[..n].to_vec();
                match held.take() {
                    // A held datagram and a fresh one: send the fresh one first now and then,
                    // with the reorder probability, the held one goes after it — swapped.
                    Some((held_out, held_data)) => {
                        if rand() % 100 < reorder_pct as u64 {
                            let _ = proxy.send_to(&data, out);
                            let _ = proxy.send_to(&held_data, held_out);
                        } else {
                            let _ = proxy.send_to(&held_data, held_out);
                            let _ = proxy.send_to(&data, out);
                        }
                    }
                    None => {
                        if reorder_pct > 0 && rand() % 100 < reorder_pct as u64 {
                            held = Some((out, data));
                        } else {
                            let _ = proxy.send_to(&data, out);
                        }
                    }
                }
            }
        }
    });

    let id_a = nearlink_engine::Identity::generate();
    let id_b = nearlink_engine::Identity::generate();
    let session = nearlink_engine::SessionId::random();
    let accepting = std::thread::spawn(move || {
        nearlink_engine::Link::accept(sb, &id_b, Duration::from_secs(10)).expect("accept")
    });
    let link_a =
        nearlink_engine::Link::handshake(sa, proxy_addr, &id_a, Duration::from_secs(10), session)
            .expect("handshake");
    (link_a, accepting.join().unwrap(), proxy_lifetime)
}

/// A payload whose position is checkable: byte i is (i % 251), so any corruption or
/// misordering shows up as a mismatch at the exact place it happened.
fn pattern(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i % 251) as u8).collect()
}

#[tokio::test]
async fn payloads_cross_a_nearlink_link_unchanged() {
    // The transport's own property: bytes handed to `send_bytes` arrive framed exactly as the TCP
    // transport would have framed them, so nothing above this layer has to know which transport
    // it is on. The proof that *RustDesk's own messages* survive the trip belongs one layer up,
    // in `base`, where those message types live -- this crate cannot name them without a cycle.
    let (link_a, link_b) = loopback_link();
    let mut a = NearlinkStream::open(link_a).expect("wrap a");
    let mut b = NearlinkStream::open(link_b).expect("wrap b");

    let payload: Vec<u8> = b"a whole message, framed once".to_vec();
    a.send_bytes(Bytes::from(payload.clone()))
        .await
        .expect("send");
    let got = b
        .next_timeout(3_000)
        .await
        .expect("a message must arrive")
        .expect("and must be readable");
    assert_eq!(
        got.as_ref(),
        &payload[..],
        "the payload must arrive unchanged"
    );
    assert!(
        a.rx_progress().is_some(),
        "this transport can report arrival progress"
    );
}

#[tokio::test]
async fn a_large_payload_survives_a_single_message_boundary() {
    // RustDesk's frame header is variable-length, so the interesting sizes are the ones where
    // the header itself changes width. Around 64 bytes the length field goes from one byte to
    // two, and a codec mistake shows up as a truncated or offset payload rather than an error.
    let (link_a, link_b) = loopback_link();
    let mut a = NearlinkStream::open(link_a).expect("wrap a");
    let mut b = NearlinkStream::open(link_b).expect("wrap b");

    // Sizes chosen around the two places a mistake hides: where RustDesk's frame header changes
    // width (63/64/65), and where a frame stops fitting in one datagram (MAX_PAYLOAD onward).
    for size in [
        1usize, 63, 64, 65, 16_383, 16_384, 1_100, 1_201, 8_000, 60_000,
    ] {
        let payload = pattern(size);
        a.send_bytes(Bytes::from(payload.clone()))
            .await
            .expect("send");
        let got = b
            .next_timeout(5_000)
            .await
            .expect("a message must arrive")
            .expect("readable");
        assert_eq!(got.len(), size, "size {size} must survive the frame header");
        assert_eq!(
            got.as_ref(),
            &payload[..],
            "size {size} must arrive unchanged"
        );
    }
}

#[tokio::test]
async fn loss_and_reorder_are_repaired_not_fatal() {
    // The property this rewrite exists for: a substrate that drops 5% of datagrams and
    // reorders another 5% still delivers every message, in order, unchanged. Before the
    // reliability layer the first lost datagram ended the session.
    for (drop_pct, reorder_pct) in [(0u32, 0u32), (1, 0), (5, 0), (1, 10), (5, 5)] {
        let (link_a, link_b, _proxy) = lossy_link(drop_pct, reorder_pct);
        let mut a = NearlinkStream::open(link_a).expect("wrap a");
        let mut b = NearlinkStream::open(link_b).expect("wrap b");

        const MESSAGES: usize = 24;
        const SIZE: usize = 128 * 1024; // a file-transfer block, the motivating size
        let send = tokio::spawn(async move {
            for i in 0..MESSAGES {
                let mut payload = pattern(SIZE);
                payload[0] = i as u8; // order checkable, not just content
                a.send_bytes(Bytes::from(payload)).await.expect("send");
            }
            a
        });
        for i in 0..MESSAGES {
            let got = b
                .next_timeout(30_000)
                .await
                .unwrap_or_else(|| {
                    panic!("drop={drop_pct}% reorder={reorder_pct}%: message {i} never arrived")
                })
                .expect("readable");
            assert_eq!(got.len(), SIZE, "drop={drop_pct}% msg {i}");
            let mut want = pattern(SIZE);
            want[0] = i as u8;
            assert_eq!(
                got.as_ref(),
                &want[..],
                "drop={drop_pct}% reorder={reorder_pct}% msg {i} corrupted"
            );
        }
        send.await.expect("sender task");
    }
}

#[tokio::test]
async fn heavy_loss_is_survived_by_retransmission() {
    // 30% loss is far past anything a real path does to UDP; it is here to prove the repair
    // machinery converges rather than livelocks when the NACKs themselves keep going missing.
    let (link_a, link_b, _proxy) = lossy_link(30, 0);
    let mut a = NearlinkStream::open(link_a).expect("wrap a");
    let mut b = NearlinkStream::open(link_b).expect("wrap b");

    const MESSAGES: usize = 8;
    const SIZE: usize = 64 * 1024;
    for i in 0..MESSAGES {
        let mut payload = pattern(SIZE);
        payload[0] = i as u8;
        a.send_bytes(Bytes::from(payload)).await.expect("send");
    }
    for i in 0..MESSAGES {
        let got = b
            .next_timeout(60_000)
            .await
            .unwrap_or_else(|| panic!("message {i} never arrived under 30% loss"))
            .expect("readable");
        let mut want = pattern(SIZE);
        want[0] = i as u8;
        assert_eq!(
            got.as_ref(),
            &want[..],
            "message {i} corrupted under 30% loss"
        );
    }
}

/// The bulk benchmark: numbers for the task record, and a completeness proof at a size no
/// scattered-loss test can fake. Ignored by default — it moves hundreds of megabytes.
#[tokio::test]
#[ignore]
async fn bulk_transfer_benchmark_100mb() {
    for (drop_pct, reorder_pct) in [(0u32, 0u32), (5, 0), (10, 0)] {
        let (link_a, link_b, _proxy) = lossy_link(drop_pct, reorder_pct);
        let mut a = NearlinkStream::open(link_a).expect("wrap a");
        let mut b = NearlinkStream::open(link_b).expect("wrap b");

        const MESSAGES: usize = 800; // 800 x 128 KiB = 100 MiB
        const SIZE: usize = 128 * 1024;
        let started = Instant::now();
        let send = tokio::spawn(async move {
            for i in 0..MESSAGES {
                let mut payload = pattern(SIZE);
                payload[0] = i as u8;
                a.send_bytes(Bytes::from(payload)).await.expect("send");
            }
            a
        });
        for i in 0..MESSAGES {
            let got = b
                .next_timeout(300_000)
                .await
                .unwrap_or_else(|| panic!("drop={drop_pct}%: message {i} never arrived"))
                .expect("readable");
            assert_eq!(got.len(), SIZE);
            let mut want = pattern(SIZE);
            want[0] = i as u8;
            assert_eq!(got.as_ref(), &want[..], "drop={drop_pct}% msg {i}");
        }
        send.await.expect("sender task");
        let elapsed = started.elapsed();
        let mib = (MESSAGES * SIZE) as f64 / 1_048_576.0;
        println!(
            "nearlink reliable stream: {mib:.0} MiB at drop={drop_pct}% reorder={reorder_pct}%: \
             {elapsed:.2?} ({:.1} MiB/s), engine counters: sent={} received={} rejected={}",
            mib / elapsed.as_secs_f64(),
            b.metrics().sent,
            b.metrics().received,
            b.metrics().rejected
        );
    }
}

#[test]
fn an_in_flight_tail_needs_no_repair_until_a_later_frame_or_refresh() {
    fn holes(packet: Vec<u8>) -> Vec<(u32, Vec<u8>)> {
        match Segment::parse(&packet) {
            Some(Segment::Ack { cum: 0, entries }) => entries,
            _ => panic!("expected a cumulative ACK for frame zero"),
        }
    }

    let mut r = Reassembler::new();
    assert!(!r.feed(0, 0, 12, vec![0]).gap);
    assert!(!r.feed(0, 1, 12, vec![1]).gap);
    assert!(holes(r.ack_packet(AckReason::Arrival)).is_empty());
    assert!(r.feed(0, 4, 12, vec![4]).gap);
    // Only chunks two and three have been overtaken. The second byte still exists on the wire.
    assert_eq!(holes(r.ack_packet(AckReason::Arrival)), vec![(0, vec![0x30, 0])]);
    assert_eq!(holes(r.ack_packet(AckReason::Refresh)), vec![(0, vec![0x37, 0xf0])]);
    // A later message proves that the sender has already transmitted the first one's tail.
    assert!(r.feed(1, 0, 8, vec![0]).gap);
    assert_eq!(holes(r.ack_packet(AckReason::Arrival)), vec![(0, vec![0x37, 0xf0])]);
    r.feed(1, 2, 8, vec![2]);
    assert_eq!(holes(r.ack_packet(AckReason::Arrival)), vec![(0, vec![0x37, 0xf0]), (1, vec![0x40])]);
    for i in 0..12 {
        r.feed(0, i, 12, vec![i as u8]);
    }
    assert_eq!(r.next_delivered().unwrap().as_ref(), &(0..12).collect::<Vec<u8>>()[..]);
    assert!(matches!(Segment::parse(&r.ack_packet(AckReason::Refresh)),
        Some(Segment::Ack { cum: 1, entries }) if entries == vec![(1, vec![0x5f])]));
}

#[test]
fn large_video_repair_maps_fit_one_link_packet_and_prioritize_earlier_frames() {
    let mut r = Reassembler::new();
    let chunks = 1024; // A little over one MiB per encoded frame.
    for frame in 0..12 {
        r.feed(frame, 1, chunks, vec![1]);
    }
    let packet = r.ack_packet(AckReason::Refresh);
    assert!(packet.len() <= SEND_CHUNK);
    let Some(Segment::Ack { cum: 0, entries }) = Segment::parse(&packet) else {
        panic!("expected a repair ACK");
    };
    assert_eq!(entries.len(), (SEND_CHUNK - 7) / (6 + 128));
    for (id, (frame, bitmap)) in entries.iter().enumerate() {
        assert_eq!(*frame, id as u32);
        assert_eq!(bitmap.len(), 128);
        assert_eq!(bitmap[0], 0xbf);
    }
    // Advancing the cumulative ACK makes room to report the previously deferred frames.
    for i in 0..chunks {
        r.feed(0, i, chunks, vec![0]);
    }
    assert!(matches!(Segment::parse(&r.ack_packet(AckReason::Refresh)),
        Some(Segment::Ack { cum: 1, entries: next }) if next.last().unwrap().0 == entries.len() as u32));
}

#[test]
fn a_wholly_missing_head_is_refreshed_without_nacking_brief_reordering() {
    let mut r = Reassembler::new();
    fn requests_head(r: &Reassembler, reason: AckReason) -> bool {
        let Some(Segment::Ack { cum, entries }) = Segment::parse(&r.ack_packet(reason)) else {
            panic!("expected ACK");
        };
        entries.iter().any(|(id, bitmap)| *id == cum && bitmap == &[0xff])
    }

    assert!(!r.in_progress());
    r.feed(1, 0, 4, vec![10]);
    r.feed(1, 0, 4, vec![10]);
    assert!(r.in_progress());
    assert!(!requests_head(&r, AckReason::Arrival));
    assert!(requests_head(&r, AckReason::Refresh));
    r.feed(1, 1, 4, vec![11]);
    assert!(!requests_head(&r, AckReason::Arrival));
    assert!(r.feed(2, 0, 1, vec![20]).gap);
    assert!(requests_head(&r, AckReason::Arrival));

    r.feed(0, 0, 1, vec![0]);
    assert_eq!(&r.next_delivered().unwrap()[..], &[0]);
    assert!(!requests_head(&r, AckReason::Refresh));
    r.feed(1, 2, 4, vec![12]);
    r.feed(1, 3, 4, vec![13]);
    assert_eq!(&r.next_delivered().unwrap()[..], &[10, 11, 12, 13]);
    assert_eq!(&r.next_delivered().unwrap()[..], &[20]);
    assert!(!r.in_progress());
    assert!(!requests_head(&r, AckReason::Refresh));
}

#[tokio::test]
async fn a_missing_head_request_resends_at_most_the_first_eight_sent_chunks() {
    for chunks in [1, 5, 12, 72] {
        let (link, peer) = loopback_link();
        let mut sender = Sender::new(Arc::new(link), CancellationToken::new());
        let size = chunks * SEND_CHUNK;
        let budget = SendBudget::new(size, 1);
        let frame = budget.reserve(size as u32).await.frame(Bytes::from(vec![0; size]));
        sender.handle(ToSender::Frame(frame));
        assert_eq!(sender.pace(), chunks);
        for _ in 0..chunks {
            peer.recv(Duration::from_secs(1)).unwrap().unwrap();
        }

        let sent = sender.link.metrics().sent;
        sender.on_ack(0, vec![(0, vec![0xff])]);
        let repaired = chunks.min(8);
        assert_eq!(sender.link.metrics().sent - sent, repaired as u64);
        for idx in 0..repaired {
            let packet = peer.recv(Duration::from_secs(1)).unwrap().unwrap();
            assert!(matches!(Segment::parse(&packet), Some(Segment::Data { frame: 0, idx: i, .. }) if i == idx as u16));
        }
        assert_eq!(sender.unacked, size);
    }
}

#[tokio::test]
async fn a_single_packet_probe_uses_clean_acks_and_preserves_bulk_recovery() {
    let (link, _peer) = loopback_link();
    let mut sender = Sender::new(Arc::new(link), CancellationToken::new());
    let budget = SendBudget::new(2 * SEND_CHUNK, 2);
    let pool = &budget;
    let queue = |size| async move {
        pool.reserve(size as u32).await.frame(Bytes::from(vec![0; size]))
    };
    sender.handle(ToSender::Frame(queue(32).await));
    assert_eq!(sender.pace(), 1);
    sender.flight.front_mut().unwrap().last_activity = Instant::now() - Duration::from_millis(20);
    sender.on_ack(1, Vec::new());

    sender.handle(ToSender::Frame(queue(32).await));
    assert_eq!(sender.pace(), 1);
    let rto = sender.rto;
    assert!(rto < Duration::from_millis(200));
    let cwnd = sender.cwnd;
    sender.flight.front_mut().unwrap().last_activity = Instant::now() - Duration::from_millis(50);
    assert_eq!(sender.check_rto(), 1);
    assert_eq!(sender.check_rto(), 0);
    assert_eq!((sender.rto, sender.cwnd, sender.unacked), (rto, cwnd, 32));
    sender.on_ack(2, Vec::new());

    sender.handle(ToSender::Frame(queue(2 * SEND_CHUNK).await));
    assert_eq!(sender.pace(), 2);
    sender.flight.front_mut().unwrap().last_activity = Instant::now() - Duration::from_millis(50);
    assert_eq!(sender.check_rto(), 0);
    sender.flight.front_mut().unwrap().last_activity = Instant::now() - rto - Duration::from_millis(1);
    assert_eq!(sender.check_rto(), 2);
}

#[tokio::test]
async fn a_small_receipt_recovers_when_its_first_probe_is_lost() {
    let (link, peer) = loopback_link();
    let mut stream = NearlinkStream::open(link).unwrap();
    stream.set_raw();
    let mut received = Reassembler::new();

    async fn receive(
        stream: &mut NearlinkStream,
        peer: &nearlink_engine::Link,
        received: &mut Reassembler,
        message: &'static [u8],
        drop_copies: usize,
    ) -> Duration {
        stream.send_bytes(Bytes::from_static(message)).await.unwrap();
        let started = Instant::now();
        for copy in 0..=drop_copies {
            let packet = peer.recv(Duration::from_secs(3)).unwrap().expect("receipt arrived");
            let Some(Segment::Data { frame, idx: 0, count: 1, payload }) = Segment::parse(&packet) else {
                panic!("expected a one-datagram receipt");
            };
            assert_eq!(frame, received.next_id);
            assert_eq!(payload, message);
            if copy == drop_copies {
                assert!(received.feed(frame, 0, 1, payload.to_vec()).completed);
                if drop_copies == 0 {
                    std::thread::sleep(Duration::from_millis(12));
                }
                peer.send(&received.ack_packet(AckReason::Arrival)).unwrap();
            }
        }
        started.elapsed()
    }

    receive(&mut stream, &peer, &mut received, b"sample", 0).await;
    let elapsed = receive(&mut stream, &peer, &mut received, b"receipt", 2).await;
    assert!(elapsed < Duration::from_millis(750), "two losses stalled the receipt for {:?}", elapsed);
}

#[tokio::test]
async fn a_large_repair_shares_one_tick_budget_and_stops_on_ack() {
    let (link, _peer) = loopback_link();
    let mut sender = Sender::new(Arc::new(link), CancellationToken::new());
    let chunks = LARGE_FRAME_CHUNKS + 8;
    let size = usize::from(chunks) * SEND_CHUNK;
    let budget = SendBudget::new(size * 2, 2);
    for _ in 0..2 {
        let frame = budget.reserve(size as u32).await.frame(Bytes::from(vec![0; size]));
        sender.handle(ToSender::Frame(frame));
    }
    assert_eq!(sender.pace(), usize::from(chunks) * 2);
    let bitmap = vec![0xff; usize::from(chunks).div_ceil(8)];
    sender.on_ack(0, vec![(0, bitmap.clone()), (1, bitmap.clone())]);
    assert_eq!(sender.pace_large_repairs(), REPAIR_CHUNKS_PER_TICK);
    assert_eq!(sender.flight[0].repair.front().copied(), Some(REPAIR_CHUNKS_PER_TICK as u16));
    assert_eq!(sender.flight[1].repair.len(), usize::from(chunks));
    sender.flight[0].last_bitmap_retx = Instant::now() - RETRANSMIT_MIN_INTERVAL;
    sender.on_ack(0, vec![(0, bitmap)]);
    assert_eq!(sender.flight[0].repair.len(), usize::from(chunks) - REPAIR_CHUNKS_PER_TICK);
    sender.on_ack(2, Vec::new());
    assert_eq!(sender.pace_large_repairs(), 0);
    assert_eq!(sender.unacked, 0);
}

#[tokio::test]
async fn a_large_frame_recovers_when_the_peer_only_sends_cumulative_acks() {
    let (link, _peer) = loopback_link();
    let mut sender = Sender::new(Arc::new(link), CancellationToken::new());
    let chunks = LARGE_FRAME_CHUNKS + 1;
    let size = usize::from(chunks) * SEND_CHUNK;
    let budget = SendBudget::new(size, 1);
    let frame = budget.reserve(size as u32).await.frame(Bytes::from(vec![0; size]));
    sender.handle(ToSender::Frame(frame));
    assert_eq!(sender.pace(), usize::from(chunks));
    sender.flight[0].last_activity = Instant::now() - RTO_CEILING * 2;
    assert_eq!(sender.check_rto(), 1);
    assert!(sender.flight[0].repair.is_empty());
    sender.flight[0].last_activity = Instant::now() - RTO_CEILING * 2;
    assert_eq!(sender.check_rto(), 0);
    assert!(sender.flight[0].repair.iter().copied().eq(0..chunks));
    let mut retried = 0;
    while !sender.flight[0].repair.is_empty() {
        let sent = sender.pace_large_repairs();
        assert!((1..=REPAIR_CHUNKS_PER_TICK).contains(&sent));
        retried += sent;
    }
    assert_eq!(retried, usize::from(chunks));
    sender.on_ack(1, Vec::new());
    assert_eq!(sender.unacked, 0);
}
