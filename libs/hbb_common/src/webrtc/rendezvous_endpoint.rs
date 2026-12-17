use super::{IcePolicy, WebRTCStream};
use std::{net::IpAddr, time::Duration};
use tokio::sync::{watch, OnceCell};
use webrtc::{
    ice_transport::{
        ice_candidate::RTCIceCandidate, ice_candidate_type::RTCIceCandidateType,
        ice_protocol::RTCIceProtocol,
    },
    peer_connection::sdp::session_description::RTCSessionDescription,
};

// The rest of gathering runs in parallel with the handshake. A missing STUN answer
// must not hold up the independent TCP and mapped-UDP attempts.
const GATHER_GRACE: Duration = Duration::from_millis(25);
const ENDPOINT_BUDGET: usize = WebRTCStream::UDP_ENDPOINT_BUDGET - 64;

struct Candidate {
    rank: (bool, bool, u32),
    line: String,
}

#[derive(Default)]
struct Candidates {
    v4: Option<Candidate>,
    v6: Option<Candidate>,
    complete: bool,
}

pub(super) struct RendezvousEndpoint {
    candidates: watch::Sender<Candidates>,
    // Retries advertise byte-identical SDP, including callers sharing a cached answerer.
    encoded: OnceCell<Option<String>>,
}

impl RendezvousEndpoint {
    pub(super) fn new() -> Self {
        Self {
            candidates: watch::channel(Candidates::default()).0,
            encoded: OnceCell::new(),
        }
    }

    pub(super) fn observe(&self, candidate: &RTCIceCandidate, line: &str) {
        if self.encoded.initialized()
            || candidate.protocol != RTCIceProtocol::Udp
            || candidate.component != 1
            || candidate.port == 0
            || line.len() > 200
            || !line.starts_with("candidate:")
            || line.contains(['\r', '\n'])
            || !matches!(IcePolicy::Direct.candidate_allowed(line), Ok(true))
        {
            return;
        }
        let Ok(ip) = candidate.address.parse::<IpAddr>() else {
            return;
        };
        if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
            return;
        }
        let wan = match ip {
            IpAddr::V4(v4) => {
                if v4.is_link_local() || v4.is_broadcast() {
                    return;
                }
                let [a, b, ..] = v4.octets();
                a > 0
                    && a < 224
                    && !v4.is_private()
                    && !v4.is_documentation()
                    && !(a == 100 && (64..128).contains(&b))
            }
            IpAddr::V6(v6) => {
                if v6.segments()[0] & 0xffc0 == 0xfe80 {
                    return;
                }
                let [first, second, ..] = v6.segments();
                first & 0xe000 == 0x2000
                    && !(first == 0x2001 && second == 0xdb8)
                    && !(first == 0x3fff && second & 0xf000 == 0)
            }
        };
        let rank = (
            wan,
            candidate.typ == RTCIceCandidateType::Srflx,
            candidate.priority,
        );
        self.candidates.send_if_modified(|candidates| {
            let slot = if ip.is_ipv4() {
                &mut candidates.v4
            } else {
                &mut candidates.v6
            };
            if slot.as_ref().is_some_and(|old| old.rank >= rank) {
                return false;
            }
            *slot = Some(Candidate {
                rank,
                line: line.to_owned(),
            });
            true
        });
    }

    pub(super) fn finish(&self) {
        self.candidates.send_modify(|state| state.complete = true);
    }

    pub(super) async fn get<'a>(&'a self, bare: &'a str) -> &'a str {
        self.encoded
            .get_or_init(|| async {
                let mut updates = self.candidates.subscribe();
                // A public IPv4 candidate can also reach peers without global IPv6.
                let _ = tokio::time::timeout(
                    GATHER_GRACE,
                    updates.wait_for(|c| c.complete || c.v4.as_ref().is_some_and(|v| v.rank.0)),
                )
                .await;
                let candidates = updates.borrow();
                candidates.encode(bare)
            })
            .await
            .as_deref()
            .unwrap_or(bare)
    }
}

