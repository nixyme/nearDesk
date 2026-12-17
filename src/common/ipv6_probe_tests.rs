use super::*;
use hbb_common::tokio::{
    self,
    sync::oneshot,
    time::{advance, sleep, timeout},
};
use std::future::pending;

async fn binding_probe(socket: &UdpSocket, local: SocketAddr) -> Result<(), ProbeFailure> {
    binding_probe_with(socket, local, Duration::from_millis(100), 7).await
}

fn local_addr() -> SocketAddr {
    SocketAddr::new("2001:4860::42".parse().unwrap(), 43123)
}

fn candidate_addr() -> SocketAddr {
    let mut addr = local_addr();
    addr.set_port(0);
    addr
}

fn response(transaction: &[u8; 12], local: SocketAddr, xor: bool) -> Vec<u8> {
    let IpAddr::V6(ip) = local.ip() else {
        panic!("test address must be IPv6");
    };
    let mut address = ip.octets();
    let mut port = local.port();
    if xor {
        port ^= u16::from_be_bytes([STUN_COOKIE[0], STUN_COOKIE[1]]);
        for (index, byte) in address.iter_mut().enumerate() {
            *byte ^= if index < 4 {
                STUN_COOKIE[index]
            } else {
                transaction[index - 4]
            };
        }
    }
    let kind = if xor { 0x0020u16 } else { 0x0001u16 };
    let mut packet = vec![0u8; 44];
    packet[..2].copy_from_slice(&[0x01, 0x01]);
    packet[2..4].copy_from_slice(&(24u16).to_be_bytes());
    packet[4..8].copy_from_slice(&STUN_COOKIE);
    packet[8..20].copy_from_slice(transaction);
    packet[20..22].copy_from_slice(&kind.to_be_bytes());
    packet[22..24].copy_from_slice(&(20u16).to_be_bytes());
    packet[25] = 2;
    packet[26..28].copy_from_slice(&port.to_be_bytes());
    packet[28..44].copy_from_slice(&address);
    packet
}

fn successful_probe(cache: Arc<Mutex<ProbeCache>>) -> tokio::task::JoinHandle<()> {
    start_probe(cache, async { Ok(local_addr()) }).unwrap()
}

#[test]
fn usable_address_rejects_non_global_and_documentation_prefixes() {
    assert!(usable_address(SocketAddr::new(
        "2001:4860::1".parse().unwrap(),
        0,
    )));
    for value in [
        "::",
        "::1",
        "fe80::1",
        "fd00::1",
        "ff02::1",
        "2001:db8::1",
        "3fff::1",
        "::ffff:192.0.2.1",
        "192.0.2.1",
    ] {
        assert!(
            !usable_address(SocketAddr::new(value.parse().unwrap(), 0)),
            "{value}"
        );
    }
}

#[test]
fn binding_response_requires_matching_transaction_and_address() {
    let transaction = [7u8; 12];
    let local = local_addr();
    let valid = response(&transaction, local, true);
    assert!(binding_response_matches(&valid, &transaction, local));

    let mut wrong_transaction = transaction;
    wrong_transaction[0] ^= 1;
    assert!(!binding_response_matches(&valid, &wrong_transaction, local));

    let mut wrong_class = valid.clone();
    wrong_class[1] = 0x11;
    assert!(!binding_response_matches(&wrong_class, &transaction, local));

    let mut wrong_cookie = valid.clone();
    wrong_cookie[4] ^= 1;
    assert!(!binding_response_matches(
        &wrong_cookie,
        &transaction,
        local
    ));

    let mut wrong_address = valid.clone();
    wrong_address[43] ^= 1;
    assert!(!binding_response_matches(
        &wrong_address,
        &transaction,
        local
    ));

    assert!(!binding_response_matches(
        &valid[..valid.len() - 1],
        &transaction,
        local
    ));
    assert!(binding_response_matches(
        &response(&transaction, local, false),
        &transaction,
        local
    ));
}

