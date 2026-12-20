//! Backpressure at the local socket, before a separate forward can build a
//! multi-megabyte queue alongside the same viewer's interactive pictures.
use super::{video_service, AuthConnType, AUTHED_CONNS};
use hbb_common::{
    bail,
    bytes::{Bytes, BytesMut},
    futures::{Stream, StreamExt},
    ResultType,
};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Outbound {
    pending: BytesMut,
    viewer: Option<(Instant, Option<i32>)>,
}

impl Outbound {
    pub(super) fn credit(&mut self, peer: &str, queued: usize) -> usize {
        if peer.is_empty() || crate::server::usage_limit::ActiveSessionGuard::active_sessions() == 0
        {
            self.viewer = None;
            return usize::MAX;
        }
        // A transfer can predate a desktop or survive a reconnect. Refresh
        // its association only on activity and never nest the two locks.
        let id = match self.viewer {
            Some((at, id)) if at.elapsed() < Duration::from_millis(250) => id,
            _ => {
                let id = AUTHED_CONNS
                    .lock()
                    .unwrap()
                    .iter()
                    .rev()
                    .find(|c| c.conn_type == AuthConnType::Remote && c.session_key.peer_id == peer)
                    .map(|c| c.conn_id);
                self.viewer = Some((Instant::now(), id));
                id
            }
        };
        let Some(id) = id else { return usize::MAX };
        video_service::VIDEO_QOS
            .lock()
            .unwrap()
            .forwarding_window(id)
            .saturating_sub(queued)
    }

    // This is a raw byte stream. Keep at most one socket read, split it
    // without copying, and never issue another read until it has drained.
    pub(super) async fn next<S>(&mut self, source: &mut S, credit: usize) -> ResultType<Bytes>
    where
        S: Stream<Item = std::io::Result<BytesMut>> + Unpin,
    {
        debug_assert_ne!(credit, 0);
        if self.pending.is_empty() {
            let Some(chunk) = source.next().await else {
                bail!("Forward reset by the peer")
            };
            self.pending = chunk?;
        }
        let n = self.pending.len().min(credit);
        Ok(self.pending.split_to(n).freeze())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::{futures::stream, tokio};

    #[tokio::test]
    async fn changing_credit_preserves_the_entire_byte_stream_before_eof() {
        let mut tx = Outbound::default();
        let mut source = stream::iter([
            Ok(BytesMut::from(&b"abcdefgh"[..])),
            Ok(BytesMut::from(&b"ij"[..])),
        ]);
        for (credit, wanted) in [(3, "abc"), (1, "d"), (usize::MAX, "efgh"), (8, "ij")] {
            assert_eq!(
                tx.next(&mut source, credit).await.unwrap().as_ref(),
                wanted.as_bytes()
            );
        }
        assert!(tx.next(&mut source, 3).await.is_err());
    }
}
