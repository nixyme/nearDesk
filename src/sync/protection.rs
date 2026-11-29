//! The source authorizes one name and generation. The recipient verifies it and archives before removal.
use super::{
    apply, history,
    journal::{self, Cursor, Edge, Object, Observation},
    mutation,
    scan::FileIndexEntry,
};
use hbb_common::{anyhow::anyhow, bail, config::Config, sodiumoxide::crypto::sign, ResultType};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path};

pub fn digest(value: &impl Serialize) -> ResultType<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(value)?)))
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Binding {
    pub pair: String,
    pub source: Object,
    pub destination: Object,
    pub key: String,
}
impl Binding {
    pub fn new(pair: &str, source: &Observation, destination: &Observation) -> Self {
        Self {
            pair: pair.into(),
            source: source.root,
            destination: destination.root,
            key: source.key.clone(),
        }
    }
    fn check(&self, root: &Path) -> ResultType<String> {
        if self.pair.len() != 64
            || !self.pair.bytes().all(|b| b.is_ascii_hexdigit())
            || self.key.len() != 64
            || !self.key.bytes().all(|b| b.is_ascii_hexdigit())
            || journal::object(root)? != self.destination
        {
            bail!("同步根目录身份已改变");
        }
        Ok(format!("pair-{}", self.pair))
    }
    pub fn register(&self, root: &Path) -> ResultType<()> {
        history::remember(root, &self.check(root)?, &serde_json::to_vec(self)?)
    }
    pub fn register_source(&self, root: &Path) -> ResultType<()> {
        if self.pair.len() != 64
            || !self.pair.bytes().all(|b| b.is_ascii_hexdigit())
            || journal::object(root)? != self.source
            || self.key != hex::encode(Config::get_key_pair().1)
        {
            bail!("同步来源身份不匹配");
        }
        history::remember(
            root,
            &format!("source-{}", self.pair),
            &serde_json::to_vec(self)?,
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Claim {
    pub binding: Binding,
    pub path: String,
    pub original: Object,
    pub target: Object,
    pub content: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Candidate {
    pub claim: Claim,
    pub chain: Vec<Edge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_directory: Option<Object>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tombstone {
    pub claim: Claim,
    pub journal: Option<Cursor>,
    pub signed: Vec<u8>,
}
fn payload(claim: &Claim, event: Option<Cursor>) -> ResultType<Vec<u8>> {
    Ok(serde_json::to_vec(&(
        "neardesk/folder-delete/v1",
        claim,
        event,
    ))?)
}

pub fn witness(
    root: &str,
    from: Option<Cursor>,
    candidates: &[Candidate],
    approved: bool,
) -> ResultType<Vec<Option<Tombstone>>> {
    if candidates.len() > 256 {
        bail!("too many deletion candidates");
    }
    let root_path = Path::new(root);
    history::allowed_root(root_path)?;
    let current = journal::object(root_path)?;
    let (secret, public) = Config::get_key_pair();
    let secret =
        sign::SecretKey::from_slice(&secret).ok_or_else(|| anyhow!("missing device key"))?;
    let key = hex::encode(public);
    let interested = candidates
        .iter()
        .flat_map(|c| c.chain.iter().map(|e| e.file.1))
        .collect();
    let changes = from
        .filter(|_| !approved)
        .and_then(|cursor| journal::changes(root_path, cursor, &interested));
    let mut answers = Vec::with_capacity(candidates.len());
    if let Some(first) = candidates.first() {
        let binding = &first.claim.binding;
        if binding.pair.len() != 64
            || !binding.pair.bytes().all(|b| b.is_ascii_hexdigit())
            || candidates.iter().any(|c| &c.claim.binding != binding)
            || history::record(root_path, &format!("source-{}", binding.pair))?.as_deref()
                != Some(serde_json::to_vec(binding)?.as_slice())
        {
            bail!("同步来源尚未绑定该配对");
        }
    }
    for candidate in candidates {
        let claim = &candidate.claim;
        if claim.binding.source != current || claim.binding.key != key {
            bail!("同步来源身份已改变");
        }
        let expected_names: Vec<_> = claim.path.rsplit('/').collect();
        if candidate.chain.len() != expected_names.len()
            || candidate.chain.is_empty()
            || candidate.chain[0].file != claim.original
            || candidate.chain.last().unwrap().parent != current
            || candidate
                .chain
                .iter()
                .zip(expected_names)
                .any(|(e, name)| e.name != name)
            || candidate.chain.windows(2).any(|c| c[0].parent != c[1].file)
        {
            bail!("invalid file identity chain");
        }
        // Same check on both sides, including the source's current ignore rules.
        if candidate.replacement_directory == Some(claim.original) { bail!("源目录项身份未改变"); }
        mutation::confirm_absent(root, &claim.path, candidate.replacement_directory)?;
        let event = changes
            .as_ref()
            .and_then(|c| c.removal(&candidate.chain))
            .and_then(|at| {
                from.map(|cursor| Cursor {
                    journal: cursor.journal,
                    next: at,
                })
            });
        answers.push(if approved || event.is_some() {
            Some(Tombstone {
                signed: sign::sign(&payload(claim, event)?, &secret),
                claim: claim.clone(),
                journal: event,
            })
        } else {
            None
        });
    }
    Ok(answers)
}

pub fn remove(
    root: &str,
    proof: &Tombstone,
    expected: &FileIndexEntry,
    directory: bool,
    keep_parents: bool,
) -> ResultType<()> {
    let claim = &proof.claim;
    let root_path = Path::new(root);
    let binding = &claim.binding;
    let grant = binding.check(root_path)?;
    if history::record(root_path, &grant)?.as_deref()
        != Some(serde_json::to_vec(binding)?.as_slice())
    {
        bail!("同步删除来源未经配对");
    }
    let key = hex::decode(&binding.key)?;
    let public = sign::PublicKey::from_slice(&key).ok_or_else(|| anyhow!("invalid peer key"))?;
    if sign::verify(&proof.signed, &public).ok().as_deref()
        != Some(payload(claim, proof.journal)?.as_slice())
        || claim.content != digest(&(directory, expected.size, &expected.blocks))?
    {
        bail!("无效的同步删除凭据");
    }
    let receipt = format!("removed-{}", digest(proof)?);
    if history::record(root_path, &receipt)?.is_some() {
        return Ok(());
    }
    let path = mutation::target(root, &claim.path)?;
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return history::remember(root_path, &receipt, b"done")
        }
        Err(e) => return Err(e.into()),
        Ok(meta) if super::paths::is_link(&meta) || meta.is_dir() != directory => {
            bail!("目标已被替换")
        }
        Ok(_) => (),
    }
    if journal::object(&path)? != claim.target {
        bail!("目标文件已重建，保留新版本");
    }
    if directory {
        #[cfg(windows)]
        journal::dispose_file(journal::lock_file(&path, claim.target)?)?;
        #[cfg(not(windows))]
        fs::remove_dir(&path)?;
    } else {
        #[cfg(windows)]
        let locked = journal::lock_file(&path, claim.target)?;
        mutation::verify_expected(&path, Some(expected))?;
        history::file(root_path, &claim.path, expected)?;
        mutation::verify_expected(&path, Some(expected))?;
        if journal::object(&path)? != claim.target {
            bail!("目标文件已重建");
        }
        #[cfg(windows)]
        {
            journal::dispose_file(locked)?;
            if !keep_parents {
                apply::prune_empty_parents(&root_path.canonicalize()?, &path);
            }
        }
        #[cfg(not(windows))]
        if keep_parents {
            fs::remove_file(&path)?;
        } else {
            apply::apply_delete(root_path, &claim.path)?;
        }
    }
    history::remember(root_path, &receipt, b"done")
}