#[test]
fn binding_response_accepts_rfc5769_ipv6_test_vector() {
    let packet = "01 01 00 48 21 12 a4 42 b7 e7 a7 01 bc 34 d6 86 fa 87 df ae
                  80 22 00 0b 74 65 73 74 20 76 65 63 74 6f 72 20
                  00 20 00 14 00 02 a1 47 01 13 a9 fa a5 d3 f1 79
                  bc 25 f4 b5 be d2 b9 d9
                  00 08 00 14 a3 82 95 4e 4b e6 7b f1 17 84 c9 7c
                  82 92 c2 75 bf e3 ed 41 80 28 00 04 c8 fb 0b 4c"
        .split_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).unwrap())
        .collect::<Vec<_>>();
    let transaction = packet[8..20].try_into().unwrap();
    let local = "[2001:db8:1234:5678:11:2233:4455:6677]:32853"
        .parse()
        .unwrap();
    assert!(binding_response_matches(&packet, &transaction, local));
}

#[test]
fn malformed_attributes_and_translated_ports_are_not_candidates() {
    let transaction = [17u8; 12];
    let local = local_addr();
    let packet = response(&transaction, local, true);
    for len in 0..packet.len() {
        assert!(!binding_response_matches(
            &packet[..len],
            &transaction,
            local
        ));
    }
    for (offset, value) in [(0, 0), (2, 255), (22, 255), (24, 1), (25, 1), (26, 0)] {
        let mut invalid = packet.clone();
        invalid[offset] = value;
        assert!(
            !binding_response_matches(&invalid, &transaction, local),
            "offset {offset}"
        );
    }
    let mut malformed_tail = packet.clone();
    malformed_tail.extend_from_slice(&[0x80, 0x22, 0, 4]);
    malformed_tail[3] = 28;
    assert!(!binding_response_matches(
        &malformed_tail,
        &transaction,
        local
    ));
    let mut missing_mapping = packet[..20].to_vec();
    missing_mapping[3] = 0;
    assert!(!binding_response_matches(
        &missing_mapping,
        &transaction,
        local
    ));
}

#[tokio::test]
async fn real_udp_binding_probe_accepts_matching_reply() {
    let server = UdpSocket::bind("[::1]:0").await.unwrap();
    let client = UdpSocket::bind("[::1]:0").await.unwrap();
    client.connect(server.local_addr().unwrap()).await.unwrap();
    let local = client.local_addr().unwrap();
    let responder = tokio::spawn(async move {
        let mut request = [0u8; 256];
        let (size, peer) = server.recv_from(&mut request).await.unwrap();
        assert_eq!(&request[..2], &[0, 1]);
        let transaction: [u8; 12] = request[8..20].try_into().unwrap();
        server
            .send_to(&response(&transaction, local, true), peer)
            .await
            .unwrap();
        size
    });
    timeout(
        std::time::Duration::from_secs(1),
        binding_probe(&client, local),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(responder.await.unwrap() >= 20);
}

#[tokio::test]
async fn real_udp_probe_retries_and_ignores_a_reply_from_another_socket() {
    let server = UdpSocket::bind("[::1]:0").await.unwrap();
    let stranger = UdpSocket::bind("[::1]:0").await.unwrap();
    let client = UdpSocket::bind("[::1]:0").await.unwrap();
    client.connect(server.local_addr().unwrap()).await.unwrap();
    let local = client.local_addr().unwrap();
    let mut probe = tokio::spawn(async move { binding_probe(&client, local).await });
    let exchange = async {
        let mut request = [0u8; 256];
        let (_, peer) = server.recv_from(&mut request).await.unwrap();
        let transaction: [u8; 12] = request[8..20].try_into().unwrap();
        let reply = response(&transaction, local, true);
        stranger.send_to(&reply, peer).await.unwrap();
        assert!(timeout(Duration::from_millis(10), &mut probe)
            .await
            .is_err());
        let (_, retry_peer) = server.recv_from(&mut request).await.unwrap();
        assert_eq!(retry_peer, peer);
        assert_eq!(request[8..20], transaction);
        server.send_to(&reply, peer).await.unwrap();
        (&mut probe).await.unwrap().unwrap();
    };
    let result = timeout(Duration::from_secs(2), exchange).await;
    probe.abort();
    result.unwrap();
}

#[tokio::test]
async fn cache_is_singleflight_and_cancellation_releases_lease() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let first = start_probe(cache.clone(), async {
        pending::<ResultType<SocketAddr>>().await
    })
    .unwrap();
    assert!(start_probe(cache.clone(), async { Ok(local_addr()) }).is_none());
    first.abort();
    let _ = first.await;
    assert!(!cache.lock().unwrap().in_flight);
    successful_probe(cache.clone()).await.unwrap();
    assert_eq!(cache.lock().unwrap().verified[0].0, candidate_addr());
}

