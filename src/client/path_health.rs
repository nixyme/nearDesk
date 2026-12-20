//! The desktop read loop can be parked inside a backpressured write. Poll a
//! second future beside the entire loop, never cancel an individual record and
//! then try to keep using its cipher. Only an authenticated desktop arms it.
use super::Data;
use base::message_proto::{Message, TestDelay};
use hbb_common::tokio::{
    self,
    sync::mpsc,
    time::{self, Duration},
};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
pub(super) struct Health(AtomicUsize);

// The old round is being discarded, including any inputs queued on the
// blocked write. A user close in that queue always wins over recovery.
pub(super) fn close_requested(rx: &mut mpsc::UnboundedReceiver<Data>) -> bool {
    (0..rx.len()).any(|_| matches!(rx.try_recv(), Ok(Data::Close)))
}

impl Health {
    #[cfg(windows)]
    pub fn armed(&self) -> bool {
        self.0.load(Ordering::Relaxed) != 0
    }

    pub fn progress(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    pub fn disarm(&self) {
        self.0.store(0, Ordering::Relaxed);
    }

    pub async fn guard(
        &self,
        io: impl std::future::Future<Output = ()>,
        sender: &mpsc::UnboundedSender<Data>,
        id: &str,
        pin: Option<&[u8]>,
    ) -> bool {
        let watch = self.watch(sender, || async {
            #[cfg(windows)]
            if let Some(key) = pin {
                return crate::agent_bridge::standby::probe(id, key).await;
            }
            let _ = (id, pin);
            false
        });
        tokio::select! {
            biased;
            _ = io => false,
            _ = watch => true,
        }
    }

    async fn watch<F: std::future::Future<Output = bool>>(
        &self,
        sender: &mpsc::UnboundedSender<Data>,
        check: impl Fn() -> F,
    ) {
        let mut last = 0;
        let mut silent = 0;
        let mut ready = false;
        loop {
            // No catch-up ticks on resume from sleep. Give the primary a chance
            // to deliver buffered packets before considering a fresh route.
            time::sleep(Duration::from_secs(1)).await;
            let current = self.0.load(Ordering::Relaxed);
            if current == 0 || current != last {
                last = current;
                silent = 0;
                ready = false;
                continue;
            }
            silent += 1;
            if matches!(silent, 2 | 4 | 6) {
                let mut probe = Message::new();
                probe.set_test_delay(TestDelay {
                    from_client: true,
                    time: silent,
                    ..Default::default()
                });
                let _ = sender.send(Data::Message(probe));
            }
            if silent == 3 {
                ready = time::timeout(Duration::from_millis(900), check())
                    .await
                    .unwrap_or(false);
            }
            if silent >= 8 || ready && silent >= 4 {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::Instant;

    #[test]
    fn queued_close_wins_over_restart_after_a_blocked_write() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(Data::Message(Message::new())).unwrap();
        tx.send(Data::Close).unwrap();
        assert!(close_requested(&mut rx));
        assert!(!close_requested(&mut rx));
    }

    #[tokio::test(start_paused = true)]
    async fn a_blocked_send_cannot_hide_outage_and_only_a_proven_alternative_shortens_grace() {
        for (verified, seconds, probes) in [(true, 5, 2), (false, 9, 3)] {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let health = Health::default();
            health.progress();
            let at = Instant::now();
            health.watch(&tx, || async { verified }).await;
            assert_eq!(at.elapsed(), Duration::from_secs(seconds));
            assert_eq!(rx.len(), probes);
            while let Ok(item) = rx.try_recv() {
                assert!(matches!(item, Data::Message(m) if m.test_delay().from_client));
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn login_close_and_a_recovering_primary_never_trigger_a_second_login() {
        let health = Health::default();
        let (tx, _rx) = mpsc::unbounded_channel();
        let primary = async {
            time::sleep(Duration::from_secs(45)).await;
            for _ in 0..10 {
                health.progress();
                time::sleep(Duration::from_millis(3500)).await;
            }
            health.disarm();
            time::sleep(Duration::from_secs(20)).await;
        };
        tokio::select! {
            _ = health.watch(&tx, || async { true }) => panic!("healthy connection was evicted"),
            _ = primary => (),
        }
    }
}
