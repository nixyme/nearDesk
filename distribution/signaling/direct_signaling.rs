//! nearDesk fork: bounded trickle ICE routes attached to a validated punch request.
use super::*;

const ROUTE_TTL: Duration = Duration::from_secs(60);
const MAX_ROUTES: usize = 4096;
const MAX_CANDIDATES: usize = 256;

pub(super) struct DirectRoute {
    peer_id: String,
    peer: LockPeer,
    peer_pk: Bytes,
    session_key: String,
    created: Instant,
    remaining: AtomicUsize,
    sender: mpsc::Sender<RendezvousMessage>,
}

pub(super) fn offer_key(endpoint: &str) -> Option<String> {
    if endpoint.len() > 16 * 1024 { return None; }
    let raw = base64::decode(endpoint.strip_prefix("webrtc://")?).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    let sdp = value.get("sdp")?.as_str()?;
    let key = sdp.lines().find_map(|line| line.strip_prefix("a=fingerprint:"))?;
    if key.is_empty() || key.len() > 128 { return None; }
    Some(key.to_owned())
}

impl DirectRoute {
    async fn registered_addr(&self) -> Option<SocketAddr> {
        let peer = self.peer.read().await;
        (peer.pk == self.peer_pk && registration_is_online(peer.last_reg_time.elapsed()))
            .then(|| try_into_v4(peer.socket_addr))
    }

    fn admit(&self, source: SocketAddr, controller: SocketAddr, peer_addr: SocketAddr, ice: &IceCandidate) -> bool {
        if self.created.elapsed() >= ROUTE_TTL
            || ice.session_key != self.session_key || ice.candidate.len() > 2048
            || ice.candidate.is_empty() {
            return false;
        }
        let authorized = if ice.socket_addr.is_empty() {
            source == controller && ice.id == self.peer_id
        } else {
            ice.id.is_empty() && source.ip() == peer_addr.ip()
                && AddrMangle::decode(&ice.socket_addr) == controller
        };
        authorized && self.remaining.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)).is_ok()
    }
}

impl RendezvousServer {
    pub(super) async fn register_direct_route(&mut self, controller: SocketAddr, peer_id: &str,
        peer: LockPeer, peer_pk: Bytes, session_key: String) {
        let controller = try_into_v4(controller);
        let Some(sink) = self.tcp_punch.lock().await.remove(&controller) else { return; };
        let mut routes = self.direct_routes.lock().await;
        routes.retain(|_, route| route.created.elapsed() < ROUTE_TTL);
        if routes.len() >= MAX_ROUTES || routes.contains_key(&controller) {
            drop(routes);
            self.tcp_punch.lock().await.entry(controller).or_insert(sink);
            return;
        }
        let (sender, mut receiver) = mpsc::channel(32);
        routes.insert(controller, Arc::new(DirectRoute {
            peer_id: peer_id.to_owned(), peer, peer_pk, session_key,
            created: Instant::now(), remaining: MAX_CANDIDATES.into(), sender,
        }));
        drop(routes);
        tokio::spawn(async move {
            let mut sink = Some(sink);
            let deadline = tokio::time::Instant::now() + ROUTE_TTL;
            while let Ok(Some(message)) = tokio::time::timeout_at(deadline, receiver.recv()).await {
                if timeout(3000, Self::send_to_sink(&mut sink, message)).await.is_err() { break; }
            }
        });
    }

    pub(super) async fn send_to_direct_route(&self, message: &RendezvousMessage,
        controller: SocketAddr) -> bool {
        let routes = self.direct_routes.lock().await;
        let Some(route) = routes.get(&try_into_v4(controller)) else { return false; };
        if route.created.elapsed() < ROUTE_TTL {
            if let Err(error) = route.sender.try_send(message.clone()) {
                log::debug!("direct signaling queue unavailable: {}", error);
            }
        }
        true
    }

