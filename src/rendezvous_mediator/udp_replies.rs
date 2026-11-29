//! During one public UDP negotiation, a repeated rendezvous request must advertise
//! the socket that is already waiting for the peer.

use hbb_common::{
    log,
    rendezvous_proto::PunchHole,
    tokio::{net::UdpSocket, sync::Notify, time},
};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

#[derive(Default)]
pub(super) struct PendingRequests(Mutex<Vec<Weak<PendingRequest>>>);

pub(super) struct PendingRequest {
    request: PunchHole,
    retry: Notify,
    reuse_until: time::Instant,
}

impl PendingRequests {
    /// An identical request wakes its current listener. A different offer, return
    /// address or permission context starts a separate negotiation.
    pub(super) fn begin(&self, request: &PunchHole) -> Option<Arc<PendingRequest>> {
        let mut entries = self.0.lock().unwrap();
        let now = time::Instant::now();
        entries.retain(|entry| entry.upgrade().is_some_and(|p| now < p.reuse_until));
        if let Some(active) = entries
            .iter()
            .filter_map(Weak::upgrade)
            .find(|p| p.request == *request)
        {
            active.retry.notify_one();
            return None;
        }
        let pending = Arc::new(PendingRequest {
            request: request.clone(),
            retry: Notify::new(),
            // Once the listener starts its own search, a late retry needs a full
            // discovery window. The original attempt can still finish in parallel.
            reuse_until: now + crate::common::udp_candidates::SEARCH_WINDOW,
        });
        // At capacity, serve the new request normally without retaining a lookup entry.
        if entries.len() < 64 {
            entries.push(Arc::downgrade(&pending));
        }
        Some(pending)
    }
}

impl PendingRequest {
    pub(super) async fn repeat_answers(
        self: Arc<Self>,
        socket: Weak<UdpSocket>,
        server: SocketAddr,
        answer: Vec<u8>,
    ) {
        let deadline = self.reuse_until;
        // Keep a fast duplicate, but space the last copy beyond a short burst of loss.
        let mut delays = [Duration::from_millis(25), Duration::from_millis(350)].into_iter();
        let mut next = delays.next().map(|d| time::Instant::now() + d);
        loop {
            let wake = next.unwrap_or(deadline);
            hbb_common::tokio::select! {
                biased;
                _ = time::sleep_until(deadline) => return,
                _ = time::sleep_until(wake), if next.is_some() => {
                    next = delays.next().map(|d| time::Instant::now() + d);
                }
                _ = self.retry.notified() => {}
            }
            // The mapped NearLink transport takes exclusive ownership of this socket
            // as soon as the peer is confirmed. Never hold it while waiting for a retry.
            let Some(socket) = socket.upgrade() else {
                return;
            };
            if socket.peer_addr().is_ok() {
                return;
            }
            if let Err(e) = socket.send_to(&answer, server).await {
                log::debug!("could not repeat UDP rendezvous answer: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::{rendezvous_proto::ControlPermissions, tokio};

    #[tokio::test]
    async fn lost_answers_are_replayed_from_the_original_udp_mapping() {
        let requests = PendingRequests::default();
        let request = PunchHole {
            udp_port: 12500,
            ..Default::default()
        };
        let pending = requests.begin(&request).unwrap();
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let original = socket.local_addr().unwrap();
        let signal = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server = signal.local_addr().unwrap();
        let answer = b"rendezvous answer";
        socket.send_to(answer, server).await.unwrap();
        let replay =
            tokio::spawn(pending.repeat_answers(Arc::downgrade(&socket), server, answer.to_vec()));
        let mut packet = [0; 64];
        // Lose the original announcement and both scheduled copies.
        for _ in 0..3 {
            let (n, source) = time::timeout(Duration::from_secs(3), signal.recv_from(&mut packet))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(source, original);
            assert_eq!(&packet[..n], answer);
        }
        assert!(requests.begin(&request).is_none());
        let (n, source) = time::timeout(Duration::from_secs(2), signal.recv_from(&mut packet))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(source, original);
        assert_eq!(&packet[..n], answer);

        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        socket.connect(peer.local_addr().unwrap()).await.unwrap();
        assert!(requests.begin(&request).is_none());
        time::timeout(Duration::from_secs(2), replay)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            signal.try_recv_from(&mut packet).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(
            peer.try_recv_from(&mut packet).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(requests.begin(&request).is_some());
    }

    #[test]
    fn changed_requests_and_cancelled_listeners_get_a_fresh_negotiation() {
        let requests = PendingRequests::default();
        let original = PunchHole {
            udp_port: 12500,
            webrtc_sdp_offer: "first".into(),
            ..Default::default()
        };
        let first = requests.begin(&original).unwrap();
        let mut different_port = original.clone();
        different_port.udp_port += 1;
        let _second = requests.begin(&different_port).unwrap();
        let mut different_offer = original.clone();
        different_offer.webrtc_sdp_offer = "second".into();
        let _third = requests.begin(&different_offer).unwrap();
        let mut different_permissions = original.clone();
        different_permissions.control_permissions = Some(ControlPermissions {
            permissions: 1,
            ..Default::default()
        })
        .into();
        let _fourth = requests.begin(&different_permissions).unwrap();
        assert!(requests.begin(&original).is_none());
        drop(first);
        assert!(requests.begin(&original).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_retry_starts_with_a_full_discovery_window() {
        let requests = PendingRequests::default();
        let request = PunchHole::default();
        let original = requests.begin(&request).unwrap();
        time::advance(Duration::from_secs(3)).await;
        assert!(requests.begin(&request).is_none());
        time::advance(Duration::from_secs(6)).await;
        let next = requests.begin(&request).unwrap();
        drop(original);
        assert!(requests.begin(&request).is_none());
        drop(next);
        assert!(requests.begin(&request).is_some());
    }
}
