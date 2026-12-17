//! Verify folder configuration against the authenticated incoming file session.
use hbb_common::{anyhow::anyhow, bail, ResultType};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::ErrorKind,
    path::{Component, Path},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceSender {
    pub peer: String,
    pub recipient: String,
    pub verified_key: Option<String>,
}

pub(super) const OWNER_KEY: &str = "_owner_device_key";
pub(super) const INITIALIZE_ON_RESUME: &str = "_initialize_on_resume";

// Older desktop builds wrote the three-digit groups from the ID display into
// membership fields. Other strings, including folder IDs, are opaque.
fn grouped_device_id(id: &str) -> bool {
    let Some((first, rest)) = id.split_once(' ') else { return false };
    (1..=3).contains(&first.len()) && first.bytes().all(|b| b.is_ascii_digit())
        && rest.split(' ').all(|part| part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit()))
}

pub(super) fn repair_stored_peer_ids(raw: &str) -> ResultType<Option<String>> {
    // Avoid parsing an unchanged record again on every scheduler poll.
    if !raw.split('"').any(grouped_device_id) { return Ok(None); }
    fn repair(value: Option<&mut Value>) -> bool {
        let Some(Value::String(id)) = value else { return false };
        if !grouped_device_id(id) { return false; }
        id.retain(|c| c != ' ');
        true
    }
    let mut records: Vec<Value> = serde_json::from_str(raw)?;
    let mut changed = false;
    for record in &mut records {
        changed |= repair(record.get_mut("owner"));
        if let Some(targets) = record.get_mut("participants").and_then(Value::as_array_mut) {
            let mut ids_changed = false;
            for target in targets.iter_mut() { ids_changed |= repair(target.get_mut("peer")); }
            if ids_changed {
                let mut unique = std::collections::HashSet::new();
                if targets.iter().filter_map(|target| target["peer"].as_str()).any(|p| !unique.insert(p)) {
                    bail!("旧同步配置中同一台电脑出现两次，请核对其目录");
                }
            }
            changed |= ids_changed;
        }
        if let Some(removals) = record.get_mut("pending_removals").and_then(Value::as_array_mut) {
            for peer in removals { changed |= repair(Some(peer)); }
        }
    }
    if changed { Ok(Some(serde_json::to_string(&records)?)) } else { Ok(None) }
}

pub(super) fn root_for<'a>(record: &'a Value, peer: &str) -> Option<&'a str> {
    record["participants"]
        .as_array()?
        .iter()
        .find(|p| p["peer"].as_str() == Some(peer))?["root"]
        .as_str()
}

pub(super) fn authorize(
    previous: Option<&Value>,
    record: &Value,
    sender: &WorkspaceSender,
    pinned: Option<&str>,
) -> ResultType<()> {
    if record["owner"].as_str() != Some(sender.peer.as_str())
        || previous.is_some_and(|old| old["owner"] != record["owner"])
        || !crate::common::is_valid_untrusted_peer_id(&sender.recipient)
        || sender.peer == sender.recipient
    {
        bail!("仅同步文件夹创建者可更新配置");
    }
    for key in pinned
        .into_iter()
        .chain(previous.and_then(|old| old[OWNER_KEY].as_str()))
        .filter(|key| !key.is_empty())
    {
        if sender.verified_key.as_deref() != Some(key) {
            bail!("同步文件夹创建者的设备身份不符");
        }
    }
    let withdrawal = record["deleted"] == true
        && record["participants"]
            .as_array()
            .is_some_and(|p| p.len() == 1)
        && root_for(record, &sender.peer).is_some();
    if !withdrawal && root_for(record, &sender.recipient).is_none() {
        bail!("此电脑不在同步文件夹的参与者中");
    }
    Ok(())
}

fn public_record(record: &Value) -> Value {
    let mut value = record.clone();
    if let Some(object) = value.as_object_mut() {
        object.remove(OWNER_KEY);
        object.remove(INITIALIZE_ON_RESUME);
        object.remove("pending_removals");
        object.entry("deleted").or_insert(Value::Bool(false));
    }
    value
}

