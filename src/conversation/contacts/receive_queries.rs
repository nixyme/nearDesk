use crate::ipc::{self, Data};
use hbb_common::tokio::{self, sync::mpsc, time};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

type Rates = BTreeMap<String, super::ReceiveProgress>;
static REQUESTS: OnceLock<Queries> = OnceLock::new();

#[derive(Default)]
struct Sample {
    rates: Option<Rates>,
    sampled: Option<Instant>,
    pending: bool,
}

const SAMPLE_LIFETIME: Duration = Duration::from_secs(6);

struct Queries {
    requests: mpsc::Sender<String>,
    samples: Arc<Mutex<BTreeMap<String, Sample>>>,
}

impl Queries {
    // A transfer receipt is already on disk. Never hold its snapshot for speed telemetry.
    fn latest(&self, peer: &str, now: Instant) -> Option<Rates> {
        let mut samples = self.samples.lock().unwrap();
        samples.retain(|_, sample| {
            sample.pending || sample.sampled.is_some_and(|at| now.saturating_duration_since(at) < SAMPLE_LIFETIME)
        });
        let sample = samples.entry(peer.to_owned()).or_default();
        let age = sample.sampled.map(|at| now.saturating_duration_since(at));
        if !sample.pending && age.map_or(true, |age| age >= Duration::from_millis(500)) {
            sample.pending = self.requests.try_send(peer.to_owned()).is_ok();
        }
        sample.rates.as_ref().filter(|_| age.is_some_and(|age| age < SAMPLE_LIFETIME)).cloned()
    }
}

// All contact windows share the UI status runtime and one local CM pipe while transfers run.
pub(crate) fn start() {
    REQUESTS.get_or_init(|| {
        let (requests, mut rx) = mpsc::channel::<String>(8);
        let queries = Queries { requests, samples: Arc::default() };
        let samples = Arc::clone(&queries.samples);
        tokio::spawn(async move {
            let mut cm = None;
            loop {
                let request = if cm.is_some() {
                    match time::timeout(Duration::from_secs(8), rx.recv()).await {
                        Ok(request) => request,
                        Err(_) => {
                            cm = None;
                            continue;
                        }
                    }
                } else {
                    rx.recv().await
                };
                let Some(peer) = request else { break };
                if cm.is_none() {
                    cm = ipc::connect(200, "_cm").await.ok();
                }
                let rates = if let Some(pipe) = cm.as_mut() {
                    time::timeout(Duration::from_millis(250), async {
                        pipe.send(&Data::ContactReceiveProgress(peer.clone(), None))
                            .await
                            .ok()?;
                        while let Some(data) = pipe.next().await.ok()? {
                            if let Data::ContactReceiveProgress(host, rates) = data {
                                return (host == peer).then_some(rates).flatten();
                            }
                        }
                        None
                    })
                    .await
                    .ok()
                    .flatten()
                } else {
                    None
                };
                if rates.is_none() {
                    cm = None;
                }
                samples.lock().unwrap().insert(peer, Sample {
                    rates, sampled: Some(Instant::now()), pending: false,
                });
            }
        });
        queries
    });
}

pub(super) fn query(peer: &str) -> Option<Rates> {
    REQUESTS.get()?.latest(peer, Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_return_while_speed_replies_are_pending() {
        let (requests, mut rx) = mpsc::channel(1);
        let queries = Queries { requests, samples: Arc::default() };
        let now = Instant::now();
        assert_eq!(queries.latest("one", now), None);
        assert_eq!(queries.latest("two", now), None); // Full queue cannot hold up this snapshot.
        assert_eq!(rx.try_recv().unwrap(), "one");
        assert_eq!(queries.latest("one", now), None);
        assert!(rx.try_recv().is_err()); // A second window shares the outstanding request.
        assert_eq!(queries.latest("two", now), None);
        assert_eq!(rx.try_recv().unwrap(), "two");

        let rates = Rates::from([("file".to_owned(), super::super::ReceiveProgress { bps: 8192, finished: 16_384 })]);
        queries.samples.lock().unwrap().insert("one".into(), Sample {
            rates: Some(rates.clone()), sampled: Some(now), pending: false,
        });
        assert_eq!(queries.latest("one", now), Some(rates.clone()));
        assert!(rx.try_recv().is_err());
        assert_eq!(queries.latest("one", now + Duration::from_secs(2)), Some(rates));
        assert_eq!(rx.try_recv().unwrap(), "one");
        assert_eq!(queries.latest("one", now + SAMPLE_LIFETIME), None);
        assert!(rx.try_recv().is_err());
    }
}
