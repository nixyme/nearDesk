use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};

/// One round can have several independent things to tell the user; none may hide the others.
fn add_notice(report: &mut Report, notice: impl Into<String>) {
    let notice = notice.into();
    report.notice = Some(match report.notice.take() {
        Some(existing) => format!("{existing}；{notice}"),
        None => notice,
    });
}

#[derive(Serialize, Deserialize)]
struct BatchObservation {
    pair: String,
    executing: bool,
    actions: BTreeMap<String, String>,
}

const BATCH_OBSERVATION: &str = "observed-batch-v1.json";

/// Only complete scans of these roots can advance the batch. Before execution an exact
/// match is required. An interrupted execution may resume an unchanged subset.
fn observe_batch(
    state: &Path,
    pair: &str,
    effects: &BTreeMap<&str, String>,
    required: bool,
    capable: bool,
) -> ResultType<bool> {
    let path = state.join(BATCH_OBSERVATION);
    if effects.is_empty() || !capable {
        remove_if_present(&path)?;
        return Ok(false);
    }
    let previous = match fs::File::open(&path) {
        Ok(file) => {
            let limit = super::super::limits::MAX_SNAPSHOT_BYTES;
            if file.metadata()?.len() > limit { bail!("批量同步复查记录过大"); }
            Some(serde_json::from_reader::<_, BatchObservation>(std::io::BufReader::new(file.take(limit + 1)))?)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    if !required && previous.is_none() { return Ok(false) }
    let stable = previous.as_ref().is_some_and(|saved| {
        saved.pair == pair && (saved.executing || saved.actions.len() == effects.len())
            && effects.iter().all(|(p, h)| saved.actions.get(*p) == Some(h))
    });
    if stable && previous.as_ref().is_some_and(|saved| saved.executing) {
        return Ok(true);
    }
    let temp = state.join(format!(".observe-{}", uuid::Uuid::new_v4()));
    let result = (|| -> ResultType<()> {
        let mut file = fs::File::create_new(&temp)?;
        let observation = BatchObservation {
            pair: pair.into(),
            executing: stable,
            actions: effects.iter().map(|(p,h)| (p.to_string(),h.clone())).collect(),
        };
        serde_json::to_writer(super::super::limits::SnapshotWriter::new(&mut file), &observation)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, &path)?;
        Ok(())
    })();
    if result.is_err() { let _ = fs::remove_file(temp); }
    result?;
    Ok(stable)
}

fn remove_if_present(path: &Path) -> ResultType<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => Ok(r?),
    }
}

pub fn finish(state: &Path) -> ResultType<()> {
    remove_if_present(&state.join(BATCH_OBSERVATION))?;
    remove_if_present(&state.join("approved-batch-v1.json"))
}

fn moved_entries(
    before: Option<&super::super::journal::Observation>,
    now: &FolderIndex,
    agreed: &FolderIndex,
) -> HashSet<super::super::journal::Object> {
    let mut result = HashSet::new();
    let (Some(previous), Some(current)) = (before, &now.observation) else {
        return result;
    };
    if previous.sync_directories && current.sync_directories && previous.same_root(current) {
        // Renaming a tree preserves each source directory's identity. Every file within
        // it still has its own byte comparison and protected deletion witness below.
        let lost_dirs: HashSet<_> = previous.objects.iter()
            .filter(|(p, _)| previous.is_directory(p) && !current.is_directory(p))
            .map(|(_, id)| *id).collect();
        result.extend(current.objects.iter()
            .filter(|(p, id)| current.is_directory(p) && lost_dirs.contains(id))
            .map(|(_, id)| *id));
    }
    let old_names: std::collections::HashMap<_, _> = previous
        .objects
        .iter()
        .filter(|(p, _)| agreed.files.contains_key(*p) && !now.files.contains_key(*p))
        .map(|(p, id)| (*id, p))
        .collect();
    for (new, entry) in &now.files {
        if let Some((id, old)) = current
            .objects
            .get(new)
            .and_then(|id| old_names.get_key_value(id))
        {
            if same(Some(entry), agreed.files.get(*old)) {
                result.insert(*id);
            }
        }
    }
    result
}

fn affected_subtree(effects: &BTreeSet<&str>, old: &FolderIndex) -> bool {
    let mut affected = BTreeMap::<&str, usize>::new();
    for name in effects {
        for (i, _) in name.match_indices('/') {
            *affected.entry(&name[..i]).or_default() += 1;
        }
    }
    affected.into_iter().any(|(dir, count)| {
        if count < 8 {
            return false;
        }
        let prefix = format!("{dir}/");
        let total = old
            .files
            .range(prefix.clone()..)
            .take_while(|(p, _)| p.starts_with(&prefix))
            .count();
        total != 0 && count >= total
    })
}