pub(super) fn prepare(
    previous: Option<&Value>,
    record: &mut Value,
    sender: &WorkspaceSender,
) -> ResultType<()> {
    if previous.is_some_and(|old| {
        old["revision"] == record["revision"] && public_record(old) != public_record(record)
    }) {
        bail!("同一版本的同步文件夹配置不一致");
    }
    if let Some(key) = sender.verified_key.as_ref() {
        record[OWNER_KEY] = Value::String(key.clone());
    }
    if record["deleted"] == true {
        return Ok(());
    }
    let local = root_for(record, &sender.recipient).ok_or_else(|| anyhow!("缺少本机同步目录"))?;
    let newly_assigned = previous.is_none_or(|old| {
        old["deleted"] == true || root_for(old, &sender.recipient) != Some(local)
    });
    if !newly_assigned && !previous.is_some_and(|old| old[INITIALIZE_ON_RESUME] == true) {
        return Ok(());
    }
    let root = Path::new(local);
    if !root.is_absolute() || root.components().any(|c| c == Component::ParentDir) {
        bail!("本机同步目录必须是绝对路径");
    }
    #[cfg(target_os = "android")]
    if !crate::common::is_peer_path_allowed(local, false) {
        bail!("Permission denied");
    }
    match fs::symlink_metadata(root) {
        Ok(meta) if meta.is_dir() && !super::paths::is_link(&meta) => {
            super::history::allowed_root(root)?
        }
        Ok(_) => bail!("请选择普通文件夹作为本机同步目录"),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if record["paused"] == true {
                record[INITIALIZE_ON_RESUME] = Value::Bool(true);
                return Ok(());
            }
            // The owner can select a path whose parents have never existed on this
            // computer. Only the initial assignment may create a missing replica.
            let mut base = root;
            let mut missing = Vec::new();
            while !base.try_exists()? {
                missing.push(base.file_name().and_then(|n| n.to_str())
                    .ok_or_else(|| anyhow!("同步目录所在磁盘不可用"))?);
                base = base.parent().ok_or_else(|| anyhow!("同步目录的父目录不存在"))?;
            }
            for dir in base.ancestors() {
                let meta = fs::symlink_metadata(dir)?;
                if !meta.is_dir() || super::paths::is_link(&meta) {
                    bail!("同步目录包含链接或非目录路径");
                }
            }
            super::history::allowed_root(base)?;
            if !missing.is_empty() {
                missing.reverse();
                super::rooted::Entry::new(base, &missing.join("/"), true)?.directory(true)?;
            }
            super::history::allowed_root(root)?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn new_replica_rejects_protected_parents_before_creating_anything() {
        let base = tempfile::tempdir().unwrap();
        let sender = WorkspaceSender { peer: "owner".into(), recipient: "member".into(), verified_key: None };
        let root = base.path().join("missing/.neardesk-history/nested");
        let mut record = json!({"participants":[{"peer":"member","root":root}]});
        assert!(prepare(None, &mut record, &sender).is_err());
        assert!(!base.path().join("missing").exists());
    }

    #[test]
    fn configured_owner_recipient_and_revisions_survive_replay() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("work/projects/team");
        let owner = WorkspaceSender {
            peer: "owner".into(),
            recipient: "member".into(),
            verified_key: Some("pinned".into()),
        };
        let mut v = json!({"owner":"owner", "revision":1, "paused":true, "participants":[{"peer":"owner","root":"/owner"},{"peer":"member","root":root}]});
        authorize(None, &v, &owner, Some("pinned")).unwrap();
        assert!(authorize(None, &v, &owner, Some("wrong device")).is_err());
        assert!(authorize(
            None,
            &v,
            &WorkspaceSender {
                peer: "other".into(),
                ..owner.clone()
            },
            None
        )
        .is_err());
        assert!(authorize(
            None,
            &v,
            &WorkspaceSender {
                recipient: "third".into(),
                ..owner.clone()
            },
            None
        )
        .is_err());
        prepare(None, &mut v, &owner).unwrap();
        assert!(!base.path().join("work").exists());
        assert_eq!(v[INITIALIZE_ON_RESUME], true);
        let mut active = public_record(&v);
        active["revision"] = 2.into();
        active["paused"] = false.into();
        prepare(Some(&v), &mut active, &owner).unwrap();
        assert!(root.is_dir());
        fs::remove_dir(&root).unwrap();
        let mut replay = public_record(&active);
        prepare(Some(&active), &mut replay, &owner).unwrap();
        assert!(!root.exists());
        replay["paused"] = true.into();
        assert!(prepare(Some(&active), &mut replay, &owner).is_err());
        let withdrawal = json!({"owner":"owner","deleted":true,"participants":[{"peer":"owner","root":"/owner"}]});
        authorize(Some(&active), &withdrawal, &owner, None).unwrap();
    }
}
