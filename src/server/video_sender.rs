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

pub(super) enum Event {
    Received(Option<io::Result<BytesMut>>),
    Sent(ResultType<()>),
}

enum Pending {
    Tcp(Option<Pin<Box<Sleep>>>),
    WebRTC {
        task: JoinHandle<ResultType<()>>,
        stream: WebRTCStream,
    },
}

#[derive(Default)]
pub(super) struct VideoSender {
    pending: Option<Pending>,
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

impl VideoSender {
    pub fn is_idle(&self) -> bool {
        self.pending.is_none()
    }

    pub fn can_start_video(&self, other_pending: bool) -> bool {
        self.is_idle() && (!other_pending || self.prefer_video)
    }

    pub fn can_start_other(&self, video_pending: bool) -> bool {
        self.is_idle() && (!video_pending || !self.prefer_video)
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
        if !self.is_idle() {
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
        match stream {
            Stream::Tcp(tcp) => {
                let mut bytes = message.write_to_bytes()?;
                if let Some(key) = tcp.2.as_mut() {
                    bytes = key.enc(&bytes);
                }
                // Feed exactly one whole encrypted message. The session polls its flush
                // alongside incoming input; no framing or cipher counters leave the stream.
                let deadline =
                    (tcp.3 > 0).then(|| Box::pin(time::sleep(Duration::from_millis(tcp.3))));
                if tcp.3 > 0 {
                    time::timeout(Duration::from_millis(tcp.3), tcp.0.feed(bytes.into())).await??;
                } else {
                    tcp.0.feed(bytes.into()).await?;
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
            // The nearlink transport completes the send here, like WebSocket: there is no separate
            // flush to wait for, because a link's send is one datagram per chunk into a socket.
            // T2 is recorded the same way as for the other transports, so the pipeline accounting does
            // not develop a hole on whichever transport happens to be in use.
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
        let event = match self.pending.as_mut() {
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
            Some(Pending::WebRTC { task, .. }) => {
                tokio::select! {
                    result = task => Event::Sent(result.map_err(hbb_common::anyhow::Error::from).and_then(|result| result)),
                    result = stream.next() => Event::Received(result),
                }
            }
            None => Event::Received(stream.next().await),
        };
        if let Event::Sent(result) = &event {
            // T2 is recorded only on success: `Sent(Err)` means the frame never reached the socket,
            // and counting it as sent would hide a real send failure inside the transit time.
            if result.is_ok() {
                self.tap_sent();
            }
            self.pending_frames.clear();
            self.pending = None;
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
