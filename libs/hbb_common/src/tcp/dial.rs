//! Direct TCP dialing. DNS and all resolved addresses share the caller's connection deadline.
use super::new_socket;
use crate::config::Config;
use futures::{stream::FuturesUnordered, StreamExt};
use std::{convert::TryFrom, future::Future, io, net::SocketAddr};
use tokio::{
    net::TcpStream,
    time::{self, Duration, Instant},
};

const ATTEMPT_DELAY: Duration = Duration::from_millis(250);

pub(super) async fn connect(
    mut addresses: Vec<SocketAddr>,
    local: Option<SocketAddr>,
    deadline: Instant,
) -> Option<TcpStream> {
    if let Some(bind) = local {
        addresses.retain(|addr| bind.is_ipv4() == addr.is_ipv4());
    }
    let dial = move |remote: SocketAddr| async move {
        let bind = local.unwrap_or_else(|| Config::get_any_listen_addr(remote.is_ipv4()));
        new_socket(bind, true)?.connect(remote).await
    };
    if local.is_some_and(|bind| bind.port() != 0) {
        // TCP hole punching must own the same source port for each successive attempt.
        let mut addresses = addresses.into_iter();
        while let Some(addr) = addresses.next() {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = u32::try_from(addresses.len() + 1).unwrap_or(u32::MAX);
            let attempt_deadline = now + (deadline - now) / remaining;
            if let Ok(Ok(stream)) = time::timeout_at(attempt_deadline, dial(addr)).await {
                return Some(stream);
            }
        }
        return None;
    }
    race_addresses(addresses, deadline, dial).await
}

async fn race_addresses<T, F, Fut>(
    addresses: Vec<SocketAddr>,
    deadline: Instant,
    dial: F,
) -> Option<T>
where
    F: Fn(SocketAddr) -> Fut,
    Fut: Future<Output = io::Result<T>>,
{
    let (v6, v4): (Vec<_>, Vec<_>) = addresses.into_iter().partition(SocketAddr::is_ipv6);
    let count = u32::try_from(v6.len() + v4.len()).unwrap_or(u32::MAX);
    if count == 0 {
        return None;
    }
    let delay = ATTEMPT_DELAY.min(deadline.saturating_duration_since(Instant::now()) / count);
    let ordered: Vec<_> = (0..v6.len().max(v4.len()))
        .flat_map(|i| v6.get(i).into_iter().chain(v4.get(i)))
        .copied()
        .collect();
    let attempts = async move {
        let mut pending = FuturesUnordered::new();
        for addr in ordered {
            pending.push(dial(addr));
            if let Ok(Some(Ok(stream))) = time::timeout(delay, pending.next()).await {
                return Some(stream);
            }
        }
        // Starting a fallback never cancels an earlier, slow handshake that can still win.
        while let Some(result) = pending.next().await {
            if let Ok(stream) = result {
                return Some(stream);
            }
        }
        None
    };
    time::timeout_at(deadline, attempts).await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, future::pending};
    use tokio::sync::Notify;

    fn v4(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }
    fn v6(port: u16) -> SocketAddr {
        SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], port))
    }

    #[tokio::test]
    async fn a_silent_ipv6_route_does_not_hold_up_working_ipv4() {
        let attempted = RefCell::new(Vec::new());
        let dial = |addr: SocketAddr| {
            attempted.borrow_mut().push(addr);
            async move {
                if addr.is_ipv6() {
                    pending::<()>().await;
                }
                Ok(addr)
            }
        };
        let candidates = vec![v4(1), v6(2), v6(3)];
        let result = time::timeout(
            Duration::from_secs(2),
            race_addresses(candidates, Instant::now() + Duration::from_secs(8), dial),
        )
        .await
        .unwrap();
        assert_eq!(result, Some(v4(1)));
        assert_eq!(attempted.into_inner(), [v6(2), v4(1)]);
    }

    #[tokio::test]
    async fn a_working_ipv6_attempt_survives_ipv4_refusal() {
        let v4_started = Notify::new();
        let dial = |addr: SocketAddr| {
            let signal = &v4_started;
            async move {
                if addr.is_ipv4() {
                    signal.notify_one();
                    Err(io::ErrorKind::ConnectionRefused.into())
                } else {
                    signal.notified().await;
                    Ok(addr)
                }
            }
        };
        let candidates = vec![v4(1), v6(2)];
        assert_eq!(
            race_addresses(candidates, Instant::now() + Duration::from_secs(2), dial).await,
            Some(v6(2))
        );
    }

    #[tokio::test]
    async fn later_records_in_one_family_get_time_before_the_deadline() {
        let candidates = vec![v4(1), v4(2)];
        let result = race_addresses(
            candidates,
            Instant::now() + Duration::from_millis(400),
            |addr| async move {
                if addr.port() == 1 {
                    pending::<()>().await;
                }
                Ok(addr)
            },
        )
        .await;
        assert_eq!(result, Some(v4(2)));
    }

    #[tokio::test]
    async fn a_slow_first_record_can_still_win_after_a_later_record_starts() {
        let second_started = Notify::new();
        let candidates = vec![v6(1), v6(2)];
        let result = race_addresses(
            candidates,
            Instant::now() + Duration::from_secs(2),
            |addr| {
                let signal = &second_started;
                async move {
                    if addr.port() == 2 {
                        signal.notify_one();
                        return pending().await;
                    }
                    signal.notified().await;
                    Ok(addr)
                }
            },
        )
        .await;
        assert_eq!(result, Some(v6(1)));
    }

    #[tokio::test]
    async fn silent_addresses_share_one_deadline() {
        let candidates = vec![v6(1), v6(2), v4(3), v4(4)];
        let result = time::timeout(
            Duration::from_secs(1),
            race_addresses(
                candidates,
                Instant::now() + Duration::from_millis(150),
                |_| pending::<io::Result<SocketAddr>>(),
            ),
        )
        .await
        .unwrap();
        assert_eq!(result, None);
    }

    #[tokio::test]
    async fn numeric_dial_preserves_the_explicit_punch_port() {
        let listener = tokio::net::TcpListener::bind(v4(0)).await.unwrap();
        let remote = listener.local_addr().unwrap();
        let reserved = tokio::net::TcpListener::bind(v4(0)).await.unwrap();
        let local = reserved.local_addr().unwrap();
        drop(reserved);
        let stream = tokio::spawn(async move {
            let target = remote.to_string();
            super::super::FramedStream::new(target.as_str(), Some(local), 2000).await
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(stream.local_addr(), local);
        assert_eq!(listener.accept().await.unwrap().1, local);
        assert!(super::super::FramedStream::new(remote, Some(v6(0)), 2000)
            .await
            .is_err());
    }
}
