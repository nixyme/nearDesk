//! nearDesk fork: bounded trickle ICE routes attached to a validated punch request.
use super::*;

const ROUTE_TTL: Duration = Duration::from_secs(60);
const MAX_ROUTES: usize = 4096;
const MAX_CANDIDATES: usize = 256;

pub(super) struct DirectRoute {
    peer_id: String,
    peer_addr: SocketAddr,
    session_key: String,
    created: Instant,
    remaining: usize,
    sender: mpsc::Sender<RendezvousMessage>,
}

fn offer_key(endpoint: &str) -> Option<String> {
    if endpoint.len() > 16 * 1024 { return None; }
    let raw = base64::decode(endpoint.strip_prefix("webrtc://")?).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    let sdp = value.get("sdp")?.as_str()?;
    let key = sdp.lines().find_map(|line| line.strip_prefix("a=fingerprint:"))?;
    if key.is_empty() || key.len() > 128 { return None; }
    Some(key.to_owned())
}

impl DirectRoute {
    fn admit(&mut self, source: SocketAddr, controller: SocketAddr, ice: &IceCandidate) -> bool {
        if self.created.elapsed() >= ROUTE_TTL || self.remaining == 0
            || ice.session_key != self.session_key || ice.candidate.len() > 2048
            || ice.candidate.is_empty() {
            return false;
        }
        let authorized = if ice.socket_addr.is_empty() {
            source == controller && ice.id == self.peer_id
        } else {
            ice.id.is_empty() && source.ip() == self.peer_addr.ip()
                && AddrMangle::decode(&ice.socket_addr) == controller
        };
        if authorized { self.remaining -= 1; }
        authorized
    }
}

impl RendezvousServer {
    pub(super) async fn register_direct_route(&mut self, controller: SocketAddr, peer_id: &str,
        peer_addr: SocketAddr, offer: &str) {
        let Some(session_key) = offer_key(offer) else { return; };
        let controller = try_into_v4(controller);
        let mut routes = self.direct_routes.lock().await;
        routes.retain(|_, route| route.created.elapsed() < ROUTE_TTL);
        if routes.len() >= MAX_ROUTES || routes.contains_key(&controller) { return; }
        drop(routes);
        let Some(sink) = self.tcp_punch.lock().await.remove(&controller) else { return; };
        let (sender, mut receiver) = mpsc::channel(32);
        let mut routes = self.direct_routes.lock().await;
        if routes.len() >= MAX_ROUTES || routes.contains_key(&controller) { return; }
        routes.insert(controller, DirectRoute {
            peer_id: peer_id.to_owned(), peer_addr: try_into_v4(peer_addr), session_key,
            created: Instant::now(), remaining: MAX_CANDIDATES, sender,
        });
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
        let mut routes = self.direct_routes.lock().await;
        let Some(route) = routes.get_mut(&controller) else { return; };
        if !route.admit(source, controller, &ice) { return; }
        let peer_addr = route.peer_addr;
        let sender = route.sender.clone();
        drop(routes);
        let mut message = RendezvousMessage::new();
        message.set_ice_candidate(ice);
        if to_controller {
            if let Err(error) = sender.try_send(message) {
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
        DirectRoute { peer_id: "peer".into(), peer_addr: addr(2000), session_key: "sha-256 abc".into(),
            created: Instant::now(), remaining: 2, sender: mpsc::channel(2).0 }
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
        let mut route = route(); let mut ice = candidate();
        assert!(!route.admit(addr(1001), addr(1000), &ice));
        ice.id = "unrelated".into(); assert!(!route.admit(addr(1000), addr(1000), &ice));
        ice.id = "peer".into(); ice.session_key = "wrong".into();
        assert!(!route.admit(addr(1000), addr(1000), &ice));
        ice.session_key = "sha-256 abc".into();
        assert!(route.admit(addr(1000), addr(1000), &ice));
    }
    #[test]
    fn responder_must_match_registered_peer_ip_and_return_route() {
        let mut route = route(); let mut ice = candidate(); ice.id.clear();
        ice.socket_addr = AddrMangle::encode(addr(1000)).into();
        assert!(!route.admit(SocketAddr::from(([127,0,0,2],2001)), addr(1000), &ice));
        assert!(!route.admit(addr(2001), addr(1001), &ice));
        assert!(route.admit(addr(2001), addr(1000), &ice));
    }
    #[test]
    fn expired_oversized_and_exhausted_routes_reject_candidates() {
        let mut route = route(); let mut ice = candidate();
        ice.candidate = "x".repeat(2049); assert!(!route.admit(addr(1000), addr(1000), &ice));
        ice = candidate();
        assert!(route.admit(addr(1000), addr(1000), &ice));
        assert!(route.admit(addr(1000), addr(1000), &ice));
        assert!(!route.admit(addr(1000), addr(1000), &ice));
        route.remaining = 1; route.created -= ROUTE_TTL;
        assert!(!route.admit(addr(1000), addr(1000), &ice));
    }
}