struct Removal<'a> {
    path: &'a str,
    local: bool,
    directory: bool,
    vault: bool,
    expected: FileIndexEntry,
}
#[derive(Default)]
pub(super) struct Safety {
    pub deletes: BTreeMap<String, (Mutation, bool)>,
    pub held: BTreeSet<String>,
    pub stop: bool,
    /// Fingerprints of unproven deletions held by this round. A matching fingerprint
    /// on the next healthy scan confirms the deletion and authorizes the tombstone.
    pub missing: BTreeMap<String, String>,
    /// Direction of a verified healthy copy when only the other side changed bytes without changing its mtime.
    pub repairs: BTreeMap<String, bool>,
    pub held_vaults: BTreeSet<String>,
    pub directories: BTreeMap<String, super::super::journal::Object>,
}

impl Safety {
    /// Use the final scan when a transfer required verification. A file can become
    /// inaccessible or unlock while siblings are being transferred.
    pub fn report_held(&self, mine: &FolderIndex, theirs: &FolderIndex, report: &mut Report) {
        let held = self.held.iter().chain(mine.unreadable.union(&theirs.unreadable)
            .filter(|path| !self.held.contains(*path)));
        report.held = held.clone().count();
        if report.held == 0 { return; }
        let samples = if mine.unreadable.is_empty() && theirs.unreadable.is_empty() { 5 } else { 1 };
        report.sample = held.take(samples).cloned().collect();
        for (side, index) in [("本机", mine), ("对端", theirs)] {
            if !index.unreadable.is_empty() {
                add_notice(report, format!(
                    "{side}有 {} 项暂时无法读取，其他文件照常同步。请检查读取权限或文件占用情况",
                    index.unreadable.len()
                ));
            }
        }
    }

