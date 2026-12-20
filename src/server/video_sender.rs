use base::message_proto::{message, Message};
use bytes::BytesMut;
use hbb_common::{
    anyhow::bail,
    futures::{future::poll_fn, Sink, SinkExt, Stream as FuturesStream},
    protobuf::Message as _,
    tokio::{
        self,
        task::JoinHandle,
        time::{self, Duration, Sleep},
    },
    webrtc::WebRTCStream,
    ResultType, Stream,
};
use std::{future::Future, io, pin::Pin, sync::Arc, task::Poll};

type LaneWrite = hbb_common::futures::future::BoxFuture<'static, ResultType<()>>;

pub(super) enum Event {
    Received(Option<io::Result<BytesMut>>),
    Sent(ResultType<()>),
    PictureTransmitted,
}

enum Pending {
    Tcp(Option<Pin<Box<Sleep>>>),
    Nearlink(LaneWrite),
    WebRTC {
        task: JoinHandle<ResultType<()>>,
        stream: WebRTCStream,
    },
}

#[derive(Default)]
pub(super) struct VideoSender {
    pending: Option<Pending>,
    measure_transmission: bool,
    other_write: Option<LaneWrite>,
    // The other queue carries audio and clipboard as well as control. Waiting for it
    // to become empty can starve video indefinitely; alternate when both have work.
    prefer_video: bool,
    /// Frame identities of the message currently in flight, for the T2 tap.
    ///
    /// Remembered rather than re-derived at completion because the completion point (`Event::Sent`)
    /// carries no message: by the time the flush resolves, the only remaining reference is here.
    pending_frames: Vec<i64>,
    capacity_pending: Option<(usize, std::time::Instant)>,
    capacity: std::collections::HashMap<usize, crate::video_capacity::WorkWindow>,
}

// Keep the two parts together through admission, discard and resynchronization.
// Only the coded frame owns a decoder receipt and a spot in the backlog.
fn take_interaction(message: &mut Arc<Message>, secured: bool) -> Option<Message> {
    use base::message_proto::{video_frame::Union, VideoFrame};
    if !matches!(&message.union, Some(message::Union::VideoFrame(v)) if v.interaction.is_some()) {
        return None;
    }
    let Some(message::Union::VideoFrame(v)) = &mut Arc::make_mut(message).union else { return None };
    let block = v.interaction.take()?;
    if !secured || v.latest_desktop || !crate::desktop_blocks::valid_interaction(&block, v.feedback_generation) {
        return None;
    }
    let (Union::H264s(packets) | Union::H265s(packets)) = v.union.as_ref()? else { return None };
    let last = packets.frames.last()?;
    if last.pts != block.pts || last.data.len() < 16 * 1024 { return None; }
    let mut prefix = Message::new();
    prefix.set_video_frame(VideoFrame {
        display: v.display,
        feedback_generation: v.feedback_generation,
        interaction: Some(block).into(),
        ..Default::default()
    });
    Some(prefix)
}

impl VideoSender {
    pub fn is_idle(&self) -> bool {
        self.pending.is_none() && self.other_write.is_none()
    }

    pub fn can_start_video(&self, other_pending: bool) -> bool {
        self.is_idle() && (!other_pending || self.prefer_video)
    }

    pub fn can_start_other(&self, video_pending: bool) -> bool {
        self.other_write.is_none()
            && (matches!(self.pending, Some(Pending::Nearlink(_)))
                || matches!(&self.pending, Some(Pending::WebRTC { stream, .. }) if self.capacity_pending.is_some() && stream.has_media_channels())
                || self.is_idle() && (!video_pending || !self.prefer_video))
    }

    /// Estimates recent capacity from capture work and completed transport flushes.
    pub fn capacity_fps(&mut self) -> std::collections::HashMap<i32, u32> {
        let now = std::time::Instant::now();
        self.capacity.iter_mut().filter_map(|(&display, work)| {
            Some((display as i32, work.fps(now)?.min(crate::video_capacity::host::fps(display, now)?)))
        }).collect()
    }

