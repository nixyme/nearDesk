//! Manual connection policy. The race lives outside Client::start so background
//! work, including either authenticated leg, can never request another hop.
use super::*;
use hbb_common::{
    config::{LocalConfig, PeerConfig},
    futures::{stream, StreamExt},
    tokio::sync::watch,
};

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Evidence {
    #[default]
    Pending,
    Verified([u8; 32]),
    Rejected,
}
tokio::task_local! { static ATTEMPT: (String, watch::Sender<Evidence>); }

// Each rendezvous response is verified independently of the helper. A changed
// key or a malformed signed response invalidates every route for this attempt.
pub(crate) fn observe_key(id: &str, signed: &[u8], root: &str) {
    let _ = ATTEMPT.try_with(|(target, evidence)| {
        if target != id {
            return;
        }
        let verified = crate::nearlink_transport::mapped_udp::peer_key(id, signed, root);
        evidence.send_modify(|state| {
            *state = match verified {
                Some(key) if *state == Evidence::Pending || *state == Evidence::Verified(key) => {
                    Evidence::Verified(key)
                }
                _ => Evidence::Rejected,
            };
        });
    });
}

struct Candidates {
    helpers: Vec<Member>,
    pin: Option<[u8; 32]>,
    paired: bool,
}

fn candidates(target: &str) -> Option<Candidates> {
    let me = Config::get_id();
    let mut contacts = ssh_trust::contacts(false).ok()?;
    contacts.remove(&me);
    let paired = contacts.remove(target);
    let profile = PeerConfig::load(target);
    let previous = profile.options.get(crate::contact_access::IDENTITY);
    if profile.options.contains_key(ssh_trust::PIN) && ssh_trust::saved_pin(&profile).is_none() {
        return None;
    }
    let pin = match previous.or_else(|| paired.as_ref().map(|c| &c.key)) {
        None => None,
        Some(hex) => Some(<[u8; 32]>::try_from(hex::decode(hex).ok()?).ok()?),
    };
    let ready = standby::ready_contacts();
    let fav = LocalConfig::get_fav();
    let mut helpers: Vec<_> = contacts
        .into_iter()
        .filter(|(id, c)| c.windows && valid(id))
        .filter_map(|(id, c)| {
            Some(Member {
                id,
                key: hex::decode(c.key).ok()?,
            })
        })
        .filter(|peer| peer.key.len() == 32 && pin.is_none_or(|k| peer.key != k))
        .collect();
    helpers.sort_by_cached_key(|p| {
        (
            !(ready.contains_key(&p.id) && standby::offers_relay(&p.id, &p.key)),
            !ready.contains_key(&p.id),
            fav.iter().position(|v| v == &p.id).unwrap_or(usize::MAX),
        )
    });
    helpers.truncate(4);
    Some(Candidates {
        helpers,
        pin,
        paired: paired.is_some(),
    })
}

pub(super) async fn via(helper: Member, target: Member, paired: bool) -> ResultType<Path> {
    let mut left = Leg::dial(&helper, REQUEST).await?;
    // A fresh hint prevents leaking an ID to contacts that don't know this device.
    let mut salt = [0u8; 32];
    hbb_common::sodiumoxide::randombytes::randombytes_into(&mut salt);
    let tag = crate::contact_access::relay_tag(&salt, &target.id, &target.key);
    left.stream.send_raw([salt, tag].concat()).await?;
    if read(&mut left.stream, READY.len()).await? != READY {
        bail!("device relay not established");
    }
    let session =
        channel::initiate(left, &channel::Identity::local()?, &helper.id, &target).await?;
    direct::select(session, true, paired).await
}

async fn endpoint_key(
    evidence: &mut watch::Receiver<Evidence>,
    pin: Option<[u8; 32]>,
) -> Option<[u8; 32]> {
    loop {
        let current = *evidence.borrow_and_update();
        match current {
            Evidence::Rejected => return None,
            Evidence::Verified(key) => return pin.is_none_or(|p| p == key).then_some(key),
            Evidence::Pending if pin.is_some() => return pin,
            Evidence::Pending => evidence.changed().await.ok()?,
        }
    }
}

async fn connect(id: &str, mut evidence: watch::Receiver<Evidence>) -> Option<(Path, Vec<u8>)> {
    let name = id.to_owned();
    let Candidates {
        helpers,
        pin,
        paired,
    } = tokio::task::spawn_blocking(move || candidates(&name))
        .await
        .ok()??;
    if helpers.is_empty() {
        return None;
    }
    let key = endpoint_key(&mut evidence, pin).await?;
    let target = Member {
        id: id.into(),
        key: key.to_vec(),
    };
    let mut attempts = stream::iter(helpers.into_iter().filter(|h| h.key != key))
        .map(|helper| timeout(SETUP / 2, via(helper, target.clone(), paired)))
        .buffer_unordered(2);
    while let Some(result) = attempts.next().await {
        if let Ok(Ok(session)) = result {
            if endpoint_key(&mut evidence, Some(key)).await.is_none() || !enabled() {
                return None;
            }
            return Some((session, key.to_vec()));
        }
    }
    None
}

