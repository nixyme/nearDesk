//! Signed candidate selection shared by the managed service and the recovery worker.
use crate::{checked_path, Activation, Result, Store, VerifiedRelease};
use std::fs;

fn check_version(current: &str, current_sequence: u64, current_digest: &str,
    next: &str, next_sequence: u64, next_digest: &str) -> Result<bool> {
    if current_digest == next_digest { return Ok(false); }
    if next_sequence <= current_sequence || semver::Version::parse(next)? <= semver::Version::parse(current)? {
        return Err("installer cannot replace NearDesk with an older or conflicting release".into());
    }
    Ok(true)
}

pub fn read_signed(store: &Store, candidate: &Activation, key: &[u8; 32], now: u64) -> Result<VerifiedRelease> {
    let signed = VerifiedRelease::verify_with_key(&store.read_manifest(candidate)?, key, "windows-x86_64", now)?;
    if signed.digest() != candidate.digest || signed.manifest().sequence != candidate.sequence
        || signed.manifest().components.len() != 1
        || signed.manifest().components[0].kind != crate::ComponentKind::Host
        || signed.manifest().components[0].id != "host" {
        return Err("stored host candidate disagrees with its signed manifest".into());
    }
    Ok(signed)
}

pub fn requested_release(store: &Store, digest: &str, key: &[u8; 32], now: u64) -> Result<VerifiedRelease> {
    if let Some(current) = store.staged()?.filter(|current| current.digest == digest) {
        return read_signed(store, &current, key, now);
    }
    for entry in fs::read_dir(checked_path(store.root(), "releases")?)? {
        let entry = entry?;
        let directory = entry.file_name().to_string_lossy().into_owned();
        let Some((sequence, found)) = directory.split_once('-') else { continue };
        if found == digest {
            return read_signed(store, &Activation { sequence: sequence.parse()?, digest: digest.into(), directory }, key, now);
        }
    }
    Err("requested signed host release is missing from the download store".into())
}

pub fn strictly_newer(old: &VerifiedRelease, new: &VerifiedRelease) -> Result<bool> {
    check_version(&old.manifest().components[0].version, old.manifest().sequence, old.digest(),
        &new.manifest().components[0].version, new.manifest().sequence, new.digest())
}

/// A newer download may have finished before the queued request got its turn.
/// Once preparation starts the journal pins that transaction to its original digest.
pub fn select_downloaded_host(
    store: &Store, digest: &str, key: &[u8; 32], now: u64, allow_newer: bool, host_version: &str,
) -> Result<VerifiedRelease> {
    if allow_newer {
        if let Some(staged) = store.staged()?.filter(|staged| staged.digest != digest) {
            let queued = requested_release(store, digest, key, 0)?;
            if store.automatic_candidate(true, queued.manifest().sequence)?.is_some() {
                if let Ok(latest) = read_signed(store, &staged, key, now) {
                    if strictly_newer(&queued, &latest).unwrap_or(false)
                        && latest.compatible_with(host_version, 1).is_ok() {
                        return Ok(latest);
                    }
                }
            }
        }
    }
    requested_release(store, digest, key, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_preserves_newer_version_and_rejects_equivocation() {
        assert!(check_version("1.5.23",25,"a","1.5.24",26,"b").unwrap());
        assert!(!check_version("1.5.23",25,"a","1.5.23",25,"a").unwrap());
        assert!(check_version("1.5.23",25,"a","1.5.11",26,"b").is_err());
        assert!(check_version("1.5.23",25,"a","1.5.24",24,"b").is_err());
        assert!(check_version("1.5.23",25,"a","1.5.23",26,"b").is_err());
    }
}
