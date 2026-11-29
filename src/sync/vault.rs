//! Closed ciphertext trees have one source per round. A file-by-file merge can
//! pair encrypted names with the wrong directory IV or publish an incomplete snapshot.
use super::{
    ignore::IgnoreRules,
    scan::{FileIndexEntry, FolderIndex},
    workspace::Mode,
};
use hbb_common::{bail, ResultType};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(super) fn on_disk(dir: &Path) -> bool {
    [
        "gocryptfs.conf",
        "vault.cryptomator",
        "masterkey.cryptomator",
    ]
    .iter()
    .any(|marker| dir.join(marker).is_file())
        || (dir.join("config").is_file()
            && dir.join("keys").read_dir().is_ok_and(|mut keys| {
                keys.any(|e| {
                    e.is_ok_and(|entry| entry.file_name().to_str().is_some_and(restic_key))
                })
            }))
}

fn restic_key(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Format {
    Restic,
    Cryptomator,
    Gocryptfs,
}

fn prefix(root: &str) -> String {
    if root.is_empty() {
        String::new()
    } else {
        format!("{root}/")
    }
}

fn roots(index: &FolderIndex) -> BTreeMap<&str, Format> {
    let mut found = BTreeMap::new();
    for path in index.files.keys().chain(&index.unreadable) {
        let (root, name) = path.rsplit_once('/').unwrap_or(("", path));
        let format = match name {
            "gocryptfs.conf" => Format::Gocryptfs,
            "vault.cryptomator" | "masterkey.cryptomator" => Format::Cryptomator,
            "config" => {
                let keys = format!("{}keys/", prefix(root));
                // An initialized restic repository always has at least one key.
                // This also recognizes a file index supplied by an older peer.
                if !index
                    .files
                    .range(keys.clone()..)
                    .take_while(|(p, _)| p.starts_with(&keys))
                    .map(|(p, _)| p)
                    .chain(index.unreadable.range(keys.clone()..).take_while(|p| p.starts_with(&keys)))
                    .any(|p| restic_key(&p[keys.len()..]))
                {
                    continue;
                }
                Format::Restic
            }
            _ => continue,
        };
        found.insert(root, format);
    }
    found
}

pub(super) fn repository_roots(index: &FolderIndex) -> BTreeSet<&str> {
    roots(index).into_keys().collect()
}

fn containing<'a, T>(mut path: &'a str, roots: &BTreeMap<&str, T>) -> Option<&'a str> {
    loop {
        if roots.contains_key(path) {
            return Some(path);
        }
        if path.is_empty() {
            return None;
        }
        path = path.rsplit_once('/').map_or("", |(parent, _)| parent);
    }
}

pub(super) fn filter_remote(index: &mut FolderIndex, rules: &IgnoreRules) -> ResultType<()> {
    if rules.is_empty() { return Ok(()); }
    let found = roots(index);
    for path in index.files.keys().chain(&index.vault_dirs).chain(&index.unreadable) {
        if rules.excludes_path(path) {
            if let Some(root) = containing(path, &found) {
                if !rules.excludes_path(root) {
                    bail!(".sync-ignore excludes part of an encrypted repository: {path}");
                }
            }
        }
    }
    index.files.retain(|p, _| !rules.excludes_path(p));
    index.vault_dirs.retain(|p| !rules.excludes_path(p));
    index.pending_missing.retain(|p,_| !rules.excludes_path(p));
    for observation in index.observation.iter_mut().chain(&mut index.peer_observation) {
        if observation.sync_directories {
            for path in observation.objects.keys().chain(&index.unreadable) {
                if rules.excludes_path(path) {
                    if let Some((parent, _)) = path.rsplit_once('/') {
                        if !rules.excludes_path(parent) {
                            observation.local_children.insert(parent.to_owned());
                        }
                    }
                }
            }
        }
        observation.objects.retain(|p,_| !rules.excludes_path(p));
        observation.modified.retain(|p,_| !rules.excludes_path(p));
        observation.local_children.retain(|p| !rules.excludes_path(p));
        observation.pending_cursors.retain(|p,_| !rules.excludes_path(p));
    }
    index.unreadable.retain(|p| !rules.excludes_path(p));
    Ok(())
}

