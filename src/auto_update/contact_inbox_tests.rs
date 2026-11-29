use super::*;
use hbb_common::sodiumoxide::crypto::sign;
use neardesk_update::{sha256, Component, Manifest};

#[test]
fn a_restored_host_only_accepts_an_automatic_offer_newer_than_the_rollback() {
    assert!(rollback_hold(HostPhase::RolledBack, 123, 122));
    assert!(rollback_hold(HostPhase::RolledBack, 123, 123));
    assert!(!rollback_hold(HostPhase::RolledBack, 123, 124));
    assert!(!rollback_hold(HostPhase::Committed, 121, 122));
}

fn fixture() -> VerifiedRelease {
    let files = [("same", &b"unchanged"[..]), ("new", &b"new bytes"[..]), ("empty", &b""[..]), ("duplicate", &b"new bytes"[..])];
    let manifest = Manifest {
        schema: 1, version: "2.0.0".into(), sequence: 1234, platform: "windows-x86_64".into(),
        expires_unix: 4_000_000_000, minimum_host_version: None,
        components: vec![Component {
            id: "host".into(), version: "2.0.0".into(), kind: ComponentKind::Host,
            host_api: 1, host_version: ">=1".into(), requires: Default::default(),
            files: files.iter().map(|(name, data)| FileEntry {
                path: (*name).into(), size: data.len() as u64, sha256: sha256(data),
            }).collect(),
        }],
    };
    let seed = sign::Seed::from_slice(&[86; 32]).unwrap();
    let (key, secret) = sign::keypair_from_seed(&seed);
    let payload = serde_json::to_string(&manifest).unwrap();
    let signature = hex::encode(sign::sign_detached(payload.as_bytes(), &secret).to_bytes());
    let bytes = serde_json::to_vec(&json!({"payload":payload,"signature":signature})).unwrap();
    VerifiedRelease::verify_with_key(&bytes, &key.0, "windows-x86_64", 1).unwrap()
}

#[test]
fn signed_objects_resume_after_disconnect_then_publish_together() {
    let temp = tempfile::tempdir().unwrap();
    let stage = temp.path().join("private");
    let install = temp.path().join("installed");
    let inbox = temp.path().join("incoming");
    fs::create_dir(&install).unwrap();
    fs::write(install.join("same"), b"unchanged").unwrap();
    fs::write(install.join("new"), b"bad bytes").unwrap(); // same size, changed hash
    let release = fixture();
    let incoming = &release.manifest().components[0].files[1];
    assert_eq!(offsets(&stage, &install, &release).unwrap()["offsets"], json!([9,0,0,0]));
    append_object_block(&stage, incoming, 0, b"new").unwrap();
    assert_eq!(offsets(&stage, &install, &release).unwrap()["offsets"], json!([9,3,0,3]));
    assert!(append_object_block(&stage, incoming, 8, b"x").is_err());
    assert!(append_object_block(&stage, incoming, 3, b"far too large").is_err());
    append_object_block(&stage, incoming, 3, b" wrong").unwrap();
    assert!(finish(&stage, &inbox, &release).is_err());
    let arrived = inbox.join(release.directory_name());
    assert!(!arrived.exists());
    assert_eq!(offsets(&stage, &install, &release).unwrap()["offsets"], json!([9,0,0,0]));
    append_object_block(&stage, incoming, 0, b"new bytes").unwrap();
    append_object_block(&stage, incoming, 0, b"new").unwrap();
    assert_eq!(finish(&stage, &inbox, &release).unwrap()["state"], "staged");
    assert_eq!(fs::read(arrived.join("manifest.json")).unwrap(), release.bytes());
    assert!(!stage.exists());
    assert_eq!(finish(&stage, &inbox, &release).unwrap()["state"], "staged");
}

#[test]
fn the_production_receiver_rejects_a_foreign_signature_before_creating_objects() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("scratch");
    let inbox = temp.path().join("inbox");
    let release = fixture();
    assert!(transact(&root, &inbox, Request::Offer{}, release.bytes()).is_err());
    assert!(!root.join(release.digest()).exists());
    assert!(!inbox.exists());
    assert!(serde_json::from_value::<Request>(json!({"op":"host_update_put_v1",
        "release":"abc","object":"hash","offset":0,"path":"unlisted"})).is_err());
}
