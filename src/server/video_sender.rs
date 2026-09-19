use base::message_proto::Message;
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
}

impl VideoSender {
    pub fn is_idle(&self) -> bool {
        self.pending.is_none()
    }

    pub async fn start(&mut self, stream: &mut Stream, message: Arc<Message>) -> ResultType<()> {
        if !self.is_idle() {
            bail!("a video send is already pending");
        }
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
            Stream::WebSocket(_) => stream.send(message.as_ref()).await?,
        }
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
        if matches!(event, Event::Sent(_)) {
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
