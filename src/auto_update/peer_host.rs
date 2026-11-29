//! An installed controller can offer its own confirmed host release to its paired computers.
use super::{host, peer_sync::controller_path};
use hbb_common::{
    config::{Config, PeerConfig},
    log,
};
use neardesk_agent::native::Controller;
use neardesk_update::{atomic_write, checked_path, HostPhase, Lease, Result};
use semver::Version;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const INTERVAL: Duration = Duration::from_secs(90);

pub(super) fn start() {
    if let Err(error) = thread::Builder::new()
        .name("neardesk-peer-update".into())
        .spawn(|| {
            let directory = Config::path("updates-peer-sync");
            loop {
                if controller_path().is_file() {
                    if let Err(error) = work(&directory) {
                        log::debug!("peer host updater deferred: {error}");
                    }
                }
                thread::sleep(INTERVAL);
            }
        })
    {
        log::error!("cannot start peer host updater: {error}");
    }
}

fn work(directory: &Path) -> Result<()> {
    fs::create_dir_all(directory)?;
    let _owner = Lease::acquire(&checked_path(directory, "host-owner.lock")?)?;
    let holds = checked_path(directory, "host-auth-holds.json")?;
    let mut refused: BTreeMap<String, String> = match fs::read(&holds) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == ErrorKind::NotFound => BTreeMap::new(),
        Err(e) => return Err(e.into()),
    };
    loop {
        let result = synchronize(directory, &holds, &mut refused);
        let value = match result {
            Ok(report) => report,
            Err(error) => json!({"state":"retry_pending","error":error.to_string()}),
        };
        atomic_write(
            &checked_path(directory, "host-status.json")?,
            &serde_json::to_vec(&value)?,
        )?;
        thread::sleep(INTERVAL);
    }
}

fn synchronize(
    directory: &Path,
    holds: &Path,
    refused: &mut BTreeMap<String, String>,
) -> Result<Value> {
    if !super::enabled() {
        return Ok(json!({"state":"disabled"}));
    }
    let Some((installation, _, _)) = host::installation()? else {
        return Ok(json!({"state":"unmanaged"}));
    };
    let Some((HostPhase::Committed, release)) = installation.release_state()? else {
        return Ok(json!({"state":"waiting_for_committed_release"}));
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    if release.manifest().expires_unix <= now {
        return Ok(json!({"state":"expired"}));
    }
    if !host::running_release()?.is_some_and(|r| r["digest"].as_str() == Some(release.digest())) {
        return Ok(json!({"state":"waiting_for_running_release"}));
    }
    let controller = Controller::from_file(&controller_path())?;
    let identity = crate::agent_bridge::identity()?;
    let version = Version::parse(&release.manifest().components[0].version)?;
    let sequence = release.manifest().sequence;
    let name = release.directory_name();
    let mut peers = BTreeMap::new();
    let mut export = None;
    for (alias, peer) in &controller.peers {
        if !super::enabled() {
            break;
        }
        let profile = PeerConfig::load(&peer.id);
        let revision = profile.password_revision().unwrap_or_default();
        if profile.password.is_empty()
            || refused.get(&peer.public_key).is_some_and(|r| r == revision)
        {
            peers.insert(alias, json!({"state":"needs_authentication"}));
            continue;
        }
        let result = (|| -> Result<&'static str> {
            let link = controller.host_update_peer(
                alias,
                &identity,
                Arc::new(crate::port_forward::agent_native::connect),
            )?;
            let state = link.state()?;
            let running = match compare(&state, &version, sequence, release.digest(), &name) {
                Decision::Send(running) => running,
                Decision::Skip(status) => return Ok(status),
            };
            release.compatible_with(running, 1)?;
            // Export lazily, only for older peers. Dropping the last link before sleeping
            // leaves the receiver's normal idle/health/recovery transaction in control.
            if export.is_none() {
                let temp = tempfile::Builder::new()
                    .prefix("host-")
                    .tempdir_in(directory)?;
                let path = installation.export_committed(temp.path(), release.digest(), now)?;
                export = Some((temp, path));
            }
            if !super::enabled() {
                return Ok("disabled");
            }
            let (_, path) = export.as_ref().ok_or("host export unavailable")?;
            link.push(path)?;
            Ok("awaiting_activation")
        })();
        let row = match result {
            Ok(status) => json!({"state":status}),
            Err(error) => {
                let message = error.to_string();
                if message.contains("NearDesk login refused")
                    || message.contains("NearDesk login needs attention")
                {
                    refused.insert(peer.public_key.clone(), revision.to_owned());
                    atomic_write(holds, &serde_json::to_vec(refused)?)?;
                    json!({"state":"needs_authentication","error":message})
                } else {
                    json!({"state":"retry_pending","error":message})
                }
            }
        };
        peers.insert(alias, row);
    }
    Ok(
        json!({"state":"checked","version":version.to_string(),"sequence":sequence,"peers":peers,"checked_unix":now}),
    )
}

