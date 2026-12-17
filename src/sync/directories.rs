//! Ordinary directory entries use the same pair baseline and signed deletion witnesses as files.
use super::{same, vault_mutation, FolderIndex, Mode, Mutation, Request, WorkspacePeer};
use crate::sync::{
    journal::{Object, Observation},
    vault,
};
use hbb_common::{bail, ResultType};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Plan<'a> {
    pub supported: bool,
    // true means the directory is present locally and needs creating remotely.
    creates: Vec<(&'a str, bool, Object)>,
    // true means a witnessed deletion should remove the surviving local directory.
    pub removes: Vec<(&'a str, bool)>,
}

fn retain_parents<'a>(mut path: &'a str, set: &mut BTreeSet<&'a str>) {
    while let Some((parent, _)) = path.rsplit_once('/') {
        if !set.insert(parent) {
            break;
        }
        path = parent;
    }
}

impl<'a> Plan<'a> {
    pub fn is_empty(&self) -> bool {
        self.creates.is_empty() && self.removes.is_empty()
    }

    pub fn new(
        mine: &'a FolderIndex,
        theirs: &'a FolderIndex,
        old: &FolderIndex,
        vaults: &vault::Plans,
        mode: Mode,
        deletions: bool,
    ) -> Self {
        let mut plan = Self::default();
        let (Some(local), Some(remote)) = (&mine.observation, &theirs.observation) else {
            return plan;
        };
        plan.supported = local.sync_directories && remote.sync_directories;
        if !plan.supported {
            return plan;
        }
        for (is_local, current, opposite, side, other, prior, prior_other) in [
            (
                true,
                mine,
                theirs,
                local,
                remote,
                old.observation.as_ref(),
                old.peer_observation.as_ref(),
            ),
            (
                false,
                theirs,
                mine,
                remote,
                local,
                old.peer_observation.as_ref(),
                old.observation.as_ref(),
            ),
        ] {
            let candidates: Vec<_> = side
                .objects
                .iter()
                .filter(|(name, _)| {
                    !side.modified.contains_key(*name)
                        && !other.is_directory(name)
                        && !vaults.contains(name)
                        && !opposite.unreadable_at(name)
                })
                .collect();
            if candidates.is_empty() {
                continue;
            }
            let baseline = prior.zip(prior_other).filter(|(a, b)| {
                a.sync_directories && b.sync_directories && a.same_root(side) && b.same_root(other)
            });
            let can_send = mode == Mode::Both || (is_local == (mode == Mode::Send));
            let can_remove = deletions && (mode == Mode::Both || !can_send);
            let mut keep = BTreeSet::new();
            if let Some((a, b)) = baseline.filter(|_| can_remove) {
                // An addition, offline edit, unreadable child, or local-only file wins over a directory
                // disappearance. Recreate the enclosing tree so the child can follow the normal file plan.
                for (path, file) in &current.files {
                    if !same(Some(file), old.files.get(path)) {
                        retain_parents(path, &mut keep);
                    }
                }
                for path in &current.unreadable {
                    retain_parents(path, &mut keep);
                }
                for (name, id) in &side.objects {
                    if side.is_directory(name)
                        && (!a.is_directory(name)
                            || !b.is_directory(name)
                            || a.objects.get(name) != Some(id)
                            || side.local_children.contains(name))
                    {
                        retain_parents(name, &mut keep);
                        keep.insert(name);
                    }
                }
            }
            for (name, id) in candidates {
                if opposite.files.contains_key(name) {
                    // A file-to-directory replacement can create the new directory only
                    // after the protected file removal. All other type collisions stay held.
                    if can_send && old.files.contains_key(name) {
                        plan.creates.push((name, is_local, *id));
                    }
                    continue;
                }
                if can_remove
                    && !keep.contains(name.as_str())
                    && baseline.is_some_and(|(a, b)| a.is_directory(name) && b.is_directory(name))
                {
                    plan.removes.push((name, is_local));
                } else if can_send {
                    plan.creates.push((name, is_local, *id));
                }
            }
        }
        // Child removals have to precede their parents. The input BTreeMap already orders
        // ancestors first, so reverse lexical order suffices for a path and all its descendants.
        plan.removes.sort_unstable_by(|a, b| b.0.cmp(a.0));
        plan
    }

