use super::TransportKind;
use hbb_common::{
    anyhow::anyhow,
    futures::{future::BoxFuture, stream::FuturesUnordered, StreamExt},
    tokio::{
        self,
        time::{self, Duration, Instant},
    },
    ResultType, Stream,
};

use std::sync::atomic::{AtomicBool, Ordering};

const DIRECT_IPV6_GRACE: Duration = Duration::from_millis(100);
// A background dial has no click waiting on it. The peer accepts a single
// standby reservation, so give the multi-path request a bounded lead *before*
// the TCP-only request can complete its own authenticated reservation.
#[cfg(any(windows, test))]
const STANDBY_HEAD_START: Duration = Duration::from_millis(200);
const VERIFY_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Priority {
    Relay,
    Direct,
    Ipv6,
}

impl Priority {
    pub(super) fn for_stream(stream: &Stream, kind: TransportKind, direct: bool) -> Self {
        let nearlink_ipv6 = matches!(stream, Stream::Nearlink(link) if link.metrics().is_ipv6);
        Self::for_path(kind, direct, nearlink_ipv6)
    }

    fn for_path(kind: TransportKind, direct: bool, nearlink_ipv6: bool) -> Self {
        if !direct {
            Self::Relay
        } else if kind == TransportKind::Ipv6 || (kind == TransportKind::Nearlink && nearlink_ipv6) {
            Self::Ipv6
        } else {
            Self::Direct
        }
    }
}

// The first attempt has the routed IPv6 peer candidate. Give it a short head start
// once another direct transport is ready, or the full handshake budget if it is alone.
pub(super) async fn race<'a, T: 'a>(
    attempts: Vec<BoxFuture<'a, ResultType<T>>>,
    relay_wait_ms: u64,
    transport: impl Fn(&T) -> Priority,
) -> ResultType<T> {
    race_inner(attempts, relay_wait_ms, transport, None).await
}

pub(super) async fn race_session<'a, T: Send + 'a>(
    attempts: Vec<BoxFuture<'a, ResultType<T>>>,
    relay_wait_ms: u64,
    peer_ipv6_candidate: &AtomicBool,
    transport: impl Fn(&T) -> Priority,
) -> ResultType<T> {
    #[cfg(windows)]
    let attempts = if crate::agent_bridge::standby::PARKING.try_with(|_| ()).is_ok()
        && crate::nearlink_transport::mode() != crate::nearlink_transport::Mode::Off
    {
        start_standby_primary(attempts).await
    } else { attempts };
    race_inner(attempts, relay_wait_ms, transport, Some(peer_ipv6_candidate)).await
}

#[cfg(any(windows, test))]
async fn start_standby_primary<'a, T: Send + 'a>(
    mut attempts: Vec<BoxFuture<'a, ResultType<T>>>,
) -> Vec<BoxFuture<'a, ResultType<T>>> {
    if attempts.len() > 1 {
        // A timeout drops only the borrow. The original dial continues in
        // the race. On early failure, start the other branch immediately.
        if let Ok(result) = time::timeout(STANDBY_HEAD_START, attempts[0].as_mut()).await {
            attempts[0] = Box::pin(std::future::ready(result));
        }
    }
    attempts
}

