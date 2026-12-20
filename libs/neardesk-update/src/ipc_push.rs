//! Transfer an already received release from a user process to the protected update store.
//! The service accepts bounded bytes, never a caller-controlled filesystem path.
use crate::{checked_path, manifest::valid_hash, store::matches_file, Result, Store, VerifiedRelease};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::PathBuf,
};

pub const IPC_PUSH_BLOCK: usize = 64 * 1024;
const MAX_PUSH_BYTES: u64 = 4 * 1024 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "operation", rename_all = "kebab-case", deny_unknown_fields)]
pub enum IpcPush {
    Begin {
        manifest: String,
    },
    Chunk {
        digest: String,
        object: String,
        offset: u64,
        data: Vec<u8>,
    },
    Finish {
        digest: String,
    },
}

/// The embedding application must authenticate the local caller and own the store's
/// writer lease. Signature, compatibility, sequence and object checks stay inside this boundary.
pub fn receive_ipc_push(
    store: &Store,
    request: IpcPush,
    platform: &str,
    host_version: &str,
    now: u64,
) -> Result<Value> {
    receive_with_key(
        store,
        request,
        platform,
        host_version,
        now,
        &crate::PUBLIC_KEY,
    )
}

fn receive_with_key(
    store: &Store,
    request: IpcPush,
    platform: &str,
    host_version: &str,
    now: u64,
    key: &[u8; 32],
) -> Result<Value> {
    if !store.is_writer() {
        return Err("update store is read-only".into());
    }
    let release = match &request {
        IpcPush::Begin { manifest } => {
            VerifiedRelease::verify_with_key(manifest.as_bytes(), key, platform, now)?
        }
        IpcPush::Chunk { digest, .. } | IpcPush::Finish { digest } => {
            let path = checked_path(&transfer_root(store, digest)?, "manifest.json")?;
            let bytes = crate::store::read_bounded(&path, crate::MAX_MANIFEST_BYTES)?;
            let release = VerifiedRelease::verify_with_key(&bytes, key, platform, now)?;
            if release.digest() != digest {
                return Err("IPC release identity changed".into());
            }
            release
        }
    };
    release.compatible_with(host_version, 1)?;
    let sequence = release.manifest().sequence;
    if store.is_rejected(sequence)? {
        return Err("release is quarantined on this machine".into());
    }
    let active = store.active()?;
    if active
        .as_ref()
        .is_some_and(|active| active.sequence > sequence)
    {
        return Err("release is older than the active generation".into());
    }
    if active
        .as_ref()
        .is_some_and(|active| active.digest == release.digest())
        || store
            .staged()?
            .as_ref()
            .is_some_and(|staged| staged.digest == release.digest())
    {
        return Ok(json!({"digest":release.digest(),"staged":true}));
    }
    let total = release
        .manifest()
        .components
        .iter()
        .flat_map(|c| &c.files)
        .try_fold(0u64, |total, file| total.checked_add(file.size))
        .ok_or("release size overflow")?;
    if total > MAX_PUSH_BYTES {
        return Err("IPC release exceeds 4 GiB".into());
    }
    let root = transfer_root(store, release.digest())?;
    match request {
        IpcPush::Begin { .. } => {
            fs::create_dir_all(checked_path(&root, "objects")?)?;
            crate::atomic_write(&checked_path(&root, "manifest.json")?, release.bytes())?;
            // This is a transfer hint only. Stage rechecks every cached hash
            // under the writer lease even when a sender skips those objects.
            let mut cached = std::collections::BTreeSet::new();
            for entry in release.manifest().components.iter().flat_map(|c| &c.files) {
                let object = checked_path(store.root(), &format!("objects/{}", entry.sha256))?;
                if !cached.contains(&entry.sha256) && matches_file(&object, entry)? {
                    cached.insert(&entry.sha256);
                }
            }
            Ok(json!({"digest":release.digest(),"staged":false,"cached":cached}))
        }
        IpcPush::Chunk {
            object,
            offset,
            data,
            ..
        } => {
            if !valid_hash(&object) || data.len() > IPC_PUSH_BLOCK {
                return Err("invalid IPC object or block size".into());
            }
            let entry = release
                .manifest()
                .components
                .iter()
                .flat_map(|c| &c.files)
                .find(|entry| entry.sha256 == object)
                .ok_or("object is absent from the signed manifest")?;
            let end = append_object_block(&root, entry, offset, &data)?;
            Ok(json!({"digest":release.digest(),"offset":end,"staged":false}))
        }
        IpcPush::Finish { .. } => {
            // Store::stage rehashes each object into immutable storage before publishing staged.json.
            let digest = release.digest().to_owned();
            store.stage(&release, |entry| {
                let path = checked_path(&root, &format!("objects/{}", entry.sha256))?;
                Ok(Box::new(fs::File::open(path)?))
            })?;
            // The digest is validated and the root is owned by this store. Preserve the
            // successful stage even when disposable transfer-cache cleanup fails.
            let cleanup_error = fs::remove_dir_all(&root)
                .err()
                .map(|error| error.to_string());
            Ok(json!({"digest":digest,"staged":true,"cleanup_error":cleanup_error}))
        }
    }
}

