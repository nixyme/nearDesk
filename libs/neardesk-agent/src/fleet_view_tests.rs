use super::*;

fn source(cursor: Option<Cursor>) -> Source {
    Source {
        peer: "bench".into(),
        request_id: "capture-1".into(),
        cursor,
    }
}
fn response(offset: usize, end: usize) -> Value {
    let bytes = &b"abcdef"[offset..end];
    json!({"request_id":"capture-1","fingerprint":"a".repeat(64),"state":"running","kind":"serial", "verified":false,
        "stdout":{"offset":offset,"next_offset":end,"available_bytes":6,"data_hex":hex::encode(bytes),"text":String::from_utf8_lossy(bytes)},
        "stderr":{"offset":0,"next_offset":0,"available_bytes":0,"data_hex":"","text":""},
        "stdout_total_bytes":6,"stderr_total_bytes":0,"stdout_truncated":false,"stderr_truncated":false})
}

#[test]
fn observation_cursors_replay_without_skipping_bytes_and_report_backlog() {
    let first = observation(&source(None), "host-key", response(0, 2), 2).unwrap();
    assert_eq!(first["has_output"], true);
    assert_eq!(first["more_available"], true);
    let cursor: Cursor = serde_json::from_value(first["cursor"].clone()).unwrap();
    assert_eq!(cursor.stdout_offset, 2);
    let resumed = source(Some(cursor));
    let second = observation(&resumed, "host-key", response(2, 6), 4).unwrap();
    assert_eq!(second["data"]["stdout"]["text"], "cdef");
    assert_eq!(second["more_available"], false);
    assert_eq!(
        second,
        observation(&resumed, "host-key", response(2, 6), 4).unwrap()
    );
    let cursor = serde_json::from_value(second["cursor"].clone()).unwrap();
    let empty = observation(&source(Some(cursor)), "host-key", response(6, 6), 4).unwrap();
    assert_eq!(empty["status"], "ok");
    assert_eq!(empty["has_output"], false);
    assert_eq!(empty["task_state"], "running");
}

#[test]
fn changed_sessions_corrupt_offsets_and_truncated_output_are_explicit() {
    let initial = observation(&source(None), "key", response(0, 2), 2).unwrap();
    let cursor = serde_json::from_value(initial["cursor"].clone()).unwrap();
    let mut changed = response(2, 4);
    changed["fingerprint"] = json!("b".repeat(64));
    assert_eq!(
        observation(&source(Some(cursor)), "key", changed, 2)
            .unwrap_err()
            .0,
        "cursor_mismatch"
    );
    for key in ["offset", "next_offset", "available_bytes"] {
        let mut bad = response(0, 2);
        bad["stdout"][key] = json!(1);
        assert_eq!(
            observation(&source(None), "key", bad, 2).unwrap_err().0,
            "invalid_response"
        );
    }
    let mut lost = response(0, 2);
    lost["stdout_truncated"] = json!(true);
    lost["state"] = json!("completion_unknown");
    let view = observation(&source(None), "key", lost, 2).unwrap();
    assert_eq!(view["truncated"], true);
    assert_eq!(view["task_state"], "completion_unknown");
}

#[test]
fn batches_are_parallel_bounded_and_preserve_source_order() {
    let active = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);
    let rows = batch(&(0..20).collect::<Vec<_>>(), 1000, |index, _| {
        let current = active.fetch_add(1, Ordering::SeqCst) + 1;
        peak.fetch_max(current, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(10));
        active.fetch_sub(1, Ordering::SeqCst);
        json!(index)
    });
    assert_eq!(rows, (0..20).map(|n| json!(n)).collect::<Vec<_>>());
    assert!((2..=WORKERS).contains(&peak.load(Ordering::SeqCst)));
    let rows = batch(&(0..20).collect::<Vec<_>>(), 1, |_, left| {
        if left.is_zero() {
            return json!("expired");
        }
        std::thread::sleep(Duration::from_millis(5));
        json!("queried")
    });
    assert_eq!(rows.len(), 20);
    assert_eq!(rows.last().unwrap(), "expired");
}


#[test]
fn preflight_resolves_exact_configuration_without_connecting_other_hosts() {
    use std::{collections::BTreeMap, sync::Arc};
    let directory = std::env::temp_dir().join(format!("preflight-{}", crate::diagnostics::instance()));
    std::fs::create_dir(&directory).unwrap_or_else(|e|panic!("create {directory:?}: {e}"));
    let called = Arc::new(AtomicUsize::new(0));
    let counter = called.clone();
    let peer = crate::native::Peer { id:"123456789".into(), public_key:hex::encode([1;32]), agent_port:41120 };
    let remote = crate::Remote { route:crate::Route::Native { peer, connector:Arc::new(move |_,_| {
        counter.fetch_add(1,Ordering::SeqCst);
        Err("NearDesk login refused: Failed to access remote 127.0.0.1:41120".into())
    }) }, key:[1;32], identity:nearlink_sdk::Identity::generate(), connect_timeout:Duration::from_secs(1),
        session:Mutex::new(None),control:Mutex::new(None) };
    let tools = FileTools::new(BTreeMap::from([("bench".into(),Arc::new(remote))]),directory.clone(),BTreeMap::new(),None,"test".into()).unwrap();
    let missing = preflight(&tools,&json!({"peer":"other"})).unwrap();
    assert_eq!(missing["diagnostic"]["code"],"target_not_configured");
    assert_eq!(called.load(Ordering::SeqCst),0);
    let failed = preflight(&tools,&json!({"peer":"bench"})).unwrap();
    assert_eq!(failed["peer_id"],"123456789");
    assert_eq!(failed["diagnostic"]["code"],"agent_endpoint_unavailable");
    assert_eq!(failed["authorization"]["state"],"not_verified");
    assert_eq!(called.load(Ordering::SeqCst),1);
    std::fs::remove_dir_all(directory).unwrap();
}
