use super::*;
use std::{
    fs,
    time::{SystemTime, UNIX_EPOCH},
};
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "neardesk-session-download-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&p).unwrap();
        Self(p.canonicalize().unwrap())
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn response(bytes: &[u8], offset: u64) -> Value {
    let count = bytes.len().min(offset as usize + 32768);
    let part = &bytes[offset as usize..count];
    json!({"kind":"device_read","state":"completed","stdout_truncated":false,
        "device_result":{"operation":"aifpv_logs","transfer_complete":true,"checksum_verified":true,"source_truncated":false,"bytes":bytes.len(),"sha256":hex::encode(Sha256::digest(bytes))},
        "stdout":{"offset":offset,"next_offset":count,"available_bytes":bytes.len(),"data_hex":hex::encode(part)}})
}
fn args(root: &Path) -> Download {
    Download {
        peer: "pc9950".into(),
        request_id: "capture-1".into(),
        destination: root.join("logs.tar"),
        timeout_ms: 1000,
    }
}
#[test]
fn interrupted_download_resumes_and_never_reruns_the_capture() {
    let root = Scratch::new();
    let bytes: Vec<u8> = (0..90000).map(|n| (n % 251) as u8).collect();
    let mut calls = 0;
    let result = download(args(&root.0), &root.0, "paired-key", |offset, _| {
        calls += 1;
        if calls == 3 {
            return Err("connection lost".into());
        }
        Ok(response(&bytes, offset))
    });
    assert!(result.is_err());
    assert!(!root.0.join("logs.tar").exists());
    let result = download(args(&root.0), &root.0, "paired-key", |offset, _| {
        Ok(response(&bytes, offset))
    })
    .unwrap();
    assert_eq!(result["transfer_verified"], true);
    assert_eq!(fs::read(root.0.join("logs.tar")).unwrap(), bytes);
    assert!(
        download(args(&root.0), &root.0, "paired-key", |offset, _| Ok(
            response(&bytes, offset)
        ))
        .is_err()
    );
}
#[test]
fn failure_state_and_changed_or_tampered_source_cannot_publish_an_archive() {
    let root = Scratch::new();
    let bytes = vec![7; 40000];
    assert!(download(args(&root.0), &root.0, "key", |offset, _| {
        let mut v = response(&bytes, offset);
        v["state"] = json!("failed");
        Ok(v)
    })
    .is_err());
    assert!(!root.0.join(".logs.tar.neardesk-part").exists());
    let mut calls = 0;
    assert!(download(args(&root.0), &root.0, "key", |offset, _| {
        calls += 1;
        if calls == 3 {
            return Err("offline".into());
        }
        Ok(response(&bytes, offset))
    })
    .is_err());
    assert!(
        download(args(&root.0), &root.0, "different-key", |offset, _| Ok(
            response(&bytes, offset)
        ))
        .is_err()
    );
    fs::write(root.0.join(".logs.tar.neardesk-part"), vec![8; 32768]).unwrap();
    assert!(
        download(args(&root.0), &root.0, "key", |offset, _| Ok(response(
            &bytes, offset
        )))
        .unwrap_err()
        .contains("prefix mismatch")
    );
    assert!(!root.0.join("logs.tar").exists());
}