/// Append to a signed inventory object inside a private transfer directory. Retries of an
/// acknowledged block never truncate later identical data. The caller owns the transfer lease.
pub fn append_object_block(root: &std::path::Path, entry: &crate::FileEntry, offset: u64, data: &[u8]) -> Result<u64> {
    if !valid_hash(&entry.sha256) || data.len() > 128 * 1024 { return Err("invalid object block".into()); }
    let end = offset
        .checked_add(data.len() as u64)
        .filter(|end| *end <= entry.size)
        .ok_or("IPC block exceeds signed object size")?;
    if data.is_empty() && entry.size != 0 {
        return Err("empty IPC object block".into());
    }
    let path = checked_path(&root, &format!("objects/{}", entry.sha256))?;
    // Retries may follow a lost IPC acknowledgment or a busy writer lease.
    // Confirm identical blocks without truncating later data. A changed block
    // repairs only this owned scratch file; staging still verifies the full hash.
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    let length = file.metadata()?.len();
    if length < offset {
        return Err("IPC object offset mismatch; retry from zero".into());
    }
    if length >= end && entry.size != 0 {
        file.seek(SeekFrom::Start(offset))?;
        let mut present = vec![0; data.len()];
        file.read_exact(&mut present)?;
        if present == data {
            return Ok(end);
        }
    }
    file.set_len(offset)?;
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(data)?;
    if end == entry.size {
        file.sync_all()?;
    }
    Ok(end)
}