impl Candidates {
    fn encode(&self, bare: &str) -> Option<String> {
        let json = WebRTCStream::get_remote_offer(bare).ok()?;
        let metadata: serde_json::Value = serde_json::from_str(&json).ok()?;
        let advertise = metadata.get(super::lanes::CAPABILITY).and_then(|v| v.as_u64()) == Some(1);
        let description: RTCSessionDescription = serde_json::from_str(&json).ok()?;
        let mut sdp = description.sdp;
        let mut media = sdp.lines().filter(|line| line.starts_with("m="));
        if !media.next()?.starts_with("m=application ") || media.next().is_some() {
            return None;
        }
        let mut by_rank = [self.v4.as_ref(), self.v6.as_ref()];
        by_rank.sort_by_key(|candidate| std::cmp::Reverse(candidate.map(|c| c.rank)));
        let mut result = None;
        for candidate in IntoIterator::into_iter(by_rank).flatten() {
            let end = sdp.len();
            sdp.push_str("a=");
            sdp.push_str(&candidate.line);
            sdp.push_str("\r\n");
            let encoded = WebRTCStream::encode_endpoint(description.sdp_type, &sdp, false, advertise).ok()?;
            if encoded.len() <= ENDPOINT_BUDGET {
                result = Some(encoded);
            } else {
                sdp.truncate(end);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use webrtc::peer_connection::sdp::sdp_type::RTCSdpType;

    fn bare(padding: usize) -> String {
        let sdp = format!(
            "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=x-pad:{}\r\n",
            "x".repeat(padding)
        );
        WebRTCStream::encode_endpoint(RTCSdpType::Answer, &sdp, false, true).unwrap()
    }

    fn candidate(addr: &str, typ: RTCIceCandidateType, priority: u32) -> RTCIceCandidate {
        RTCIceCandidate {
            foundation: "1".into(),
            component: 1,
            protocol: RTCIceProtocol::Udp,
            address: addr.into(),
            port: 25667,
            related_address: "192.168.4.5".into(),
            related_port: 25667,
            typ,
            priority,
            ..Default::default()
        }
    }

    fn observe(snapshot: &RendezvousEndpoint, c: &RTCIceCandidate) {
        snapshot.observe(c, &c.to_json().unwrap().candidate);
    }

    fn lines(endpoint: &str) -> Vec<String> {
        let json = WebRTCStream::get_remote_offer(endpoint).unwrap();
        let sdp = serde_json::from_str::<RTCSessionDescription>(&json)
            .unwrap()
            .sdp;
        assert!(!sdp.contains("end-of-candidates"));
        sdp.lines()
            .filter(|l| l.starts_with("a=candidate:"))
            .map(str::to_owned)
            .collect()
    }

    #[tokio::test]
    async fn first_request_prefers_wan_addresses_and_freezes_the_result() {
        use RTCIceCandidateType::{Host, Srflx};
        let snap = RendezvousEndpoint::new();
        observe(&snap, &candidate("192.168.4.5", Host, 100));
        observe(&snap, &candidate("fd12::4", Host, 200));
        observe(&snap, &candidate("2606:4700::2", Host, 12));
        observe(&snap, &candidate("8.8.4.4", Host, 120));
        observe(&snap, &candidate("8.8.8.8", Srflx, 10));
        let base = bare(0);
        let first = snap.get(&base).await.to_owned();
        assert!(first.len() <= ENDPOINT_BUDGET && WebRTCStream::endpoint_declares_all_ice(&first));
        let admitted = lines(&first);
        assert_eq!(admitted.len(), 2);
        assert!(
            admitted[0].contains("8.8.8.8") && admitted[1].contains("2606:4700::2"),
            "unexpected candidate order: {:?}",
            admitted
        );
        observe(&snap, &candidate("8.8.4.4", Srflx, 99));
        assert_eq!(snap.get(&base).await, first);
    }

    #[tokio::test]
    async fn no_candidate_returns_on_deadline_and_oversize_falls_back_to_bare() {
        let snap = RendezvousEndpoint::new();
        let base = bare(0);
        let without = tokio::time::timeout(Duration::from_secs(1), snap.get(&base))
            .await
            .unwrap();
        assert_eq!(without, base);
        // Include the current capability envelope in the budget. Leave less room
        // than an encoded candidate so this exercises the fallback at the wire limit.
        let padding = (ENDPOINT_BUDGET - bare(0).len()).saturating_sub(4) * 3 / 4;
        let crowded = bare(padding);
        assert!(crowded.len() <= ENDPOINT_BUDGET);
        let snap = RendezvousEndpoint::new();
        observe(&snap, &candidate("8.8.8.8", RTCIceCandidateType::Host, 22));
        assert_eq!(snap.get(&crowded).await, crowded);
    }

    #[tokio::test]
    async fn relay_overlay_tcp_and_multiline_candidates_stay_out_of_first_signal() {
        use RTCIceCandidateType::{Host, Relay};
        let snap = RendezvousEndpoint::new();
        observe(&snap, &candidate("8.8.8.8", Relay, 30));
        observe(&snap, &candidate("fd7a:115c:a1e0::1", Host, 40));
        let mut tcp = candidate("8.8.4.4", Host, 50);
        tcp.protocol = RTCIceProtocol::Tcp;
        observe(&snap, &tcp);
        let host = candidate("172.16.3.6", Host, 60);
        snap.observe(
            &host,
            &format!(
                "{}\r\na=end-of-candidates",
                host.to_json().unwrap().candidate
            ),
        );
        snap.finish();
        let base = bare(0);
        assert_eq!(snap.get(&base).await, base);
    }
}
