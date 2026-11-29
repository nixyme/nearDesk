//! Login challenges for unattended sync survive restart and are shared by all
//! local windows. A delayed failure may only replace the receipt it started with.
use hbb_common::{anyhow::anyhow, bail, config::Config, ResultType};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{fs, io::ErrorKind, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    peer: String,
    expected: Option<String>,
    value: Option<String>,
}

pub(crate) fn query(request: &str) -> String {
    let result = serde_json::from_str(request)
        .map_err(Into::into)
        .and_then(|request| update(&Config::path("workspace-sync").join("access"), request));
    // An unavailable/corrupt receipt must not turn into an empty (unblocked) one.
    result.unwrap_or_else(|_| "unavailable".into())
}

fn update(root: &Path, request: Request) -> ResultType<String> {
    if !crate::common::is_valid_untrusted_peer_id(&request.peer) {
        bail!("invalid sync participant");
    }
    let path = root.join(format!("{}.json", hex::encode(Sha256::digest(request.peer.as_bytes()))));
    let read = || match fs::read_to_string(&path) {
        Ok(raw) => Ok(raw),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    };
    let Some(value) = request.value else { return Ok(read()?); };
    let receipt: (Option<String>, String) = serde_json::from_str(&value)?;
    match receipt {
        (Some(revision), kind)
            if (revision.is_empty() || uuid::Uuid::parse_str(&revision).is_ok())
                && matches!(kind.as_str(), "input-password" | "re-input-password" | "input-2fa"
                    | "wait-remote-accept-nook" | "select-windows-session" | "file-access-denied") => {}
        (None, nonce) if uuid::Uuid::parse_str(&nonce).is_ok() => {}
        _ => bail!("invalid sync authentication receipt"),
    }
    fs::create_dir_all(root)?;
    let _lease = super::workspace::lock_record(&path)?;
    if let Some(expected) = request.expected {
        let current = read()?;
        if current != expected { return Ok(current); }
    }
    neardesk_update::atomic_write(&path, value.as_bytes()).map_err(|e| anyhow!("{e}"))?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_challenge_cannot_replace_verified_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let change = |expected: Option<&str>, value: Option<&str>| {
            update(dir.path(), Request { peer: "123456".into(),
                expected: expected.map(String::from), value: value.map(String::from) }).unwrap()
        };
        assert_eq!(change(None, None), "");
        let verified = serde_json::json!([null, uuid::Uuid::new_v4().to_string()]).to_string();
        assert_eq!(change(None, Some(&verified)), verified);
        let denied = r#"["","re-input-password"]"#;
        assert_eq!(change(Some(""), Some(denied)), verified);
        assert_eq!(change(Some(&verified), Some(denied)), denied);
        assert_eq!(change(None, None), denied);
    }
}