async fn race_inner<'a, T: 'a>(
    attempts: Vec<BoxFuture<'a, ResultType<T>>>,
    relay_wait_ms: u64,
    transport: impl Fn(&T) -> Priority,
    negotiating: Option<&AtomicBool>,
) -> ResultType<T> {
    let mut pending = attempts
        .into_iter()
        .enumerate()
        .map(|(index, attempt)| async move {
            let preferred = index == 0;
            // The outer request also owns DNS, rendezvous, candidate discovery and
            // identity verification. Its fallback grace starts when an alternative
            // is actually ready; the inner peer handshake owns the two-second limit.
            let result = if preferred && negotiating.is_none() {
                time::timeout(VERIFY_TIMEOUT, attempt)
                    .await
                    .unwrap_or_else(|_| Err(anyhow!("IPv6 connection verification timed out")))
            } else {
                attempt.await
            };
            (preferred, result)
        })
        .collect::<FuturesUnordered<_>>();
    let mut preferred_pending = true;
    let mut held: Option<(T, Priority)> = None;
    let mut relay_deadline: Option<Instant> = None;
    let mut preferred_deadline: Option<Instant> = None;
    let mut last_error = anyhow!("No connection candidates");
    loop {
        if pending.is_empty() {
            return held.map(|(result, _)| result).ok_or(last_error);
        }
        if !preferred_pending {
            if held
                .as_ref()
                .is_some_and(|(_, rank)| *rank == Priority::Direct)
            {
                if let Some((result, _)) = held.take() {
                    return Ok(result);
                }
            }
        }
        tokio::select! {
            biased;
            result = pending.next() => {
                let Some((preferred, result)) = result else { continue; };
                if preferred { preferred_pending = false; }
                match result {
                    Ok(result) => {
                        let priority = transport(&result);
                        if priority == Priority::Ipv6 { return Ok(result); }
                        if preferred_pending && priority == Priority::Direct {
                            // An outer TCP session is already authenticated. Only a peer IPv6
                            // endpoint learned in this dial can justify delaying its handoff.
                            if negotiating.is_some_and(|peer| !peer.load(Ordering::Relaxed)) {
                                return Ok(result);
                            }
                            let until = Instant::now() + DIRECT_IPV6_GRACE;
                            preferred_deadline = Some(preferred_deadline.map_or(until, |old| old.min(until)));
                        } else if negotiating.is_some() && !preferred && preferred_deadline.is_none() {
                            preferred_deadline = Some(Instant::now() + VERIFY_TIMEOUT.max(Duration::from_millis(relay_wait_ms)));
                        }
                        if held.as_ref().is_none_or(|(_, rank)| priority > *rank) {
                            held = Some((result, priority));
                            if priority == Priority::Relay && relay_deadline.is_none() {
                                relay_deadline = Some(Instant::now() + Duration::from_millis(relay_wait_ms));
                            }
                        }
                    }
                    Err(error) => last_error = error,
                }
            }
            _ = async {
                match preferred_deadline {
                    Some(until) => time::sleep_until(until).await,
                    None => std::future::pending().await,
                }
            }, if preferred_pending && preferred_deadline.is_some() => {
                if let Some((result, _)) = held.take() { return Ok(result); }
            }
            _ = async {
                match relay_deadline {
                    Some(until) => time::sleep_until(until).await,
                    None => std::future::pending().await,
                }
            }, if !preferred_pending => {
                if let Some((result, _)) = held.take() { return Ok(result); }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::futures::FutureExt;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    type Result = (TransportKind, bool);
    fn priority(&(kind, direct): &Result) -> Priority {
        Priority::for_path(kind, direct, false)
    }
    fn ok(ms: u64, kind: TransportKind, direct: bool) -> BoxFuture<'static, ResultType<Result>> {
        async move {
            time::sleep(Duration::from_millis(ms)).await;
            Ok((kind, direct))
        }
        .boxed()
    }
    fn fail(ms: u64) -> BoxFuture<'static, ResultType<Result>> {
        async move {
            time::sleep(Duration::from_millis(ms)).await;
            Err(anyhow!("unreachable"))
        }
        .boxed()
    }
    async fn choose(attempts: Vec<BoxFuture<'static, ResultType<Result>>>) -> ResultType<Result> {
        race(attempts, 2500, priority).await
    }

    #[tokio::test(start_paused = true)]
    async fn standby_lead_preserves_the_primary_and_releases_tcp_on_failure_or_timeout() {
        for (primary, expected, elapsed) in [
            (ok(170, TransportKind::Nearlink, true), TransportKind::Nearlink, 170),
            (fail(20), TransportKind::Tcp, 30),
            (ok(205, TransportKind::Ipv6, true), TransportKind::Ipv6, 205),
            (ok(900, TransportKind::Ipv6, true), TransportKind::Tcp, 210),
        ] {
            let start = Instant::now();
            let attempts = start_standby_primary(vec![primary, ok(10, TransportKind::Tcp, true)]).await;
            let winner = race_inner(attempts, 2500, priority, Some(&AtomicBool::new(false))).await.unwrap();
            assert_eq!(winner.0, expected);
            assert_eq!(start.elapsed(), Duration::from_millis(elapsed));
        }
    }
    #[tokio::test(start_paused = true)]
    async fn a_ready_nearlink_ipv6_wins_both_races_with_its_original_transport_label() {
        for negotiating in [false, true] {
            for ipv6 in [false, true] {
                let start = Instant::now();
                let peer = AtomicBool::new(true);
                let result = race_inner(
                    vec![ok(800, TransportKind::Ipv6, true), ok(10, TransportKind::Nearlink, true)],
                    2500,
                    |&(kind, direct)| Priority::for_path(kind, direct, ipv6),
                    negotiating.then_some(&peer),
                ).await.unwrap();
                assert_eq!(result.0, TransportKind::Nearlink);
                assert_eq!(start.elapsed(), Duration::from_millis(if ipv6 { 10 } else { 110 }));
            }
        }
    }
    #[tokio::test(start_paused = true)]
    async fn verified_ipv4_waits_at_most_one_short_grace_for_ipv6() {
        for ms in [100, 400, 900, 1900] {
            let start = Instant::now();
            let winner = choose(vec![ok(ms, TransportKind::Ipv6, true), ok(10, TransportKind::Tcp, true)])
                .await.unwrap().0;
            assert_eq!(winner, if ms <= 110 { TransportKind::Ipv6 } else { TransportKind::Tcp });
            assert_eq!(start.elapsed(), Duration::from_millis(ms.min(110)));
        }
    }
    #[tokio::test(start_paused = true)]
    async fn unreachable_ipv6_has_a_bounded_verification_deadline() {
        let start = Instant::now();
        assert_eq!(
            choose(vec![fail(10000), ok(10, TransportKind::Udp, true)])
                .await
                .unwrap()
                .0,
            TransportKind::Udp
        );
        assert_eq!(start.elapsed(), Duration::from_millis(10) + DIRECT_IPV6_GRACE);
    }
    #[tokio::test(start_paused = true)]
    async fn ipv6_failure_releases_direct_fallback_without_waiting_for_other_attempts() {
        let start = Instant::now();
        assert_eq!(
            choose(vec![fail(25), ok(10, TransportKind::Tcp, true), fail(10000)])
                .await
                .unwrap()
                .0,
            TransportKind::Tcp
        );
        assert!(start.elapsed() < Duration::from_millis(30));
    }
    #[tokio::test(start_paused = true)]
    async fn direct_fallback_replaces_a_held_relay_while_ipv6_is_pending() {
        assert_eq!(
            choose(vec![
                fail(10000),
                ok(10, TransportKind::Relay, false),
                ok(80, TransportKind::Udp, true)
            ])
            .await
            .unwrap()
            .0,
            TransportKind::Udp
        );
    }
    #[tokio::test(start_paused = true)]
    async fn relay_cannot_preempt_a_working_ipv6_path() {
        assert_eq!(
            choose(vec![ok(1900, TransportKind::Ipv6, true), ok(10, TransportKind::Relay, false)])
                .await
                .unwrap()
                .0,
            TransportKind::Ipv6
        );
    }
    #[tokio::test(start_paused = true)]
    async fn relay_waits_for_other_direct_paths_after_ipv6_fails() {
        assert_eq!(
            choose(vec![fail(5), ok(10, TransportKind::Relay, false), ok(300, TransportKind::Tcp, true)])
                .await
                .unwrap()
                .0,
            TransportKind::Tcp
        );
    }
    #[tokio::test(start_paused = true)]
    async fn a_label_without_a_direct_path_is_not_ipv6_success() {
        assert_eq!(
            choose(vec![ok(0, TransportKind::Ipv6, false), ok(20, TransportKind::Udp, true)])
                .await
                .unwrap(),
            (TransportKind::Udp, true)
        );
    }
    #[tokio::test(start_paused = true)]
    async fn all_failed_and_empty_attempts_return_errors() {
        assert!(choose(vec![]).await.is_err());
        assert!(choose(vec![fail(5), fail(10)]).await.is_err());
    }
    #[tokio::test(start_paused = true)]
    async fn a_completed_primary_without_ipv6_releases_the_best_result() {
        let start = Instant::now();
        assert_eq!(
            choose(vec![ok(15, TransportKind::Udp, true), ok(10, TransportKind::Tcp, true)])
                .await
                .unwrap()
                .0,
            TransportKind::Tcp
        );
        assert!(start.elapsed() < Duration::from_millis(20));
    }
    #[tokio::test(start_paused = true)]
    async fn losing_attempts_are_cancelled() {
        struct Cleanup(Arc<AtomicBool>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let cleanup = Cleanup(dropped.clone());
        let loser = async move {
            let _cleanup = cleanup;
            std::future::pending::<ResultType<Result>>().await
        }
        .boxed();
        choose(vec![ok(5, TransportKind::Ipv6, true), loser]).await.unwrap();
        assert!(dropped.load(Ordering::SeqCst));
    }
    #[tokio::test(start_paused = true)]
    async fn a_timed_out_primary_is_cancelled_and_parallel_work_keeps_running() {
        let start = Instant::now();
        let marker = tokio::spawn(async {
            time::sleep(Duration::from_millis(5)).await;
            42
        });
        let result = choose(vec![std::future::pending().boxed(), ok(10, TransportKind::Tcp, true)])
            .await
            .unwrap();
        assert_eq!(marker.await.unwrap(), 42);
        assert_eq!(result.0, TransportKind::Tcp);
        assert!(start.elapsed() <= VERIFY_TIMEOUT + Duration::from_millis(1));
    }
    #[tokio::test(start_paused = true)]
    async fn an_immediate_relay_policy_still_cannot_cancel_ipv6_verification() {
        let result = race(
            vec![ok(900, TransportKind::Ipv6, true), ok(5, TransportKind::Relay, false)],
            0,
            priority,
        )
        .await
        .unwrap();
        assert_eq!(result.0, TransportKind::Ipv6);
    }
    #[tokio::test(start_paused = true)]
    async fn verification_does_not_restart_the_relay_wait_window() {
        let start = Instant::now();
        assert_eq!(
            choose(vec![fail(10000), ok(10, TransportKind::Relay, false), fail(10000)])
                .await
                .unwrap()
                .0,
            TransportKind::Relay
        );
        assert!(start.elapsed() <= Duration::from_millis(2511));
    }

    #[tokio::test(start_paused = true)]
    async fn slow_signaling_does_not_cancel_the_only_working_connection() {
        let result = race_session(
            vec![ok(4000, TransportKind::Ipv6, true), fail(20)], 2500, &AtomicBool::new(false), priority,
        ).await.unwrap();
        assert_eq!(result, (TransportKind::Ipv6, true));
    }

    #[tokio::test(start_paused = true)]
    async fn session_grace_starts_when_fallback_is_ready_not_before_signaling() {
        let result = race_session(
            vec![ok(3500, TransportKind::Ipv6, true), ok(2000, TransportKind::Relay, false)],
            2500, &AtomicBool::new(true), priority,
        ).await.unwrap();
        assert_eq!(result, (TransportKind::Ipv6, true));
    }

    #[tokio::test(start_paused = true)]
    async fn unusable_session_candidate_releases_ready_ipv4_within_grace() {
        let start = Instant::now();
        let result = race_session(
            vec![std::future::pending().boxed(), ok(20, TransportKind::Tcp, true)],
            2500, &AtomicBool::new(true), priority,
        ).await.unwrap();
        assert_eq!(result, (TransportKind::Tcp, true));
        assert_eq!(start.elapsed(), Duration::from_millis(20) + DIRECT_IPV6_GRACE);
    }

    #[tokio::test(start_paused = true)]
    async fn missing_peer_ipv6_returns_authenticated_ipv4_immediately() {
        let start = Instant::now();
        let result = race_session(
            vec![ok(1900, TransportKind::Ipv6, true), ok(10, TransportKind::Tcp, true)],
            2500, &AtomicBool::new(false), priority,
        ).await.unwrap();
        assert_eq!(result, (TransportKind::Tcp, true));
        assert_eq!(start.elapsed(), Duration::from_millis(10));
    }

    #[tokio::test(start_paused = true)]
    async fn primary_failure_releases_session_fallback_immediately() {
        let start = Instant::now();
        let result = race_session(
            vec![fail(40), ok(10, TransportKind::Tcp, true)], 2500, &AtomicBool::new(true), priority,
        ).await.unwrap();
        assert_eq!(result, (TransportKind::Tcp, true));
        assert_eq!(start.elapsed(), Duration::from_millis(40));
    }
}
