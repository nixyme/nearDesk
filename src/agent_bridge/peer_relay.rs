//! nearDesk fork: a paired computer may introduce two devices and carry one
//! encrypted desktop/file session. Neither hop can fall back to another helper.
use super::{ssh, ssh_trust, standby};
use base::{
    config::keys,
    message_proto::{message, misc, Hash, Message},
};
use hbb_common::{
    anyhow::{anyhow, bail},
    config::{self, Config},
    sha2::{Digest, Sha256},
    sodiumoxide::crypto::secretbox,
    tokio,
    tokio::{
        sync::{Semaphore, SemaphorePermit},
        time::timeout,
    },
    ResultType, Stream,
};
use std::{future::Future, time::Duration};
mod channel;
mod dial;
mod direct;
mod introduction;
#[cfg(test)]
mod tests;
pub(crate) use dial::{observe_key, with_fallback};
use direct::Path;

pub(super) const REQUEST: u32 = 1;
pub(super) const DELIVER: u32 = 2;
const READY: &[u8] = b"NearDesk device relay ready 1";
const SETUP: Duration = Duration::from_secs(12);
const CHUNK: usize = 32 * 1024;
static SLOTS: Semaphore = Semaphore::const_new(2);
tokio::task_local! { static HOP: u32; }
tokio::task_local! { pub(crate) static ORIGIN: Member; }
pub(crate) fn role() -> u32 {
    HOP.try_with(|v| *v).unwrap_or_default()
}

pub(crate) fn paired(id: &str, key: &str) -> bool {
    hex::decode(key).is_ok_and(|key| ssh_trust::service_trusts(id, &key))
}

pub(crate) fn allows_message(msg: &Message, hash: &Hash) -> bool {
    ORIGIN
        .try_with(|source| match &msg.union {
            Some(message::Union::LoginRequest(lr)) => {
                lr.username == Config::get_id()
                    && crate::contact_access::relay_login(lr, hash, &source.id, &source.key)
            }
            Some(message::Union::SwitchSidesResponse(_)) => false,
            Some(message::Union::Misc(m)) => {
                !matches!(m.union, Some(misc::Union::SwitchSidesRequest(_)))
            }
            _ => true,
        })
        .unwrap_or(true)
}

#[derive(Clone)]
pub(crate) struct Member {
    id: String,
    key: Vec<u8>,
}
impl Member {
    fn permitted(&self) -> bool {
        crate::contact_access::relay_member(&self.id, &self.key)
            && ssh_trust::service_trusts(&self.id, &self.key)
            && allowed_id(&self.id)
    }
}

fn valid(id: &str) -> bool {
    // A contact ID cannot contain the dots, colons or @ used by address forms.
    ssh::valid_id(id)
}
fn allowed_id(id: &str) -> bool {
    let rules: Vec<_> = Config::get_option(keys::OPTION_ID_WHITELIST)
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect();
    crate::server::id_whitelist_allows(&rules, id)
}
fn enabled() -> bool {
    !Config::is_proxy()
        && !config::option2bool("stop-service", &Config::get_option("stop-service"))
        && crate::nearlink_transport::mode() != crate::nearlink_transport::Mode::Only
}
fn receiving() -> bool {
    // An observed IP on a relayed connection belongs to the helper, never to the controller.
    let whitelist = Config::get_option("whitelist");
    enabled()
        && !config::is_outgoing_only()
        && (whitelist.is_empty() || whitelist.split(',').any(|ip| ip == "0.0.0.0"))
}
fn forwarding() -> bool {
    receiving()
        && !config::is_incoming_only()
        && crate::server::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_TUNNEL)
        && (Config::get_option("allow-only-conn-window-open") != "Y"
            || crate::check_process("", !crate::platform::is_root()))
}

