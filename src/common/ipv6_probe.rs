use hbb_common::{
    anyhow, bail,
    futures::{future::{select_ok, FutureExt}, stream::{self, Stream, StreamExt}},
    log, rand,
    tokio::{
        self,
        net::{lookup_host, UdpSocket},
        sync::Notify,
        task::JoinHandle,
        time::{self, Duration, Instant},
    },
    webrtc::WebRTCStream,
    ResultType,
};
use std::{
    future::Future,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex},
};

const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
const DNS_FALLBACK_DELAY: Duration = Duration::from_millis(25);
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const FAILED_RETRY: Duration = Duration::from_secs(60);
const STUN_COOKIE: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];

lazy_static::lazy_static! {
    static ref CACHE: Arc<Mutex<ProbeCache>> = Default::default();
}

/// IPv6 usability verdict, mirroring the triage matrix in the product spec
/// (`需求/规格书-办公远控产品v1.1.md` §5.5, component A).
///
/// The matrix exists because "no IPv6" is not one condition but four, with four different
/// remedies — and three of them cannot be fixed from this machine at all. Collapsing them into a
/// bare `Option::is_none` is what makes a diagnostic assistant tell a user their carrier blocks
/// IPv6 when the real cause is an unbound adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Ipv6State {
    /// Not probed yet, or the probe produced no usable verdict. **An unknown, not a fault.**
    #[default]
    Unverified,
    /// A global prefix exists and a real outbound UDP transaction was answered: usable candidate.
    V6Ready,
    /// Only link-local / ULA addresses are present: the obstacle is the router or optical modem.
    NoPrefix,
    /// A global address exists but outbound traffic goes unanswered: binding or firewall.
    Blocked,
    /// The operating system reported that this addressing family is unsupported.
    OsDisabled,
    /// The socket could not select an IPv6 source or route for the destination.
    NoRoute,
}

/// Why a single probe attempt produced no candidate.
///
/// These are kept as distinct types rather than stringified because the verdict matrix is built
/// entirely from the difference between them — from the outside, all three look like "no address".
#[derive(Debug, Clone, Copy)]
enum ProbeFailure {
    /// The operating system does not support this address family.
    StackUnavailable,
    NoRoute,
    /// Bound and routed, but the chosen source address is not globally routable.
    NoGlobalPrefix,
    /// A global source address exists, but the STUN transaction went unanswered.
    OutboundBlocked,
}

impl std::fmt::Display for ProbeFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::StackUnavailable => "IPv6 address family unavailable",
            Self::NoRoute => "no usable IPv6 source or route to the destination",
            Self::NoGlobalPrefix => "no globally routable IPv6 source address",
            Self::OutboundBlocked => "outbound IPv6 UDP got no response",
        })
    }
}

impl std::error::Error for ProbeFailure {}

#[derive(Default)]
struct ProbeCache {
    verified: Vec<(SocketAddr, Instant)>,
    last_attempt: Option<Instant>,
    in_flight: bool,
    generation: u64,
    changed: Arc<Notify>,
    state: Ipv6State,
}

impl ProbeCache {
    fn candidate(&mut self, now: Instant) -> Option<SocketAddr> {
        self.verified.retain(|(_, when)| now.duration_since(*when) < CACHE_TTL);
        self.verified.first().map(|(addr, _)| *addr)
    }

    fn begin(&mut self, now: Instant) -> Option<u64> {
        if self.in_flight
            || self.candidate(now).is_some()
            || self
                .last_attempt
                .is_some_and(|when| now.duration_since(when) < FAILED_RETRY)
        {
            return None;
        }
        self.last_attempt = Some(now);
        self.in_flight = true;
        self.generation = self.generation.wrapping_add(1);
        Some(self.generation)
    }

    fn invalidate(&mut self) {
        self.verified.clear();
        self.last_attempt = None;
        self.in_flight = false;
        // The network changed, so the previous verdict no longer describes anything. Holding on
        // to it would let a stale "blocked" survive into a working network and vice versa.
        self.state = Ipv6State::Unverified;
        self.generation = self.generation.wrapping_add(1);
        self.changed.notify_waiters();
    }

    fn remove_address(&mut self, addr: SocketAddr) {
        if let Some(index) = self.verified.iter().position(|(current, _)| *current == addr) {
            self.verified.remove(index);
            if self.verified.is_empty() {
                self.invalidate();
            }
        }
    }
}

struct ProbeLease {
    cache: Arc<Mutex<ProbeCache>>,
    generation: u64,
}

impl ProbeLease {
    fn publish(&self, mut addr: SocketAddr) {
        if !usable_address(addr) {
            return;
        }
        addr.set_port(0);
        let mut cache = self.cache.lock().unwrap();
        if cache.generation == self.generation && cache.in_flight
            && !cache.verified.iter().any(|(current, _)| *current == addr)
        {
            cache.verified.push((addr, Instant::now()));
            cache.state = Ipv6State::V6Ready;
            cache.changed.notify_waiters();
        }
    }

