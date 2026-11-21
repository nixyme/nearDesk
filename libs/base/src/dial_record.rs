//! Structured outcome for nearLink dial attempts (task 23 ②).
//!
//! The engine classifies a failure, but the app used to flatten it into an `anyhow` string, so a
//! later diagnosis could not tell "symmetric NAT" from "no IPv6 here". This module writes one
//! record per attempt in the same store the strategy layer reads: environment → technique →
//! outcome → elapsed.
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