struct Leg {
    stream: Stream,
    owner: (
        Option<crate::kcp_stream::KcpStream>,
        Option<tokio::sync::mpsc::UnboundedSender<()>>,
    ),
}
impl Leg {
    fn incoming(stream: Stream) -> Self {
        Self {
            stream,
            owner: (None, None),
        }
    }
    async fn dial(peer: &Member, role: u32) -> ResultType<Self> {
        if !enabled() || !valid(&peer.id) || config::is_incoming_only() {
            bail!("device route unavailable");
        }
        let parked = async {
            let mut stream = standby::open_relay(&peer.id, &peer.key, role).await?;
            prepare(&mut stream, true)?;
            if read(&mut stream, READY.len()).await? != READY {
                bail!("parked helper refused");
            }
            Ok::<_, hbb_common::anyhow::Error>(Self::incoming(stream))
        };
        if let Ok(Ok(leg)) = timeout(Duration::from_millis(650), parked).await {
            return Ok(leg);
        }
        // A cold dial owns the whole direct transport race. Keep it out of
        // the stack of the parked path and of the receiving server task.
        let connect = Box::pin(crate::port_forward::agent_native::standby_dial(
            &peer.id, &peer.key,
        ));
        let (mut stream, kcp, health, _) = HOP
            .scope(role, standby::recover(&peer.key, connect))
            .await?;
        prepare(&mut stream, true)?;
        if read(&mut stream, READY.len()).await? != READY {
            bail!("device route refused");
        }
        Ok(Self {
            stream,
            owner: (kcp, health),
        })
    }
}

fn prepare(stream: &mut Stream, caller: bool) -> ResultType<()> {
    stream.set_send_timeout(5000);
    match stream {
        Stream::Tcp(tcp) => {
            tcp.codec_mut()
                .set_max_packet_length(CHUNK + secretbox::MACBYTES);
            // The legacy handshake transports a single fresh secret. Separate
            // directions before the first application frame on a new hop.
            let key = &tcp
                .2
                .as_ref()
                .ok_or_else(|| anyhow!("unsecured device hop"))?
                .0;
            let derive = |direction: u8| {
                secretbox::Key(
                    Sha256::new()
                        .chain_update(b"NearDesk device hop v1\0")
                        .chain_update([direction])
                        .chain_update(key.as_ref())
                        .finalize()
                        .into(),
                )
            };
            tcp.set_session_keys(derive(u8::from(!caller)), derive(u8::from(caller)));
        }
        Stream::Nearlink(link) => {
            if !caller {
                link.watch_forwarded_peer();
            }
        }
        _ => bail!("unsupported device hop"),
    }
    Ok(())
}
async fn read(stream: &mut Stream, max: usize) -> ResultType<Vec<u8>> {
    let data = stream
        .next()
        .await
        .ok_or_else(|| anyhow!("device route closed"))??;
    if data.is_empty() || data.len() > max {
        bail!("invalid device route frame size");
    }
    Ok(data.to_vec())
}

pub(crate) enum Route {
    Forward(Box<Forward>),
    Incoming(Path, Member),
}
pub(crate) struct Forward {
    _slot: SemaphorePermit<'static>,
    left: Stream,
    right: Leg,
    source: Member,
    target: Member,
}

pub(crate) async fn accept(
    stream: Stream,
    id: String,
    key: Vec<u8>,
    role: u32,
) -> ResultType<Route> {
    timeout(SETUP, setup(stream, Member { id, key }, role)).await?
}

