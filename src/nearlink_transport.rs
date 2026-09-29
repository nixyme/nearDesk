//! Switching a session's transport to nearLink.
//!
//! `hbb_common::nearlink_stream` makes a nearlink link *usable* as a `Stream`; this module makes one
//! *exist* for a session, which is the part that turns that adapter into a transport the product
//! actually runs on.
//!
//! # What is borrowed and what is replaced
//!
//! RustDesk's rendezvous is kept — deliberately, and only as a **directory**. It answers one
//! question, "what address is that machine at", and it answers it with an address the machine's own
//! NAT observed. Everything that makes a path is nearlink's: the punching, the handshake, the
//! session keys. RustDesk's own session authentication (`secure_connection`) still runs on top, so
//! this adds a transport rather than replacing the layer that decides *who* the peer is.
//!
//! # The fixed-port convention, and why it is not optional
//!
//! Both ends must be able to send *first*. A path through a NAT exists only after this end has sent
//! something out through it, so an end that can only listen is unreachable no matter how well the
//! other end punches — the engine's `accept_with_probe` documents the measurement (a sniffer saw
//! zero packets while the far end transmitted hard for twenty seconds). The rendezvous tells each
//! side the other's public *IP*, but not the source port of the other's nearlink socket, and there
//! is no field in the punch message to carry it. So the port is a convention: both sides bind
//! [`port`], and each probes `<peer public IP>:<that port>`. That is also why a fixed port is a
//! real cost — two simultaneous sessions on one machine cannot both use it — and it is accepted
//! here as the price of the first version working at all.
//!
//! # Switches
//!
//! | `NEARDESK_TRANSPORT` | behaviour |
//! |---|---|
//! | unset / anything else | unchanged: RustDesk's own transports |
//! | `nearlink` | nearlink raced first; the legacy transports and the relay remain as fallbacks |
//! | `nearlink-strict` | nearlink only: no legacy direct transport, no relay fallback |
//!
//! The switch is *policy*; whether this machine is composed with nearlink at all is *structure*, and
//! it comes first — see [`crate::transport_composition`] and [`mode`] below. A build whose
//! composition does not mount nearlink cannot have it switched on from outside, and says so in the
//! log rather than pretending.
//!
//! `NEARDESK_NEARLINK_PORT` overrides the port (default [`DEFAULT_PORT`]).
//!
//! Two policies outrank the switch, both because they exist to *hide the peer's address* and a
//! direct path would defeat them: a force-relay connection policy, and a proxy. The switch is
//! skipped with a warning rather than silently honoured.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hbb_common::{anyhow::anyhow, log, ResultType};
use hbb_common::nearlink_engine::{Identity, Link};

/// The port both ends bind unless `NEARDESK_NEARLINK_PORT` says otherwise.
///
/// 21520 is unassigned and outside every range the OS picks from for ephemeral ports on the
/// platforms this ships on, which matters: a fixed port that collides with the ephemeral range
/// would fail intermittently, in the field, for reasons no log would explain.
pub const DEFAULT_PORT: u16 = 21520;

/// The floor a nearlink attempt gets, whatever the legacy punch timeout came out as.
///
/// The legacy timeout is derived from how long the punch took, and can be as low as one second —
/// sized for a TCP SYN, not for "open a mapping, exchange handshakes, agree keys". A nearlink
/// attempt cut off before its handshake could complete would look exactly like a network that does
/// not work.
const MIN_BUDGET: Duration = Duration::from_millis(4000);

/// Which transport a session should be built on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// RustDesk's own transports. Nothing in this module touches a session.
    Off,
    /// nearlink raced first, legacy transports and the relay kept as fallbacks.
    Prefer,
    /// nearlink only. A failure here fails the connection, which is the point: it is what makes
    /// "the session ran over nearlink" a claim that cannot be satisfied by a fallback.
    Only,
}

