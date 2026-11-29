//! A parked, paired direct transport. Activation starts a fresh normal NearDesk login.
use super::{ssh, ssh_trust};
use base::message_proto::{message, Message, PublicKey};
use hbb_common::{
    anyhow::{anyhow, bail}, config::{Config, LocalConfig, PeerConfig},
    protobuf::Message as _, sodiumoxide::crypto::sign, tokio,
    tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::{TcpListener, TcpStream}, sync::watch},
    ResultType, Stream,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet}, fs, net::Ipv4Addr, path::PathBuf,
    sync::{Arc, Mutex, OnceLock}, time::{Duration, Instant, SystemTime},
};

const LIMIT: usize = 4;
const HEARTBEAT: Duration = Duration::from_secs(25);
const OPEN: &[u8] = b"NearDesk standby open 1";
const READY: &[u8] = b"NearDesk standby ready 1";
const PING: &[u8] = b"ping";
const PONG: &[u8] = b"pong";
const DOMAIN: &[u8] = b"NearDesk standby v1\0";
tokio::task_local! { pub(crate) static PARKING: (); }
tokio::task_local! { pub(crate) static CERTIFICATE_ONLY: (); }
/// Marks background agent/port-forward connects that must not consume the parked
/// transport. The park exists for the desk's manual connections; a background sync
/// polling the same peer used to take the only ticket and, when its session then
/// failed, leave the next manual connect with no parked path (measured 2026-11-26:
/// first connect succeeded, the immediate second and third found no ticket and got
/// no punch response for the length of the peer's silent window).
tokio::task_local! { pub(crate) static BACKGROUND: (); }
pub(crate) const CERT_PORT: u16 = 41121;

pub(crate) fn certificate_message(msg: &Message) -> bool {
    use base::message_proto::login_request;
    match &msg.union {
        Some(message::Union::TestDelay(_)) => true,
        Some(message::Union::LoginRequest(lr)) => lr.ssh_login && !lr.ssh_pair
            && ssh::public_key(&lr.ssh_login_key).as_ref() == Some(&lr.ssh_login_key)
            && matches!(&lr.union, Some(login_request::Union::PortForward(p)) if p.multiplex && p.host == "127.0.0.1" && p.port == 0),
        _ => false,
    }
}

