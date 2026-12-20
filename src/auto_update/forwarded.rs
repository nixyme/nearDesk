//! User inbox -> authenticated local IPC -> service-owned immutable update store.
use hbb_common::{log, tokio::runtime::Runtime};
use neardesk_update::{checked_path, Arrival, IpcPush, Lease, Result, Store, IPC_PUSH_BLOCK};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Runs on a blocking IPC worker, after coordinator::accept authenticated this as a managed
/// service command. Unprivileged caller paths never enter the privileged process.
pub(super) fn accept(request: IpcPush) -> std::result::Result<String, String> {
    super::ensure_enabled(false).map_err(|e| e.to_string())?;
    // A user click takes priority over the next incoming block. Do not
    // contend for the store with local activation or publish a new target
    // after a manual request has pinned its reviewed digest.
    let _handoff = super::HANDOFF.lock().unwrap();
    if matches!(request, IpcPush::Finish { .. }) && super::host::pending_request().map_err(|e| e.to_string())?.is_some()
        && super::host::action_result().map_err(|e| e.to_string())?.is_some_and(|r| r["manual"] == true && r["state"] == "queued") {
        return Err("a host installation is pending".into());
    }
    let store = super::open_store().map_err(|e| e.to_string())?;
    let result = neardesk_update::receive_ipc_push(
        &store,
        request,
        &super::platform(),
        super::HOST_VERSION,
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_secs(),
    )
    .map_err(|e| e.to_string())?;
    drop(store);
    drop(_handoff);
    if result["staged"] == true {
        super::notify_staged();
    }
    Ok(result.to_string())
}

pub(super) fn ingest(
    root: &Path,
    store: &Store,
    rpc: &Runtime,
) -> Result<super::incoming::Ingested> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(error) => return Err(error.into()),
    };
    let _lease = Lease::acquire(&checked_path(root, ".handoff.lock")?)?;
    let mut outcome = super::incoming::Ingested::default();
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !name.eq_ignore_ascii_case("accepted") && !name.eq_ignore_ascii_case("rejected") {
            names.push(name);
        }
    }
    names.sort();
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    for name in names {
        let path = checked_path(root, &name)?;
        let arrival = Arrival::open(&path, &super::platform(), now).and_then(|arrival| {
            arrival.release().compatible_with(super::HOST_VERSION, 1)?;
            if store.is_rejected(arrival.release().manifest().sequence)? {
                return Err("release is quarantined on this machine".into());
            }
            // A sequence this store already passed can never stage. Retiring it here stops the
            // whole IPC transfer from being retried on every local cadence.
            if !store.advances_seen(arrival.release())? {
                return Err(
                    "release is older than or conflicts with this machine's observed sequence"
                        .into(),
                );
            }
            Ok(arrival)
        });
        let arrival = match arrival {
            Ok(arrival) => arrival,
            Err(error) => {
                let reason = error.to_string();
                super::incoming::retire(root, &path, "rejected", &reason)?;
                record_event(super::incoming::signal_event(
                    "blocked", &name, None, &reason,
                ));
                outcome.rejected.push(name);
                continue;
            }
        };
        // Authenticate once per handoff. A lost reply invalidates this stream
        // only; replay the same idempotent block on a new connection.
        let mut connection = None;
        let epoch = super::DOWNLOAD_EPOCH.load(std::sync::atomic::Ordering::Acquire);
        let result = forward(&path, &arrival, &mut |request| {
            let command = crate::ipc::Data::UpdateCommand(super::coordinator::Command::Import { request });
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if epoch != super::DOWNLOAD_EPOCH.load(std::sync::atomic::Ordering::Acquire) {
                    return Err("update handoff yielded to a user action".into());
                }
                let reply = rpc.block_on(async {
                    let stream = match &mut connection {
                        Some(current) => current,
                        None => connection.insert(crate::ipc::connect(1000, "").await.map_err(|e| e.to_string())?),
                    };
                    super::coordinator::exchange(stream, &command).await
                });
                match reply {
                    Ok(reply) => return Ok(serde_json::from_str(&reply)?),
                    Err(error) if Instant::now() >= deadline => return Err(error),
                    Err(_) => {
                        connection = None;
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        });
        if let Err(error) = result {
            // A busy/restarting service is retried by the existing local cadence. It may
            // already have staged the release when its acknowledgment was lost.
            log::debug!("local update handoff deferred: {error}");
            continue;
        }
        super::record_download(arrival.release());
        super::incoming::retire(
            root,
            &path,
            "accepted",
            "staged by the managed update service",
        )?;
        let manifest = arrival.release().manifest();
        record_event(super::incoming::signal_event(
            "progress",
            &name,
            Some((manifest.sequence, manifest.version.clone())),
            &format!(
                "signed release {} (sequence {}) staged by the managed update service",
                manifest.version, manifest.sequence
            ),
        ));
        outcome.accepted.push(name);
    }
    Ok(outcome)
}

fn forward(
    path: &Path,
    arrival: &Arrival,
    send: &mut dyn FnMut(IpcPush) -> Result<Value>,
) -> Result<()> {
    let release = arrival.release();
    let digest = release.digest();
    let check = |reply: &Value| -> Result<()> {
        if reply["digest"].as_str() != Some(digest) {
            return Err("update service acknowledged a different release".into());
        }
        Ok(())
    };
    let response = send(IpcPush::Begin {
        manifest: String::from_utf8(release.bytes().to_vec())?,
    })?;
    check(&response)?;
    if response["staged"] == true {
        return Ok(());
    }
    let mut seen: BTreeSet<&str> = response["cached"].as_array().into_iter().flatten()
        .filter_map(Value::as_str).collect();
    for component in &release.manifest().components {
        for entry in &component.files {
            if !seen.insert(entry.sha256.as_str()) {
                continue;
            }
            let mut file =
                fs::File::open(checked_path(path, &format!("objects/{}", entry.sha256))?)?;
            let mut offset = 0;
            loop {
                let take = (entry.size - offset).min(IPC_PUSH_BLOCK as u64) as usize;
                let mut data = vec![0; take];
                file.read_exact(&mut data)?;
                let response = send(IpcPush::Chunk {
                    digest: digest.to_owned(),
                    object: entry.sha256.clone(),
                    offset,
                    data,
                })?;
                check(&response)?;
                if response["staged"] == true {
                    return Ok(());
                }
                offset += take as u64;
                if response["offset"].as_u64() != Some(offset) {
                    return Err("update service acknowledged the wrong object offset".into());
                }
                if offset == entry.size {
                    break;
                }
            }
        }
    }
    let response = send(IpcPush::Finish {
        digest: digest.to_owned(),
    })?;
    check(&response)?;
    if response["staged"] != true {
        return Err("update service did not confirm durable staging".into());
    }
    Ok(())
}

fn record_event(event: crate::conversation::event_log::Event) {
    if let Err(error) = crate::conversation::event_log::post(event) {
        log::warn!("update arrival signal not recorded: {error}");
    }
}