    pub(super) async fn handle_ice_candidate(&self, source: SocketAddr, ice: IceCandidate) {
        let source = try_into_v4(source);
        let to_controller = !ice.socket_addr.is_empty();
        let controller = if to_controller { AddrMangle::decode(&ice.socket_addr) } else { source };
        let route = self.direct_routes.lock().await.get(&controller).cloned();
        let Some(route) = route else { return; };
        // A network change can move the registered socket while this offer is in flight.
        // Follow the same device's live registration, including changes of address family.
        let Some(peer_addr) = route.registered_addr().await else { return; };
        if !route.admit(source, controller, peer_addr, &ice) { return; }
        let mut message = RendezvousMessage::new();
        message.set_ice_candidate(ice);
        if to_controller {
            if let Err(error) = route.sender.try_send(message) {
                log::debug!("direct ICE queue unavailable: {}", error);
            }
        } else if let Err(error) = self.tx.send(Data::Msg(message.into(), peer_addr)) {
            log::debug!("direct ICE UDP queue unavailable: {}", error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn addr(port: u16) -> SocketAddr { SocketAddr::from(([127, 0, 0, 1], port)) }
    fn route() -> DirectRoute {
        let peer_pk = Bytes::from_static(b"test-device-key");
        let peer = Peer { socket_addr: addr(2000), pk: peer_pk.clone(), last_reg_time: Instant::now(), ..Default::default() };
        DirectRoute { peer_id: "peer".into(), peer: Arc::new(tokio::sync::RwLock::new(peer)), peer_pk,
            session_key: "sha-256 abc".into(), created: Instant::now(), remaining: 2.into(), sender: mpsc::channel(2).0 }
    }
    fn candidate() -> IceCandidate {
        IceCandidate { id: "peer".into(), session_key: "sha-256 abc".into(),
            candidate: "candidate:1".into(), ..Default::default() }
    }
    #[test]
    fn offer_binds_route_to_fingerprint() {
        let json = r#"{"sdp":"v=0\r\na=fingerprint:sha-256 abc\r\n"}"#;
        assert_eq!(offer_key(&format!("webrtc://{}", base64::encode(json))), Some("sha-256 abc".into()));
        assert!(offer_key("webrtc://invalid").is_none());
        assert!(offer_key(&"a".repeat(17000)).is_none());
    }
    #[test]
    fn controller_must_match_connection_peer_and_session() {
        let route = route(); let mut ice = candidate();
        assert!(!route.admit(addr(1001), addr(1000), addr(2000), &ice));
        ice.id = "unrelated".into(); assert!(!route.admit(addr(1000), addr(1000), addr(2000), &ice));
        ice.id = "peer".into(); ice.session_key = "wrong".into();
        assert!(!route.admit(addr(1000), addr(1000), addr(2000), &ice));
        ice.session_key = "sha-256 abc".into();
        assert!(route.admit(addr(1000), addr(1000), addr(2000), &ice));
    }
    #[test]
    fn responder_must_match_registered_peer_ip_and_return_route() {
        let route = route(); let mut ice = candidate(); ice.id.clear();
        ice.socket_addr = AddrMangle::encode(addr(1000)).into();
        assert!(!route.admit(SocketAddr::from(([127,0,0,2],2001)), addr(1000), addr(2000), &ice));
        assert!(!route.admit(addr(2001), addr(1001), addr(2000), &ice));
        assert!(route.admit(addr(2001), addr(1000), addr(2000), &ice));
    }
    #[test]
    fn expired_oversized_and_exhausted_routes_reject_candidates() {
        let mut route = route(); let mut ice = candidate();
        ice.candidate = "x".repeat(2049); assert!(!route.admit(addr(1000), addr(1000), addr(2000), &ice));
        ice = candidate();
        assert!(route.admit(addr(1000), addr(1000), addr(2000), &ice));
        assert!(route.admit(addr(1000), addr(1000), addr(2000), &ice));
        assert!(!route.admit(addr(1000), addr(1000), addr(2000), &ice));
        route.remaining = 1.into(); route.created -= ROUTE_TTL;
        assert!(!route.admit(addr(1000), addr(1000), addr(2000), &ice));
    }
    #[test]
    fn registration_stays_offline_after_weeks_without_a_heartbeat() {
        assert!(registration_is_online(Duration::from_millis(29_999)));
        for age in [Duration::from_secs(30), Duration::from_secs(25 * 86400), Duration::from_secs(75 * 86400)] {
            assert!(!registration_is_online(age));
        }
    }
    #[tokio::test]
    async fn a_route_tracks_the_registered_device_until_its_key_changes_or_it_goes_offline() {
        let route = route();
        assert_eq!(route.registered_addr().await, Some(addr(2000)));
        route.peer.write().await.socket_addr = addr(33000);
        assert_eq!(route.registered_addr().await, Some(addr(33000)));
        route.peer.write().await.last_reg_time = get_expired_time();
        assert_eq!(route.registered_addr().await, None);
        {
            let mut peer = route.peer.write().await;
            peer.last_reg_time = Instant::now();
            peer.pk = Bytes::from_static(b"new-device-key");
        }
        assert_eq!(route.registered_addr().await, None);
    }
}