#[derive(Clone, Copy)]
enum Entry<'a> {
    Directory,
    File(&'a FileIndexEntry),
}
impl PartialEq for Entry<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Directory, Self::Directory) => true,
            (Self::File(a), Self::File(b)) => a.size == b.size && a.blocks == b.blocks,
            _ => false,
        }
    }
}
type Tree<'a> = BTreeMap<&'a str, Entry<'a>>;

fn tree<'a>(index: &'a FolderIndex, root: &str) -> ResultType<Tree<'a>> {
    if index.legacy_wire {
        bail!("对端版本无法确认加密库内是否有文件被占用，请更新对端后同步");
    }
    let mut tree = Tree::new();
    let start = prefix(root);
    if let Some(path) = index.unreadable.get(root).or_else(|| {
        index.unreadable.range(start.clone()..).next().filter(|p| p.starts_with(&start))
    }) {
        bail!("加密库文件暂时无法读取，解锁后再同步：{path}");
    }
    for (p, e) in index
        .files
        .range(start.clone()..)
        .take_while(|(p, _)| p.starts_with(&start))
    {
        tree.insert(p, Entry::File(e));
    }
    for p in index
        .vault_dirs
        .range(start.clone()..)
        .take_while(|p| p.starts_with(&start))
    {
        tree.insert(p, Entry::Directory);
    }
    if let Some((p, e)) = index.files.get_key_value(root) {
        tree.insert(p, Entry::File(e));
    } else if let Some(p) = index.vault_dirs.get(root) {
        tree.insert(p, Entry::Directory);
    }
    Ok(tree)
}

pub(super) struct Plan {
    pub root: String,
    pub push: bool,
    pub writes: Vec<String>,
    pub mkdirs: Vec<String>,
    pub deletes: Vec<String>,
    pub rmdirs: Vec<String>,
}

impl Plan {
    pub fn changed(&self) -> bool {
        !(self.writes.is_empty()
            && self.mkdirs.is_empty()
            && self.deletes.is_empty()
            && self.rmdirs.is_empty())
    }

    pub fn verify_staged(
        &self,
        source: &FolderIndex,
        now: &FolderIndex,
        dest: &FolderIndex,
        dest_now: &FolderIndex,
    ) -> ResultType<()> {
        if tree(source, &self.root)? != tree(now, &self.root)? {
            bail!(
                "encrypted repository source changed while staging: {}",
                self.root
            );
        }
        if tree(dest_now, &self.root)? != tree(dest, &self.root)? {
            bail!(
                "encrypted repository destination changed while staging: {}",
                self.root
            );
        }
        Ok(())
    }

    pub fn verify_complete(&self, source: &FolderIndex, dest: &FolderIndex) -> ResultType<()> {
        if tree(source, &self.root)? != tree(dest, &self.root)? {
            bail!(
                "encrypted repository contents or directories differ: {}",
                self.root
            );
        }
        Ok(())
    }
}

pub(super) struct Plans<'a> {
    roots: BTreeMap<&'a str, Format>,
    pub groups: Vec<Plan>,
}