    fn tap_sent(&mut self) {
        if let Some((display, start)) = self.capacity_pending.take() {
            self.capacity.entry(display).or_default().observe(std::time::Instant::now(), start.elapsed());
        }
        if self.pending_frames.is_empty() {
            return;
        }
        for pts in self.pending_frames.drain(..) {
            crate::video_instrument::tap(crate::video_instrument::Stage::Sent, pts, 0);
        }
    }

    pub async fn start(&mut self, stream: &mut Stream, message: Arc<Message>) -> ResultType<()> {
        self.start_ordered(stream, message, false).await
    }

    pub async fn start_ordered(&mut self, stream: &mut Stream, mut message: Arc<Message>, measure: bool) -> ResultType<()> {
        if !self.is_idle() {
            if self.other_write.is_none() && !matches!(message.union, Some(message::Union::VideoFrame(_))) {
                self.other_write = match (&self.pending, stream) {
                    (Some(Pending::Nearlink(_)), Stream::Nearlink(link)) => Some(link.queue_message(message.as_ref())?),
                    (Some(Pending::WebRTC { stream: rtc, .. }), _) if self.capacity_pending.is_some() && rtc.has_media_channels() => {
                        let mut writer = rtc.clone();
                        Some(Box::pin(async move { writer.send(message.as_ref()).await }))
                    }
                    _ => None,
                };
                if self.other_write.is_some() { return Ok(()); }
            }
            bail!("a video send is already pending");
        }
        self.capacity_pending = match &message.union {
            Some(message::Union::VideoFrame(vf)) => Some((vf.display as usize, std::time::Instant::now())),
            _ => None,
        };
        self.pending_frames = if crate::video_instrument::enabled() {
            crate::video_instrument::message_frame_pts(&message)
        } else {
            Vec::new()
        };
        let is_video = matches!(&message.union, Some(message::Union::VideoFrame(_)));
        let prefix = take_interaction(&mut message, stream.is_secured());
        match stream {
            Stream::Tcp(tcp) => {
                // Both encrypted records fit in one flush. Preserve the nonce order.
                let deadline =
                    (tcp.3 > 0).then(|| Box::pin(time::sleep(Duration::from_millis(tcp.3))));
                for part in prefix.iter().chain(std::iter::once(message.as_ref())) {
                    let mut bytes = part.write_to_bytes()?;
                    if let Some(key) = tcp.2.as_mut() {
                        bytes = key.enc(&bytes);
                    }
                    if tcp.3 > 0 {
                        time::timeout(Duration::from_millis(tcp.3), tcp.0.feed(bytes.into())).await??;
                    } else {
                        tcp.0.feed(bytes.into()).await?;
                    }
                }
                self.pending = Some(Pending::Tcp(deadline));
            }
            Stream::WebRTC(webrtc) => {
                let mut writer = webrtc.clone();
                // The task owns the non-cancel-safe fragment send. Losing a select race
                // only cancels waiting for its result, never the send itself.
                let task = tokio::spawn(async move { writer.send(message.as_ref()).await });
                self.pending = Some(Pending::WebRTC {
                    task,
                    stream: webrtc.clone(),
                });
            }
            Stream::Nearlink(link) if matches!(&message.union, Some(message::Union::VideoFrame(vf))
                if vf.latest_desktop || crate::desktop_blocks::regions::is_frame(vf)) => {
                let display = match &message.union {
                    Some(message::Union::VideoFrame(vf)) if crate::latest_desktop::independent_picture(vf) => Some(vf.display),
                    _ => None,
                };
                self.pending = Some(Pending::Nearlink(link.send_picture(message.as_ref(), display)?));
            }
            Stream::Nearlink(link) if is_video => {
                // Admission can wait for the peer to release byte credit. Poll
                // it alongside incoming input and decoder receipts, even for
                // ordinary predictive pictures with no interaction prefix.
                self.measure_transmission = measure;
                let full = if measure {
                    link.send_paced(message.as_ref())?
                } else {
                    link.queue_message(message.as_ref())?
                };
                let write: LaneWrite = if let Some(prefix) = prefix {
                    let first = link.queue_preview(&prefix)?;
                    Box::pin(async move {
                        first.await?;
                        full.await
                    })
                } else {
                    full
                };
                self.pending = Some(Pending::Nearlink(write));
            }
            Stream::Nearlink(_) => {
                stream.send(message.as_ref()).await?;
                self.tap_sent();
            }
            Stream::WebSocket(_) => {
                stream.send(message.as_ref()).await?;
                // This arm completes the send inside `start` and never produces an `Event::Sent`, so
                // T2 has to be recorded here. Leaving it to the shared completion point below would
                // drop every frame on the WebSocket transport -- an under-count that looks exactly
                // like a working measurement.
                self.tap_sent();
            }
        }
        self.prefer_video = !is_video;
        Ok(())
    }

