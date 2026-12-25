//! nearDesk fork: an explicitly provisioned pair can use its own isolated TURN service.
use super::{IcePolicy, WebRTCStream, BASE64_STANDARD};
use crate::{config::Config, ResultType};
use anyhow::{anyhow, ensure};
use base64::Engine;
use serde_json::Value;
use sodiumoxide::crypto::auth;
use std::{
    net::Ipv4Addr,
    time::{SystemTime, UNIX_EPOCH},
};
use webrtc::ice_transport::ice_server::RTCIceServer;

#[derive(serde::Deserialize)]
struct Pair {
    host: Ipv4Addr,
    username: String,
    credential: String,
    target: String,
    pairing: String,
}

fn load() -> ResultType<Option<Pair>> {
    let path = Config::path("NearDesk_pair.json");
    #[cfg(target_os = "ios")]
    let path = path.with_file_name("../Library/NearDesk_pair.json");
    let bytes = match std::fs::read(path) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let pair: Pair = serde_json::from_slice(&bytes)?;
    ensure!(
        !pair.target.is_empty() && !pair.username.is_empty() && !pair.credential.is_empty(),
        "Incomplete TURN pair"
    );
    Ok(Some(pair))
}

fn pair() -> ResultType<Pair> {
    load()?.ok_or_else(|| anyhow!("TURN pair unavailable"))
}

pub(super) fn server() -> ResultType<RTCIceServer> {
    let p = pair()?;
    Ok(RTCIceServer {
        urls: vec![format!("turn:{}:3478?transport=tcp", p.host)],
        username: p.username,
        credential: p.credential,
        ..Default::default()
    })
}

fn now() -> ResultType<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

impl Pair {
    fn key(&self) -> ResultType<auth::Key> {
        auth::Key::from_slice(&BASE64_STANDARD.decode(&self.pairing)?)
            .ok_or_else(|| anyhow!("Invalid pairing key"))
    }

    fn message(&self, value: &Value, time: u64) -> ResultType<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "neardesk-turn-v1",
            &self.target,
            time,
            &value["type"],
            &value["sdp"],
        ))?)
    }

    fn verify(&self, value: &Value, kind: &str) -> ResultType<()> {
        let stamp = value["ts"]
            .as_u64()
            .ok_or_else(|| anyhow!("Missing TURN timestamp"))?;
        ensure!(
            value["type"] == kind && stamp.abs_diff(now()?) <= 90,
            "Invalid TURN envelope"
        );
        let encoded = value["ndp"]
            .as_str()
            .ok_or_else(|| anyhow!("Missing TURN proof"))?;
        let tag = auth::Tag::from_slice(&BASE64_STANDARD.decode(encoded)?)
            .ok_or_else(|| anyhow!("Malformed TURN proof"))?;
        ensure!(
            auth::verify(&tag, &self.message(value, stamp)?, &self.key()?),
            "TURN pairing failed"
        );
        Ok(())
    }
}

pub(super) fn sign(endpoint: &str) -> ResultType<String> {
    let p = pair()?;
    let mut value: Value = serde_json::from_str(&WebRTCStream::get_remote_offer(endpoint)?)?;
    let stamp = now()?;
    let tag = auth::authenticate(&p.message(&value, stamp)?, &p.key()?);
    value["ts"] = stamp.into();
    value["ndp"] = BASE64_STANDARD.encode(tag.as_ref()).into();
    Ok(WebRTCStream::sdp_to_endpoint(&serde_json::to_string(
        &value,
    )?))
}

pub(super) fn verify_answer(json: &str) -> ResultType<()> {
    pair()?.verify(&serde_json::from_str(json)?, "answer")
}

impl WebRTCStream {
    pub async fn new_apple_session(
        remote: &str,
        timeout: u64,
        index: Option<u32>,
        target: &str,
    ) -> ResultType<Self> {
        let paired = if remote.is_empty() {
            index.is_some() && load()?.is_some_and(|p| p.target == target)
        } else {
            let v: Value = serde_json::from_str(&Self::get_remote_offer(remote)?)?;
            if v.get("ndp").is_some() {
                let p = pair()?;
                ensure!(p.target == target, "Wrong TURN target");
                p.verify(&v, "offer")?;
                true
            } else {
                false
            }
        };
        if paired {
            crate::log::info!("Starting paired TURN/TCP candidate");
            return Self::new_with_policy(remote, IcePolicy::Paired, timeout).await;
        }
        Self::new_direct_on_interface(remote, timeout, index).await
    }
}