#[tokio::test(start_paused = true)]
async fn candidate_stays_hidden_until_reply_and_cancellation_after_poll_allows_retry() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let (started, observed) = oneshot::channel();
    let job = start_probe(cache.clone(), async move {
        started.send(()).unwrap();
        pending::<ResultType<SocketAddr>>().await
    })
    .unwrap();
    observed.await.unwrap();
    assert_eq!(cache.lock().unwrap().candidate(Instant::now()), None);
    job.abort();
    assert!(job.await.unwrap_err().is_cancelled());
    successful_probe(cache.clone()).await.unwrap();
    assert_eq!(
        cache.lock().unwrap().candidate(Instant::now()),
        Some(candidate_addr())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_callers_start_only_one_probe() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let barrier = Arc::new(tokio::sync::Barrier::new(17));
    let mut callers = Vec::new();
    for _ in 0..16 {
        let cache = cache.clone();
        let barrier = barrier.clone();
        callers.push(tokio::spawn(async move {
            barrier.wait().await;
            start_probe(cache, pending::<ResultType<SocketAddr>>())
        }));
    }
    barrier.wait().await;
    let mut jobs = Vec::new();
    for caller in callers {
        if let Some(job) = caller.await.unwrap() {
            jobs.push(job);
        }
    }
    assert_eq!(jobs.len(), 1);
    for job in jobs {
        job.abort();
        let _ = job.await;
    }
}

#[tokio::test(start_paused = true)]
async fn cache_hides_expired_candidate_and_applies_failed_retry() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    successful_probe(cache.clone()).await.unwrap();
    assert_eq!(
        cache.lock().unwrap().candidate(Instant::now()),
        Some(candidate_addr())
    );
    advance(CACHE_TTL + Duration::from_secs(1)).await;
    assert_eq!(cache.lock().unwrap().candidate(Instant::now()), None);

    let failed = start_probe(cache.clone(), async {
        Err(hbb_common::anyhow::Error::msg("offline"))
    })
    .unwrap();
    failed.await.unwrap();
    assert!(cache.lock().unwrap().candidate(Instant::now()).is_none());
    assert!(start_probe(cache, async { Ok(local_addr()) }).is_none());
}

#[tokio::test(start_paused = true)]
async fn stale_completion_cannot_restore_invalidated_candidate() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let (sender, receiver) = oneshot::channel::<ResultType<SocketAddr>>();
    let old = start_probe(cache.clone(), async move { receiver.await.unwrap() }).unwrap();
    cache.lock().unwrap().invalidate();
    sender.send(Ok(local_addr())).unwrap();
    old.await.unwrap();
    assert!(cache.lock().unwrap().candidate(Instant::now()).is_none());

    successful_probe(cache.clone()).await.unwrap();
    assert_eq!(
        cache.lock().unwrap().candidate(Instant::now()),
        Some(candidate_addr())
    );
}

#[tokio::test(start_paused = true)]
async fn old_result_cannot_replace_newer_verified_address() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let (sender, receiver) = oneshot::channel();
    let old = start_probe(cache.clone(), async move { Ok(receiver.await.unwrap()) }).unwrap();
    cache.lock().unwrap().invalidate();
    successful_probe(cache.clone()).await.unwrap();
    let different = "[2606:4700::42]:43123".parse().unwrap();
    sender.send(different).unwrap();
    old.await.unwrap();
    assert_eq!(
        cache.lock().unwrap().candidate(Instant::now()),
        Some(candidate_addr())
    );
}

#[tokio::test(start_paused = true)]
async fn probe_timeout_is_bounded_and_allows_later_retry() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let timed_out = start_probe(cache.clone(), async {
        pending::<ResultType<SocketAddr>>().await
    })
    .unwrap();
    advance(PROBE_TIMEOUT + Duration::from_millis(1)).await;
    timed_out.await.unwrap();
    assert!(!cache.lock().unwrap().in_flight);
    assert!(cache.lock().unwrap().candidate(Instant::now()).is_none());
    advance(FAILED_RETRY + Duration::from_millis(1)).await;
    successful_probe(cache).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn slow_stun_response_does_not_disable_a_working_ipv6_route() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    start_probe(cache.clone(), async {
        sleep(Duration::from_millis(900)).await;
        Ok(local_addr())
    }).unwrap().await.unwrap();
    assert_eq!(cache.lock().unwrap().candidate(Instant::now()), Some(candidate_addr()));
}

