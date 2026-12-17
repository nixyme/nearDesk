use super::*;
use crate::traffic_lane::TrafficLane;
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;
use webrtc::data_channel::data_channel_init::RTCDataChannelInit;

pub(super) const CAPABILITY: &str = "nd_lanes";

pub(super) struct Channels {
    media: OnceCell<[Channel; 3]>,
    pub(super) cancel: CancellationToken,
}

pub(super) struct Channel {
    open: watch::Receiver<Option<Arc<DetachedDataChannel>>>,
    pub(super) gate: Arc<Semaphore>,
    receive: Mutex<RecvState>,
    class: TrafficLane,
}

impl Channels {
    pub(super) fn new() -> Self {
        Self { media: OnceCell::new(), cancel: CancellationToken::new() }
    }

    pub(super) async fn negotiate(&self, pc: &RTCPeerConnection, envelope: &str) -> ResultType<()> {
        let metadata: serde_json::Value = serde_json::from_str(envelope)?;
        if metadata.get(CAPABILITY).and_then(|v| v.as_u64()) == Some(1) {
            self.media.get_or_try_init(|| async {
                // Fixed application-negotiated stream IDs leave bootstrap and legacy DCEP alone.
                Ok::<_, anyhow::Error>([
                    Channel::create(pc, 16, "nd-audio", TrafficLane::Audio).await?,
                    Channel::create(pc, 17, "nd-video", TrafficLane::Video).await?,
                    Channel::create(pc, 18, "nd-bulk", TrafficLane::Bulk).await?,
                ])
            }).await?;
        }
        Ok(())
    }

    pub(super) fn active(&self) -> bool {
        self.media.initialized()
    }

    pub(super) fn channel(&self, class: TrafficLane) -> Option<&Channel> {
        let index = (class as usize).checked_sub(1)?;
        self.media.get()?.get(index)
    }

    pub(super) async fn receive(&self, stream: &WebRTCStream) -> Option<Result<BytesMut, Error>> {
        let [audio, video, bulk] = self.media.get()?;
        tokio::select! {
            result = audio.next(stream) => result,
            result = video.next(stream) => result,
            result = bulk.next(stream) => result,
            _ = self.cancel.cancelled() => None,
        }
    }
}

impl Channel {
    pub(super) fn fragment_limit(&self) -> usize {
        // SCTP on these endpoints interleaves streams at message boundaries. A short
        // reliable fragment gives an arriving input event an earlier scheduling point.
        if self.class == TrafficLane::Audio { MAX_FRAGMENT_PAYLOAD } else { 4096 }
    }

    async fn create(pc: &RTCPeerConnection, id: u16, name: &str, class: TrafficLane) -> ResultType<Self> {
        let audio = class == TrafficLane::Audio;
        let rtc = pc.create_data_channel(name, Some(RTCDataChannelInit {
            negotiated: Some(id),
            ordered: Some(true),
            max_packet_life_time: audio.then_some(60),
            ..Default::default()
        })).await?;
        let (signal, open) = watch::channel(None);
        let weak = Arc::downgrade(&rtc);
        rtc.on_open(Box::new(move || Box::pin(async move {
            if let Some(rtc) = weak.upgrade() {
                match rtc.detach().await {
                    Ok(channel) => { signal.send_replace(Some(channel)); }
                    Err(error) => log::warn!("failed to detach negotiated SCTP channel: {}", error),
                }
            }
        })));
        Ok(Self { open, class, receive: Mutex::default(), gate: Arc::new(Semaphore::new(1)) })
    }

    pub(super) async fn detached(&self, cancel: &CancellationToken) -> ResultType<Arc<DetachedDataChannel>> {
        let mut open = self.open.clone();
        loop {
            if let Some(dc) = open.borrow_and_update().clone() {
                return Ok(dc);
            }
            tokio::select! {
                result = open.changed() => result?,
                _ = cancel.cancelled() => return Err(Error::from(ErrorKind::BrokenPipe).into()),
            }
        }
    }

    async fn next(&self, stream: &WebRTCStream) -> Option<Result<BytesMut, Error>> {
        match self.detached(&stream.lanes.cancel).await {
            Ok(dc) => stream.read_message(&dc, &self.receive, self.class == TrafficLane::Audio).await,
            Err(error) => Some(Err(Error::new(ErrorKind::BrokenPipe, error.to_string()))),
        }
    }
}