    pub fn apply(
        &self,
        request: &Request,
        local: &FolderIndex,
        remote: &FolderIndex,
        safety: &super::safety_plan::Safety,
        peer: &mut dyn WorkspacePeer,
    ) -> ResultType<()> {
        if !self.supported {
            return Ok(());
        }
        let (Some(a), Some(b)) = (&local.observation, &remote.observation) else {
            bail!("同步期间目录观察记录已丢失");
        };
        for (push, src, dst, src_id, dst_id) in [
            (
                true,
                &request.local_root,
                &request.remote_root,
                a.root,
                b.root,
            ),
            (
                false,
                &request.remote_root,
                &request.local_root,
                b.root,
                a.root,
            ),
        ] {
            let entries: Vec<_> = self
                .creates
                .iter()
                .filter(|(p, dir, _)| {
                    *dir == push
                        && !safety.held.contains(*p)
                        && !p
                            .match_indices('/')
                            .any(|(i, _)| safety.held.contains(&p[..i]))
                })
                .collect();
            for chunk in entries.chunks(64) {
                let rows = |check: bool| {
                    chunk
                        .iter()
                        .map(|(p, _, id)| (p.to_string(), check.then_some(*id)))
                        .collect()
                };
                vault_mutation(
                    peer,
                    !push,
                    &Mutation::SyncDirectories {
                        root: src.clone(),
                        root_id: src_id,
                        entries: rows(true),
                    },
                )?;
                vault_mutation(
                    peer,
                    push,
                    &Mutation::SyncDirectories {
                        root: dst.clone(),
                        root_id: dst_id,
                        entries: rows(false),
                    },
                )?;
            }
        }
        for &(path, local_removal) in &self.removes {
            let Some((command, _)) = safety.deletes.get(path) else {
                continue;
            };
            let prefix = format!("{path}/");
            if safety
                .held
                .range(prefix.clone()..)
                .next()
                .is_some_and(|p| p.starts_with(&prefix))
            {
                continue;
            }
            let source = if local_removal {
                &request.remote_root
            } else {
                &request.local_root
            };
            vault_mutation(
                peer,
                local_removal,
                &Mutation::ConfirmAbsent {
                    root: source.clone(),
                    path: path.into(),
                    replacement_directory: None,
                },
            )?;
            vault_mutation(peer, !local_removal, command)?;
        }
        Ok(())
    }

    pub fn verify(
        &self,
        local: &FolderIndex,
        remote: &FolderIndex,
        mode: Mode,
        held: &BTreeSet<String>,
        vaults: &vault::Plans,
    ) -> ResultType<()> {
        if !self.supported {
            return Ok(());
        }
        let (Some(a), Some(b)) = (&local.observation, &remote.observation) else {
            bail!("同步期间目录观察记录已丢失");
        };
        if !a.sync_directories || !b.sync_directories {
            bail!("同步期间对端目录能力已改变");
        }
        let agreed = |a: &Observation, b: &Observation, other: &FolderIndex| {
            a.objects.keys().all(|p| {
                if a.modified.contains_key(p)
                    || b.is_directory(p)
                    || other.unreadable_at(p)
                    || vaults.contains(p)
                    || held.contains(p)
                {
                    return true;
                }
                let prefix = format!("{p}/");
                p.match_indices('/').any(|(i, _)| held.contains(&p[..i]))
                    || held
                        .range(prefix.clone()..)
                        .next()
                        .is_some_and(|name| name.starts_with(&prefix))
            })
        };
        if (mode != Mode::Receive && !agreed(a, b, remote)) || (mode != Mode::Send && !agreed(b, a, local)) {
            bail!("同步期间目录结构已改变，将重新扫描");
        }
        Ok(())
    }
}