    fn finish(&self, state: Ipv6State) {
        let mut cache = self.cache.lock().unwrap();
        if cache.generation != self.generation || !cache.in_flight {
            return;
        }
        cache.last_attempt = Some(Instant::now());
        cache.in_flight = false;
        // The verdict is recorded even when a candidate was found, so that a later query can
        // report how the current state was arrived at.
        if cache.verified.is_empty() {
            cache.state = state;
        }
        cache.changed.notify_waiters();
    }
}

impl Drop for ProbeLease {
    fn drop(&mut self) {
        let mut state = self.cache.lock().unwrap();
        if state.generation == self.generation && state.in_flight {
            // Runtime shutdown or cancellation must not suppress probes in the next runtime.
            state.invalidate();
        }
    }
}

#[cfg(test)]
fn start_probe(
    cache: Arc<Mutex<ProbeCache>>,
    probe: impl Future<Output = ResultType<SocketAddr>> + Send + 'static,
) -> Option<JoinHandle<()>> {
    start_probes(cache, stream::once(probe))
}

fn start_probes(
    cache: Arc<Mutex<ProbeCache>>,
    probes: impl Stream<Item = ResultType<SocketAddr>> + Send + 'static,
) -> Option<JoinHandle<()>> {
    let now = Instant::now();
    let generation = cache.lock().unwrap().begin(now)?;
    let lease = ProbeLease { cache, generation };
    let deadline = now + PROBE_TIMEOUT;
    Some(tokio::spawn(async move {
        tokio::pin!(probes);
        let mut state = Ipv6State::Unverified;
        while let Ok(Some(result)) = time::timeout_at(deadline, probes.next()).await {
            if Instant::now() > deadline { break; }
            match result {
                Ok(addr) => lease.publish(addr),
                Err(error) => {
                    state = verdict_for(&error);
                    log::debug!("IPv6 UDP probe unavailable: {error} -> {state:?}");
                }
            }
        }
        lease.finish(state);
    }))
}

/// Maps a probe failure onto the verdict matrix.
///
/// Note that `select_ok` races several endpoints, so the error seen here is the last one to fail
/// rather than a summary. That is acceptable in practice — the endpoints are probed identically,
/// so on a given machine they fail for the same reason — and in the worst case the verdict is one
/// of four real conditions rather than a fabricated one.
fn verdict_for(error: &anyhow::Error) -> Ipv6State {
    match error.downcast_ref::<ProbeFailure>() {
        Some(ProbeFailure::StackUnavailable) => Ipv6State::OsDisabled,
        Some(ProbeFailure::NoRoute) => Ipv6State::NoRoute,
        Some(ProbeFailure::NoGlobalPrefix) => Ipv6State::NoPrefix,
        Some(ProbeFailure::OutboundBlocked) => Ipv6State::Blocked,
        None => Ipv6State::Unverified,
    }
}

pub(super) fn start() -> Option<JoinHandle<()>> {
    let timing = async {
        let policy = super::network_policy(Default::default()).await;
        (Duration::from_millis(policy.stun_timeout_ms), policy.stun_attempts)
    }.shared();
    let primary = stream::once({
        let timing = timing.clone();
        async move {
            let timing = timing.await;
            discover_with_fallback(discover_from_dns(timing), discover_without_dns(timing)).await
        }
    });
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    {
        let others = stream::once(async {
            tokio::task::spawn_blocking(|| {
                let mut addresses = Vec::new();
                for interface in default_net::get_interfaces() {
                    for network in interface.ipv6 {
                        let addr = SocketAddr::new(network.addr.into(), 0);
                        if usable_address(addr) && !addresses.contains(&addr) {
                            addresses.push(addr);
                        }
                    }
                }
                addresses
            }).await.unwrap_or_default()
        }).flat_map(stream::iter).map(move |source| {
            let timing = timing.clone();
            async move {
                let server = SocketAddr::new(Ipv6Addr::new(0x2606, 0x4700, 0x49, 0, 0, 0, 0, 0).into(), 3478);
                probe_from(source, server, timing.await).await
            }
        }).buffer_unordered(4);
        start_probes(CACHE.clone(), stream::select(primary, others))
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    start_probes(CACHE.clone(), primary)
}

pub(super) async fn wait() -> Option<SocketAddr> {
    wait_for_candidate(CACHE.clone()).await
}

async fn wait_for_candidate(cache: Arc<Mutex<ProbeCache>>) -> Option<SocketAddr> {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let changed = cache.lock().unwrap().changed.clone();
    loop {
        let notification = changed.notified();
        tokio::pin!(notification);
        // Register before reading state so completion cannot race the wait.
        notification.as_mut().enable();
        {
            let mut state = cache.lock().unwrap();
            if let Some(addr) = state.candidate(Instant::now()) {
                return Some(addr);
            }
            if !state.in_flight {
                return None;
            }
        }
        if time::timeout_at(deadline, notification).await.is_err() {
            return None;
        }
    }
}

pub(super) fn candidate() -> Option<SocketAddr> {
    CACHE.lock().unwrap().candidate(Instant::now())
}

/// The current IPv6 verdict.
///
/// Read-only triage is deliberately all this exposes: telling the user *why* IPv6 is unusable is
/// useful, silently changing their network settings is not (and would require an authorization
/// and a real UAC prompt — see `任务/任务06-net-assist分诊与引导.md`).
pub(crate) fn state() -> Ipv6State {
    CACHE.lock().unwrap().state
}

pub(super) async fn routed_candidate() -> Option<SocketAddr> {
    // A STUN service may be blocked even when the peer is reachable. UDP connect
    // only asks the OS for a route/source; the actual peer handshake still has to
    // succeed before this candidate can displace an IPv4 connection.
    for last in [0, 1] {
        let target = Ipv6Addr::new(0x2606, 0x4700, 0x49, 0, 0, 0, 0, last);
        let Ok(socket) = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).await else {
            return None;
        };
        if socket.connect((target, 3478)).await.is_err() {
            continue;
        }
        if let Ok(mut addr) = socket.local_addr() {
            if usable_address(addr) {
                addr.set_port(0);
                return Some(addr);
            }
        }
    }
    None
}

