use crate::{Result, PUBLIC_KEY};
use ring::{digest, signature};
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_RELEASE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ComponentKind {
    Host,
    Strategy,
    WasmPlugin,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FileEntry {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub id: String,
    pub version: String,
    pub kind: ComponentKind,
    pub host_api: u32,
    pub host_version: String,
    #[serde(default)]
    pub requires: BTreeMap<String, String>,
    pub files: Vec<FileEntry>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: u32,
    pub sequence: u64,
    pub version: String,
    pub platform: String,
    pub expires_unix: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_host_version: Option<String>,
    pub components: Vec<Component>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Envelope {
    pub payload: String,
    pub signature: String,
}

/// Only construction by signature verification can produce a release accepted by the store.
pub struct VerifiedRelease {
    manifest: Manifest,
    envelope: Vec<u8>,
    digest: String,
}

impl VerifiedRelease {
    pub fn verify(bytes: &[u8], platform: &str, now_unix: u64) -> Result<Self> {
        Self::verify_with_key(bytes, &PUBLIC_KEY, platform, now_unix)
    }

    pub fn verify_with_key(
        bytes: &[u8],
        key: &[u8; 32],
        platform: &str,
        now_unix: u64,
    ) -> Result<Self> {
        if bytes.len() as u64 > MAX_MANIFEST_BYTES {
            return Err("release manifest exceeds size limit".into());
        }
        let envelope: Envelope = serde_json::from_slice(bytes)?;
        let sig = decode_hex(&envelope.signature)?;
        signature::UnparsedPublicKey::new(&signature::ED25519, key)
            .verify(envelope.payload.as_bytes(), &sig)
            .map_err(|_| "release signature rejected")?;
        let manifest: Manifest = serde_json::from_str(&envelope.payload)?;
        manifest.validate(platform)?;
        if now_unix != 0 && manifest.expires_unix <= now_unix {
            return Err("release manifest expired".into());
        }
        Ok(Self {
            digest: sha256(envelope.payload.as_bytes()),
            manifest,
            envelope: bytes.to_vec(),
        })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn bytes(&self) -> &[u8] {
        &self.envelope
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn directory_name(&self) -> String {
        format!("{}-{}", self.manifest.sequence, self.digest)
    }

    pub fn compatible_with(&self, host_version: &str, host_api: u32) -> Result<()> {
        let host = Version::parse(host_version)?;
        for c in &self.manifest.components {
            if c.host_api != host_api || !VersionReq::parse(&c.host_version)?.matches(&host) {
                return Err(format!(
                    "component {} is incompatible with host {} / API {}",
                    c.id, host, host_api
                )
                .into());
            }
        }
        Ok(())
    }
}

impl Manifest {
    fn validate(&self, platform: &str) -> Result<()> {
        if self.schema != 1
            || self.sequence == 0
            || self.platform != platform
            || self.expires_unix == 0
        {
            return Err("unsupported release schema, sequence, platform or expiry".into());
        }
        Version::parse(&self.version)?;
        if let Some(minimum) = &self.minimum_host_version {
            let minimum = Version::parse(minimum)?;
            if self.components.len() != 1
                || self.components[0].kind != ComponentKind::Host
                || self.components[0].id != "host"
                || minimum > Version::parse(&self.components[0].version)?
            {
                return Err("only a complete host release can set its minimum safe version".into());
            }
        }
        if self.components.is_empty() || self.components.len() > 64 {
            return Err("release must contain between 1 and 64 components".into());
        }
        let mut components = BTreeMap::new();
        let mut total = 0u64;
        let mut count = 0usize;
        for component in &self.components {
            if !valid_id(&component.id) || components.insert(&component.id, component).is_some() {
                return Err("invalid or duplicate component identity".into());
            }
            Version::parse(&component.version)?;
            VersionReq::parse(&component.host_version)?;
            if component.files.is_empty() {
                return Err(format!("component {} has no files", component.id).into());
            }
            let mut paths = BTreeSet::new();
            for file in &component.files {
                validate_path(&file.path)?;
                if file.size > MAX_FILE_BYTES || !valid_hash(&file.sha256) {
                    return Err("invalid artifact size or SHA-256".into());
                }
                total = total
                    .checked_add(file.size)
                    .ok_or("release size overflow")?;
                count += 1;
                if total > MAX_RELEASE_BYTES || count > 4096 {
                    return Err("release exceeds total size or file-count limit".into());
                }
                if !paths.insert(file.path.to_ascii_lowercase()) {
                    return Err("case-insensitive duplicate artifact path".into());
                }
            }
            for path in &paths {
                let mut parent = path.as_str();
                while let Some((p, _)) = parent.rsplit_once('/') {
                    if paths.contains(p) {
                        return Err("artifact is both a directory and a file".into());
                    }
                    parent = p;
                }
            }
        }
        for component in &self.components {
            for (id, constraint) in &component.requires {
                let dependency = components.get(id).ok_or("missing component dependency")?;
                if id == &component.id
                    || !VersionReq::parse(constraint)?
                        .matches(&Version::parse(&dependency.version)?)
                {
                    return Err("incompatible component dependency".into());
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn validate_path(path: &str) -> Result<()> {
    // Use the same spelling on Windows and Unix. In particular reject drive-relative paths,
    // alternate data streams, device names, trailing-dot aliases and URL metacharacters.
    if path.is_empty() || path.len() > 200 {
        return Err("invalid artifact path length".into());
    }
    for part in path.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with('.')
            || part.ends_with(' ')
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._- ".contains(&b))
        {
            return Err(format!("invalid artifact path: {path}").into());
        }
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && matches!(stem.as_bytes()[3], b'0'..=b'9'))
        {
            return Err("Windows device name in artifact path".into());
        }
    }
    Ok(())
}

pub(crate) fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn sha256(bytes: &[u8]) -> String {
    encode_hex(digest::digest(&digest::SHA256, bytes).as_ref())
}

pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(DIGITS[(byte >> 4) as usize] as char);
        output.push(DIGITS[(byte & 15) as usize] as char);
    }
    output
}

fn decode_hex(text: &str) -> Result<Vec<u8>> {
    if text.len() != 128 || !text.is_ascii() {
        return Err("invalid signature encoding".into());
    }
    text.as_bytes()
        .chunks_exact(2)
        .map(|chunk| {
            let hi = (chunk[0] as char)
                .to_digit(16)
                .ok_or("invalid signature hex")?;
            let lo = (chunk[1] as char)
                .to_digit(16)
                .ok_or("invalid signature hex")?;
            Ok(((hi << 4) | lo) as u8)
        })
        .collect()
}
