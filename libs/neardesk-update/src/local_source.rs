//! A release that arrived as a directory instead of over HTTP.
//!
//! Task 31 S2: a release can be pushed to a machine as a directory, not only fetched from a
//! server. The directory must pass exactly the same check as a download — the pinned key and the
//! same expiry/platform/compatibility gates — and then serve as the fetch source for
//! `Store::stage`. Nothing here weakens the trust boundary: the manifest is verified before a
//! single object is touched, and the store rehashes every object after reading it.

use crate::{checked_path, FileEntry, Result, Store, VerifiedRelease};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

impl VerifiedRelease {
    /// Verify `<root>/manifest.json` exactly as the HTTP source verifies it.
    pub fn from_directory(root: &Path, platform: &str, now_unix: u64) -> Result<Self> {
        let path = root.join("manifest.json");
        let bytes = fs::read(&path)
            .map_err(|error| format!("no readable manifest.json in {}: {error}", root.display()))?;
        Self::verify(&bytes, platform, now_unix)
    }
}

/// A verified release whose objects are content-addressed files in a local directory.
///
/// The layout is the server's: `manifest.json` beside `objects/<sha256>`. Keeping one layout
/// means a pushed directory and a fetched server are interchangeable sources, not two dialects.
pub struct DirectorySource {
    release: VerifiedRelease,
    root: PathBuf,
}

impl DirectorySource {
    /// Verify the directory with the pinned key and require every object it names.
    pub fn open(root: &Path, platform: &str, now_unix: u64) -> Result<Self> {
        let release = VerifiedRelease::from_directory(root, platform, now_unix)?;
        Self::from_verified(release, root)
    }

    /// The caller already verified the manifest (tests, or a transport that verified on arrival).
    pub fn from_verified(release: VerifiedRelease, root: &Path) -> Result<Self> {
        let source = Self {
            release,
            root: root.to_path_buf(),
        };
        source.check_objects()?;
        Ok(source)
    }

    pub fn release(&self) -> &VerifiedRelease {
        &self.release
    }

    /// One object per manifest entry; the closure body `Store::stage` expects.
    pub fn fetch(&self, entry: &FileEntry) -> Result<Box<dyn Read>> {
        let path = self.object_path(entry)?;
        let size = fs::metadata(&path)?.len();
        if size != entry.size {
            return Err(format!(
                "object {} has {size} bytes, manifest says {}",
                entry.sha256, entry.size
            )
            .into());
        }
        Ok(Box::new(fs::File::open(path)?))
    }

    /// Stage the directory into `store` exactly as a downloaded release is staged.
    pub fn stage_into(&self, store: &Store) -> Result<PathBuf> {
        store.stage(&self.release, |entry| self.fetch(entry))
    }

    /// Give up the directory and hand the verified release to the caller.
    pub fn into_release(self) -> VerifiedRelease {
        self.release
    }

    fn object_path(&self, entry: &FileEntry) -> Result<PathBuf> {
        checked_path(&self.root, &format!("objects/{}", entry.sha256))
    }