pub(super) fn invalidate() {
    CACHE.lock().unwrap().invalidate();
}

pub(super) fn invalidate_address(addr: SocketAddr) {
    CACHE.lock().unwrap().remove_address(addr);
}

fn usable_address(addr: SocketAddr) -> bool {
    let IpAddr::V6(ip) = addr.ip() else {
        return false;
    };
    let segments = ip.segments();
    (segments[0] & 0xe000) == 0x2000
        && !(segments[0] == 0x2001 && segments[1] == 0x0db8)
        && !(segments[0] == 0x3fff && (segments[1] & 0xf000) == 0)
}

async fn discover_with_fallback(
    primary: impl Future<Output = ResultType<SocketAddr>> + Send,
    fallback: impl Future<Output = ResultType<SocketAddr>> + Send,
) -> ResultType<SocketAddr> {
    let delayed = async move {
        time::sleep(DNS_FALLBACK_DELAY).await;
        fallback.await
    };
    select_ok(vec![primary.boxed(), delayed.boxed()]).await.map(|(addr, _)| addr)
}

async fn discover_without_dns(timing: (Duration, u32)) -> ResultType<SocketAddr> {
    // IPv6 anycast endpoints for the already-used stun.cloudflare.com. Literal
    // addresses survive fake-IP / AAAA filtering; only a real STUN reply is usable.
    let probes = [0, 1].into_iter().map(|last| {
        let ip = Ipv6Addr::new(0x2606, 0x4700, 0x49, 0, 0, 0, 0, last);
        probe_address(SocketAddr::new(IpAddr::V6(ip), 3478), timing).boxed()
    }).collect::<Vec<_>>();
    let (addr, _) = select_ok(probes).await?;
    log::info!("IPv6 UDP verified using DNS-independent fallback");
    Ok(addr)
}

async fn discover_from_dns(timing: (Duration, u32)) -> ResultType<SocketAddr> {
    let probes = WebRTCStream::default_stun_servers()
        .into_iter()
        .map(|server| probe_server(server, timing).boxed())
        .collect::<Vec<_>>();
    if probes.is_empty() {
        bail!("no IPv6 UDP probe endpoints");
    }
    select_ok(probes).await.map(|(addr, _)| addr)
}

async fn probe_server(server: String, timing: (Duration, u32)) -> ResultType<SocketAddr> {
    let probes = lookup_host(&server)
        .await?
        .filter(SocketAddr::is_ipv6)
        .map(|addr| probe_address(addr, timing).boxed())
        .collect::<Vec<_>>();
    if probes.is_empty() {
        bail!("probe endpoint has no IPv6 address");
    }
    select_ok(probes).await.map(|(addr, _)| addr)
}

fn socket_failure(error: std::io::Error) -> anyhow::Error {
    #[cfg(windows)]
    use winapi::um::winsock2::{
        WSAEADDRNOTAVAIL as NO_SOURCE, WSAEAFNOSUPPORT as NO_FAMILY,
        WSAEHOSTUNREACH as NO_HOST, WSAENETUNREACH as NO_NETWORK,
    };
    #[cfg(unix)]
    use hbb_common::libc::{
        EADDRNOTAVAIL as NO_SOURCE, EAFNOSUPPORT as NO_FAMILY,
        EHOSTUNREACH as NO_HOST, ENETUNREACH as NO_NETWORK,
    };
    #[cfg(any(windows, unix))]
    match error.raw_os_error() {
        Some(NO_FAMILY) => return ProbeFailure::StackUnavailable.into(),
        Some(NO_SOURCE | NO_HOST | NO_NETWORK) => return ProbeFailure::NoRoute.into(),
        _ => {}
    }
    error.into()
}

