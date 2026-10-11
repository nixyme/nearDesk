//! ICE route restrictions live at candidate admission, before connectivity checks or payloads.

use crate::ResultType;
use webrtc::{
    ice::candidate::{candidate_base::unmarshal_candidate, Candidate, CandidateType},
    ice_transport::ice_server::RTCIceServer,
    peer_connection::sdp::session_description::RTCSessionDescription,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IcePolicy {
    All,
    Relay,
    Direct,
}

impl IcePolicy {
    pub(super) fn from_relay_flag(relay: bool) -> Self {
        if relay {
            Self::Relay
        } else {
            Self::All
        }
    }

    pub(super) fn servers(self, mut servers: Vec<RTCIceServer>) -> Vec<RTCIceServer> {
        if self == Self::Direct {
            for server in &mut servers {
                server
                    .urls
                    .retain(|url| url.starts_with("stun:") || url.starts_with("stuns:"));
            }
            servers.retain(|server| !server.urls.is_empty());
        }
        servers
    }

    pub(super) fn candidate_allowed(self, candidate: &str) -> ResultType<bool> {
        if self != Self::Direct || candidate.is_empty() {
            return Ok(true);
        }
        let candidate =
            unmarshal_candidate(candidate.strip_prefix("candidate:").unwrap_or(candidate))?;
        Ok(matches!(
            candidate.candidate_type(),
            CandidateType::Host | CandidateType::ServerReflexive | CandidateType::PeerReflexive
        ))
    }

    pub(super) fn description(self, json: &str) -> ResultType<RTCSessionDescription> {
        // Deserialize first: its private parsed cache is empty, so filtering the text also
        // filters what set_remote_description parses. Never mutate an already-parsed SDP.
        let mut description: RTCSessionDescription = serde_json::from_str(json)?;
        if self == Self::Direct {
            let mut sdp = String::with_capacity(description.sdp.len());
            for line in description.sdp.lines() {
                if let Some(candidate) = line.strip_prefix("a=candidate:") {
                    if !self.candidate_allowed(candidate)? {
                        continue;
                    }
                }
                sdp.push_str(line);
                sdp.push_str("\r\n");
            }
            description.sdp = sdp;
        }
        Ok(description)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_servers_drop_turn_even_in_mixed_entries() {
        let servers = vec![RTCIceServer {
            urls: vec!["turn:a".into(), "stun:b".into(), "turns:c".into()],
            ..Default::default()
        }];
        assert_eq!(IcePolicy::All.servers(servers.clone())[0].urls.len(), 3);
        assert_eq!(IcePolicy::Direct.servers(servers)[0].urls, ["stun:b"]);
        assert!(IcePolicy::Direct
            .servers(vec![RTCIceServer {
                urls: vec!["turn:a".into()],
                ..Default::default()
            }])
            .is_empty());
    }

    #[test]
    fn direct_admission_filters_relay_and_rejects_malformed_candidates() {
        for typ in ["host", "srflx", "prflx", "relay"] {
            let candidate = format!("candidate:1 1 udp 1 127.0.0.1 12345 typ {typ}");
            assert_eq!(
                IcePolicy::Direct.candidate_allowed(&candidate).unwrap(),
                typ != "relay"
            );
        }
        assert!(IcePolicy::Direct.candidate_allowed("").unwrap());
        assert!(IcePolicy::Direct.candidate_allowed("garbage").is_err());
    }

    #[test]
    fn direct_sdp_keeps_identity_and_direct_candidates() {
        let sdp = "v=0\r\na=fingerprint:sha-256 identity\r\na=candidate:1 1 udp 1 127.0.0.1 12345 typ host\r\na=candidate:2 1 udp 1 127.0.0.1 12346 typ relay\r\n";
        let json = serde_json::json!({"type":"offer", "sdp":sdp}).to_string();
        let direct = IcePolicy::Direct.description(&json).unwrap();
        assert!(direct.sdp.contains("identity\r\n"));
        assert!(direct.sdp.contains("typ host\r\n"));
        assert!(!direct.sdp.contains("typ relay"));
        assert_eq!(IcePolicy::All.description(&json).unwrap().sdp, sdp);
        assert_eq!(IcePolicy::Relay.description(&json).unwrap().sdp, sdp);
    }
}