#[tokio::test(start_paused = true)]
async fn pending_discovery_never_holds_up_other_connection_work() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let now = Instant::now();
    let job = start_probe(cache.clone(), pending::<ResultType<SocketAddr>>()).unwrap();
    assert_eq!(Instant::now(), now);
    assert_eq!(
        tokio::spawn(async { "IPv4 connection ready" })
            .await
            .unwrap(),
        "IPv4 connection ready"
    );
    assert_eq!(Instant::now(), now);
    assert!(cache.lock().unwrap().candidate(now).is_none());
    job.await.unwrap();
    assert!(now.elapsed() <= PROBE_TIMEOUT + Duration::from_millis(1));
}

#[tokio::test(start_paused = true)]
async fn invalid_source_is_not_published_even_when_discovery_returns_success() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    start_probe(cache.clone(), async { Ok("[::]:54321".parse().unwrap()) })
        .unwrap()
        .await
        .unwrap();
    assert!(cache.lock().unwrap().candidate(Instant::now()).is_none());
}

#[tokio::test]
async fn real_udp_silence_finishes_within_probe_deadline() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let server = UdpSocket::bind("[::1]:0").await.unwrap();
    let client = UdpSocket::bind("[::1]:0").await.unwrap();
    client.connect(server.local_addr().unwrap()).await.unwrap();
    let local = client.local_addr().unwrap();
    let now = Instant::now();
    let job = start_probe(cache.clone(), async move {
        binding_probe(&client, local).await?;
        Ok(local)
    })
    .unwrap();
    timeout(Duration::from_secs(2), job).await.unwrap().unwrap();
    // Silence is bounded by the transaction timeout, which is deliberately shorter than the probe
    // budget: the verdict must be reached while budget remains, so that a blocked endpoint still
    // fails over to the next attempt in time instead of consuming the whole window.
    assert!(now.elapsed() < PROBE_TIMEOUT, "silence should not consume the whole budget");
    assert!(now.elapsed() >= Duration::from_millis(700), "silence should not be declared instantly");
    assert!(!cache.lock().unwrap().in_flight);
    assert!(cache.lock().unwrap().candidate(Instant::now()).is_none());
    // And the silence is classified rather than merely recorded — this is the "blocked" verdict,
    // which is what distinguishes a firewall on this machine from a missing prefix.
    assert_eq!(cache.lock().unwrap().state, Ipv6State::Blocked);
}

#[tokio::test]
async fn binding_probe_retries_without_blocking_other_tasks() {
    let server = UdpSocket::bind("[::1]:0").await.unwrap();
    let client = UdpSocket::bind("[::1]:0").await.unwrap();
    client.connect(server.local_addr().unwrap()).await.unwrap();
    let local = client.local_addr().unwrap();
    let marker = tokio::spawn(async {
        sleep(std::time::Duration::from_millis(5)).await;
        1u8
    });
    let probe = tokio::spawn(async move { binding_probe(&client, local).await });
    assert_eq!(marker.await.unwrap(), 1);
    probe.abort();
    let _ = probe.await;
}
#[tokio::test(start_paused = true)]
async fn suppressed_aaaa_answers_use_the_dns_independent_probe() {
    let start = Instant::now();
    let result = discover_with_fallback(
        async {
            Err(hbb_common::anyhow::anyhow!(
                "probe endpoint has no IPv6 address"
            ))
        },
        async { Ok(local_addr()) },
    )
    .await
    .unwrap();
    assert_eq!(result, local_addr());
    assert_eq!(start.elapsed(), DNS_FALLBACK_DELAY);
}

#[tokio::test(start_paused = true)]
async fn stuck_system_dns_cannot_prevent_a_verified_fallback() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let job = start_probe(
        cache.clone(),
        discover_with_fallback(pending::<ResultType<SocketAddr>>(), async {
            sleep(Duration::from_millis(200)).await;
            Ok(local_addr())
        }),
    )
    .unwrap();
    job.await.unwrap();
    assert_eq!(
        cache.lock().unwrap().candidate(Instant::now()),
        Some(candidate_addr())
    );
}

