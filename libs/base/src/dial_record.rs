//! Structured outcome for nearLink dial attempts (task 23 鈶?.
//!
//! The engine classifies a failure, but the app used to flatten it into an `anyhow` string, so a
//! later diagnosis could not tell "symmetric NAT" from "no IPv6 here". This module writes one
//! record per attempt in the same store the strategy layer reads: environment 鈫?technique 鈫?//! outcome 鈫?elapsed.
//!
//! The environment is deliberately conservative: the transport neither resolves the ISP nor
//! proves IPv6 usable, so the record lands in the "unknown/unusable" bucket instead of claiming a
//! network identity it did not measure.

use nearlink_strategy::{now_iso8601, NetworkEnvironment, Outcome, PluginId, RecordStore};
use std::net::SocketAddr;
use std::time::Duration;

/// The technique name a direct nearLink dial is recorded under.
const TECHNIQUE: &str = "nearDesk-direct";

/// Record one dial attempt. Never panics and never blocks the caller on a write failure: a failed
/// bookkeeping write must not turn a successful connection into an error.
pub fn record_dial(candidates: &[SocketAddr], success: bool, elapsed: Duration) {
    let environment = NetworkEnvironment {
        local_addresses: candidates.to_vec(),
        ipv6_usable: false,
        isp: None,
    };
    let plugin = PluginId::new(TECHNIQUE, "1.5");
    let outcome = if success {
        Outcome::Success
    } else {
        Outcome::Failure
    };
    let mut store = RecordStore::load_default();
    store.note(
        &environment,
        &plugin,
        outcome,
        Some(elapsed),
        &now_iso8601(),
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_dial_outcome_is_written_into_the_strategy_store() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("dial-record-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("NEARLINK_DATA_DIR", &dir);
        super::record_dial(
            &["127.0.0.1:21115".parse().expect("addr")],
            false,
            std::time::Duration::from_millis(120),
        );
        let records = dir.join("strategy").join("records.json");
        let written = records.is_file();
        let body = std::fs::read_to_string(&records).unwrap_or_default();
        std::env::remove_var("NEARLINK_DATA_DIR");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(written, "records.json must be written at {}", records.display());
        assert!(body.contains("nearDesk-direct"), "the technique must be named: {body}");
    }
}
