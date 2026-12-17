//! Per-pair coordination leases for the centreless sync mesh.
//!
//! Every participant may try to run a folder pair. The two ends agree on one authority:
//! the device with the lower NearDesk ID. The authority only stores a short lease file;
//! it is not a data relay and does not need its client UI running. A claimant holds the
//! lease for one round; the other side's attempt sees the fresh file and skips.
//!
//! The authority is a passive file holder because both processes on that machine (the
//! client that initiates and the connection manager that serves the peer's lease request)
//! must see the same state. A lease expires after [`LEASE_TTL`] so a crashed coordinator
//! cannot block the pair forever.

use hbb_common::{anyhow::anyhow, bail, config::Config, ResultType};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Long enough for a slow multi-gigabyte round. A coordinator that crashes without
/// releasing it blocks the pair only this long; the lease serializes rounds but is not
/// the data-safety gate (compare-before-replace still protects every write).
pub(super) const LEASE_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Debug)]
pub(super) struct Pair {
    key: String,
    holder: String,
    local: bool,
    renewed: Instant,
}

impl Pair {
    pub fn claim(
        folder: &str, holder: String, other: &str, peer: &mut dyn super::workspace::WorkspacePeer,
    ) -> ResultType<Option<Self>> {
        let pair = Self {
            key: pair_key(folder, &holder, other)?,
            local: self_is_authority(&holder, other),
            holder,
            renewed: Instant::now(),
        };
        Ok(pair.request(peer, false)?.then_some(pair))
    }

    fn request(&self, peer: &mut dyn super::workspace::WorkspacePeer, release_pair: bool) -> ResultType<bool> {
        if !self.local {
            return peer.try_lease(&self.key, &self.holder, LEASE_TTL, release_pair);
        }
        if release_pair {
            release(&self.key, &self.holder)?;
            Ok(true)
        } else {
            acquire(&self.key, &self.holder, LEASE_TTL)
        }
    }

    // Piggyback on transfer progress. A stalled or crashed round still expires.
    pub fn renew(&mut self, peer: &mut dyn super::workspace::WorkspacePeer) -> ResultType<()> {
        let now = Instant::now();
        if now.duration_since(self.renewed) >= LEASE_TTL / 3 {
            if !self.request(peer, false)? {
                bail!("sync coordination lease lost; retry will rescan");
            }
            self.renewed = now;
        }
        Ok(())
    }

    pub fn release(self, peer: &mut dyn super::workspace::WorkspacePeer) -> ResultType<()> {
        self.request(peer, true).map(drop)
    }
}

/// Stable on both ends: folder id plus the two device IDs in sorted order.
pub(super) fn pair_key(folder_id: &str, self_id: &str, peer_id: &str) -> ResultType<String> {
    if folder_id.is_empty() || folder_id.len() > 512 {
        bail!("invalid sync folder id");
    }
    if self_id.is_empty() || peer_id.is_empty() {
        bail!("missing device id for sync lease");
    }
    let (lower, upper) = if self_id <= peer_id {
        (self_id, peer_id)
    } else {
        (peer_id, self_id)
    };
    let mut digest = Sha256::new();
    digest.update(folder_id.as_bytes());
    digest.update([0]);
    digest.update(lower.as_bytes());
    digest.update([0]);
    digest.update(upper.as_bytes());
    Ok(hex::encode(digest.finalize()))
}

pub(super) fn self_is_authority(self_id: &str, peer_id: &str) -> bool {
    self_id <= peer_id
}

pub(super) fn acquire(key: &str, holder: &str, ttl: Duration) -> ResultType<bool> {
    acquire_at(&directory(), key, holder, ttl)
}

pub(super) fn release(key: &str, holder: &str) -> ResultType<()> {
    release_at(&directory(), key, holder)
}

fn directory() -> PathBuf {
    Config::path("workspace-sync").join("leases")
}

