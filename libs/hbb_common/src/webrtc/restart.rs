use super::*;
use crate::sodiumoxide::crypto::{auth, secretbox};
use anyhow::{anyhow, ensure};
use serde::{Deserialize, Serialize};
use std::sync::atomic::AtomicU64;
use webrtc::peer_connection::offer_answer_options::RTCOfferOptions;

const MAX_ENDPOINT: usize = 16 * 1024;

#[derive(Serialize, Deserialize)]
struct Description {
    generation: u64,
    sdp: RTCSessionDescription,
}

pub(super) struct Restart {
    pub(super) health: watch::Sender<Option<bool>>,
    supported: AtomicBool,
    key: StdMutex<Option<Key>>,
    generation: AtomicU64,
    last_answer: Mutex<Option<(u64, String)>>,
}

impl Restart {
    pub(super) fn new(remote: &str) -> Self {
        let state = Self {
            health: watch::channel(Some(false)).0,
            supported: AtomicBool::new(false),
            key: Default::default(),
            generation: AtomicU64::new(0),
            last_answer: Default::default(),
        };
        state.note_capability(remote);
        state
    }

    pub(super) fn note_capability(&self, remote: &str) {
        let capable = serde_json::from_str::<serde_json::Value>(remote)
            .ok().is_some_and(|v| v["neardesk_restart"].as_u64() == Some(1));
        self.supported.store(capable, Ordering::Release);
    }

    pub(super) fn bind_key(&self, key: Key) {
        let tag = auth::authenticate(b"nearDesk WebRTC ICE restart v1", &auth::Key(key.0));
        *self.key.lock().unwrap() = Some(Key(tag.0));
    }

    fn encode(&self, session: &str, generation: u64, sdp: RTCSessionDescription) -> ResultType<String> {
        let payload = serde_json::to_vec(&Description { generation, sdp })?;
        let nonce = secretbox::gen_nonce();
        let key = self.key.lock().unwrap();
        let key = key.as_ref().ok_or_else(|| anyhow!("ICE restart requires a secured session"))?;
        let mut packet = nonce.as_ref().to_vec();
        packet.extend(secretbox::seal(&payload, &nonce, key));
        // The existing rendezvous route indexes only the public DTLS fingerprint.
        let envelope = serde_json::json!({
            "sdp": format!("a=fingerprint:{session}\r\n"),
            "ice_policy": "all",
            "restart_box": BASE64_STANDARD.encode(packet),
        });
        let endpoint = WebRTCStream::sdp_to_endpoint(&envelope.to_string());
        ensure!(endpoint.len() <= MAX_ENDPOINT, "ICE restart description exceeds rendezvous limit");
        Ok(endpoint)
    }

    fn decode(&self, ciphertext: &str) -> ResultType<Description> {
        let packet = BASE64_STANDARD.decode(ciphertext)?;
        ensure!(packet.len() >= secretbox::NONCEBYTES + secretbox::MACBYTES, "short ICE restart");
        let (nonce, body) = packet.split_at(secretbox::NONCEBYTES);
        let nonce = secretbox::Nonce::from_slice(nonce).ok_or_else(|| anyhow!("invalid ICE nonce"))?;
        let key = self.key.lock().unwrap();
        let key = key.as_ref().ok_or_else(|| anyhow!("ICE restart requires a secured session"))?;
        let plain = secretbox::open(body, &nonce, key).map_err(|_| anyhow!("ICE restart authentication failed"))?;
        Ok(serde_json::from_slice(&plain)?)
    }
}

impl WebRTCStream {
    pub fn supports_restart(&self) -> bool {
        self.ice_policy == IcePolicy::Direct && self.is_secured()
            && self.restart.supported.load(Ordering::Acquire)
    }

    pub fn restart_health(&self) -> Option<watch::Receiver<Option<bool>>> {
        self.supports_restart().then(|| self.restart.health.subscribe())
    }

    pub async fn create_restart_offer(&self) -> ResultType<(u64, String)> {
        ensure!(self.supports_restart(), "ICE restart is unavailable");
        let generation = self.restart.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let offer = self.pc.create_offer(Some(RTCOfferOptions { ice_restart: true, ..Default::default() })).await?;
        let endpoint = self.gather_restart(offer, generation).await?;
        Ok((generation, endpoint))
    }

    async fn gather_restart(&self, sdp: RTCSessionDescription, generation: u64) -> ResultType<String> {
        let mut gathered = self.pc.gathering_complete_promise().await;
        self.pc.set_local_description(sdp).await?;
        // A slow STUN service must leave time to exchange already gathered host candidates.
        let _ = timeout(Duration::from_millis(1200), gathered.recv()).await;
        let local = self.pc.local_description().await.ok_or_else(|| anyhow!("missing restart description"))?;
        self.restart.encode(&self.session_key, generation, local)
    }

    fn restart_envelope(endpoint: &str) -> Option<(String, String)> {
        if endpoint.len() > MAX_ENDPOINT { return None; }
        let json = Self::get_remote_offer(endpoint).ok()?;
        let value: serde_json::Value = serde_json::from_str(&json).ok()?;
        let key = value["sdp"].as_str()?.strip_prefix("a=fingerprint:")?.trim_end();
        Some((key.to_owned(), value["restart_box"].as_str()?.to_owned()))
    }

    /// Reuse only an already authenticated, direct answerer. An expired restart cannot
    /// create a second application session or change the original DTLS peer.
    pub async fn answer_restart(endpoint: &str) -> ResultType<Option<String>> {
        let Some((session, ciphertext)) = Self::restart_envelope(endpoint) else { return Ok(None) };
        let stream = SESSIONS.lock().await.get(&Self::cache_key(&session, false)).cloned()
            .ok_or_else(|| anyhow!("ICE restart session expired"))?;
        ensure!(stream.supports_restart(), "ICE restart is unavailable");
        let description = stream.restart.decode(&ciphertext)?;
        ensure!(description.sdp.sdp_type == RTCSdpType::Offer && description.generation > 0,
            "invalid ICE restart offer");
        let mut last = stream.restart.last_answer.lock().await;
        if let Some((generation, answer)) = last.as_ref() {
            ensure!(description.generation >= *generation, "stale ICE restart offer");
            if description.generation == *generation { return Ok(Some(answer.clone())); }
        }
        stream.set_restart_remote(description.sdp).await?;
        let answer = stream.pc.create_answer(None).await?;
        let endpoint = stream.gather_restart(answer, description.generation).await?;
        *last = Some((description.generation, endpoint.clone()));
        Ok(Some(endpoint))
    }

    pub async fn finish_restart(&self, generation: u64, endpoint: &str) -> ResultType<()> {
        let (session, ciphertext) = Self::restart_envelope(endpoint).ok_or_else(|| anyhow!("missing ICE restart answer"))?;
        ensure!(session == self.session_key && self.restart.generation.load(Ordering::Relaxed) == generation,
            "unexpected ICE restart session");
        let description = self.restart.decode(&ciphertext)?;
        ensure!(description.generation == generation && description.sdp.sdp_type == RTCSdpType::Answer,
            "unexpected ICE restart answer");
        self.set_restart_remote(description.sdp).await
    }

    async fn set_restart_remote(&self, remote: RTCSessionDescription) -> ResultType<()> {
        ensure!(Self::get_key_for_sdp(&remote)? == self.remote_dtls_fingerprint().await?,
            "ICE restart changed the DTLS identity");
        let filtered = self.ice_policy.description(&serde_json::to_string(&remote)?)?;
        self.pc.set_remote_description(filtered).await?;
        Ok(())
    }
}