/// Reads the switch. Called on both ends of every connection attempt; the environment cannot change
/// under a running process, and a cache would only add a way for the two ends to disagree.
///
/// Two answers are combined, and they are different kinds of answer:
///
/// - **Whether this machine is composed with nearlink at all** — a fact about the build and its
///   composition file, read through [`crate::transport_composition`]. A transport this machine is not
///   made of cannot be switched on from outside, so this is checked first and the environment
///   variable is not even consulted. It is logged when the variable *was* set, because a switch that
///   does nothing is worse than one that is absent: the person who set it would otherwise be left
///   believing the session ran over nearlink.
/// - **Which way to prefer it** — `Prefer` or `Only`, which is a deployment decision and stays an
///   environment variable for now.
///
/// Note that the two ends are different machines: if one is composed with nearlink and the other is
/// not, the dialling end is simply not answered, and the connection falls back (or fails, under
/// `Only`). That is the honest consequence of a per-machine composition, and it is why the report
/// says what is mounted.
pub fn mode() -> Mode {
    if !crate::transport_composition::transport_available("nearlink") {
        if std::env::var("NEARDESK_TRANSPORT").is_ok() {
            log::warn!(
                "NEARDESK_TRANSPORT is set, but this machine's transport composition does not mount \
                 nearlink; the session will use RustDesk's own transports"
            );
        }
        return Mode::Off;
    }
    match std::env::var("NEARDESK_TRANSPORT") {
        Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
            "nearlink" => Mode::Prefer,
            "nearlink-strict" | "nearlink-only" => Mode::Only,
            "" => Mode::Off,
            other => {
                log::warn!("NEARDESK_TRANSPORT={other:?} is not a known transport; using RustDesk's own");
                Mode::Off
            }
        },
        Err(_) => Mode::Off,
    }
}

/// The port both ends bind, and the port each dials on the other.
pub fn port() -> u16 {
    std::env::var("NEARDESK_NEARLINK_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|p| *p != 0)
        .unwrap_or(DEFAULT_PORT)
}

/// This device's nearlink identity: the *same* Ed25519 key `Config::get_key_pair` already uses.
///
/// Not a fresh key. A nearlink link authenticated by a key nobody has seen before would prove only
/// that the handshake happened, which the peer could already tell from the traffic; binding it to
/// the device's long-term key is what makes the engine's `peer_identity` a trust anchor the session
/// layer can check against the rendezvous answer.
///
/// RustDesk stores the key as `sodiumoxide`'s 64-byte Ed25519 secret key (seed followed by public
/// key); `ring` wants PKCS#8. The wrapper is RFC 8410's `OneAsymmetricKey` with no optional fields,
/// so it is built here rather than pulling in a DER encoder for 16 constant bytes.
pub fn identity() -> ResultType<Identity> {
    let (sk, pk) = hbb_common::config::Config::get_key_pair();
    if sk.len() < 32 || pk.len() != 32 {
        return Err(anyhow!(
            "device key pair is not an Ed25519 pair ({} + {} bytes)",
            sk.len(),
            pk.len()
        ));
    }
    let mut pkcs8 = Vec::with_capacity(48);
    pkcs8.extend_from_slice(&[
        0x30, 0x2e, // SEQUENCE, 46 bytes
        0x02, 0x01, 0x00, // version 0
        0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, // AlgorithmIdentifier: OID 1.3.101.112 (Ed25519)
        0x04, 0x22, 0x04, 0x20, // OCTET STRING { OCTET STRING(32) }
    ]);
    pkcs8.extend_from_slice(&sk[..32]);
    let identity = Identity::from_pkcs8(&pkcs8)
        .map_err(|e| anyhow!("device key pair is not a usable Ed25519 key: {e}"))?;
    // The key we hand the engine must be the key RustDesk publishes, or the peer's check of
    // `peer_identity` against the rendezvous answer would fail for a reason that looks like an
    // attack. Cheap to verify, and impossible to debug later without it.
    if identity.public_key() != pk[..] {
        return Err(anyhow!(
            "device key pair does not agree with itself: signing key gives {}, registered key is {}",
            hex(&identity.public_key()),
            hex(&pk)
        ));
    }
    Ok(identity)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The addresses to try for a peer, from the addresses the rendezvous reported.
///
/// The peer's *IP* is what the rendezvous knows; the port is the convention (see the module doc),
/// so the reported port is discarded rather than dialled — the reported port belongs to the peer's
/// rendezvous socket and has nothing listening on it for us.
pub fn candidates(peer_v4: Option<SocketAddr>, peer_v6: Option<SocketAddr>) -> Vec<SocketAddr> {
    let port = port();
    let mut out = Vec::new();
    let mut push = |ip: IpAddr| {
        if ip.is_unspecified() {
            return;
        }
        let addr = SocketAddr::new(ip, port);
        if !out.contains(&addr) {
            out.push(addr);
        }
    };
    // IPv6 first: it is the path with no NAT in it, so when both are offered it is the one worth
    // the attempt, and the IPv4 attempt (if any) is still raced behind it.
    if let Some(a) = peer_v6 {
        push(a.ip());
    }
    if let Some(a) = peer_v4 {
        push(a.ip());
    }
    out
}

/// Binds a socket for talking to `peer`, on the conventional port and in the peer's family.
///
/// The v6 socket is made v6-only: its v4 counterpart is bound separately, and on Windows a
/// dual-stack `[::]` bind would take the v4 port too, making the second bind fail with an error
/// that reads as "port in use by someone else". `std` cannot ask for v6-only (`set_only_v6` is
/// unstable), so the v6 socket is built through `socket2`.
fn bind_for(peer: &SocketAddr) -> ResultType<UdpSocket> {
    let port = port();
    let socket = match peer {
        SocketAddr::V4(_) => UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port)),
        SocketAddr::V6(_) => {
            let unbound = hbb_common::socket2::Socket::new(
                hbb_common::socket2::Domain::ipv6(),
                hbb_common::socket2::Type::dgram(),
                Some(hbb_common::socket2::Protocol::udp()),
            )?;
            unbound.set_only_v6(true)?;
            unbound.bind(&SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port).into())?;
            Ok(unbound.into_udp_socket())
        }
    }
    .map_err(|e| {
        anyhow!(
            "cannot bind UDP port {port} for the nearLink transport: {e}. \
             Another nearDesk session on this machine is probably using it; \
             set NEARDESK_NEARLINK_PORT to move both ends."
        )
    })?;
    Ok(socket)
}