    fn check_objects(&self) -> Result<()> {
        for component in &self.release.manifest().components {
            for entry in &component.files {
                let path = self.object_path(entry)?;
                let size = fs::metadata(&path)
                    .map_err(|error| format!("missing object {}: {error}", entry.sha256))?
                    .len();
                if size != entry.size {
                    return Err(format!(
                        "object {} has {size} bytes, manifest says {}",
                        entry.sha256, entry.size
                    )
                    .into());
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{sha256, Component, ComponentKind, Manifest};
    use ring::signature::{Ed25519KeyPair, KeyPair};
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
                "neardesk-local-source-{}-{}",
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

    fn manifest_with(entry: &FileEntry) -> Manifest {
        Manifest {
            schema: 1,
            sequence: 1,
            version: "1.5.33".into(),
            platform: PLATFORM.into(),
            expires_unix: 4_000_000_000,
            minimum_host_version: None,
            components: vec![Component {
                id: "host".into(),
                version: "1.5.33".into(),
                kind: ComponentKind::Host,
                host_api: 1,
                host_version: ">=1.5.0".into(),
                requires: Default::default(),
                files: vec![entry.clone()],
            }],
        }
    }

    fn signed(manifest: &Manifest) -> Vec<u8> {
        let payload = serde_json::to_string(manifest).expect("payload");
        let signature = crate::manifest::encode_hex(key().sign(payload.as_bytes()).as_ref());
        serde_json::to_vec(&crate::manifest::Envelope { payload, signature }).expect("envelope")
    }

    /// A release directory with one object, plus everything the caller needs to assert on it.
    fn release_dir(content: &[u8]) -> (TempDir, DirectorySource, FileEntry) {
        let dir = TempDir::new();
        let entry = FileEntry {
            path: "neardesk.dll".into(),
            sha256: sha256(content),
            size: content.len() as u64,
        };
        let manifest = manifest_with(&entry);
        fs::write(dir.0.join("manifest.json"), signed(&manifest)).expect("manifest");
        fs::create_dir_all(dir.0.join("objects")).expect("objects dir");
        fs::write(dir.0.join("objects").join(&entry.sha256), content).expect("object");
        let release = VerifiedRelease::verify_with_key(
            &signed(&manifest),
            &public_key(),
            PLATFORM,
            1,
        )
        .expect("verified");
        let source = DirectorySource::from_verified(release, &dir.0).expect("source");
        (dir, source, entry)
    }

    #[test]
    fn from_directory_uses_the_pinned_key_and_requires_a_manifest() {
        let empty = TempDir::new();
        assert!(VerifiedRelease::from_directory(&empty.0, PLATFORM, 1).is_err());

        // A directory signed with any key other than the pinned one must not become a release.
        let (dir, _, _) = release_dir(b"content");
        let rejected = VerifiedRelease::from_directory(&dir.0, PLATFORM, 1);
        assert!(rejected.is_err(), "a foreign key must not verify");
    }

    #[test]
    fn fetch_returns_the_object_bytes() {
        let (_dir, source, entry) = release_dir(b"payload bytes");
        let mut reader = source.fetch(&entry).expect("fetch");
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).expect("read");
        assert_eq!(bytes, b"payload bytes");
    }

    #[test]
    fn from_verified_requires_every_object() {
        let (dir, _, entry) = release_dir(b"content");
        fs::remove_file(dir.0.join("objects").join(&entry.sha256)).expect("remove");
        let release = VerifiedRelease::verify_with_key(
            &fs::read(dir.0.join("manifest.json")).expect("manifest bytes"),
            &public_key(),
            PLATFORM,
            1,
        )
        .expect("verified");
        assert!(DirectorySource::from_verified(release, &dir.0).is_err());
    }

    #[test]
    fn a_truncated_object_is_rejected_before_the_store_reads_it() {
        let (dir, _, entry) = release_dir(b"content");
        fs::write(dir.0.join("objects").join(&entry.sha256), b"con").expect("truncate");
        let release = VerifiedRelease::verify_with_key(
            &fs::read(dir.0.join("manifest.json")).expect("manifest bytes"),
            &public_key(),
            PLATFORM,
            1,
        )
        .expect("verified");
        assert!(DirectorySource::from_verified(release, &dir.0).is_err());
    }

    /// Acceptance, not a unit test: it needs a directory signed with the **pinned** key.
    ///
    /// Publish one with
    /// `python 工具/update-server/publish.py <src> 1.5.33 --sequence 7 --kind strategy --root <dir>`
    /// and point `NEARDESK_SIGNED_RELEASE_DIR` at it. Ignored by default so a checkout without
    /// the signing key still runs green; `--ignored` runs it where the key exists.
    #[test]
    #[ignore = "acceptance: needs a release signed with the pinned key"]
    fn a_real_signed_release_verifies_with_the_pinned_key_and_stages() {
        let Some(dir) = std::env::var_os("NEARDESK_SIGNED_RELEASE_DIR") else {
            return;
        };
        let dir = PathBuf::from(dir);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs();
        let source = DirectorySource::open(&dir, PLATFORM, now)
            .expect("the published release must verify under the pinned key");
        let sequence = source.release().manifest().sequence;
        let version = source.release().manifest().version.clone();
        let component = source.release().manifest().components[0].id.clone();

        let store_dir = TempDir::new();
        let store = Store::open(&store_dir.0).expect("writer store");
        let staged = source.stage_into(&store).expect("stage");
        assert!(staged.join(&component).join("layer.json").is_file());
        assert!(sequence > 0 && !version.is_empty());

        // The same release, this time through the push path: a staging copy is renamed into
        // place and adopted, so S2 and S3 are both exercised against a real signature.
        let work = TempDir::new();
        let staging = work.0.join("staging");
        copy_tree(&dir, &staging).expect("copy");
        let arrived = work.0.join("arrived");
        crate::mark_arrived(&staging, &arrived).expect("arrival");
        let arrival = crate::Arrival::open(&arrived, PLATFORM, now).expect("arrival verifies");
        let store_dir = TempDir::new();
        let store = Store::open(&store_dir.0).expect("writer store");
        let adopted = arrival.adopt(&store).expect("adopt");
        assert_eq!(adopted.manifest().sequence, sequence);
        assert_eq!(adopted.manifest().version, version);
    }

    fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            let target = to.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                copy_tree(&entry.path(), &target)?;
            } else {
                fs::copy(entry.path(), target)?;
            }
        }
        Ok(())
    }

    #[test]
    fn a_directory_stages_like_a_download() {
        let (dir, source, entry) = release_dir(b"staged payload");
        let store_dir = TempDir::new();
        let store = Store::open(&store_dir.0).expect("writer store");
        let staged = source.stage_into(&store).expect("stage");
        let installed = staged.join("host").join(&entry.path);
        assert_eq!(fs::read(installed).expect("staged file"), b"staged payload");
        let _ = dir;
    }
}