fn transfer_root(store: &Store, digest: &str) -> Result<PathBuf> {
    if !valid_hash(digest) {
        return Err("invalid IPC release digest".into());
    }
    checked_path(store.root(), &format!("incoming-ipc/{digest}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{sha256, Component, ComponentKind, FileEntry, Manifest};
    use ring::signature::{Ed25519KeyPair, KeyPair};
    #[test]
    fn local_ipc_never_trusts_a_source_path_or_an_unverified_object() {
        let root = std::env::temp_dir().join(format!(
            "neardesk-ipc-push-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = Store::open(&root).unwrap();
        let key = Ed25519KeyPair::from_seed_unchecked(&[71; 32]).unwrap();
        let public: [u8; 32] = key.public_key().as_ref().try_into().unwrap();
        let data = b"a signed component delivered from the user process";
        let object = sha256(data);
        let manifest = Manifest {
            schema: 1,
            sequence: 9,
            version: "1.5.34".into(),
            platform: "windows-x86_64".into(),
            expires_unix: 4_000_000_000,
            minimum_host_version: None,
            components: vec![Component {
                id: "host".into(),
                version: "1.5.34".into(),
                kind: ComponentKind::Host,
                host_api: 1,
                host_version: ">=1.5.0".into(),
                requires: Default::default(),
                files: vec![FileEntry {
                    path: "neardesk.dll".into(),
                    sha256: object.clone(),
                    size: data.len() as u64,
                }],
            }],
        };
        let payload = serde_json::to_string(&manifest).unwrap();
        let envelope=json!({"payload":payload,"signature":crate::manifest::encode_hex(key.sign(payload.as_bytes()).as_ref())}).to_string();
        let digest = sha256(payload.as_bytes());
        let call =
            |request| receive_with_key(&store, request, "windows-x86_64", "1.5.0", 1, &public);
        assert!(
            receive_ipc_push(
                &store,
                IpcPush::Begin {
                    manifest: envelope.clone()
                },
                "windows-x86_64",
                "1.5.0",
                1
            )
            .is_err(),
            "production pin rejects this test key"
        );
        assert!(!root.join("incoming-ipc").exists());
        call(IpcPush::Begin {
            manifest: envelope.clone(),
        })
        .unwrap();
        assert!(call(IpcPush::Chunk {
            digest: digest.clone(),
            object: "../escape".into(),
            offset: 0,
            data: vec![1]
        })
        .is_err());
        assert!(call(IpcPush::Chunk {
            digest: digest.clone(),
            object: object.clone(),
            offset: 0,
            data: vec![1; data.len() + 1]
        })
        .is_err());
        assert!(
            call(IpcPush::Finish {
                digest: digest.clone()
            })
            .is_err(),
            "incomplete transfers cannot stage"
        );
        call(IpcPush::Chunk {
            digest: digest.clone(),
            object: object.clone(),
            offset: 0,
            data: vec![b'x'; data.len()],
        })
        .unwrap();
        assert!(
            call(IpcPush::Finish {
                digest: digest.clone()
            })
            .is_err(),
            "same size with wrong hash cannot stage"
        );
        assert!(store.staged().unwrap().is_none());
        call(IpcPush::Chunk {
            digest: digest.clone(),
            object: object.clone(),
            offset: 0,
            data: data[..7].to_vec(),
        })
        .unwrap();
        call(IpcPush::Chunk {
            digest: digest.clone(),
            object,
            offset: 7,
            data: data[7..].to_vec(),
        })
        .unwrap();
        // Replaying a previously acknowledged block cannot truncate the later blocks.
        call(IpcPush::Chunk {
            digest: digest.clone(),
            object: sha256(data),
            offset: 0,
            data: data[..7].to_vec(),
        })
        .unwrap();
        assert!(serde_json::from_value::<IpcPush>(
            json!({"operation":"begin","manifest":"{}","source":"C:/private"})
        )
        .is_err());
        let done = call(IpcPush::Finish {
            digest: digest.clone(),
        })
        .unwrap();
        assert_eq!(done["staged"], true);
        assert_eq!(store.staged().unwrap().unwrap().digest, digest);
        assert_eq!(
            call(IpcPush::Begin { manifest: envelope.clone() }).unwrap()["staged"],
            true,
            "lost completion reply is idempotent"
        );
        let staged = root.join("staged.json");
        fs::remove_file(&staged).unwrap();
        let begin = || call(IpcPush::Begin { manifest: envelope.clone() }).unwrap();
        assert_eq!(begin()["cached"], json!([sha256(data)]));
        let cached = root.join("objects").join(sha256(data));
        fs::write(&cached, vec![b'x'; data.len()]).unwrap();
        assert!(call(IpcPush::Finish { digest: digest.clone() }).is_err());
        assert!(store.staged().unwrap().is_none());
        assert_eq!(begin()["cached"], json!([]));
        fs::write(cached, data).unwrap();
        assert_eq!(call(IpcPush::Finish { digest: digest.clone() }).unwrap()["staged"], true);
        let view = Store::view(&root).unwrap();
        assert!(receive_with_key(
            &view,
            IpcPush::Finish { digest },
            "windows-x86_64",
            "1.5.0",
            1,
            &public
        )
        .is_err());
        drop(view);
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }
}