/// Dials a peer over nearlink, one thread per candidate, first link wins.
///
/// Blocking, and the caller is an async context: this is called through `spawn_blocking`, because
/// the engine is a blocking API on purpose (its socket is a plain `UdpSocket`, and a sync engine is
/// one a plugin author can reason about).
pub fn dial_blocking(
    candidates: &[SocketAddr],
    identity: &Identity,
    expected_peer: Option<&[u8]>,
    budget: Duration,
) -> ResultType<Link> {
    if candidates.is_empty() {
        return Err(anyhow!("no nearLink candidate addresses"));
    }
    let (tx, rx) = std::sync::mpsc::channel::<ResultType<Link>>();
    let stop = Arc::new(AtomicBool::new(false));
    let mut started = 0;
    for candidate in candidates {
        let socket = match bind_for(candidate) {
            Ok(s) => s,
            Err(e) => {
                // One family failing to bind (no IPv6 on this host, most often) must not cancel the
                // attempt in the other family, which is the one that will work.
                log::debug!("nearLink: skipping {candidate}: {e}");
                continue;
            }
        };
        let (candidate, identity) = (*candidate, identity.clone());
        let (tx, stop) = (tx.clone(), stop.clone());
        std::thread::spawn(move || {
            let result = Link::connect(socket, candidate, &identity, budget)
                .map_err(|e| anyhow!("{candidate}: {e}"));
            // The winner sets the flag; a loser is not interrupted mid-handshake (the engine has no
            // cancellation, and cutting a socket mid-handshake is exactly the failure its comments
            // warn about), it just runs out its own budget and reports into a channel nobody reads.
            if result.is_ok() {
                stop.store(true, Ordering::SeqCst);
            }
            let _ = tx.send(result);
        });
        started += 1;
    }
    drop(tx);
    if started == 0 {
        return Err(anyhow!(
            "cannot bind the nearLink port in any candidate's address family"
        ));
    }

    let deadline = Instant::now() + budget;
    let mut last: Option<hbb_common::anyhow::Error> = None;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok(Ok(link)) => {
                if let Some(expected) = expected_peer.filter(|e| e.len() == 32) {
                    let got = link.peer_identity();
                    if got[..] != expected[..] {
                        // The exit path with the most value: the handshake proved *a* key, and this
                        // is where we find out it is not the key the rendezvous service signed.
                        return Err(anyhow!(
                            "nearLink peer identity mismatch: handshake proved {}, rendezvous signed {}",
                            hex(&got),
                            hex(expected)
                        ));
                    }
                }
                return Ok(link);
            }
            Ok(Err(e)) => last = Some(e),
            Err(_) => break,
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("no nearLink path to {candidates:?} within {budget:?}")))
}

