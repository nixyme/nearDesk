//! Resource ownership for one reliable stream. A frame keeps its reservation while queued and
//! while awaiting acknowledgement; moving it between those states cannot reopen the budget.

use bytes::Bytes;
use std::sync::Arc;
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub(super) struct SendBudget {
    bytes: Arc<Semaphore>,
    frames: Arc<Semaphore>,
}

impl SendBudget {
    pub(super) fn new(bytes: usize, frames: usize) -> Self {
        Self {
            bytes: Arc::new(Semaphore::new(bytes)),
            frames: Arc::new(Semaphore::new(frames)),
        }
    }

    /// Bytes still free in the budget. The total is a compile-time constant of the stream, so
    /// the difference is the payload queued or awaiting acknowledgement.
    pub(super) fn available_bytes(&self) -> usize {
        self.bytes.available_permits()
    }

    /// The caller selects this future against cancellation and its send deadline. Dropping a
    /// pending reservation releases any permits it has already acquired.
    pub(super) async fn reserve(&self, bytes: u32) -> FrameReservation {
        let frame = self
            .frames
            .clone()
            .acquire_owned()
            .await
            .expect("budget is never closed");
        let bytes = self
            .bytes
            .clone()
            .acquire_many_owned(bytes)
            .await
            .expect("budget is never closed");
        FrameReservation {
            _bytes: bytes,
            _frame: frame,
        }
    }
}

pub(super) struct FrameReservation {
    _bytes: OwnedSemaphorePermit,
    _frame: OwnedSemaphorePermit,
}

impl FrameReservation {
    pub(super) fn frame(self, data: Bytes) -> OutboundFrame {
        OutboundFrame {
            data,
            replaceable_display: None,
            expires: None,
            _reservation: self,
            first_sent: None,
        }
    }
}

pub(super) struct OutboundFrame {
    pub(super) data: Bytes,
    pub(super) replaceable_display: Option<i32>,
    pub(super) expires: Option<std::time::Instant>,
    pub(super) first_sent: Option<tokio::sync::oneshot::Sender<()>>,
    _reservation: FrameReservation,
}

/// Either worker exiting (including unwinding) ends the stream and wakes the other worker.
/// Construct before spawning so a spawn failure also cancels any worker already started.
pub(super) struct CancelOnDrop(pub(super) CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Only called on the dedicated reader thread. Channel futures and cancellation need no Tokio
/// runtime: this parks the worker until there is capacity or shutdown, without polling or making
/// a full channel prevent the stream from closing.
pub(super) fn deliver<T>(tx: &mpsc::Sender<T>, value: T, cancel: &CancellationToken) -> bool {
    if cancel.is_cancelled() {
        return false;
    }
    let value = match tx.try_send(value) {
        Ok(()) => return true,
        Err(mpsc::error::TrySendError::Closed(_)) => return false,
        Err(mpsc::error::TrySendError::Full(value)) => value,
    };
    futures::executor::block_on(async {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => false,
            result = tx.send(value) => result.is_ok(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn bytes_and_frame_count_are_independent_limits() {
        let budget = SendBudget::new(10, 2);
        let large = budget.reserve(9).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(20), budget.reserve(2))
                .await
                .is_err()
        );
        // Cancelling that wait must release its frame slot.
        let small = budget.reserve(1).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(20), budget.reserve(0))
                .await
                .is_err()
        );
        drop((large, small));
        let _all = tokio::time::timeout(Duration::from_secs(1), budget.reserve(10))
            .await
            .unwrap();
    }

    #[test]
    fn cancellation_wakes_a_worker_blocked_on_a_full_channel() {
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send(1).unwrap();
        let cancel = CancellationToken::new();
        let worker_cancel = cancel.clone();
        let worker = std::thread::spawn(move || deliver(&tx, 2, &worker_cancel));
        cancel.cancel();
        assert!(!worker.join().unwrap());
        assert_eq!(rx.try_recv().unwrap(), 1);
        assert!(rx.try_recv().is_err());
    }
}