    pub fn prepare(
        request: &Request,
        state: &Path,
        mine: &FolderIndex,
        theirs: &FolderIndex,
        old: &FolderIndex,
        vaults: &super::super::vault::Plans,
        ordinary_dirs: &super::directories::Plan,
        peer: &mut dyn WorkspacePeer,
        report: &mut Report,
    ) -> ResultType<Self> {
        let mut plan = Self::default();
        for (previous, current) in [
            (&old.observation, &mine.observation),
            (&old.peer_observation, &theirs.observation),
        ] {
            if let (Some(a), Some(b)) = (previous, current) {
                if !a.same_root(b) {
                    bail!("同步目录或设备身份已改变，已保留双方文件，原目录返回后自动继续");
                }
            }
        }
        let pair = protection::digest(&(
            state,
            &request.pair_id,
            &request.local_root,
            &request.remote_root,
            request.mode,
        ))?;
        let mut removals = Vec::new();
        let mut effects = BTreeMap::new();
        let mut risky = BTreeSet::new();
        let mut suspect_vaults = BTreeSet::new();
        let mut overlaps = BTreeSet::new();
        for (path, a) in &mine.files {
            let Some(b) = theirs.files.get(path) else {
                continue;
            };
            if same(Some(a), Some(b)) {
                continue;
            }
            let local_id = mine.observation.as_ref().and_then(|o| o.objects.get(path));
            let remote_id = theirs
                .observation
                .as_ref()
                .and_then(|o| o.objects.get(path));
            effects.insert(
                path.as_str(),
                protection::digest(&(a, b, local_id, remote_id, old.files.get(path),
                    mine.observation.as_ref().and_then(|o| o.modified.get(path)),
                    theirs.observation.as_ref().and_then(|o| o.modified.get(path))))?,
            );
            risky.insert(path.as_str());
            let prior = old.files.get(path);
            if !vaults.contains(path) && (prior.is_none() || match request.mode {
                Mode::Send => !same(Some(b), prior),
                Mode::Receive => !same(Some(a), prior),
                Mode::Both => false,
            }) {
                overlaps.insert(path.as_str());
            }
            if let Some(base) = old.files.get(path) {
                let suspect =
                    |entry: &FileIndexEntry,
                     before: &Option<super::super::journal::Observation>,
                     now: &Option<super::super::journal::Observation>| {
                        before.as_ref().zip(now.as_ref()).is_some_and(|(old, now)| {
                            entry.size == base.size
                                && old.same_root(now)
                                && old
                                    .objects
                                    .get(path)
                                    .is_some_and(|id| now.objects.get(path) == Some(id))
                                && old
                                    .modified
                                    .get(path)
                                    .is_some_and(|stamp| now.modified.get(path) == Some(stamp))
                        })
                    };
                let healthy_local = if same(Some(b), Some(base))
                    && suspect(a, &old.observation, &mine.observation)
                {
                    false
                } else if same(Some(a), Some(base))
                    && suspect(b, &old.peer_observation, &theirs.observation)
                {
                    true
                } else {
                    continue;
                };
                if let Some(root) = vaults.root_for(path) {
                    suspect_vaults.insert(root.to_owned());
                } else {
                    plan.repairs.insert(path.clone(), healthy_local);
                }
            }
        }
        if request.deletions {
            for &(path, local) in &ordinary_dirs.removes {
                removals.push(Removal { path, local, directory: true, vault: false, expected: FileIndexEntry::default() });
            }
            for (path, entry) in &old.files {
                if vaults.contains(path) {
                    continue;
                }
                // Absent because the file is locked, not because anyone deleted it.
                if mine.unreadable_at(path) || theirs.unreadable_at(path) {
                    continue;
                }
                if let Some(local) = deletion(
                    request.mode,
                    mine.files.get(path),
                    theirs.files.get(path),
                    Some(entry),
                ) {
                    // A replacement with identical bytes is still a new object. Two-way
                    // folders copy it back; one-way folders leave the target-only addition intact.
                    let (prior, present, missing) = if local {
                        (&old.observation, &mine.observation, &theirs.observation)
                    } else {
                        (&old.peer_observation, &theirs.observation, &mine.observation)
                    };
                    if missing.as_ref().is_some_and(|o| !o.objects.contains_key(path))
                        && prior.as_ref().zip(present.as_ref()).is_some_and(|(a, b)| a.same_root(b)
                            && a.objects.get(path).zip(b.objects.get(path)).is_some_and(|(x, y)| x != y)) {
                        continue;
                    }
                    removals.push(Removal {
                        path,
                        local,
                        directory: false,
                        vault: false,
                        expected: entry.clone(),
                    });
                }
            }
            // A peer that sends no protection observation cannot name its files, so
            // these removals stay held (their candidates cannot be built). The rest of
            // the folder keeps syncing; once the peer updates, the second-scan
            // confirmation propagates the deletion normally.
            if !removals.is_empty() && theirs.observation.is_none() {
                add_notice(
                    report,
                    "对端版本尚不能验证同步删除，更新并重启对端后自动继续",
                );
            }
        }
        for group in &vaults.groups {
            let destination = if group.push { theirs } else { mine };
            for p in &group.deletes {
                removals.push(Removal {
                    path: p,
                    local: !group.push,
                    directory: false,
                    vault: true,
                    expected: destination.files[p].clone(),
                });
            }
            for p in &group.rmdirs {
                removals.push(Removal {
                    path: p,
                    local: !group.push,
                    directory: true,
                    vault: true,
                    expected: FileIndexEntry::default(),
                });
            }
        }
        let (local_moves, remote_moves) = if removals.is_empty() {
            (HashSet::new(), HashSet::new())
        } else {
            (
                moved_entries(old.observation.as_ref(), mine, old),
                moved_entries(old.peer_observation.as_ref(), theirs, old),
            )
        };
        for removal in &removals {
            let current = if removal.local { mine } else { theirs };
            let (previous, moved) = if removal.local {
                (&old.peer_observation, &remote_moves)
            } else {
                (&old.observation, &local_moves)
            };
            if removal.vault
                || !previous
                    .as_ref()
                    .and_then(|o| o.objects.get(removal.path))
                    .is_some_and(|id| moved.contains(id))
            {
                risky.insert(removal.path);
            }
            effects.insert(
                removal.path,
                protection::digest(&(
                    removal.local,
                    removal.directory,
                    &removal.expected,
                    previous.as_ref().and_then(|o| o.objects.get(removal.path)),
                    (if removal.local {
                        &theirs.observation
                    } else {
                        &mine.observation
                    })
                    .as_ref()
                    .and_then(|o| o.objects.get(removal.path)),
                    (if removal.local { &old.observation } else { &old.peer_observation })
                        .as_ref().and_then(|o| o.objects.get(removal.path)),
                    current.observation.as_ref().and_then(|o| o.modified.get(removal.path)),
                    current
                        .observation
                        .as_ref()
                        .and_then(|o| o.objects.get(removal.path)),
                ))?,
            );
        }
        // A file replaced by a directory at the same path keeps that directory: the
        // removal must not take the replacement with it. Resolve the replacement once;
        // both the delete path and the confirmation below need the same answer.
        for removal in &removals {
            let p = removal.path;
            let source = if removal.local {
                &theirs.observation
            } else {
                &mine.observation
            };
            let replacement = if removal.directory || removal.vault {
                None
            } else {
                source.as_ref().and_then(|o| o.objects.get(p).copied())
            };
            if let Some(id) = replacement {
                plan.directories.insert(p.to_owned(), id);
            }
        }
        // A departure that the source's journal cannot prove is still a deletion once a
        // second healthy scan agrees: same pair, same file record, same identities. The
        // fingerprint is stored in the agreement and only a matching one authorizes the
        // confirmation on the next run. This applies to every direction, not only
        // two-way folders: a one-way delete is just as real.
        let mut confirmations: BTreeMap<&str, String> = BTreeMap::new();
        for removal in &removals {
            if removal.vault || plan.directories.contains_key(removal.path) {
                continue;
            }
            let old_source = if removal.local {
                &old.peer_observation
            } else {
                &old.observation
            };
            let fingerprint = if request.mode == Mode::Both && !request.folder_id.is_empty() && peer.supports_pair_agreement() {
                // The node which initiates may change between scans. Bind this witness to
                // the absent and surviving replicas in that order, on either coordinator.
                let (source, destination) = if removal.local { (&theirs.observation, &mine.observation) }
                    else { (&mine.observation, &theirs.observation) };
                let path = removal.path;
                protection::digest(&(
                    "pair-missing-v1", &request.folder_id, path, removal.directory,
                    removal.expected.size, &removal.expected.blocks,
                    old_source.as_ref().and_then(|o| o.objects.get(path)),
                    source.as_ref().map(|o| (&o.key, o.root, o.objects.get(path))),
                    destination.as_ref().map(|o| (&o.key, o.root, o.objects.get(path), o.modified.get(path))),
                ))?
            } else {
                protection::digest(&(
                    &pair,
                    effects.get(removal.path),
                    old_source.as_ref().and_then(|o| o.objects.get(removal.path)),
                    mine.observation.as_ref().map(|o| o.root),
                    theirs.observation.as_ref().map(|o| o.root),
                ))?
            };
            confirmations.insert(removal.path, fingerprint);
        }
        let mut confirmed: BTreeSet<&str> = BTreeSet::new();
        for (path, fingerprint) in &confirmations {
            if old.pending_missing.get(*path) == Some(fingerprint) {
                confirmed.insert(*path);
            }
        }
        // Bind a vault decision to every planned change, including added ciphertext and empty directories.
        for group in vaults
            .groups
            .iter()
            .filter(|g| suspect_vaults.contains(&g.root) || !g.deletes.is_empty() || !g.rmdirs.is_empty()
                || g.writes.iter().any(|p| mine.files.contains_key(p) && theirs.files.contains_key(p)))
        {
            for p in group.writes.iter().chain(&group.mkdirs) {
                effects.insert(
                    p.as_str(),
                    protection::digest(&(
                        group.push,
                        mine.files.get(p),
                        theirs.files.get(p),
                        mine.observation.as_ref().and_then(|o| o.objects.get(p)),
                        theirs.observation.as_ref().and_then(|o| o.objects.get(p)),
                        mine.observation.as_ref().and_then(|o| o.modified.get(p)),
                        theirs.observation.as_ref().and_then(|o| o.modified.get(p)),
                        old.files.get(p),
                    ))?,
                );
            }
        }
        let baseline = if old.files.is_empty() {
            if request.mode == Mode::Receive {
                mine
            } else {
                theirs
            }
        } else {
            old
        };
        let bulk = risky.len() >= 100
            || (risky.len() >= 12 && risky.len() * 4 >= baseline.files.len())
            || affected_subtree(&risky, baseline);
        let wrong_direction = |push: bool| {
            (push && request.mode == Mode::Receive) || (!push && request.mode == Mode::Send)
        };
        let one_way_repairs: BTreeSet<_> = plan.repairs.iter().filter(|(_,push)| wrong_direction(**push))
            .map(|(p,_)| p.clone()).collect();
        let special_removals: BTreeSet<_> = removals.iter().filter(|r| r.vault || plan.directories.contains_key(r.path))
            .map(|r| r.path).collect();
        let capable = !mine.legacy_wire && !theirs.legacy_wire && mine.observation.as_ref()
            .zip(theirs.observation.as_ref()).is_some_and(|(a,b)| a.safety_v2 && b.safety_v2);
        let batch_pair = protection::digest(&(&pair, request.deletions,
            mine.observation.as_ref().map(|o| (&o.key, o.root, &o.ignore)),
            theirs.observation.as_ref().map(|o| (&o.key, o.root, &o.ignore))))?;
        let needed = bulk || !overlaps.is_empty() || !one_way_repairs.is_empty()
            || !suspect_vaults.is_empty() || !special_removals.is_empty();
        if needed && !bulk {
            // Routine independent edits can keep arriving while an overlap awaits its
            // second scan. Only the paths in that decision belong in its observation.
            let vaults_to_check: BTreeSet<_> = vaults.groups.iter()
                .filter(|g| suspect_vaults.contains(&g.root) || !g.deletes.is_empty() || !g.rmdirs.is_empty())
                .map(|g| g.root.as_str()).collect();
            effects.retain(|p,_| overlaps.contains(p) || one_way_repairs.contains(*p)
                || special_removals.contains(p) || vaults.root_for(p).is_some_and(|r| vaults_to_check.contains(r)));
        }
        let stable = observe_batch(state, &batch_pair, &effects, needed, capable)?;
        if stable {
            // The two scans agreed about these exact destinations. Each deletion still
            // needs the prior object chain, fresh absence check, signature and destination check.
            confirmed.extend(removals.iter().filter(|r| effects.contains_key(r.path)).map(|r| r.path));
        } else {
            plan.held.extend(overlaps.into_iter().map(str::to_owned));
            plan.held.extend(one_way_repairs.iter().cloned());
            if bulk {
                plan.held.extend(effects.keys().map(|p| (*p).to_owned()));
            }
        }
        if stable {
            for path in &one_way_repairs { plan.repairs.remove(path); }
        }

        // A pre-protection receiver cannot guarantee that overwrites are recoverable.
        if theirs.observation.is_none()
            && request.mode != Mode::Receive
            && mine
                .files
                .iter()
                .any(|(p, a)| theirs.files.get(p).is_some_and(|b| !same(Some(a), Some(b))))
        {
            bail!("对端版本尚不能保存旧版，更新对端后自动继续");
        }
        for local in [false, true] {
            let (source, target, previous, old_target, source_root, dest_root) = if local {
                (
                    theirs,
                    mine,
                    &old.peer_observation,
                    &old.observation,
                    &request.remote_root,
                    &request.local_root,
                )
            } else {
                (
                    mine,
                    theirs,
                    &old.observation,
                    &old.peer_observation,
                    &request.local_root,
                    &request.remote_root,
                )
            };
            let mut candidates = Vec::new();
            for removal in removals.iter().filter(|r| r.local == local) {
                let p = removal.path;
                if plan.held.contains(p) { continue; }
                let replacement_directory = plan.directories.get(p).copied();
                let prepared = (|| -> Option<Candidate> {
                    let old_source = previous.as_ref()?;
                    let src = source.observation.as_ref()?;
                    let dst = target.observation.as_ref()?;
                    let target_id = *old_target.as_ref()?.objects.get(p)?;
                    if !old_source.same_root(src) || dst.objects.get(p) != Some(&target_id) {
                        return None;
                    }
                    let chain = super::super::journal::edges(old_source, p)?;
                    Some(Candidate {
                        claim: Claim {
                            binding: Binding::new(&pair, src, dst),
                            path: p.into(),
                            original: chain.first()?.file,
                            target: target_id,
                            content: protection::digest(&(
                                removal.directory,
                                removal.expected.size,
                                &removal.expected.blocks,
                            ))
                            .ok()?,
                        },
                        chain,
                        replacement_directory,
                    })
                })();
                if let Some(candidate) = prepared {
                    candidates.push((removal, candidate));
                } else {
                    // Never drop a failed removal silently, in any mode: the user must
                    // see that this path is protected and still pending.
                    plan.held.insert(p.into());
                }
            }
            let cursor_for = |p: &str| {
                previous
                    .as_ref()
                    .and_then(|s| s.pending_cursors.get(p).copied().unwrap_or(s.cursor))
            };
            // One Witness command signs either from a journal event or from the
            // second-scan confirmation, so a chunk must agree on which.
            let group_key = |r: &Removal| {
                (
                    cursor_for(r.path).map(|c| (c.journal, c.next)),
                    confirmed.contains(&r.path),
                )
            };
            candidates.sort_by_key(|(r, _)| group_key(*r));
            for same_proof in
                candidates.chunk_by(|(a, _), (b, _)| group_key(*a) == group_key(*b))
            {
                let witness_approved = confirmed.contains(&same_proof[0].0.path);
                let from = cursor_for(same_proof[0].0.path)
                    .filter(|_| source.observation.as_ref().is_some_and(|s| s.safety_v2));
                if from.is_none() && !witness_approved {
                    plan.held
                        .extend(same_proof.iter().map(|(r, _)| r.path.to_owned()));
                    continue;
                }
                for part in same_proof.chunks(64) {
                    let items: Vec<_> = part.iter().map(|(_, c)| c.clone()).collect();
                    let binding = &part[0].1.claim.binding;
                    vault_mutation(
                        peer,
                        local,
                        &Mutation::BindProtection {
                            root: source_root.clone(),
                            binding: binding.clone(),
                            source: true,
                        },
                    )?;
                    let command = Mutation::Witness {
                        root: source_root.clone(),
                        from,
                        candidates: items,
                        approved: witness_approved,
                    };
                    let proofs: Vec<Option<Tombstone>> = if local {
                        peer.witnesses(&command)?
                    } else {
                        serde_json::from_slice(&super::super::mutation::apply_reply(
                            &command,
                            &[],
                        )?)?
                    };
                    if proofs.len() != part.len() {
                        bail!("不完整的同步删除记录");
                    }
                    if proofs.iter().any(Option::is_some) {
                        vault_mutation(
                            peer,
                            !local,
                            &Mutation::BindProtection {
                                root: dest_root.clone(),
                                binding: binding.clone(),
                                source: false,
                            },
                        )?;
                    }
                    for ((removal, candidate), proof) in part.iter().zip(proofs) {
                        if let Some(proof) = proof {
                            if proof.claim != candidate.claim {
                                bail!("同步删除记录与请求不匹配");
                            }
                            plan.deletes.insert(
                                removal.path.into(),
                                (
                                    Mutation::ProtectedDelete {
                                        root: dest_root.clone(),
                                        proof,
                                        expected: removal.expected.clone(),
                                        directory: removal.directory,
                                        vault: removal.vault,
                                        keep_parents: ordinary_dirs.supported && !removal.vault && !removal.directory,
                                    },
                                    local,
                                ),
                            );
                        } else {
                            plan.held.insert(removal.path.into());
                        }
                    }
                }
            }
        }
        for removal in &removals {
            if !plan.held.contains(removal.path) {
                continue;
            }
            let p = removal.path;
            let source = if removal.local {
                &request.remote_root
            } else {
                &request.local_root
            };
            let replacement = plan.directories.get(p).copied();
            vault_mutation(
                peer,
                removal.local,
                &Mutation::ConfirmAbsent {
                    root: source.clone(),
                    path: p.into(),
                    replacement_directory: replacement,
                },
            )?;
            if !removal.vault && replacement.is_none() {
                // Keep the record even when this run matched it but still could not
                // sign (for example the target was replaced): the next healthy scan
                // may be able to, and the deletion must not be forgotten meanwhile.
                if let Some(fingerprint) = confirmations.get(p) {
                    plan.missing.insert(p.into(), fingerprint.clone());
                }
            }
        }
        if !stable && !suspect_vaults.is_empty() {
            plan.held_vaults = suspect_vaults;
            for index in [mine, theirs, old] {
                plan.held.extend(
                    index
                        .files
                        .keys()
                        .chain(&index.vault_dirs)
                        .filter(|p| {
                            vaults
                                .root_for(p)
                                .is_some_and(|r| plan.held_vaults.contains(r))
                        })
                        .cloned(),
                );
            }
        }
        if !plan.held.is_empty() {
            plan.stop = plan.held.iter().any(|p| {
                vaults
                    .root_for(p)
                    .is_some_and(|r| !plan.held_vaults.contains(r))
            });
            if needed && !stable {
                if capable {
                    report.recheck = true;
                    add_notice(report, "已保留当前版本，后台将复查文件变化后继续同步");
                } else {
                    add_notice(report, "对端版本暂不支持安全复查，更新对端后自动继续");
                }
            }

        }
        Ok(plan)
    }
}