/// Listens for a nearlink link from a peer we know the address of, probing it so our own NAT opens.
///
/// `probe_targets` is not optional in practice: it is the half of the punch that this end has to
/// perform. An end that only listens is invisible behind a NAT, which is the case this exists for.
pub fn accept_blocking(
    probe_targets: &[SocketAddr],
    identity: &Identity,
    budget: Duration,
) -> ResultType<Link> {
    let family_of = |a: &SocketAddr| match a {
        SocketAddr::V4(_) => 4,
        SocketAddr::V6(_) => 6,
    };
    let families: Vec<u8> = if probe_targets.is_empty() {
        vec![4]
    } else {
        let mut f: Vec<u8> = probe_targets.iter().map(family_of).collect();
        f.sort_unstable();
        f.dedup();
        f
    };
    let (tx, rx) = std::sync::mpsc::channel::<ResultType<Link>>();
    let stop = Arc::new(AtomicBool::new(false));
    let mut started = 0;
    for family in families {
        let probe: Vec<SocketAddr> = probe_targets
            .iter()
            .filter(|a| family_of(a) == family)
            .copied()
            .collect();
        let socket = match bind_for(&probe.first().copied().unwrap_or_else(|| {
            if family == 6 {
                SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port())
            } else {
                SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port())
            }
        })) {
            Ok(s) => s,
            Err(e) => {
                log::debug!("nearLink: not listening on the {family} family: {e}");
                continue;
            }
        };
        let identity = identity.clone();
        let (tx, stop) = (tx.clone(), stop.clone());
        std::thread::spawn(move || {
            let should_stop = {
                let stop = stop.clone();
                move || stop.load(Ordering::SeqCst)
            };
            let result = Link::accept_with_probe(socket, &identity, budget, &probe, &should_stop)
                .map_err(|e| anyhow!("listening on the {family} family: {e}"));
            if result.is_ok() {
                stop.store(true, Ordering::SeqCst);
            }
            let _ = tx.send(result);
        });
        started += 1;
    }
    drop(tx);
    if started == 0 {
        return Err(anyhow!("nearLink is not listening: no address family could be bound"));
    }

    let deadline = Instant::now() + budget;
    let mut last: Option<hbb_common::anyhow::Error> = None;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok(Ok(link)) => return Ok(link),
            Ok(Err(e)) => last = Some(e),
            Err(_) => break,
        }
    }
    // Shut the losers down as soon as the answer is decided: they hold the port, and the next thing
    // that usually happens is that the same program restarts and binds it again.
    stop.store(true, Ordering::SeqCst);
    Err(last.unwrap_or_else(|| anyhow!("no nearLink link arrived within {budget:?}")))
}

/// The budget a nearlink attempt gets, given the legacy punch timeout.
pub fn budget_for(legacy_timeout_ms: u64) -> Duration {
    Duration::from_millis(legacy_timeout_ms).max(MIN_BUDGET)
}

/// How long the controlled end waits for the caller's link before falling back to the legacy
/// transports.
///
/// It has to outlast the caller's attempt, or the two ends give up on different clocks: the caller
/// still dialling while this end has already gone back to the old path is a round where the two
/// halves are trying different things.
pub const ACCEPT_BUDGET: Duration = MIN_BUDGET;

