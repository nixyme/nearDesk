//! Exchange a signed desktop release over the file session already opened for a contact.
pub(crate) use super::contact_inbox::receive;
use super::contact_source;
use crate::sync::wire_client::WireSyncPeer;
use hbb_common::{anyhow::anyhow, bail, log, ResultType};
use neardesk_update::{ComponentKind, FileEntry, VerifiedRelease};
use semver::Version;
use serde_json::{json, Value};
use std::{
    cmp::Ordering,
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};

fn identity(bytes: &[u8]) -> ResultType<VerifiedRelease> {
    // An installed release may have expired while its owner was offline. Its signed
    // identity still establishes which machine needs the new, unexpired release.
    let release =
        VerifiedRelease::verify(bytes, &super::platform(), 0).map_err(|e| anyhow!("{e}"))?;
    if !matches!(release.manifest().components.as_slice(), [host]
        if host.kind == ComponentKind::Host && host.id == "host" && host.version == release.manifest().version)
    {
        bail!("expected one signed desktop release");
    }
    Ok(release)
}

fn compare(local: (u64, &str, &str), remote: (u64, &str, &str)) -> ResultType<Ordering> {
    let sequence_order = local.0.cmp(&remote.0);
    if sequence_order == Ordering::Equal && local.2 == remote.2 {
        return Ok(Ordering::Equal);
    }
    let version_order = Version::parse(local.1)?.cmp(&Version::parse(remote.1)?);
    if sequence_order == Ordering::Equal || sequence_order != version_order {
        bail!("conflicting signed desktop release versions");
    }
    Ok(sequence_order)
}

fn target(remote: &mut WireSyncPeer, push: bool, command: Value, data: &[u8]) -> ResultType<Value> {
    let reply = if push {
        remote.host_update_request(command, data)?
    } else {
        receive(&command, data)?
    };
    Ok(serde_json::from_slice(&reply)?)
}

fn remaining<'a>(files: &'a [FileEntry], offered: &Value) -> ResultType<Vec<(&'a FileEntry, u64)>> {
    let offsets = offered
        .as_array()
        .filter(|a| a.len() == files.len())
        .ok_or_else(|| anyhow!("incorrect number of signed object offsets"))?;
    let mut seen = HashMap::new();
    let mut pending = Vec::new();
    for (file, offset) in files.iter().zip(offsets) {
        let offset = offset
            .as_u64()
            .filter(|n| *n <= file.size)
            .ok_or_else(|| anyhow!("invalid offset for signed object"))?;
        if let Some(previous) = seen.insert(&file.sha256, (file.size, offset)) {
            if previous != (file.size, offset) {
                bail!("conflicting offsets for the same object");
            }
        } else if offset < file.size {
            pending.push((file, offset));
        }
    }
    Ok(pending)
}

fn exchange_signed(remote: &mut WireSyncPeer) -> ResultType<Value> {
    if !super::contact_release_enabled() {
        return Ok(json!({"state":"disabled"}));
    }
    let local = identity(&contact_source::manifest()?)?;
    let peer = identity(&remote.host_update_manifest()?)?;
    let id = |r: &VerifiedRelease| r.manifest().sequence;
    let order = compare(
        (id(&local), &local.manifest().version, local.digest()),
        (id(&peer), &peer.manifest().version, peer.digest()),
    )?;
    if order == Ordering::Equal {
        return Ok(json!({"state":"current"}));
    }
    let push = order == Ordering::Greater;
    if push && !super::SHARE_HOST_RELEASE {
        return Ok(json!({"state":"disabled"}));
    }
    let (release, recipient) = if push {
        (&local, &peer)
    } else {
        (&peer, &local)
    };
    let version = &release.manifest().version;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    if release.manifest().expires_unix <= now {
        bail!("newer signed desktop release has expired");
    }
    release
        .compatible_with(&recipient.manifest().version, 1)
        .map_err(|e| anyhow!("{e}"))?;
    let offered = target(
        remote,
        push,
        json!({"op":"host_update_offer_v1"}),
        release.bytes(),
    )?;
    match offered["state"].as_str() {
        Some("ready") => {}
        Some("current" | "disabled" | "staged") => return Ok(offered),
        _ => bail!("unexpected contact release offer reply"),
    }
    let digest = release.digest();
    let files = &release.manifest().components[0].files;
    let mut transferred = 0u64;
    for (file, mut offset) in remaining(files, &offered["offsets"])? {
        while offset < file.size {
            let bytes = if push {
                contact_source::object(digest, &file.sha256, offset)?
            } else {
                remote.host_update_object(digest, &file.sha256, offset)?
            };
            let size = bytes.len() as u64;
            if size != (file.size - offset).min(contact_source::BLOCK_SIZE as u64) {
                bail!("unexpected signed object block length");
            }
            let accepted = target(
                remote,
                push,
                json!({
                    "op":"host_update_put_v1", "release":digest, "object":file.sha256, "offset":offset
                }),
                &bytes,
            )?;
            offset += size;
            if accepted["offset"].as_u64() != Some(offset) {
                bail!("unexpected contact release write offset");
            }
            transferred += size;
        }
    }
    let receipt = target(
        remote,
        push,
        json!({"op":"host_update_finish_v1","release":digest}),
        &[],
    )?;
    if !matches!(receipt["state"].as_str(), Some("staged" | "current")) {
        bail!("release arrival was not confirmed");
    }
    Ok(
        json!({"state": if push { "offered" } else { "staged" }, "version":version,"bytes":transferred}),
    )
}

pub(crate) fn exchange(contact: &str, remote: &mut WireSyncPeer) -> String {
    match exchange_signed(remote) {
        Ok(reply) => {
            if let Some(version) = reply["version"].as_str() {
                log::info!("Contact update {} for {}: {}", version, contact, reply);
            }
            reply.to_string()
        }
        Err(error) => {
            log::debug!("Contact update for {} will retry: {}", contact, error);
            json!({"state":"retry","error":error.to_string()}).to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn either_contact_can_supply_the_newer_release() {
        let old = (133, "1.5.127", "a");
        let new = (134, "1.5.128", "b");
        assert_eq!(compare(new, old).unwrap(), Ordering::Greater);
        assert_eq!(compare(old, new).unwrap(), Ordering::Less);
        assert_eq!(compare(old, old).unwrap(), Ordering::Equal);
        assert!(compare(old, (133, "1.5.128", "b")).is_err());
        assert!(compare(old, (135, "1.5.126", "b")).is_err());
    }

    #[test]
    fn resumes_only_missing_bytes_once_per_signed_object() {
        let entry = |path: &str, hash: &str| FileEntry {
            path: path.into(),
            size: 8,
            sha256: hash.into(),
        };
        let files = [entry("a", "h"), entry("b", "h"), entry("c", "i")];
        let pending = remaining(&files, &json!([3, 3, 8])).unwrap();
        assert_eq!(pending, vec![(&files[0], 3)]);
        assert!(remaining(&files, &json!([3, 4, 8])).is_err());
        assert!(remaining(&files, &json!([3, 3, 9])).is_err());
        assert!(remaining(&files, &json!([3])).is_err());
    }
}