fn unavailable(error: &hbb_common::anyhow::Error) -> bool {
    let message = error.to_string();
    let label = crate::connection_policy::DIRECT_UNAVAILABLE;
    let reason = message
        .strip_prefix(label)
        .and_then(|s| s.strip_prefix(": "))
        .unwrap_or(&message);
    let lower = reason.to_ascii_lowercase();
    if [
        "identity",
        "permission",
        "mismatch",
        "denied",
        "signature",
        "authentication",
        "rejected",
    ]
    .iter()
    .any(|s| lower.contains(s))
    {
        return false;
    }
    message == label
        || reason.starts_with("Failed to connect to ")
        || reason.starts_with("UDP punch is timed out")
        || matches!(
            reason,
            "deadline has elapsed" | "timeout" | "WebRTC wait_connected timeout"
        )
        || ssh::dial_unavailable(&message)
        || error.downcast_ref::<std::io::Error>().is_some_and(|e| {
            matches!(
                e.kind(),
                std::io::ErrorKind::TimedOut
                    | std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::NetworkUnreachable
            )
        })
}

// Give a normal direct dial a head start. Only check for a previously offered
// standby route when the first 350 ms passed without a winner. No IPC or peer
// contact is needed to read the hint. A stale hint cannot authorize a session.
async fn start_after(grace: Duration, warm: impl Future<Output = bool>) {
    const HEAD_START: Duration = Duration::from_millis(350);
    let deadline = tokio::time::Instant::now() + grace;
    tokio::time::sleep(grace.min(HEAD_START)).await;
    if grace > HEAD_START && !timeout(grace - HEAD_START, warm).await.unwrap_or(false) {
        tokio::time::sleep_until(deadline).await;
    }
}

pub(super) async fn race<T>(
    direct: impl Future<Output = ResultType<T>>,
    fallback: impl Future<Output = Option<T>>,
    start: impl Future<Output = ()>,
) -> ResultType<T> {
    tokio::pin!(direct);
    let mut failure = None;
    tokio::select! {
        biased;
        result = &mut direct => match result {
            Err(e) if unavailable(&e) => failure = Some(e),
            other => return other,
        },
        _ = start => (),
    }
    let fallback = async { timeout(SETUP, fallback).await.ok().flatten() };
    tokio::pin!(fallback);
    if let Some(error) = failure {
        return fallback.await.ok_or(error);
    }
    tokio::select! {
        biased;
        result = &mut direct => match result {
            Err(e) if unavailable(&e) => fallback.await.ok_or(e),
            other => other,
        },
        result = &mut fallback => match result {
            Some(session) => Ok(session),
            None => direct.await,
        }
    }
}

pub(crate) async fn with_fallback<T>(
    id: &str,
    grace: Duration,
    direct: impl Future<Output = ResultType<T>>,
    make: impl FnOnce(Path, Vec<u8>) -> T,
) -> ResultType<T> {
    if !valid(id)
        || !enabled()
        || config::is_incoming_only()
        || id == Config::get_id()
        || role() != 0
        || standby::PARKING.try_with(|_| ()).is_ok()
        || standby::BACKGROUND.try_with(|_| ()).is_ok()
        || standby::CERTIFICATE_ONLY.try_with(|_| ()).is_ok()
    {
        return direct.await;
    }
    let (tx, evidence) = watch::channel(Evidence::Pending);
    // Drop the sender when dialing finishes, even if the completed future is still pinned.
    let direct = async move { ATTEMPT.scope((id.to_owned(), tx), direct).await };
    race(
        direct,
        async {
            let (path, key) = connect(id, evidence).await?;
            crate::contact_access::remember_verified_peer(id, &key);
            Some(make(path, key))
        },
        start_after(grace, async {
            let target = id.to_owned();
            tokio::task::spawn_blocking(move || standby::has_helper(&target))
                .await
                .unwrap_or(false)
        }),
    )
    .await
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn only_a_parked_offer_shortens_the_direct_head_start() {
    let normal = Duration::from_millis(2500);
    for (grace, warm, expected) in [
        (normal, false, normal),
        (normal, true, Duration::from_millis(350)),
        (Duration::from_millis(75), true, Duration::from_millis(75)),
    ] {
        let now = tokio::time::Instant::now();
        start_after(grace, async { warm }).await;
        assert_eq!(now.elapsed(), expected);
    }
}

#[cfg(test)]
#[tokio::test]
async fn late_signaling_only_accepts_consistent_evidence() {
    let (tx, mut rx) = watch::channel(Evidence::Pending);
    let (received, ()) = tokio::join!(endpoint_key(&mut rx, None), async {
        tokio::task::yield_now().await;
        tx.send(Evidence::Verified([3; 32])).unwrap();
    });
    assert_eq!(received, Some([3; 32]));
    assert_eq!(endpoint_key(&mut rx, Some([4; 32])).await, None);
    tx.send(Evidence::Rejected).unwrap();
    assert_eq!(endpoint_key(&mut rx, Some([3; 32])).await, None);
    let (tx, mut rx) = watch::channel(Evidence::Pending);
    drop(tx);
    assert_eq!(endpoint_key(&mut rx, None).await, None);
}