pub(crate) async fn serve_certificates(server: crate::server::ServerPtr) {
    let permits = Arc::new(tokio::sync::Semaphore::new(4));
    loop {
        let ip = tokio::task::spawn_blocking(|| hbb_common::webrtc::tailscale_ips().ok()?.into_iter()
            .filter(|ip| ssh::tail_ip(*ip)).min_by_key(|ip| ip.is_ipv6())).await.ok().flatten();
        if let Some(ip) = ip.filter(|_| !stopped() && !Config::is_proxy()) {
            if let Ok(listener) = TcpListener::bind((ip, CERT_PORT)).await {
                let mut recheck = tokio::time::interval_at(tokio::time::Instant::now()+Duration::from_secs(60),Duration::from_secs(60));
                loop {
                    tokio::select! {
                        _ = recheck.tick() => {
                            if stopped() || Config::is_proxy() || !tokio::task::spawn_blocking(move ||
                                hbb_common::webrtc::tailscale_ips().is_ok_and(|ips| ips.contains(&ip))).await.unwrap_or(false) { break; }
                        }
                        incoming = listener.accept() => {
                            let Ok((socket, addr)) = incoming else { break };
                            if !ssh::tail_ip(addr.ip()) || stopped() || Config::is_proxy() { continue; }
                            let Ok(permit) = permits.clone().try_acquire_owned() else { continue };
                            let Ok(local) = socket.local_addr() else { continue };
                            let server = server.clone();
                            tokio::spawn(async move {
                                let _permit = permit;
                                let session = crate::server::create_tcp_connection(server,Stream::from(socket,local),addr,true,Default::default());
                                let _ = tokio::time::timeout(Duration::from_secs(18), CERTIFICATE_ONLY.scope((),session)).await;
                            });
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

pub(crate) fn proof(challenge: &[u8], public: &[u8], sealed: &[u8]) -> Vec<u8> {
    if PARKING.try_with(|_| ()).is_err() { return Vec::new(); }
    let (secret, _) = Config::get_key_pair();
    let Some(key) = sign::SecretKey::from_slice(&secret) else { return Vec::new() };
    let id = Config::get_id();
    let body = [DOMAIN, challenge, public, sealed, id.as_bytes()].concat();
    [sign::sign_detached(&body, &key).as_ref(), id.as_bytes()].concat()
}

fn verified(challenge: &[u8], public: &[u8], sealed: &[u8], proof: &[u8], key: &[u8]) -> Option<String> {
    let id = std::str::from_utf8(proof.get(sign::SIGNATUREBYTES..)?).ok()?;
    if !ssh::valid_id(id) { return None; }
    let sig = sign::Signature::from_bytes(&proof[..sign::SIGNATUREBYTES]).ok()?;
    let pk = sign::PublicKey::from_slice(key)?;
    sign::verify_detached(&sig, &[DOMAIN, challenge, public, sealed, id.as_bytes()].concat(), &pk).then(|| id.to_owned())
}

pub(crate) fn accept_proof(challenge: &[u8], packet: &PublicKey) -> ResultType<(String, Vec<u8>)> {
    let proof = packet.standby_proof.as_ref();
    let id = std::str::from_utf8(proof.get(sign::SIGNATUREBYTES..).ok_or_else(|| anyhow!("invalid standby proof"))?)?;
    let key = ssh_trust::service_peer_key(id).ok_or_else(|| anyhow!("standby contact is not paired"))?;
    Ok((verified(challenge, &packet.asymmetric_value, &packet.symmetric_value, proof, &key)
        .ok_or_else(|| anyhow!("invalid standby signature"))?, key))
}

async fn expect(stream: &mut Stream, frame: &[u8], timeout: Duration) -> ResultType<()> {
    let reply = tokio::time::timeout(timeout, stream.next()).await?.ok_or_else(|| anyhow!("standby closed"))??;
    if reply.as_ref() != frame { bail!("unexpected standby reply"); }
    Ok(())
}

/// How many unacknowledged bytes the bridge leaves in the stream before it stops reading the
/// session socket.
///
/// The stream's own budget must fit one whole frame, so left alone the relay would move the
/// server's entire encoded queue onto it. That queue is invisible to the server's ageing, the
/// pictures arrive later than the client's queue accepts, and the data whose acknowledgements
/// would drain it is already out of the server's hands. The limit also covers bytes on the wire,
/// so it must stay above the path's bandwidth-delay product to keep the pipe full: half a
/// mebibyte is four times the product of a 50 Mbps link at 25 ms and roughly 100 ms of queued
/// video at the top of the quality range.
const BRIDGE_QUEUE_LIMIT: usize = 512 * 1024;
const DESKTOP_BRIDGE_QUEUE_LIMIT: usize = 64 * 1024;

/// How long the outbound queue may stay full before the peer is treated as gone.
///
/// While the bridge is not sending, the stream's own send deadline cannot fire; without this a
/// peer that stopped acknowledging would hold the session open forever instead of letting the
/// client reconnect. Longer than the 5 s send deadline because a full queue alone is congestion,
/// not evidence that the path died.
const BRIDGE_STALL_TIMEOUT: Duration = Duration::from_secs(30);

async fn bridge(mut local: TcpStream, mut outer: Stream) {
    let mut buf = vec![0; 32 * 1024];
    let mut stalled = None;
    let desktop_pacing = match &outer {
        Stream::Nearlink(link) => Some(link.desktop_pacing()),
        _ => None,
    };
    loop {
        let desktop = desktop_pacing.as_ref().is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
        let limit = if desktop { DESKTOP_BRIDGE_QUEUE_LIMIT } else { BRIDGE_QUEUE_LIMIT };
        let can_read = outer.queued_bytes() < limit;
        if can_read {
            stalled = None;
        } else if stalled.get_or_insert_with(Instant::now).elapsed() >= BRIDGE_STALL_TIMEOUT {
            hbb_common::log::info!("standby bridge closed: peer stopped acknowledging for {BRIDGE_STALL_TIMEOUT:?}");
            break;
        }
        tokio::select! {
            read = local.read(&mut buf), if can_read => match read {
                Ok(n) if n > 0 => if let Err(error) = outer.send_raw(buf[..n].to_vec()).await {
                    hbb_common::log::info!("standby bridge closed: send to peer failed: {error}");
                    break;
                },
                Ok(_) => {
                    hbb_common::log::info!("standby bridge closed: local side ended");
                    break;
                }
                Err(error) => {
                    hbb_common::log::info!("standby bridge closed: local read failed: {error}");
                    break;
                }
            },
            // Keeps the queue bound from starving the opposite direction: `outer.next()` stays
            // polled while the local side is paused, and the loop re-checks the queue.
            _ = tokio::time::sleep(Duration::from_millis(5)), if !can_read => (),
            read = outer.next() => match read {
                Some(Ok(b)) if !b.is_empty() && b.len() <= buf.len() =>
                    if let Err(error) = local.write_all(&b).await {
                        hbb_common::log::info!("standby bridge closed: local write failed: {error}");
                        break;
                    },
                Some(Ok(_)) => {
                    hbb_common::log::info!("standby bridge closed: unexpected peer frame");
                    break;
                }
                Some(Err(error)) => {
                    hbb_common::log::info!("standby bridge closed: peer stream error: {error}");
                    break;
                }
                None => {
                    hbb_common::log::info!("standby bridge closed: peer stream ended");
                    break;
                }
            },
        }
    }
}

struct Incoming(String);
fn incoming() -> &'static Mutex<BTreeSet<String>> {
    static ACTIVE: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    ACTIVE.get_or_init(Default::default)
}
impl Drop for Incoming {
    fn drop(&mut self) { incoming().lock().unwrap().remove(&self.0); }
}

async fn wait_for_activation(outer: &mut Stream, allowed: impl Fn() -> bool) -> ResultType<()> {
    outer.set_send_timeout(5000);
    outer.send_raw(READY.to_vec()).await?;
    loop {
        let frame = tokio::time::timeout(HEARTBEAT * 2, outer.next()).await?.ok_or_else(|| anyhow!("standby closed"))??;
        if !allowed() { bail!("standby withdrawn"); }
        if frame.as_ref() == OPEN { return Ok(()); }
        if frame.as_ref() != PING { bail!("unexpected standby frame"); }
        outer.send_raw(PONG.to_vec()).await?;
    }
}

pub(crate) async fn accept(mut outer: Stream, id: String, key: Vec<u8>) -> ResultType<Stream> {
    let guard = {
        let mut active = incoming().lock().unwrap();
        if active.len() >= 16 || !active.insert(id.clone()) { bail!("standby already reserved"); }
        Incoming(id)
    };
    wait_for_activation(&mut outer, || !stopped() && ssh_trust::service_trusts(&guard.0, &key)).await?;
    // Use a socket pair so the existing desktop/SSH protocol owns its framing and encryption.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    let inner = TcpStream::connect(addr).await?;
    let expected = inner.local_addr()?;
    let proxy = loop {
        let (socket, peer) = listener.accept().await?;
        if peer == expected { break socket; }
    };
    inner.set_nodelay(true)?;
    proxy.set_nodelay(true)?;
    tokio::spawn(bridge(proxy, outer));
    Ok(Stream::from(inner, addr))
}

fn stopped() -> bool {
    hbb_common::config::option2bool("stop-service", &Config::get_option("stop-service"))
}

#[derive(Serialize, Deserialize)]
struct Ticket { port: u16, token: String, transport: String, updated: u64 }
fn now() -> u64 { SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs() }
fn dir() -> PathBuf { Config::path("ssh-client/standby") }
fn file(id: &str) -> PathBuf { dir().join(format!("{}.json", hex::encode(id))) }
fn ticket(id: &str) -> Option<Ticket> {
    if !ssh::valid_id(id) { return None; }
    let t: Ticket = serde_json::from_slice(&fs::read(file(id)).ok()?).ok()?;
    (t.port > 0 && t.token.len() == 64 && now().checked_sub(t.updated)? <= 42).then_some(t)
}
pub(crate) fn state(id: &str) -> serde_json::Value {
    ticket(id).map(|t| serde_json::json!({"state":"ready","transport":t.transport,"observed_at":t.updated}))
        .unwrap_or_else(|| serde_json::json!({"state":"cold"}))
}

pub(crate) fn ready_contacts() -> BTreeMap<String, String> {
    let mut ready = BTreeMap::new();
    if let Ok(files) = fs::read_dir(dir()) {
        for entry in files.flatten() {
            let path = entry.path();
            if path.extension().and_then(|v| v.to_str()) != Some("json") { continue; }
            let Some(id) = path.file_stem().and_then(|n| n.to_str())
                .and_then(|n| hex::decode(n).ok()).and_then(|v| String::from_utf8(v).ok()) else { continue };
            if let Some(t) = ticket(&id) { ready.insert(id, t.transport); }
        }
    }
    ready
}

struct TicketGuard(String);
impl Drop for TicketGuard { fn drop(&mut self) { let _ = fs::remove_file(file(&self.0)); } }

pub(crate) async fn pinned_inner(mut stream: Stream, id: &str, pin: &[u8]) -> ResultType<Stream> {
    let pk = sign::PublicKey::from_slice(pin).ok_or_else(|| anyhow!("invalid standby peer key"))?;
    let bytes = stream.next().await.ok_or_else(|| anyhow!("standby peer closed"))??;
    let msg = Message::parse_from_bytes(&bytes)?;
    let Some(message::Union::SignedId(signed)) = msg.union else { bail!("expected peer signature"); };
    let (actual, ephemeral, _) = crate::decode_id_pk_dtls(&signed.id, &pk)?;
    if actual != id { bail!("standby peer identity changed"); }
    let (asymmetric_value, symmetric_value, key) = crate::create_symmetric_key_msg(ephemeral);
    let mut reply = Message::new();
    reply.set_public_key(PublicKey { asymmetric_value, symmetric_value, ..Default::default() });
    stream.send(&reply).await?;
    stream.set_key(key);
    Ok(stream)
}

pub(crate) async fn take(id: &str) -> Option<(Stream, Vec<u8>, crate::client::TransportKind)> {
    use crate::client::TransportKind;
    if PARKING.try_with(|_| ()).is_ok() { return None; }
    let ticket = ticket(id)?;
    let kind = [TransportKind::Udp, TransportKind::Tcp, TransportKind::Ipv6, TransportKind::WebRtc, TransportKind::Nearlink]
        .into_iter().find(|k| k.label() == ticket.transport)?;
    if crate::nearlink_transport::mode() == crate::nearlink_transport::Mode::Only && kind != TransportKind::Nearlink { return None; }
    let enabled = match kind {
        TransportKind::Tcp => crate::client::tcp_punch_allowed(),
        TransportKind::Udp => crate::get_udp_punch_enabled() && !crate::is_udp_disabled(),
        TransportKind::Ipv6 => crate::get_ipv6_punch_enabled() && !crate::is_udp_disabled(),
        TransportKind::WebRtc => crate::get_webrtc_enabled(),
        TransportKind::Nearlink => crate::nearlink_transport::mode() != crate::nearlink_transport::Mode::Off,
        _ => false,
    };
    if !enabled { return None; }
    let id_owned = id.to_owned();
    let pin = tokio::task::spawn_blocking(move || {
        let cfg = ssh_trust::paired_config(&id_owned).ok()?;
        ssh_trust::saved_pin(&cfg)
    }).await.ok()??;
    let connected = tokio::time::timeout(Duration::from_secs(3), async {
        let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, ticket.port)).await?;
        socket.set_nodelay(true)?;
        socket.write_all(&hex::decode(&ticket.token)?).await?;
        let addr = socket.local_addr()?;
        pinned_inner(Stream::from(socket, addr), id, &pin).await
    }).await.ok()?.ok()?;
    hbb_common::log::info!("Reused standby for {id} ({})", kind.label());
    Some((connected, pin, kind))
}

fn publish(id: &str, port: u16, token: &[u8], kind: &str) -> ResultType<()> {
    let t = Ticket { port, token: hex::encode(token), transport: kind.into(), updated: now() };
    neardesk_update::atomic_write(&file(id), &serde_json::to_vec(&t)?).map_err(|e| anyhow!("{e}"))
}

async fn park(id: &str, pin: &[u8], cancel: &mut watch::Receiver<bool>, permit: tokio::sync::OwnedSemaphorePermit) -> ResultType<()> {
    let (mut outer, kcp, health, kind) = tokio::select! {
        dial = crate::port_forward::agent_native::standby_dial(id, pin) => dial?,
        _ = cancel.changed() => bail!("contact removed"),
    };
    outer.set_send_timeout(5000);
    expect(&mut outer, READY, Duration::from_secs(3)).await?;
    drop(permit);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    let mut token = [0u8; 32];
    hbb_common::sodiumoxide::randombytes::randombytes_into(&mut token);
    let ticket = TicketGuard(id.into());
    publish(id, port, &token, kind.label())?;
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
    loop {
        tokio::select! {
            _ = cancel.changed() => bail!("contact removed"),
            _ = tick.tick() => {
                outer.send_raw(PING.to_vec()).await?;
                expect(&mut outer, PONG, Duration::from_secs(5)).await?;
                publish(id, port, &token, kind.label())?;
            },
            remote = outer.next() => { let _ = remote; bail!("standby peer closed"); }
            result = listener.accept() => {
                let (mut local, _) = result?;
                let mut supplied = [0u8;32];
                if !matches!(tokio::time::timeout(Duration::from_millis(350), local.read_exact(&mut supplied)).await, Ok(Ok(_))) ||
                    !hbb_common::sodiumoxide::utils::memcmp(&token, &supplied) { continue; }
                local.set_nodelay(true)?;
                outer.send_raw(OPEN.to_vec()).await?;
                drop(ticket);
                tokio::spawn(async move {
                    let _owners = (kcp, health);
                    bridge(local, outer).await;
                });
                return Ok(());
            }
        }
    }
}

async fn worker(id: String, pin: Vec<u8>, mut cancel: watch::Receiver<bool>, permits: Arc<tokio::sync::Semaphore>) {
    let mut delay = 3;
    loop {
        let permit = tokio::select! {
            p = permits.clone().acquire_owned() => match p { Ok(p) => p, Err(_) => return },
            _ = cancel.changed() => return,
        };
        let result = park(&id, &pin, &mut cancel, permit).await;
        if let Err(error) = &result {
            hbb_common::log::warn!("standby park for {id} ended: {error}");
        }
        if result.is_ok() { delay = 1; }
        if *cancel.borrow() { return; }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(delay)) => (),
            _ = cancel.changed() => return,
        }
        // A failed park that merely took long used to reset the delay too, so a peer that
        // timed out for 25 s was retried almost immediately. Reset only on success.
        // Offline peers and peers without standby support will not change on a seconds
        // scale, and every retry costs rendezvous connections plus dial sockets; those
        // states back off far harder than a transient stall.
        let terminal = result.as_ref().err().map(|error| error.to_string()).is_some_and(|error| {
            error.contains("offline") || error.contains("does not offer standby")
        });
        if terminal {
            delay = 300;
        } else {
            // The parked transport is the interactive fast path, so a transient peer stall
            // must cost seconds rather than the three minutes the old 180 s cap allowed.
            delay = (delay * 2).min(30);
        }
    }
}

fn selected() -> BTreeMap<String, Vec<u8>> {
    if stopped() || Config::is_proxy() || hbb_common::config::is_incoming_only() { return BTreeMap::new(); }
    let Ok(paired) = ssh_trust::contacts(false) else { return BTreeMap::new() };
    let favorites = LocalConfig::get_fav();
    let recent: BTreeMap<_,_> = PeerConfig::peers(None).into_iter().map(|(id,t,_)|(id,t)).collect();
    prioritize(paired, &favorites, &recent)
}

fn prioritize(
    paired: BTreeMap<String, ssh_trust::SshContact>, favorites: &[String], recent: &BTreeMap<String, SystemTime>,
) -> BTreeMap<String, Vec<u8>> {
    let mut peers: Vec<_> = paired.into_iter().filter(|(_, contact)| contact.windows).collect();
    peers.sort_by_key(|(id,_)| (favorites.iter().position(|p| p == id).unwrap_or(usize::MAX),
        std::cmp::Reverse(recent.get(id).copied()), id.clone()));
    peers.into_iter().filter_map(|(id,c)| Some((id,hex::decode(c.key).ok()?))).take(LIMIT).collect()
}

async fn manage() {
    let mut workers = BTreeMap::<String,(Vec<u8>,watch::Sender<bool>)>::new();
    let permits = Arc::new(tokio::sync::Semaphore::new(1));
    loop {
        let desired = tokio::task::spawn_blocking(selected).await.unwrap_or_default();
        workers.retain(|id,(key,cancel)| {
            if desired.get(id) == Some(key) { return true; }
            cancel.send_replace(true);
            false
        });
        for (id,key) in desired {
            if !workers.contains_key(&id) {
                let (cancel,rx) = watch::channel(false);
                tokio::spawn(worker(id.clone(),key.clone(),rx,permits.clone()));
                workers.insert(id,(key,cancel));
            }
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

pub(crate) fn start() {
    if crate::get_app_name() != "NearDesk" || !crate::platform::is_installed() { return; }
    let result = std::thread::Builder::new().name("neardesk-standby".into()).spawn(|| {
        let dir = dir();
        if fs::create_dir_all(&dir).is_err() { return; }
        if crate::platform::windows::set_path_permission_for_ssh_dir(&dir).is_err() { return; }
        loop {
            if let Ok(_owner) = neardesk_update::Lease::acquire(&dir.join("owner.lock")) {
                if let Ok(runtime) = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
                    runtime.block_on(manage());
                }
            }
            std::thread::sleep(Duration::from_secs(30));
        }
    });
    if let Err(error) = result { hbb_common::log::warn!("standby: {error}"); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standby_slots_go_to_supported_favorites_then_recent_computers() {
        let paired = ["tablet", "older", "fourth", "first", "second", "third"].into_iter()
            .map(|id| (id.to_string(), ssh_trust::SshContact {
                windows: id != "tablet", key: hex::encode([1u8; 32]), ..Default::default()
            })).collect();
        let favorites = ["tablet".into(), "fourth".into()];
        let recent = ["older", "third", "second", "first"].into_iter().enumerate()
            .map(|(i, id)| (id.to_string(), SystemTime::UNIX_EPOCH + Duration::from_secs(i as u64))).collect();
        let selected = prioritize(paired, &favorites, &recent);
        assert_eq!(selected.keys().map(String::as_str).collect::<Vec<_>>(),
            ["first", "fourth", "second", "third"]);
    }

    #[test]
    fn standby_proof_binds_both_session_keys_and_host_challenge() {
        let (pk, sk) = sign::gen_keypair();
        let request = [DOMAIN, b"challenge", b"public", b"sealed", b"peer-01"].concat();
        let sig = sign::sign_detached(&request, &sk);
        let proof = [sig.as_ref(), b"peer-01"].concat();
        assert_eq!(verified(b"challenge", b"public", b"sealed", &proof, &pk.0).as_deref(), Some("peer-01"));
        assert!(verified(b"different", b"public", b"sealed", &proof, &pk.0).is_none());
        assert!(verified(b"challenge", b"other", b"sealed", &proof, &pk.0).is_none());
        assert!(verified(b"challenge", b"public", b"other", &proof, &pk.0).is_none());
        assert!(verified(b"challenge", b"public", b"sealed", b"short", &pk.0).is_none());
    }

    #[tokio::test]
    async fn parked_encrypted_stream_carries_heartbeats_then_session_bytes() {
        async fn pair() -> (TcpStream, TcpStream) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
            (client, listener.accept().await.unwrap().0)
        }
        let (mut app, local) = pair().await;
        let (a, b) = pair().await;
        let a_addr = a.local_addr().unwrap();
        let b_addr = b.local_addr().unwrap();
        let mut peer = Stream::from(b, b_addr);
        let mut outer = Stream::from(a, a_addr);
        let key = hbb_common::sodiumoxide::crypto::secretbox::gen_key();
        peer.set_key(key.clone());
        outer.set_key(key);
        let pump = tokio::spawn(async move {
            wait_for_activation(&mut outer, || true).await.unwrap();
            bridge(local, outer).await;
        });
        expect(&mut peer, READY, HEARTBEAT).await.unwrap();
        peer.send_raw(PING.to_vec()).await.unwrap();
        expect(&mut peer, PONG, HEARTBEAT).await.unwrap();
        peer.send_raw(OPEN.to_vec()).await.unwrap();
        let bytes = vec![71u8; 90000];
        app.write_all(&bytes).await.unwrap();
        let mut got = Vec::new();
        while got.len() < bytes.len() { got.extend_from_slice(&peer.next().await.unwrap().unwrap()); }
        assert_eq!(got, bytes);
        peer.send_raw(b"reply".to_vec()).await.unwrap();
        let mut reply = [0;5]; app.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply,b"reply");
        drop(app);
        tokio::time::timeout(Duration::from_secs(2), pump).await.unwrap().unwrap();
    }
}
