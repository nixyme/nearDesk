//! One sequence space and one congestion budget, however many authenticated paths are up.
use super::{
    path_policy::{Class, Policy, PATHS},
    *,
};
use nearlink_engine::Link;
use std::convert::TryInto;
use std::{
    net::IpAddr,
    sync::{mpsc as sync, Mutex, OnceLock, Weak},
};

const SIGNAL: &[u8] = b"\xf3NDP\x01";
const PING: &[u8] = b"\xf4NDP\x01";
const PONG: &[u8] = b"\xf5NDP\x01";
const ACTIVE: Duration = Duration::from_millis(25);
const IDLE: Duration = Duration::from_millis(250);

struct Table<L> {
    links: [Option<Arc<L>>; PATHS],
    policy: Policy,
    busy_until: Instant,
}

type Queue = (sync::SyncSender<Vec<u8>>, Mutex<sync::Receiver<Vec<u8>>>);
pub(super) struct Paths<L> {
    original: Arc<L>,
    table: Arc<Mutex<Table<L>>>,
    cancel: CancellationToken,
    active: AtomicBool,
    workers: AtomicBool,
    queue: OnceLock<Queue>,
    signal: OnceLock<mpsc::Sender<Vec<u8>>>,
    alternate: OnceLock<IpAddr>,
    bridged_desktop: AtomicBool,
}

impl<L: PacketLink> Paths<L> {
    pub(super) fn new(original: Arc<L>, cancel: CancellationToken) -> Self {
        let mut links = std::array::from_fn(|_| None);
        links[0] = Some(original.clone());
        Self {
            original,
            cancel,
            active: false.into(),
            workers: false.into(),
            table: Arc::new(Mutex::new(Table {
                links,
                policy: Policy::default(),
                busy_until: Instant::now(),
            })),
            queue: OnceLock::new(),
            signal: OnceLock::new(),
            alternate: OnceLock::new(),
            bridged_desktop: false.into(),
        }
    }

    pub(super) fn consume_signal(&self, packet: &[u8]) -> bool {
        if let Some(data) = packet.strip_prefix(SIGNAL) {
            if data.len() <= 96 {
                if let Some(tx) = self.signal.get() {
                    let _ = tx.try_send(data.to_vec());
                }
            }
            return true;
        }
        packet.starts_with(PING) || packet.starts_with(PONG) || packet.starts_with(b"\xf7NDP\x01")
    }

    pub(super) fn attach(&self, id: usize, link: Arc<L>) -> bool {
        if !(1..PATHS).contains(&id) || self.cancel.is_cancelled() {
            return false;
        }
        let mut t = self.table.lock().unwrap();
        if t.links[id].is_some() {
            return false;
        }
        self.queue.get_or_init(|| {
            let (tx, rx) = sync::sync_channel(512);
            (tx, Mutex::new(rx))
        });
        if !self.spawn(id, link.clone()) {
            return false;
        }
        t.links[id] = Some(link);
        t.policy.reset(id);
        t.busy_until = Instant::now() + Duration::from_millis(500);
        self.active.store(true, Ordering::Release);
        true
    }

