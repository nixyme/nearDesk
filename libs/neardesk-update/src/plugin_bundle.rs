//! Export only a locally confirmed plugin generation for peer-to-peer distribution.
//! The original signature and object names are preserved; exporting never signs a release.
use crate::{
    atomic_write, checked_path, sha256, ComponentKind, Lease, Result, Store, VerifiedRelease,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const MAX_PLUGIN_OBJECT_BYTES: u64 = 16 * 1024 * 1024;

pub fn export_active_plugins(
    store: &Store,
    destination: &Path,
    platform: &str,
    now: u64,
) -> Result<Option<PathBuf>> {
    let Some(active) = store.active()? else {
        return Ok(None);
    };
    if checked_path(store.root(), "pending.json")?.exists() || store.is_rejected(active.sequence)? {
        return Ok(None);
    }
    let release = VerifiedRelease::verify(&store.read_manifest(&active)?, platform, now)?;
    if release
        .manifest()
        .components
        .iter()
        .any(|c| c.kind == ComponentKind::Host)
    {
        return Ok(None);
    }
    export_confirmed(store, destination, &release).map(Some)
}

fn export_confirmed(
    store: &Store,
    destination: &Path,
    release: &VerifiedRelease,
) -> Result<PathBuf> {
    let active = store
        .active()?
        .ok_or("there is no active plugin generation")?;
    if active.digest != release.digest()
        || active.sequence != release.manifest().sequence
        || checked_path(store.root(), "pending.json")?.exists()
        || store.is_rejected(active.sequence)?
    {
        return Err("plugin activation has not been confirmed".into());
    }
    if release
        .manifest()
        .components
        .iter()
        .any(|c| c.kind == ComponentKind::Host)
    {
        return Err("automatic plugin synchronization cannot distribute a host release".into());
    }
    checked_path(destination, "export.lock")?;
    fs::create_dir_all(destination)?;
    // Atomic replacement uses Win32 directly; canonicalization supplies its
    // extended-length prefix before appending the two SHA-256 path components.
    let destination = destination.canonicalize()?;
    let _lease = Lease::acquire(&checked_path(&destination, "export.lock")?)?;
    let directory = checked_path(&destination, &release.directory_name())?;
    fs::create_dir_all(checked_path(&directory, "objects")?)?;
    for component in &release.manifest().components {
        for entry in &component.files {
            if entry.size > MAX_PLUGIN_OBJECT_BYTES {
                return Err("plugin object exceeds the peer synchronization limit".into());
            }
            let relative = format!("objects/{}", entry.sha256);
            let bytes =
                crate::store::read_bounded(&checked_path(store.root(), &relative)?, entry.size)?;
            if bytes.len() as u64 != entry.size || sha256(&bytes) != entry.sha256 {
                return Err(format!("plugin object changed: {}", entry.sha256).into());
            }
            let target = checked_path(&directory, &relative)?;
            let matches = fs::metadata(&target).is_ok_and(|m| m.len() == entry.size)
                && fs::read(&target).is_ok_and(|existing| sha256(&existing) == entry.sha256);
            if !matches {
                atomic_write(&target, &bytes)?;
            }
        }
    }
    if store.active()?.as_ref() != Some(&active)
        || checked_path(store.root(), "pending.json")?.exists()
    {
        return Err("active plugins changed while preparing peer synchronization".into());
    }
    let manifest = checked_path(&directory, "manifest.json")?;
    if fs::read(&manifest).ok().as_deref() != Some(release.bytes()) {
        atomic_write(&manifest, release.bytes())?;
    }
    Ok(directory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Component, FileEntry, Manifest};
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use std::io::Cursor;

    fn release(kind: ComponentKind) -> VerifiedRelease {
        let key = Ed25519KeyPair::from_seed_unchecked(&[47; 32]).unwrap();
        let manifest = Manifest {
            schema: 1,
            sequence: 7,
            version: "1.0.7".into(),
            platform: "windows-x86_64".into(),
            expires_unix: 4_000_000_000,
            minimum_host_version: None,
            components: vec![Component {
                id: "encoder-policy".into(),
                version: "1.0.7".into(),
                kind,
                host_api: 1,
                host_version: ">=1.0.0".into(),
                requires: Default::default(),
                files: vec![FileEntry {
                    path: "policy.json".into(),
                    sha256: sha256(b"plugin"),
                    size: 6,
                }],
            }],
        };
        let payload = serde_json::to_string(&manifest).unwrap();
        let envelope = serde_json::to_vec(&serde_json::json!({"signature":crate::manifest::encode_hex(key.sign(payload.as_bytes()).as_ref()),"payload":payload})).unwrap();
        VerifiedRelease::verify_with_key(
            &envelope,
            key.public_key().as_ref().try_into().unwrap(),
            "windows-x86_64",
            1,
        )
        .unwrap()
    }

    #[test]
    fn only_confirmed_plugin_generations_are_exported_and_corruption_is_refused() {
        let root = std::env::temp_dir().join(format!(
            "neardesk-plugin-export-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = Store::open(&root.join("store")).unwrap();
        let release = release(ComponentKind::Strategy);
        store
            .stage(&release, |_| Ok(Box::new(Cursor::new(b"plugin".to_vec()))))
            .unwrap();
        assert!(
            export_active_plugins(&store, &root.join("export"), "windows-x86_64", 1)
                .unwrap()
                .is_none()
        );
        store.begin_activation(&release).unwrap();
        assert!(export_confirmed(&store, &root.join("export"), &release).is_err());
        store.confirm_activation(&release).unwrap();
        let directory = export_confirmed(&store, &root.join("export"), &release).unwrap();
        assert_eq!(
            fs::read(directory.join("manifest.json")).unwrap(),
            release.bytes()
        );
        assert_eq!(
            export_confirmed(&store, &root.join("export"), &release).unwrap(),
            directory
        );
        fs::write(
            store.root().join("objects").join(sha256(b"plugin")),
            b"broken",
        )
        .unwrap();
        assert!(export_confirmed(&store, &root.join("export"), &release).is_err());
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn confirmed_host_packages_are_not_exported() {
        let root = std::env::temp_dir().join(format!(
            "neardesk-host-export-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = Store::open(&root.join("store")).unwrap();
        let release = release(ComponentKind::Host);
        store
            .stage(&release, |_| Ok(Box::new(Cursor::new(b"plugin".to_vec()))))
            .unwrap();
        store.begin_activation(&release).unwrap();
        store.confirm_activation(&release).unwrap();
        assert!(export_confirmed(&store, &root.join("export"), &release).is_err());
        assert!(!root.join("export").exists());
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }
}