#[derive(Debug, PartialEq)]
enum Decision<'a> {
    Send(&'a str),
    Skip(&'static str),
}

fn compare<'a>(
    state: &'a Value,
    version: &Version,
    sequence: u64,
    digest: &str,
    name: &str,
) -> Decision<'a> {
    let store = &state["store"];
    if store["status"] != "present" {
        return Decision::Skip("waiting_for_managed_host");
    }
    // The active pointer may describe an encoder plugin. Only a fresh, live receipt
    // whose signed host matches its compiled version identifies the running application.
    let running = state["runtime"]["receipts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["live"] == true && r["fresh"] == true)
        .filter_map(|r| {
            let h = &r["host_release"];
            let v = h["component_version"].as_str()?;
            if r["host_version"].as_str() != Some(v) {
                return None;
            }
            Some((
                h["sequence"].as_u64()?,
                Version::parse(v).ok()?,
                h["digest"].as_str()?,
                v,
            ))
        })
        .max_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let Some((installed, installed_version, installed_digest, v)) = running else {
        return Decision::Skip("waiting_for_running_release");
    };
    if installed == sequence {
        return Decision::Skip(
            if installed_digest == digest && &installed_version == version {
                "up_to_date"
            } else {
                "release_conflict"
            },
        );
    }
    if installed > sequence || &installed_version >= version {
        return Decision::Skip("same_or_newer_on_peer");
    }
    if store["automatic_hold"]
        .as_u64()
        .is_some_and(|held| held >= sequence)
        || store["rejected"]["sequence"].as_u64() == Some(sequence)
    {
        return Decision::Skip("held_on_peer");
    }
    for key in ["active", "staged"] {
        let pointer = &store[key];
        if let Some(n) = pointer["sequence"].as_u64() {
            if n > sequence {
                return Decision::Skip("newer_on_peer");
            }
            if n == sequence {
                return Decision::Skip(if pointer["digest"].as_str() == Some(digest) {
                    "awaiting_activation"
                } else {
                    "release_conflict"
                });
            }
        }
    }
    if state["inbox"]["rejected"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|r| r["name"] == name))
    {
        return Decision::Skip("rejected_by_peer");
    }
    if state["inbox"]["pending"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|r| r == name))
    {
        return Decision::Skip("awaiting_activation");
    }
    Decision::Send(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision(state: &Value) -> Decision<'_> {
        compare(state, &Version::new(1, 5, 10), 20, "new", "20-new")
    }

    #[test]
    fn only_a_live_older_host_is_offered_the_package() {
        let mut state = json!({"store":{"status":"present"}, "runtime":{"receipts":[{
            "live":true, "fresh":true, "host_version":"1.5.9",
            "host_release":{"component_version":"1.5.9","sequence":19,"digest":"old"}
        }]}});
        assert_eq!(decision(&state), Decision::Send("1.5.9"));
        state["runtime"]["receipts"][0]["fresh"] = json!(false);
        assert_eq!(
            decision(&state),
            Decision::Skip("waiting_for_running_release")
        );
        state["runtime"]["receipts"][0]["fresh"] = json!(true);
        state["store"]["automatic_hold"] = json!(20);
        assert_eq!(decision(&state), Decision::Skip("held_on_peer"));
        state["store"]["automatic_hold"] = json!(0);
        state["store"]["staged"] = json!({"sequence":20,"digest":"new"});
        assert_eq!(decision(&state), Decision::Skip("awaiting_activation"));
        state["store"]["staged"] = Value::Null;
        state["inbox"]["pending"] = json!(["20-new"]);
        assert_eq!(decision(&state), Decision::Skip("awaiting_activation"));
        let receipt = &mut state["runtime"]["receipts"][0];
        receipt["host_release"] =
            json!({"sequence":20,"digest":"new","component_version":"1.5.10"});
        receipt["host_version"] = json!("1.5.10");
        assert_eq!(decision(&state), Decision::Skip("up_to_date"));
        state["runtime"]["receipts"][0]["host_release"]["digest"] = json!("other");
        assert_eq!(decision(&state), Decision::Skip("release_conflict"));
        state["runtime"]["receipts"][0]["host_release"]["sequence"] = json!(21);
        assert_eq!(decision(&state), Decision::Skip("same_or_newer_on_peer"));
    }
}