    fn spawn(&self, id: usize, link: Arc<L>) -> bool {
        let Some((tx, _)) = self.queue.get() else {
            return false;
        };
        let tx = tx.clone();
        let table = self.table.clone();
        let cancel = self.cancel.clone();
        std::thread::Builder::new()
            .name(format!("nearlink-path-{id}"))
            .spawn(move || {
                let mut pending = VecDeque::<(u64, Instant)>::with_capacity(32);
                let mut sequence = 0u64;
                let mut full_probe: Option<(u64, Instant)> = None;
                let mut last_full = None;
                let mut last_probe = None;
                let mut interval = ACTIVE;
                while !cancel.is_cancelled() {
                    let now = Instant::now();
                    if last_probe.is_none_or(|last| now.duration_since(last) >= interval) {
                        let mut t = table.lock().unwrap();
                        interval = if now < t.busy_until { ACTIVE } else { IDLE };
                        // A small echo cannot establish that a tunneled path
                        // carries a full-size picture fragment in this direction.
                        let full = interval == ACTIVE
                            && last_full.is_none_or(|at| {
                                now.duration_since(at) >= Duration::from_millis(250)
                            })
                            && full_probe.is_none_or(|(_, at)| {
                                now.duration_since(at) >= t.policy.large_probe_timeout(id)
                            });
                        if full {
                            if full_probe.is_some() {
                                t.policy.large_probe(id, false);
                            }
                            full_probe = Some((sequence + 1, now));
                            last_full = Some(now);
                        }
                        t.policy.sent_probe(id, now);
                        drop(t);
                        last_probe = Some(now);
                        sequence += 1;
                        let mut ping = [0; SEND_CHUNK + SEGMENT_HEADER];
                        ping[..5].copy_from_slice(PING);
                        ping[5..13].copy_from_slice(&sequence.to_be_bytes());
                        if pending.len() == 32 {
                            pending.pop_front();
                        }
                        pending.push_back((sequence, now));
                        if link
                            .send(if full { &ping[..] } else { &ping[..13] })
                            .is_err()
                        {
                            pending.clear();
                            table.lock().unwrap().policy.failed(id, now);
                        }
                    }
                    let wait = interval
                        .saturating_sub(last_probe.map_or(Duration::ZERO, |at| at.elapsed()))
                        .min(ACTIVE)
                        .max(Duration::from_millis(1));
                    let mut packet = match link.recv(wait) {
                        Ok(Some(packet)) => packet,
                        Ok(None) => continue,
                        Err(_) => {
                            // A socket error on one interface must not cancel the desktop.
                            pending.clear();
                            table.lock().unwrap().policy.failed(id, Instant::now());
                            std::thread::sleep(ACTIVE);
                            continue;
                        }
                    };
                    if (packet.len() == 13 || packet.len() == SEND_CHUNK + SEGMENT_HEADER)
                        && packet.starts_with(PING)
                    {
                        packet.truncate(13);
                        packet[..5].copy_from_slice(PONG);
                        let _ = link.send(&packet);
                    } else if let Some(echo) = packet.strip_prefix(PONG) {
                        let Ok(bytes) = echo.try_into() else {
                            continue;
                        };
                        let seq = u64::from_be_bytes(bytes);
                        if full_probe.is_some_and(|(expected, _)| seq == expected) {
                            table.lock().unwrap().policy.large_probe(id, true);
                            full_probe = None;
                        }
                        if let Some(pos) = pending.iter().position(|(n, _)| *n == seq) {
                            let sent = pending[pos].1;
                            pending.drain(..=pos);
                            let now = Instant::now();
                            let rtt = now.duration_since(sent);
                            if rtt < Duration::from_secs(2) {
                                table.lock().unwrap().policy.record(id, rtt, now);
                            }
                        }
                    } else {
                        if interval == IDLE
                            && matches!(
                                classify(&packet),
                                Class::Video | Class::Feedback | Class::Control
                            )
                        {
                            table.lock().unwrap().busy_until =
                                Instant::now() + Duration::from_millis(500);
                            interval = ACTIVE;
                        }
                        if tx.send(packet).is_err() {
                            break;
                        }
                    }
                }
            })
            .is_ok()
    }

    pub(super) fn best_id(&self) -> usize {
        if !self.active.load(Ordering::Acquire) {
            return 0;
        }
        self.table.lock().unwrap().policy.best(Instant::now())
    }
    pub(super) fn best_link(&self) -> Arc<L> {
        let id = self.best_id();
        if id == 0 {
            self.original.clone()
        } else {
            self.table.lock().unwrap().links[id]
                .as_ref()
                .unwrap_or(&self.original)
                .clone()
        }
    }
    pub(super) fn has_secondary(&self, now: Instant) -> bool {
        self.active.load(Ordering::Acquire) && self.table.lock().unwrap().policy.has_secondary(now)
    }

    fn transmit(&self, bytes: &[u8], class: Class) -> Result<(), String> {
        if !self.active.load(Ordering::Acquire) {
            return self.original.send(bytes);
        }
        let now = Instant::now();
        let (route, first, second) = {
            let mut t = self.table.lock().unwrap();
            if class != Class::Bulk {
                t.busy_until = now + Duration::from_millis(500);
            }
            let route = t.policy.route(class, bytes.len(), now);
            (
                route,
                t.links[route.primary]
                    .as_ref()
                    .unwrap_or(&self.original)
                    .clone(),
                route.duplicate.and_then(|id| t.links[id].clone()),
            )
        };
        let result = first.send(bytes);
        if result.is_err() {
            self.table.lock().unwrap().policy.failed(route.primary, now);
        }
        if let (Some(other), Some(id)) = (second, route.duplicate) {
            if other.send(bytes).is_ok() {
                return Ok(());
            }
            self.table.lock().unwrap().policy.failed(id, now);
        } else if result.is_err() {
            let fallback = self.best_link();
            if !Arc::ptr_eq(&first, &fallback) {
                return fallback.send(bytes);
            }
        }
        result
    }
}

fn classify(packet: &[u8]) -> Class {
    let Some(&kind) = packet.first() else {
        return Class::Bulk;
    };
    if kind == 0xf2 {
        return Class::Control;
    }
    if matches!(kind & 15, KIND_ACK | KIND_ACK_REQUEST) {
        return Class::Ack;
    }
    match kind >> 4 {
        0 if packet.get(7..9) == Some(&[0, 1]) => Class::Control,
        1 => Class::Audio,
        2 => Class::Video,
        4 => Class::Feedback,
        _ => Class::Bulk,
    }
}

