use crate::{checked_path, manifest::validate_path, store::read_bounded, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Written by the elevated bootstrapper only after enrolling a signed installation and
/// installing its independent recovery task. Ordinary updates cannot replace this file.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedHost {
    pub activity_api: u32,
    pub service: String,
    pub executable: String,
    pub library: String,
}

impl ManagedHost {
    pub fn read(state: &Path) -> Result<Self> {
        let config: Self =
            serde_json::from_slice(&read_bounded(&checked_path(state, "managed.json")?, 4096)?)?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<()> {
        if self.activity_api != 1
            || !self.service.to_ascii_lowercase().starts_with("neardesk")
            || !self
                .service
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || self.executable != format!("{}.exe", self.service)
            || self.library != "neardesk.dll"
        {
            return Err("unsupported managed host identity or activity protocol".into());
        }
        validate_path(&self.executable)?;
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostHealthChallenge {
    pub nonce: String,
    pub release_digest: String,
    pub expires_unix: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostHealthReceipt {
    pub nonce: String,
    pub release_digest: String,
    pub pid: u32,
    pub ready_unix: u64,
    pub host_version: String,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "kebab-case", deny_unknown_fields)]
pub enum HostRequest {
    Apply { digest: String },
    Rollback { digest: String },
}