    pub async fn next(&mut self, stream: &mut Stream) -> Event {
        let pending = self.pending.as_mut();
        let next = async {
            match pending {
                Some(Pending::Tcp(deadline)) => {
                    let Stream::Tcp(tcp) = stream else {
                        return Event::Sent(Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "video transport changed",
                        )
                        .into()));
                    };
                    poll_fn(|cx| {
                        if let Some(deadline) = deadline.as_mut() {
                            if deadline.as_mut().poll(cx).is_ready() {
                                return Poll::Ready(Event::Sent(Err(io::Error::new(
                                    io::ErrorKind::TimedOut,
                                    "video send timeout",
                                )
                                .into())));
                            }
                        }
                        // Poll both directions with the same task waker. Framed keeps a
                        // partially written message across cancellations of this future.
                        if let Poll::Ready(result) = Pin::new(&mut tcp.0).poll_flush(cx) {
                            return Poll::Ready(Event::Sent(result.map_err(Into::into)));
                        }
                        match Pin::new(&mut tcp.0).poll_next(cx) {
                            Poll::Ready(mut result) => {
                                if let Some(Ok(bytes)) = result.as_mut() {
                                    if let Some(key) = tcp.2.as_mut() {
                                        if let Err(error) = key.dec(bytes) {
                                            return Poll::Ready(Event::Received(Some(Err(error))));
                                        }
                                    }
                                }
                                Poll::Ready(Event::Received(result))
                            }
                            Poll::Pending => Poll::Pending,
                        }
                    })
                    .await
                }
                Some(Pending::Nearlink(write)) => {
                    tokio::select! {
                        result = write => Event::Sent(result),
                        result = stream.next() => Event::Received(result),
                    }
                }
                Some(Pending::WebRTC { task, .. }) => {
                    tokio::select! {
                        result = task => Event::Sent(result.map_err(hbb_common::anyhow::Error::from).and_then(|result| result)),
                        result = stream.next() => Event::Received(result),
                    }
                }
                None => Event::Received(stream.next().await),
            }
        };
        let event = if let Some(control) = self.other_write.as_mut() {
            tokio::select! {
                result = control => {
                    self.other_write = None;
                    return Event::Sent(result);
                }
                event = next => event,
            }
        } else {
            next.await
        };
        if let Event::Sent(result) = &event {
            // T2 is recorded only on success: `Sent(Err)` means the frame never reached the socket,
            // and counting it as sent would hide a real send failure inside the transit time.
            if result.is_ok() {
                self.tap_sent();
            }
            self.pending_frames.clear();
            self.pending = None;
            if std::mem::take(&mut self.measure_transmission) && result.is_ok() {
                return Event::PictureTransmitted;
            }
        }
        event
    }
}

impl Drop for VideoSender {
    fn drop(&mut self) {
        if let Some(Pending::WebRTC { task, stream }) = self.pending.as_ref() {
            // A partially sent logical message cannot be followed by another message.
            // This guard only runs when abandoning the session with a send in flight.
            stream.close_detached();
            task.abort();
        }
    }
}

#[cfg(test)]
#[path = "video_sender_tests.rs"]
mod tests;