impl<L: PacketLink> PacketLink for Paths<L> {
    fn send(&self, bytes: &[u8]) -> Result<(), String> {
        self.transmit(bytes, self.traffic_class(bytes))
    }
    fn repair(&self, bytes: &[u8]) -> Result<(), String> {
        let class = if self.traffic_class(bytes) == Class::Video {
            Class::VideoRepair
        } else {
            Class::Repair
        };
        self.transmit(bytes, class)
    }
    fn redundant(&self, now: Instant) -> bool {
        self.has_secondary(now)
    }
    fn video_burst(&self) -> usize {
        if !self.active.load(Ordering::Acquire) {
            return DESKTOP_PACING_BURST;
        }
        self.table.lock().unwrap().policy.video_burst()
    }
    fn recv(&self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        if !self.active.load(Ordering::Acquire) {
            return self.original.recv(timeout);
        }
        // Only the original receiver starts its replacement. Readers never race on a socket.
        if !self.workers.load(Ordering::Relaxed) {
            if !self.spawn(0, self.original.clone()) {
                self.table.lock().unwrap().policy.failed(0, Instant::now());
            }
            self.workers.store(true, Ordering::Relaxed);
        }
        let Some((_, queue)) = self.queue.get() else {
            return self.original.recv(timeout);
        };
        Ok(queue.lock().unwrap().recv_timeout(timeout).ok())
    }
    fn local_addr(&self) -> SocketAddr {
        self.original.local_addr()
    }
    fn metrics(&self) -> nearlink_engine::LinkMetrics {
        if !self.active.load(Ordering::Acquire) {
            return self.original.metrics();
        }
        let t = self.table.lock().unwrap();
        let id = t.policy.best(Instant::now());
        let mut metrics = t.links[id].as_ref().unwrap_or(&self.original).metrics();
        metrics.rtt_ms = t.policy.rtt_ms(id).or(metrics.rtt_ms);
        metrics
    }
}

impl<L: PacketLink> Paths<L> {
    fn traffic_class(&self, bytes: &[u8]) -> Class {
        let class = classify(bytes);
        // A standby bridge carries encrypted desktop records on the ordered
        // byte stream. Stripe multi-fragment slices below that framing.
        if class == Class::Bulk
            && bytes.first() == Some(&KIND_DATA)
            && self.bridged_desktop.load(Ordering::Relaxed)
        {
            Class::Video
        } else {
            class
        }
    }
}

/// Signaling lives inside the original encrypted link. It cannot reserve a desktop,
/// extend a session's lifetime or feed messages to the login parser.
#[derive(Clone)]
pub struct DesktopPaths(Weak<Paths<Link>>);
impl NearlinkStream<Link> {
    pub fn desktop_paths(&self) -> DesktopPaths {
        DesktopPaths(Arc::downgrade(&self.paths))
    }
    pub fn mark_desktop_bridge(&self) {
        self.paths.bridged_desktop.store(true, Ordering::Relaxed);
    }
    pub fn set_alternate_ip(&self, address: IpAddr) {
        if address.is_ipv4() != self.link.peer_addr().is_ipv4() {
            let _ = self.paths.alternate.set(address);
        }
    }
    pub fn active_path(&self) -> usize {
        self.paths.best_id()
    }
    pub fn joined_paths(&self) -> usize {
        self.paths
            .table
            .lock()
            .unwrap()
            .links
            .iter()
            .flatten()
            .count()
    }
    pub fn has_backup(&self) -> bool {
        self.paths.has_secondary(Instant::now())
    }
}
impl DesktopPaths {
    pub fn begin(
        &self,
    ) -> Option<(
        mpsc::Receiver<Vec<u8>>,
        CancellationToken,
        SocketAddr,
        Option<IpAddr>,
        [u8; 32],
    )> {
        let paths = self.0.upgrade()?;
        let (tx, rx) = mpsc::channel(12);
        paths.signal.set(tx).ok()?;
        let link = &paths.original;
        Some((
            rx,
            paths.cancel.child_token(),
            link.peer_addr(),
            paths.alternate.get().copied(),
            link.peer_identity(),
        ))
    }
    pub fn signal(&self, bytes: &[u8]) -> bool {
        bytes.len() <= 96
            && self.0.upgrade().is_some_and(|paths| {
                !paths.cancel.is_cancelled()
                    && paths.original.send(&[SIGNAL, bytes].concat()).is_ok()
            })
    }
    pub fn join(&self, slot: usize, link: Link) -> bool {
        self.0.upgrade().is_some_and(|paths| {
            link.peer_identity() == paths.original.peer_identity()
                && paths.attach(slot, Arc::new(link))
        })
    }
}