async fn setup(mut stream: Stream, peer: Member, role: u32) -> ResultType<Route> {
    if !stream.is_secured()
        || !valid(&peer.id)
        || !receiving()
        || !allowed_id(&peer.id)
        || !ssh_trust::service_trusts(&peer.id, &peer.key)
    {
        bail!("device route refused");
    }
    let slot = match role {
        REQUEST if forwarding() && peer.permitted() => Some(SLOTS.try_acquire()?),
        DELIVER => None,
        _ => bail!("device forwarding disabled"),
    };
    prepare(&mut stream, false)?;
    // Never send the destination ID to a helper which did not opt in for us.
    stream.send_raw(READY.to_vec()).await?;
    let request = read(&mut stream, 128).await?;
    let other = if role == REQUEST {
        crate::contact_access::relay_target(&request)
            .ok_or_else(|| anyhow!("unknown device route"))?
    } else {
        String::from_utf8(request)?
    };
    let local = Config::get_id();
    if !valid(&other)
        || other == peer.id
        || other == local
        || peer.id == local
        || !allowed_id(&other)
    {
        bail!("invalid device route");
    }
    let (key, paired) = if slot.is_some() {
        (
            ssh_trust::service_peer_key(&other).ok_or_else(|| anyhow!("unpaired endpoint"))?,
            true,
        )
    } else {
        introduction::origin_key(&other).await?
    };
    let local_key = Config::get_key_pair().1;
    if key == peer.key || key == local_key || peer.key == local_key {
        bail!("duplicate endpoint");
    }
    let other = Member { id: other, key };
    if let Some(slot) = slot {
        if !other.permitted() {
            bail!("device route refused");
        }
        // Only the enrolled destination can be dialled. Do not keep dialing if
        // the caller's own direct attempt has already won and closed this leg.
        let mut right = tokio::select! {
            dial = Box::pin(Leg::dial(&other, DELIVER)) => dial?,
            _ = stream.next() => bail!("device request cancelled"),
        };
        if !forwarding() || !peer.permitted() || !other.permitted() {
            bail!("device route withdrawn");
        }
        right.stream.send_raw(peer.id.as_bytes().to_vec()).await?;
        stream.send_raw(READY.to_vec()).await?;
        Ok(Route::Forward(Box::new(Forward {
            _slot: slot,
            left: stream,
            right,
            source: peer,
            target: other,
        })))
    } else {
        let target = channel::Identity::local()?;
        let inner = channel::receive(Leg::incoming(stream), &other, &peer.id, &target).await?;
        let inner = direct::select(inner, false, paired).await?;
        if !receiving()
            || (paired && !ssh_trust::service_trusts(&other.id, &other.key))
            || !ssh_trust::service_trusts(&peer.id, &peer.key)
        {
            bail!("device pairing withdrawn");
        }
        Ok(Route::Incoming(inner, other))
    }
}

impl Forward {
    pub(crate) async fn run(mut self: Box<Self>) -> ResultType<()> {
        let source = &self.source;
        let target = &self.target;
        transfer(
            &mut self.left,
            &mut self.right.stream,
            || forwarding() && source.permitted() && target.permitted(),
            Duration::from_secs(2),
        )
        .await
    }
}

async fn transfer(
    left: &mut Stream,
    right: &mut Stream,
    allowed: impl Fn() -> bool,
    interval: Duration,
) -> ResultType<()> {
    let mut check = tokio::time::interval(interval);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let progress = |leg: &Stream| match leg {
        Stream::Nearlink(link) => Some(link.ack_progress()),
        _ => None,
    };
    let (left_ack, right_ack) = (progress(left), progress(right));
    async fn writable(
        ack: &Option<std::sync::Arc<tokio::sync::Notify>>,
        since: Option<tokio::time::Instant>,
    ) {
        if let (Some(ack), Some(since)) = (ack, since) {
            let _ = tokio::time::timeout_at(since + Duration::from_secs(30), ack.notified()).await;
        }
    }
    let pump = async {
        let mut blocked = [None, None];
        let mut last_frame = tokio::time::Instant::now();
        loop {
            let to_left = left.queued_bytes() < 128 * 1024;
            let to_right = right.queued_bytes() < 128 * 1024;
            for (since, writable) in blocked.iter_mut().zip([to_left, to_right]) {
                if writable {
                    *since = None;
                } else if since
                    .get_or_insert_with(tokio::time::Instant::now)
                    .elapsed()
                    >= Duration::from_secs(30)
                {
                    bail!("device relay stopped acknowledging data");
                }
            }
            tokio::select! {
                frame = read(left, CHUNK), if to_right => right.send_raw(frame?).await?,
                frame = read(right, CHUNK), if to_left => left.send_raw(frame?).await?,
                _ = tokio::time::sleep_until(last_frame + Duration::from_secs(90)) => bail!("idle device route"),
                _ = writable(&left_ack, blocked[0]), if !to_left => continue,
                _ = writable(&right_ack, blocked[1]), if !to_right => continue,
            }
            last_frame = tokio::time::Instant::now();
        }
    };
    tokio::pin!(pump);
    loop {
        tokio::select! {
            biased;
            _ = check.tick() => if !allowed() { bail!("device forwarding withdrawn"); },
            result = &mut pump => return result,
        }
    }
}