impl<'a> Plans<'a> {
    pub fn root_for<'p>(&self, path: &'p str) -> Option<&'p str> { containing(path, &self.roots) }

    pub fn contains(&self, path: &str) -> bool {
        !self.roots.is_empty() && self.root_for(path).is_some()
    }

    pub fn new(
        local: &'a FolderIndex,
        remote: &'a FolderIndex,
        old: &'a FolderIndex,
        mode: Mode,
        deletions: bool,
    ) -> ResultType<Self> {
        if remote.legacy_wire && !remote.vault_dirs.is_empty() {
            // A locked marker can be missing from an old scan even though it
            // identified ciphertext directories on disk.
            bail!("对端版本无法确认加密库内是否有文件被占用，请更新对端后同步");
        }
        let mut found = roots(local);
        for (path, format) in roots(remote).into_iter().chain(roots(old)) {
            if found
                .insert(path, format)
                .is_some_and(|previous| previous != format)
            {
                bail!("different encrypted repository formats at {path}");
            }
        }
        let mut groups = Vec::new();
        let mut outer = BTreeMap::new();
        for (&root, &format) in &found {
            if containing(root, &outer).is_some() {
                continue;
            }
            outer.insert(root, format);
            let a = tree(local, root)?;
            let b = tree(remote, root)?;
            let last = tree(old, root)?;
            if a.is_empty() && b.is_empty() {
                continue;
            }
            let source_absent =
                (mode == Mode::Send && a.is_empty()) || (mode == Mode::Receive && b.is_empty());
            if source_absent && (last.is_empty() || !deletions) {
                continue;
            }
            if format == Format::Restic {
                if mode == Mode::Both {
                    bail!("restic 仓库仅支持单向镜像。请选择仅发送或仅接收。目录 {root:?}");
                }
                let locks = format!("{}locks/", prefix(root));
                if a.keys().chain(b.keys()).any(|p| p.starts_with(&locks)) {
                    bail!("restic 仓库存在锁，请等备份或清理完成后再同步。目录 {root:?}");
                }
            }
            let paths: BTreeSet<_> = a
                .keys()
                .chain(b.keys())
                .copied()
                .filter(|p| a.get(p) != b.get(p))
                .collect();
            let can_send = paths.iter().all(|p| b.get(p) == last.get(p));
            let can_receive = paths.iter().all(|p| a.get(p) == last.get(p));
            let push = match mode {
                Mode::Both if !deletions && a.is_empty() => false,
                Mode::Both if !deletions && b.is_empty() => true,
                Mode::Send | Mode::Both if can_send => true,
                Mode::Receive | Mode::Both if can_receive => false,
                _ => bail!("加密库两端的内容有分歧，已保留两端版本。目录 {root:?}"),
            };
            let (source, dest) = if push { (&a, &b) } else { (&b, &a) };
            validate_source(format, root, source)?;
            let mut plan = Plan {
                root: root.into(),
                push,
                writes: vec![],
                mkdirs: vec![],
                deletes: vec![],
                rmdirs: vec![],
            };
            let base = prefix(root);
            for p in paths {
                match (source.get(p), dest.get(p)) {
                    (Some(Entry::File(_)), Some(Entry::Directory))
                    | (Some(Entry::Directory), Some(Entry::File(_))) => {
                        bail!("encrypted repository file/directory collision: {p}");
                    }
                    (Some(Entry::File(_)), _) => plan.writes.push(p.into()),
                    (Some(Entry::Directory), _) => plan.mkdirs.push(p.into()),
                    (None, _) if !deletions => {
                        bail!("加密库需要移除旧条目，启用同步删除后才能生成一致副本：{p}")
                    }
                    (None, Some(Entry::File(_))) => plan.deletes.push(p.into()),
                    (None, Some(Entry::Directory)) => plan.rmdirs.push(p.into()),
                    (None, None) => (),
                }
            }
            let priority = |p: &String| {
                let rel = p.strip_prefix(&base).unwrap_or(p);
                match (format, rel) {
                    (Format::Restic, "config")
                    | (Format::Gocryptfs, "gocryptfs.conf")
                    | (Format::Cryptomator, "vault.cryptomator") => 4,
                    (Format::Cryptomator, "masterkey.cryptomator") => 3,
                    (Format::Restic, _) if rel.starts_with("snapshots/") => 2,
                    (Format::Restic, _) if rel.starts_with("index/") => 1,
                    _ => 0,
                }
            };
            plan.writes.sort_by_key(priority);
            plan.deletes.sort_by_key(|p| std::cmp::Reverse(priority(p)));
            plan.rmdirs.reverse(); // children before parents
            groups.push(plan);
        }
        Ok(Self {
            roots: outer,
            groups,
        })
    }
}

fn validate_source(format: Format, root: &str, source: &Tree<'_>) -> ResultType<()> {
    if source.is_empty() {
        return Ok(());
    } // a whole-tree deletion still needs the deletion setting
    let base = prefix(root);
    let file = |name: &str| {
        matches!(
            source.get(format!("{base}{name}").as_str()),
            Some(Entry::File(_))
        )
    };
    let marker = match format {
        Format::Restic => file("config"),
        Format::Gocryptfs => file("gocryptfs.conf"),
        Format::Cryptomator => file("vault.cryptomator") || file("masterkey.cryptomator"),
    };
    if !marker {
        bail!("encrypted repository configuration is missing: {root:?}");
    }
    if format == Format::Restic {
        let keys = format!("{base}keys/");
        if !source.iter().any(|(p, e)| {
            matches!(e, Entry::File(_)) && p.strip_prefix(&keys).is_some_and(restic_key)
        }) {
            bail!("restic repository has no key: {root:?}");
        }
    }
    Ok(())
}