/// The controlled end of a session: accept the caller's nearlink link and hand it to the server as
/// the session's transport.
///
/// `caller_v4`/`caller_v6` are the addresses the rendezvous reported for the caller — its public
/// *IP*, with a port that belongs to a different socket and is therefore replaced by the convention.
/// Both are probed: this end must send, or its NAT drops the caller's packets, and only one of the
/// two families will actually carry.
pub async fn accept_for_session(
    caller_v4: SocketAddr,
    caller_v6: SocketAddr,
    server: crate::server::ServerPtr,
    meta: crate::server::ConnectionMeta,
) -> ResultType<()> {
    let probes = candidates(Some(caller_v4), Some(caller_v6));
    if probes.is_empty() {
        return Err(anyhow!("the rendezvous reported no caller address to probe"));
    }
    let identity = identity()?;
    let link = hbb_common::tokio::task::spawn_blocking(move || {
        accept_blocking(&probes, &identity, ACCEPT_BUDGET)
    })
    .await??;
    log::info!(
        "nearLink: accepted a link from {} (local {}, {:?})",
        link.peer_addr(),
        link.local_addr(),
        link.metrics()
    );
    let stream = hbb_common::nearlink_stream::NearlinkStream::open(link)?;
    // `secure` is true, and not only because the link is already AEAD: the session layer's own
    // handshake is what binds the RustDesk id to this connection, and skipping it here would make
    // the transport switch a way around authentication rather than a way to carry it.
    crate::server::create_tcp_connection(
        server,
        hbb_common::Stream::Nearlink(stream),
        caller_v4,
        true,
        meta,
    )
        .await
}

