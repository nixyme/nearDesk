//! A release a peer pushed into a staging directory (task 31 S3).
//!
//! The transport owns the bytes and the channel. This module owns the two decisions that must
//! not belong to the transport: when a directory counts as arrived, and whether it becomes a
//! release. A directory counts as arrived only after the sender renamed it into its final name;
//! it becomes a release only through the pinned-key verification and the store's rehash. The
//! publisher's identity is decided by the signature, never by which channel carried the files.

use crate::{DirectorySource, Result, Store, VerifiedRelease};
use std::fs;
use std::path::Path;

/// Move a completed staging directory to its arrival name.
///
/// `fs::rename` is atomic on one volume, so a reader never observes a half-written arrival.
/// An existing arrival name is refused rather than replaced: two pushes of the same release
/// must not let the later one overwrite what the store already accepted.
pub fn mark_arrived(staging: &Path, arrived: &Path) -> Result<()> {
    if arrived.exists() {
        return Err(format!(
            "arrival {} already exists; a second push must not replace it",
            arrived.display()
        )
        .into());
    }
    fs::rename(staging, arrived)?;
    Ok(())
}

/// An arrived, verified release waiting to be staged into the local store.
pub struct Arrival {
    source: DirectorySource,
}

impl Arrival {
    /// Verify an arrived directory with the pinned key and require every object it names.
    pub fn open(arrived: &Path, platform: &str, now_unix: u64) -> Result<Self> {
        Ok(Self {
            source: DirectorySource::open(arrived, platform, now_unix)?,
        })
    }

    /// A transport that already verified the manifest on arrival can hand the source over
    /// directly instead of verifying the same bytes twice.
    pub fn from_source(source: DirectorySource) -> Self {
        Self { source }
    }

    pub fn release(&self) -> &VerifiedRelease {
        self.source.release()
    }

    /// Stage into `store` and return the release that is now staged.
    ///
    /// The store rehashes every object it writes, so a lying transport cannot smuggle bytes
    /// past the manifest; and the manifest was already verified under the pinned key.
    pub fn adopt(self, store: &Store) -> Result<VerifiedRelease> {
        self.source.stage_into(store)?;
        Ok(self.source.into_release())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{sha256, Component, ComponentKind, FileEntry, Manifest};
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const PLATFORM: &str = "windows-x86_64";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let base = std::env::var_os("NEARDESK_UPDATE_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let dir = base.join(format!(
                "neardesk-arrival-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn key() -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&[7u8; 32]).expect("test key")
    }

    fn public_key() -> [u8; 32] {
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(key().public_key().as_ref());
        bytes
    }

    fn signed(manifest: &Manifest) -> Vec<u8> {
        let payload = serde_json::to_string(manifest).expect("payload");
        let signature = crate::manifest::encode_hex(key().sign(payload.as_bytes()).as_ref());
        serde_json::to_vec(&crate::manifest::Envelope { payload, signature }).expect("envelope")
    }

    /// A staging directory ready for `mark_arrived`, plus its verified source.
    fn staged(content: &[u8]) -> (TempDir, PathBuf, crate::DirectorySource) {
        let dir = TempDir::new();
        let staging = dir.0.join("staging");
        fs::create_dir_all(&staging).expect("staging");
        let entry = FileEntry {
            path: "neardesk.dll".into(),
            sha256: sha256(content),
            size: content.len() as u64,
        };
        let manifest = Manifest {
            schema: 1,
            sequence: 7,
            version: "1.5.34".into(),
            platform: PLATFORM.into(),
            expires_unix: 4_000_000_000,
            minimum_host_version: None,
            components: vec![Component {
                id: "host".into(),
                version: "1.5.34".into(),
                kind: ComponentKind::Host,
                host_api: 1,
                host_version: ">=1.5.0".into(),
                requires: Default::default(),
                files: vec![entry.clone()],
            }],
        };
        fs::write(staging.join("manifest.json"), signed(&manifest)).expect("manifest");
        fs::create_dir_all(staging.join("objects")).expect("objects");
        fs::write(staging.join("objects").join(&entry.sha256), content).expect("object");
        let release =
            VerifiedRelease::verify_with_key(&signed(&manifest), &public_key(), PLATFORM, 1)
                .expect("verified");
        let source = crate::DirectorySource::from_verified(release, &staging).expect("source");
        (dir, staging, source)
    }

    #[test]
    fn arrival_is_atomic_and_never_replaces_an_earlier_one() {
        let (dir, staging, _) = staged(b"payload");
        let arrived = dir.0.join("arrived");
        mark_arrived(&staging, &arrived).expect("first arrival");
        assert!(!staging.exists() && arrived.is_dir());

        let (dir2, staging2, _) = staged(b"payload");
        let _ = dir2;
        assert!(
            mark_arrived(&staging2, &arrived).is_err(),
            "a second push must not replace an accepted arrival"
        );
    }

    #[test]
    fn an_arrival_adopts_into_the_store() {
        let (dir, staging, source) = staged(b"adopted payload");
        let arrived = dir.0.join("arrived");
        mark_arrived(&staging, &arrived).expect("arrival");
        let store_dir = dir.0.join("store");
        let store = Store::open(&store_dir).expect("writer store");
        // The test manifest is signed by the test key, so hand the verified source over
        // directly; `Arrival::open` is the pinned-key path and must reject the same directory.
        assert!(
            Arrival::open(&arrived, PLATFORM, 1).is_err(),
            "a foreign key must not verify"
        );
        let arrived_source =
            crate::DirectorySource::from_verified(source.into_release(), &arrived)
                .expect("arrived source");
        let release = Arrival::from_source(arrived_source)
            .adopt(&store)
            .expect("adopt");
        assert_eq!(release.manifest().sequence, 7);
        let staged_dir = store_dir
            .join("releases")
            .join(release.directory_name());
        assert!(staged_dir.join("host").join("neardesk.dll").is_file());
    }

    #[test]
    fn an_incomplete_arrival_is_refused_before_the_store() {
        let (dir, staging, source) = staged(b"payload");
        let arrived = dir.0.join("arrived");
        mark_arrived(&staging, &arrived).expect("arrival");
        fs::remove_file(arrived.join("objects").join(sha256(b"payload"))).expect("remove object");
        let release = source.into_release();
        assert!(
            crate::DirectorySource::from_verified(release, &arrived).is_err(),
            "an arrival missing an object is not a release"
        );
    }
}