#[tokio::test(start_paused = true)]
async fn fast_healthy_dns_does_not_start_the_fallback() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let polled = Arc::new(AtomicBool::new(false));
    let check = polled.clone();
    assert_eq!(
        discover_with_fallback(async { Ok(local_addr()) }, async move {
            check.store(true, Ordering::SeqCst);
            Ok(local_addr())
        },)
        .await
        .unwrap(),
        local_addr()
    );
    assert!(!polled.load(Ordering::SeqCst));
}

#[tokio::test(start_paused = true)]
async fn fallback_failure_keeps_a_slow_healthy_system_probe_alive() {
    assert_eq!(
        discover_with_fallback(
            async {
                sleep(Duration::from_millis(80)).await;
                Ok(local_addr())
            },
            async { Err(hbb_common::anyhow::anyhow!("no IPv6 route")) },
        )
        .await
        .unwrap(),
        local_addr()
    );
}

#[tokio::test(start_paused = true)]
async fn fallback_silence_does_not_extend_the_existing_probe_deadline() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let start = Instant::now();
    start_probe(
        cache.clone(),
        discover_with_fallback(
            async { Err(hbb_common::anyhow::anyhow!("filtered AAAA")) },
            pending::<ResultType<SocketAddr>>(),
        ),
    )
    .unwrap()
    .await
    .unwrap();
    assert!(start.elapsed() <= PROBE_TIMEOUT + Duration::from_millis(1));
    assert!(cache.lock().unwrap().candidate(Instant::now()).is_none());
}

#[tokio::test(start_paused = true)]
async fn both_failed_probes_do_not_publish_an_address() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    start_probe(
        cache.clone(),
        discover_with_fallback(
            async { Err(hbb_common::anyhow::anyhow!("no AAAA")) },
            async { Err(hbb_common::anyhow::anyhow!("no IPv6 route")) },
        ),
    )
    .unwrap()
    .await
    .unwrap();
    assert!(cache.lock().unwrap().candidate(Instant::now()).is_none());
}

#[tokio::test]
#[ignore = "requires a working external IPv6 UDP path; run explicitly on the diagnostic host"]
async fn live_dns_independent_ipv6_probe() {
    let start = Instant::now();
    let result = timeout(PROBE_TIMEOUT, discover_without_dns((Duration::from_millis(300), 3)))
        .await
        .unwrap()
        .unwrap();
    assert!(usable_address(result));
    println!(
        "DNS-independent IPv6 UDP verified in {} ms",
        start.elapsed().as_millis()
    );
}

#[tokio::test(start_paused = true)]
async fn cold_cache_waiters_share_one_probe_and_all_receive_its_result() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let probe = start_probe(cache.clone(), async {
        sleep(Duration::from_millis(100)).await;
        Ok(local_addr())
    }).unwrap();
    let mut waiters = Vec::new();
    for _ in 0..16 {
        waiters.push(tokio::spawn(wait_for_candidate(cache.clone())));
    }
    for waiter in waiters {
        assert_eq!(waiter.await.unwrap(), Some(candidate_addr()));
    }
    probe.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn warm_cache_wait_has_no_extra_delay_or_lost_notification() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    successful_probe(cache.clone()).await.unwrap();
    let now = Instant::now();
    assert_eq!(wait_for_candidate(cache).await, Some(candidate_addr()));
    assert_eq!(now.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn failed_discovery_wakes_waiters_without_waiting_out_the_budget() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let job = start_probe(cache.clone(), async {
        sleep(Duration::from_millis(25)).await;
        Err(hbb_common::anyhow::anyhow!("no IPv6 route"))
    }).unwrap();
    let now = Instant::now();
    assert_eq!(wait_for_candidate(cache).await, None);
    assert!(now.elapsed() < Duration::from_millis(30));
    job.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn cancelled_discovery_wakes_a_registered_waiter() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let job = start_probe(cache.clone(), pending::<ResultType<SocketAddr>>()).unwrap();
    let waiter = tokio::spawn(wait_for_candidate(cache));
    tokio::task::yield_now().await;
    job.abort();
    let _ = job.await;
    assert_eq!(waiter.await.unwrap(), None);
}