/// Whether a connection policy forbids a direct path, in which case a direct transport is not ours
/// to choose. Returns the reason for the log.
pub fn blocked_by_policy(force_relay: bool, is_proxy: bool) -> Option<&'static str> {
    if force_relay {
        Some("the connection policy requires a relay")
    } else if is_proxy {
        Some("a proxy is configured, and a direct path would bypass it")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The PKCS#8 wrapper is 16 constant bytes in front of the seed, and a mistake in it does not
    /// fail loudly — it fails as "bad identity", at connection time, on the far end. So it is
    /// checked against the one property that matters: the public key `ring` derives must equal the
    /// public key RustDesk publishes for the same seed.
    #[test]
    fn a_rustdesk_seed_and_its_public_key_make_the_same_nearlink_identity() {
        // A deterministic seed, so this test says the same thing on every run.
        let seed: Vec<u8> = (0u8..32).collect();
        let mut pkcs8 = vec![
            0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22,
            0x04, 0x20,
        ];
        pkcs8.extend_from_slice(&seed);
        let identity = Identity::from_pkcs8(&pkcs8).expect("the wrapper must parse");

        // The same seed through sodiumoxide, which is what RustDesk's key pair is made of. Going
        // through `keypair_from_seed` rather than assembling the 64-byte key by hand keeps the test
        // about the wrapper: sodiumoxide's own answer for this seed is the expected value.
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&seed);
        let (expected_pk, _) =
            hbb_common::sodiumoxide::crypto::sign::keypair_from_seed(
                &hbb_common::sodiumoxide::crypto::sign::Seed(arr),
            );
        assert_eq!(
            expected_pk.0[..],
            identity.public_key()[..],
            "the PKCS#8 wrapper must carry the seed, not some other 32 bytes"
        );
    }

    #[test]
    fn a_candidate_keeps_the_peers_ip_and_uses_our_port_convention() {
        let peer = "203.0.113.7:51234".parse().unwrap();
        let peer_v6 = "[2001:db8::7]:51234".parse().unwrap();
        let got = candidates(Some(peer), Some(peer_v6));
        assert_eq!(got.len(), 2);
        // v6 first: the path without NAT in it is the one worth the attempt.
        assert_eq!(got[0], SocketAddr::new("2001:db8::7".parse().unwrap(), port()));
        assert_eq!(got[1], SocketAddr::new("203.0.113.7".parse().unwrap(), port()));
        assert_ne!(got[0].port(), 51234, "the rendezvous port must not be dialled");
    }

    #[test]
    fn an_unspecified_peer_address_is_not_a_candidate() {
        // 0.0.0.0:0 is what a rendezvous answer looks like when the target never registered one.
        // Dialling it would be a packet to nowhere that still burns the attempt's budget.
        let got = candidates(
            Some("0.0.0.0:0".parse().unwrap()),
            Some("[::]:0".parse().unwrap()),
        );
        assert!(got.is_empty(), "got {got:?}");
    }

    #[test]
    fn the_switch_has_an_explicit_off_and_refuses_to_guess() {
        // The parser is the whole reason the modes cannot be confused: `nearlink` and
        // `nearlink-strict` must not behave the same, or "it ran over nearlink" would be a claim
        // a relay fallback could satisfy.
        std::env::set_var("NEARDESK_TRANSPORT", "nearlink");
        assert_eq!(mode(), Mode::Prefer);
        std::env::set_var("NEARDESK_TRANSPORT", "nearlink-strict");
        assert_eq!(mode(), Mode::Only);
        std::env::set_var("NEARDESK_TRANSPORT", " NEARLINK ");
        assert_eq!(mode(), Mode::Prefer, "the switch is case- and space-tolerant");
        std::env::set_var("NEARDESK_TRANSPORT", "webrtc");
        assert_eq!(mode(), Mode::Off);
        std::env::remove_var("NEARDESK_TRANSPORT");
        assert_eq!(mode(), Mode::Off);
    }

    #[test]
    fn a_relay_policy_outranks_the_switch() {
        // A direct transport under a force-relay policy would leak the very address the policy
        // exists to hide, so the policy has to win — this asserts it is not merely documented.
        assert!(blocked_by_policy(true, false).is_some());
        assert!(blocked_by_policy(false, true).is_some());
        assert!(blocked_by_policy(false, false).is_none());
    }

    #[test]
    fn the_attempt_budget_never_falls_below_what_a_handshake_needs() {
        assert_eq!(budget_for(1000), MIN_BUDGET);
        assert_eq!(budget_for(0), MIN_BUDGET);
        assert_eq!(budget_for(9000), Duration::from_millis(9000));
    }

    /// The two-armed punch itself, on loopback: two sockets, each probing toward the other, end up
    /// with a link they can talk over in both directions.
    ///
    /// What is tested here is the mechanism both ends depend on — *each side must send*, or the
    /// other's probes are dropped. The fixed-port convention that lets each side know where to send
    /// is a deployment fact rather than a mechanism, so the ports are passed explicitly here.
    #[test]
    fn two_ends_that_both_probe_end_up_with_a_link() {
        let a = UdpSocket::bind("127.0.0.1:0").expect("bind a");
        let b = UdpSocket::bind("127.0.0.2:0").expect("bind b");
        let a_where = a.local_addr().unwrap();
        let b_where = b.local_addr().unwrap();

        let identity_a = Identity::generate();
        let identity_b = Identity::generate();
        let budget = Duration::from_secs(5);

        let caller = std::thread::spawn({
            let identity_a = identity_a.clone();
            move || Link::connect(a, b_where, &identity_a, budget)
        });
        let accepted = Link::accept_with_probe(b, &identity_b, budget, &[a_where], &|| false);

        let caller = caller.join().expect("caller thread").expect("caller link");
        let accepted = accepted.expect("accepted link");
        assert_eq!(caller.peer_identity(), identity_b.public_key());
        assert_eq!(accepted.peer_identity(), identity_a.public_key());

        // A round trip in both directions, so the assertion covers the links rather than the
        // handshake that made them.
        caller.send(b"from-caller").expect("send from caller");
        let got = accepted
            .recv(Duration::from_secs(5))
            .expect("recv on accepted")
            .expect("payload");
        assert_eq!(got, b"from-caller");
        accepted.send(b"from-accepted").expect("send from accepted");
        let got = caller
            .recv(Duration::from_secs(5))
            .expect("recv on caller")
            .expect("payload");
        assert_eq!(got, b"from-accepted");
    }
}