fn acquire_at(base: &Path, key: &str, holder: &str, ttl: Duration) -> ResultType<bool> {
    let path = lease_path(base, key)?;
    if holder.is_empty() || holder.len() > 128 || holder.chars().any(char::is_control) {
        bail!("invalid sync lease holder");
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // create_new is the atomic claim shared by the authority's client and its connection
    // manager. The few retries only cover an expired lease being removed concurrently.
    for _ in 0..4 {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(holder.as_bytes())?;
                file.sync_all()?;
                return Ok(true);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let current = fs::read_to_string(&path).unwrap_or_default();
                if current == holder {
                    // The same coordinator re-enters (e.g. a retry); renew the lease age.
                    fs::write(&path, holder)?;
                    return Ok(true);
                }
                let expired = fs::metadata(&path)
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_none_or(|age| age > ttl);
                if !expired {
                    return Ok(false);
                }
                let _ = fs::remove_file(&path);
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(false)
}

fn release_at(base: &Path, key: &str, holder: &str) -> ResultType<()> {
    let path = lease_path(base, key)?;
    if fs::read_to_string(&path).ok().as_deref() == Some(holder) {
        let _ = fs::remove_file(&path);
    }
    Ok(())
}

fn lease_path(base: &Path, key: &str) -> ResultType<PathBuf> {
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(anyhow!("invalid sync lease key"));
    }
    Ok(base.join(format!("{key}.lease")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "neardesk-lease-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn one_claimant_and_a_release_frees_the_pair() {
        let dir = temp("basic");
        let key = pair_key("folder-a", "device-2", "device-1").unwrap();
        assert!(acquire_at(&dir, &key, "device-2", LEASE_TTL).unwrap());
        assert!(!acquire_at(&dir, &key, "device-1", LEASE_TTL).unwrap());
        release_at(&dir, &key, "device-2").unwrap();
        assert!(acquire_at(&dir, &key, "device-1", LEASE_TTL).unwrap());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_foreign_release_does_not_steal_the_lease() {
        let dir = temp("steal");
        let key = pair_key("folder-a", "a", "b").unwrap();
        assert!(acquire_at(&dir, &key, "a", LEASE_TTL).unwrap());
        release_at(&dir, &key, "b").unwrap();
        assert!(!acquire_at(&dir, &key, "b", LEASE_TTL).unwrap());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_same_holder_can_reenter_and_an_expired_lease_is_reclaimed() {
        let dir = temp("renew");
        let key = pair_key("folder-a", "a", "b").unwrap();
        assert!(acquire_at(&dir, &key, "a", LEASE_TTL).unwrap());
        assert!(acquire_at(&dir, &key, "a", LEASE_TTL).unwrap());
        std::thread::sleep(Duration::from_millis(20));
        assert!(acquire_at(&dir, &key, "b", Duration::from_millis(1)).unwrap());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn progress_renews_the_pair_and_stops_if_authority_rejects_it() {
        use crate::sync::wire_client::SessionReplies;
        use base::message_proto::{file_action, message, SyncMutationReply};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let session = Arc::new(SessionReplies::new());
        let replies = session.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let mut peer = session.peer(Default::default(), Box::new(move |msg| {
            let Some(message::Union::FileAction(action)) = msg.union else { panic!() };
            let Some(file_action::Union::SyncMutationRequest(request)) = action.union else { panic!() };
            let call = count.fetch_add(1, Ordering::Relaxed);
            let command: serde_json::Value = serde_json::from_str(&request.command).unwrap();
            assert_eq!(command["key"], pair_key("folder", "b", "a").unwrap());
            assert_eq!(command["holder"], "b");
            assert_eq!(command["release"], call == 3);
            let mut ack = SyncMutationReply::new();
            ack.id = request.id;
            ack.data = serde_json::to_vec(&serde_json::json!({"granted":call < 2})).unwrap().into();
            assert!(replies.route_mutation(ack));
        }));
        let mut pair = Pair::claim("folder", "b".into(), "a", &mut peer).unwrap().unwrap();
        pair.renew(&mut peer).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        pair.renewed -= LEASE_TTL / 3;
        pair.renew(&mut peer).unwrap();
        pair.renewed -= LEASE_TTL / 3;
        assert!(pair.renew(&mut peer).is_err());
        pair.release(&mut peer).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn both_ends_compute_the_same_pair_key() {
        assert_eq!(
            pair_key("folder-a", "a", "b").unwrap(),
            pair_key("folder-a", "b", "a").unwrap()
        );
        assert_ne!(
            pair_key("folder-a", "a", "b").unwrap(),
            pair_key("folder-b", "a", "b").unwrap()
        );
        assert!(pair_key("", "a", "b").is_err());
    }
}
