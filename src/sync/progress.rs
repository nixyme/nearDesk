use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
        OnceLock,
    },
    time::{Duration, Instant},
};

/// Network counters measure payload. Staged bytes also include verified local block copies.
#[derive(Debug, Default)]
pub struct TransferProgress {
    uploaded: AtomicU64,
    downloaded: AtomicU64,
    staged: AtomicU64,
    total: OnceLock<u64>,
}

impl TransferProgress {
    pub(super) fn upload(&self, bytes: usize) {
        self.uploaded.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub(super) fn download(&self, bytes: usize) {
        self.downloaded.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub(super) fn totals(&self) -> (u64, u64) {
        (
            self.uploaded.load(Ordering::Relaxed),
            self.downloaded.load(Ordering::Relaxed),
        )
    }

    pub(super) fn plan(&self, bytes: u64) {
        self.total.get_or_init(|| bytes);
    }

    pub(super) fn stage(&self, bytes: u64) {
        self.staged.fetch_add(bytes, Ordering::Relaxed);
    }

    pub(super) fn file_bytes(&self) -> (u64, Option<u64>) {
        (self.staged.load(Ordering::Relaxed), self.total.get().copied())
    }

    /// The FFI thread already waits for this worker. Sampling here reports stalls without
    /// putting a timer or a UI callback on the network thread.
    pub fn wait(&self, result: Receiver<String>, notify: impl FnMut(u64, u64, u64, Option<u64>)) -> String {
        self.wait_with_interval(result, Duration::from_millis(250), notify)
    }

    fn wait_with_interval(
        &self,
        result: Receiver<String>,
        interval: Duration,
        mut notify: impl FnMut(u64, u64, u64, Option<u64>),
    ) -> String {
        let start = Instant::now();
        let mut previous = start;
        let mut last = (0, 0);
        let mut last_sample = (0, 0, 0, None);
        loop {
            match result.recv_timeout(interval) {
                Ok(report) => {
                    let (up, down) = self.totals();
                    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&report) else {
                        return report;
                    };
                    if let Some(object) = value.as_object_mut() {
                        let (staged, total) = self.file_bytes();
                        object.insert("staged_bytes".into(), staged.into());
                        object.insert("total_bytes".into(), total.into());
                        object.insert("uploaded_bytes".into(), up.into());
                        object.insert("downloaded_bytes".into(), down.into());
                        object.insert(
                            "elapsed_ms".into(),
                            (start.elapsed().as_millis() as u64).into(),
                        );
                    }
                    return value.to_string();
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return r#"{"error":"sync worker closed"}"#.into()
                }
                Err(RecvTimeoutError::Timeout) => {
                    let now = Instant::now();
                    let current = self.totals();
                    let elapsed = (now - previous).as_secs_f64();
                    let rate = |bytes: u64| (bytes as f64 / elapsed).round() as u64;
                    let (staged, total) = self.file_bytes();
                    let upload = rate(current.0 - last.0);
                    let download = rate(current.1 - last.1);
                    let sample = (upload, download, staged, total);
                    if sample != last_sample {
                        notify(upload, download, staged, total);
                        last_sample = sample;
                    }
                    last = current;
                    previous = now;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ready_receipt_finishes_without_another_speed_sample() {
        let progress = TransferProgress::default();
        progress.plan(512);
        progress.stage(512);
        progress.download(512);
        let (sender, receiver) = std::sync::mpsc::channel();
        sender.send(r#"{"received":1}"#.into()).unwrap();
        let report = progress.wait(receiver, |_, _, _, _| panic!("progress after completion"));
        let value: serde_json::Value = serde_json::from_str(&report).unwrap();
        assert_eq!(value["received"], 1);
        assert_eq!(value["staged_bytes"], 512);
        assert_eq!(value["downloaded_bytes"], 512);
    }

    #[test]
    fn samples_directions_independently_and_a_stall_clears_the_speed() {
        let progress = TransferProgress::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        assert_eq!(progress.file_bytes(), (0, None));
        progress.plan(131_072);
        progress.upload(65_536);
        progress.stage(65_536);
        let mut samples = Vec::new();
        let result = progress.wait_with_interval(receiver, Duration::from_millis(5), |up, down, staged, total| {
            assert_eq!(total, Some(131_072));
            assert_eq!(staged, if samples.is_empty() { 65_536 } else { 131_072 });
            samples.push((up, down));
            match samples.len() {
                1 => {
                    progress.download(32_768);
                    progress.stage(65_536);
                }
                3 => sender.send(r#"{"bytes":98304}"#.into()).unwrap(),
                _ => {}
            }
        });
        assert!(matches!(samples.as_slice(), [(u, 0), (0, d), (0, 0)] if *u > 0 && *d > 0));
        let report: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(report["uploaded_bytes"], 65_536);
        assert_eq!(report["downloaded_bytes"], 32_768);
        assert_eq!(report["bytes"], 98_304);
        assert_eq!(report["staged_bytes"], 131_072);
        assert_eq!(report["total_bytes"], 131_072);
        assert!(report["elapsed_ms"].as_u64().unwrap() >= 15);
    }
}