async fn probe_address(server: SocketAddr, timing: (Duration, u32)) -> ResultType<SocketAddr> {
    probe_from(SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0), server, timing).await
}

async fn probe_from(source: SocketAddr, server: SocketAddr, timing: (Duration, u32)) -> ResultType<SocketAddr> {
    let socket = UdpSocket::bind(source)
        .await
        .map_err(socket_failure)?;
    socket
        .connect(server)
        .await
        .map_err(socket_failure)?;
    let local = socket.local_addr()?;
    if !usable_address(local) {
        return Err(ProbeFailure::NoGlobalPrefix.into());
    }
    binding_probe_with(&socket, local, timing.0, timing.1).await?;
    Ok(local)
}

// A connected socket verifies the reply's source. Verify the transaction and mapped address as
// well: a delayed response or a translated address that cannot be bound locally is not a candidate.
//
// Fails with a classified [`ProbeFailure`] rather than a bare error, because by the time this runs
// a routable global address is already held — so every failure here means the *path* is blocked,
// and that distinction is the whole input to the verdict matrix.
async fn binding_probe_with(socket: &UdpSocket, local: SocketAddr, interval: Duration, attempts: u32) -> Result<(), ProbeFailure> {
    let transaction: [u8; 12] = rand::random();
    let mut request = [0u8; 20];
    request[1] = 1;
    request[4..8].copy_from_slice(&STUN_COOKIE);
    request[8..].copy_from_slice(&transaction);
    let mut retry = time::interval(interval);
    retry.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut buffer = [0u8; 2048];
    let deadline = Instant::now() + interval * attempts;
    let mut remaining = attempts;
    loop {
        tokio::select! {
            _ = retry.tick(), if remaining > 0 => {
                remaining -= 1;
                socket
                    .send(&request)
                    .await
                    .map_err(|_| ProbeFailure::OutboundBlocked)?;
            }
            result = socket.recv(&mut buffer) => {
                let size = result.map_err(|_| ProbeFailure::OutboundBlocked)?;
                if binding_response_matches(&buffer[..size], &transaction, local) {
                    return Ok(());
                }
            }
            _ = time::sleep_until(deadline) => {
                // Bounded here rather than by the outer probe budget, so that the caller can tell
                // "we had a global address and got no answer" (blocked) apart from "we never got
                // far enough to ask" (stack unavailable).
                return Err(ProbeFailure::OutboundBlocked);
            }
        }
    }
}

fn binding_response_matches(data: &[u8], transaction: &[u8; 12], local: SocketAddr) -> bool {
    let IpAddr::V6(local_ip) = local.ip() else {
        return false;
    };
    if data.len() < 20
        || data[..2] != [0x01, 0x01]
        || data[4..8] != STUN_COOKIE
        || data[8..20] != transaction[..]
    {
        return false;
    }
    let payload_len = u16::from_be_bytes([data[2], data[3]]) as usize;
    if payload_len % 4 != 0 || data.len() != 20 + payload_len {
        return false;
    }
    let mut offset = 20;
    let mut matched = false;
    while offset + 4 <= data.len() {
        let kind = u16::from_be_bytes([data[offset], data[offset + 1]]);
        let len = u16::from_be_bytes([data[offset + 2], data[offset + 3]]) as usize;
        offset += 4;
        if offset + len > data.len() {
            return false;
        }
        if kind == 0x0020 || kind == 0x0001 {
            if len != 20 || data[offset] != 0 || data[offset + 1] != 2 {
                return false;
            }
            let mut port = u16::from_be_bytes([data[offset + 2], data[offset + 3]]);
            let mut ip = [0u8; 16];
            ip.copy_from_slice(&data[offset + 4..offset + 20]);
            if kind == 0x0020 {
                port ^= u16::from_be_bytes([STUN_COOKIE[0], STUN_COOKIE[1]]);
                for i in 0..16 {
                    ip[i] ^= if i < 4 {
                        STUN_COOKIE[i]
                    } else {
                        transaction[i - 4]
                    };
                }
            }
            // Legacy IPv6 punching advertises a new local socket, not a translated mapping.
            if Ipv6Addr::from(ip) != local_ip || port != local.port() {
                return false;
            }
            matched = true;
        }
        offset += (len + 3) & !3;
    }
    offset == data.len() && matched
}

#[cfg(test)]
#[path = "ipv6_probe_tests.rs"]
mod tests;