#[tokio::test(start_paused = true)]
async fn cancelling_one_waiter_does_not_cancel_shared_discovery() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let job = start_probe(cache.clone(), async {
        sleep(Duration::from_millis(100)).await;
        Ok(local_addr())
    }).unwrap();
    let waiter = tokio::spawn(wait_for_candidate(cache.clone()));
    tokio::task::yield_now().await;
    waiter.abort();
    let _ = waiter.await;
    assert_eq!(wait_for_candidate(cache).await, Some(candidate_addr()));
    job.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn cold_discovery_never_blocks_the_parallel_ipv4_attempt() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let job = start_probe(cache.clone(), pending::<ResultType<SocketAddr>>()).unwrap();
    let waiter = tokio::spawn(wait_for_candidate(cache));
    let now = Instant::now();
    let ipv4 = tokio::spawn(async { sleep(Duration::from_millis(5)).await; true });
    assert!(ipv4.await.unwrap());
    assert!(now.elapsed() < Duration::from_millis(10));
    assert!(!waiter.is_finished());
    assert_eq!(waiter.await.unwrap(), None);
    assert!(now.elapsed() <= PROBE_TIMEOUT + Duration::from_millis(1));
    job.await.unwrap();
}

#[test]
fn verdict_matrix_maps_each_failure_class_distinctly() {
    // The point of the matrix: failure classes that all look like "no address" from the outside
    // must not collapse into one verdict, because they have different remedies — and two of them
    // cannot be fixed from this machine at all.
    let cases = [
        (ProbeFailure::StackUnavailable, Ipv6State::OsDisabled),
        (ProbeFailure::NoRoute, Ipv6State::NoRoute),
        (ProbeFailure::NoGlobalPrefix, Ipv6State::NoPrefix),
        (ProbeFailure::OutboundBlocked, Ipv6State::Blocked),
    ];
    for (failure, expected) in cases {
        let error: anyhow::Error = failure.into();
        assert_eq!(verdict_for(&error), expected, "{failure} was misclassified");
    }
    // An error we do not recognise must not be promoted to a fault.
    assert_eq!(verdict_for(&anyhow::anyhow!("unrelated")), Ipv6State::Unverified);
}

#[cfg(any(windows, unix))]
#[test]
fn unreachable_route_does_not_report_a_disabled_stack() {
    #[cfg(windows)]
    let (route, family) = (10051, 10047);
    #[cfg(unix)]
    let (route, family) = (hbb_common::libc::ENETUNREACH, hbb_common::libc::EAFNOSUPPORT);
    let verdict = |code| verdict_for(&socket_failure(std::io::Error::from_raw_os_error(code)));
    assert_eq!(verdict(route), Ipv6State::NoRoute);
    assert_eq!(verdict(family), Ipv6State::OsDisabled);
    assert_eq!(verdict_for(&socket_failure(std::io::ErrorKind::PermissionDenied.into())), Ipv6State::Unverified);
}

#[test]
fn a_fresh_cache_is_unverified_not_broken() {
    // "Not measured yet" must not read as a fault. An assistant that presents the absence of a
    // measurement as a broken network sends the user off to fix nothing.
    assert_eq!(ProbeCache::default().state, Ipv6State::Unverified);
}

#[tokio::test(start_paused = true)]
async fn address_failover_keeps_verified_alternatives_in_the_same_network() {
    let cache = Arc::new(Mutex::new(ProbeCache::default()));
    let first = candidate_addr();
    let second: SocketAddr = "[2606:4700::42]:0".parse().unwrap();
    let (results, rx) = tokio::sync::mpsc::unbounded_channel();
    let discoveries = stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|addr| (Ok(addr), rx))
    });
    let probe = start_probes(cache.clone(), discoveries).unwrap();
    results.send(first).unwrap();
    assert_eq!(wait_for_candidate(cache.clone()).await, Some(first));
    results.send(SocketAddr::new(first.ip(), 4567)).unwrap();
    results.send(second).unwrap();
    drop(results);
    probe.await.unwrap();
    let mut cache = cache.lock().unwrap();
    assert_eq!(cache.verified.len(), 2);
    cache.remove_address(first);
    assert_eq!(cache.candidate(Instant::now()), Some(second));
    assert_eq!(cache.state, Ipv6State::V6Ready);
    cache.invalidate();
    assert_eq!(cache.candidate(Instant::now()), None);
    assert_eq!(cache.state, Ipv6State::Unverified);
}

#[test]
fn invalidate_clears_the_previous_verdict() {
    // A network change invalidates the verdict along with the address: a stale "blocked" must not
    // survive into a working network, nor a stale "ready" into a broken one.
    let mut cache = ProbeCache::default();
    cache.state = Ipv6State::Blocked;
    cache.invalidate();
    assert_eq!(cache.state, Ipv6State::Unverified);
}
