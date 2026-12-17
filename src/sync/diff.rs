//! The diff: two indexes plus the last agreement produce a [`SyncPlan`].
//!
//! Every rule in one place, because they are one policy:
//!
//! | state (last, mine, theirs) | outcome |
//! |---|---|
//! | same everywhere | nothing |
//! | theirs moved, mine unchanged | pull (blocks I lack) |
//! | mine moved, theirs unchanged | advertise — the peer's diff will pull from me |
//! | both moved, same content | nothing (hashes agree) |
//! | both moved differently | **conflict**: newer mtime wins, equal mtime falls back to content hash; loser renamed |
//! | in last, gone from mine, theirs unchanged | delete propagates to theirs |
//! | in last, gone from mine, theirs moved | theirs wins — deletion vs modification
//! |   | resolves for the modifier, the Syncthing default |
//! | new on theirs only | pull |
//! | new on both (never agreed) | treated as conflict only if content differs |
//!
//! "Unchanged" always means *relative to the last agreement*, so a file that changed and
//! changed back hashes its way to "same" — mtime lies, content testifies.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::scan::{FileIndexEntry, FolderIndex};

/// What this machine should do next for one folder pair.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct SyncPlan {
    /// Blocks to fetch from the peer, in file order. `block_ids` index into the file's
    /// block list (0-based); the fetcher reads the peer's same-numbered blocks.
    pub pulls: Vec<Pull>,
    /// Paths to delete locally (the peer deleted them after our last agreement and we have
    /// not touched ours since).
    pub local_deletes: Vec<String>,
    /// Paths whose peer-side copy should be deleted (mirror of the above, computed by the
    /// peer's own plan — carried for the UI's symmetric display).
    pub remote_deletes_hint: Vec<String>,
    /// Both sides changed since the agreement and disagree; the loser keeps a
    /// `.sync-conflict-*` copy. The winner is decided by mtime here and applied when the
    /// winning content arrives.
    pub conflicts: Vec<Conflict>,
    /// Files whose blocks all match already — for progress denominators.
    pub already_in_sync: usize,
    /// Paths this scan could not read because another program holds them. They are left
    /// untouched on both sides and reported, never treated as additions or deletions.
    #[serde(default)]
    pub skipped_unreadable: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Pull {
    pub path: String,
    pub size: u64,
    /// The complete peer-side block list (so landing can verify completeness) with the
    /// indices this side is missing.
    pub peer_blocks: Vec<String>,
    pub needed_block_ids: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Conflict {
    pub path: String,
    /// `"theirs"` | `"mine"` — whose version wins (newer mtime, then content hash).
    pub winner: String,
}

/// Computes the plan for **this** side: what to pull from the peer, what to delete locally,
/// and which paths conflict. `mine` and `theirs` are the two current indexes;
/// `agreement` is what both looked like after the last successful sync.
pub fn diff(mine: &FolderIndex, theirs: &FolderIndex, agreement: &FolderIndex) -> SyncPlan {
    let mut plan = SyncPlan::default();
    // A path either scan could not read is off-limits for every decision below. Without
    // this, a locked local file would look deleted to the peer (and vice versa) and a
    // persistent lock would eventually authorize deleting the only readable copy.
    let blocked: std::collections::BTreeSet<&String> = mine
        .unreadable
        .iter()
        .chain(&theirs.unreadable)
        .chain(&agreement.unreadable)
        .collect();
    plan.skipped_unreadable = blocked.len();
    let mut paths: std::collections::BTreeSet<&String> = std::collections::BTreeSet::new();
    paths.extend(mine.files.keys());
    paths.extend(theirs.files.keys());

    for path in paths {
        if mine.unreadable_at(path) || theirs.unreadable_at(path) || agreement.unreadable_at(path) {
            continue;
        }
        let a = agreement.files.get(path);
        let m = mine.files.get(path);
        let t = theirs.files.get(path);
        match (a, m, t) {
            // gone from both, or never anywhere interesting
            (None, None, None) => {}
            // agreed once, deleted on both sides since: already converged
            (Some(_), None, None) => {}
            // only I have it: nothing to do; their plan will pull it from me
            (_, Some(_), None) => {}
            // only they have it: new file (or they created over a deletion) → pull
            (None, None, Some(t)) => plan.pulls.push(full_pull(path, t)),
            (Some(_), None, Some(t)) => plan.pulls.push(full_pull(path, t)),
            (None, Some(_), Some(t)) => {
                // new on both sides since the folder started syncing
                if entry_eq(m.unwrap(), t) {
                    plan.already_in_sync += 1;
                } else {
                    plan.conflicts.push(decide(path, m.unwrap(), t));
                    if plan.conflicts.last().unwrap().winner == "theirs" {
                        plan.pulls.push(full_pull(path, t));
                    }
                }
            }
            (Some(a), Some(m), Some(t)) => {
                let mine_moved = !entry_eq(a, m);
                let theirs_moved = !entry_eq(a, t);
                match (mine_moved, theirs_moved) {
                    (false, false) => {
                        plan.already_in_sync += 1;
                    }
                    (false, true) => {
                        if entry_eq(m, t) {
                            // changed and changed back / same edit
                            plan.already_in_sync += 1;
                        } else {
                            plan.pulls.push(partial_pull(path, m, t));
                        }
                    }
                    (true, false) => {
                        // mine moved; their plan pulls from me. Nothing here.
                    }
                    (true, true) => {
                        if entry_eq(m, t) {
                            plan.already_in_sync += 1;
                        } else {
                            plan.conflicts.push(decide(path, m, t));
                            if plan.conflicts.last().unwrap().winner == "theirs" {
                                plan.pulls.push(partial_pull(path, m, t));
                            }
                        }
                    }
                }
            }
        }
    }

    // deletions: agreed once, now absent from one side, untouched on the other
    for (path, a) in &agreement.files {
        if mine.unreadable_at(path) || theirs.unreadable_at(path) || agreement.unreadable_at(path) {
            continue;
        }
        let m = mine.files.get(path);
        let t = theirs.files.get(path);
        if m.is_none() && t.is_some() && !entry_eq(a, t.unwrap()) {
            // they modified what I deleted: their content wins (already pulled above)
        }
        if t.is_none() && m.is_some() && !entry_eq(a, m.unwrap()) {
            // I modified what they deleted: my content wins for me; nothing here
        }
        if t.is_none() && m.is_some() && entry_eq(a, m.unwrap()) {
            // they deleted, I never touched it → delete mine
            plan.local_deletes.push(path.clone());
        }
        if m.is_none() && t.is_some() && entry_eq(a, t.unwrap()) {
            plan.remote_deletes_hint.push(path.clone());
        }
    }
    plan
}

fn full_pull(path: &str, t: &FileIndexEntry) -> Pull {
    Pull {
        path: path.to_string(),
        size: t.size,
        needed_block_ids: (0..t.blocks.len()).collect(),
        peer_blocks: t.blocks.clone(),
    }
}

/// Blocks to fetch when my copy exists but differs: keep every block whose hash already
/// matches the peer's — that is the delta, and the whole point of block-level sync.
fn partial_pull(path: &str, m: &FileIndexEntry, t: &FileIndexEntry) -> Pull {
    let needed = t
        .blocks
        .iter()
        .enumerate()
        .filter(|(i, b)| m.blocks.get(*i).map(|mine| mine != *b).unwrap_or(true))
        .map(|(i, _)| i)
        .collect();
    Pull { path: path.to_string(), size: t.size, needed_block_ids: needed, peer_blocks: t.blocks.clone() }
}

fn decide(path: &str, mine: &FileIndexEntry, theirs: &FileIndexEntry) -> Conflict {
    let theirs_wins = theirs.mtime > mine.mtime
        || (theirs.mtime == mine.mtime && theirs.blocks > mine.blocks);
    Conflict {
        path: path.to_string(),
        winner: if theirs_wins { "theirs" } else { "mine" }.to_string(),
    }
}

fn entry_eq(a: &FileIndexEntry, b: &FileIndexEntry) -> bool {
    a.size == b.size && a.blocks == b.blocks
}

/// Test/verification helper: fold a plan into a flat "what happens" map. Kept because the
/// tests below read better against it than against nested structures.
#[cfg(test)]
pub fn summarize(plan: &SyncPlan) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for p in &plan.pulls {
        m.insert(p.path.clone(), format!("pull:{}", p.needed_block_ids.len()));
    }
    for d in &plan.local_deletes {
        m.insert(d.clone(), "delete-local".to_string());
    }
    for c in &plan.conflicts {
        m.insert(c.path.clone(), format!("conflict:{}", c.winner));
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(data: &[u8], mtime: u64) -> FileIndexEntry {
        FileIndexEntry {
            size: data.len() as u64,
            mtime,
            blocks: vec![super::super::scan::block_hash(data)],
        }
    }

    fn idx(files: &[(&str, FileIndexEntry)]) -> FolderIndex {
        FolderIndex {
            files: files
                .iter()
                .map(|(p, e)| (p.to_string(), e.clone()))
                .collect(),
            ..Default::default()
        }
    }

    const EMPTY: FolderIndex = FolderIndex { legacy_wire: false, skipped_directory: false, pending_missing: BTreeMap::new(), files: BTreeMap::new(), vault_dirs: std::collections::BTreeSet::new(), unreadable: std::collections::BTreeSet::new(), observation: None, peer_observation: None, pair_id:String::new() };

    #[test]
    fn a_locked_path_is_never_treated_as_a_deletion() {
        let entry_ = entry(b"x", 1);
        let agreement = idx(&[("f", entry_.clone())]);
        let mut locked_mine = idx(&[]);
        locked_mine.unreadable.insert("f".into());
        let plan = diff(&locked_mine, &idx(&[("f", entry_.clone())]), &agreement);
        assert!(plan.pulls.is_empty(), "a locked path is not pulled from the peer");
        assert!(plan.local_deletes.is_empty());
        assert!(plan.remote_deletes_hint.is_empty());
        assert_eq!(plan.skipped_unreadable, 1);

        let mut locked_theirs = idx(&[("f", entry_.clone())]);
        locked_theirs.unreadable.insert("f".into());
        let plan = diff(&idx(&[("f", entry_)]), &locked_theirs, &agreement);
        assert!(plan.pulls.is_empty());
        assert!(plan.local_deletes.is_empty());
        assert!(plan.remote_deletes_hint.is_empty());
        assert_eq!(plan.skipped_unreadable, 1);
    }

    #[test]
    fn identical_indexes_do_nothing() {
        let a = idx(&[("f", entry(b"x", 1))]);
        let plan = diff(&a, &a, &a);
        assert_eq!(plan.already_in_sync, 1);
        assert!(plan.pulls.is_empty() && plan.conflicts.is_empty());
    }

    #[test]
    fn new_file_on_their_side_is_pulled_whole() {
        let theirs = idx(&[("f", entry(b"new", 5))]);
        let plan = diff(&EMPTY, &theirs, &EMPTY);
        assert_eq!(summarize(&plan)["f"], "pull:1");
    }

    #[test]
    fn only_my_change_advertises_nothing_for_me() {
        let mine = idx(&[("f", entry(b"mine", 9))]);
        let plan = diff(&mine, &EMPTY, &EMPTY);
        assert!(plan.pulls.is_empty());
    }

    #[test]
    fn same_content_on_both_sides_never_conflicts() {
        let both = idx(&[("f", entry(b"same", 2))]);
        let plan = diff(&both, &both, &EMPTY);
        assert!(plan.conflicts.is_empty());
        assert_eq!(plan.already_in_sync, 1);
    }

    #[test]
    fn newer_side_wins_a_conflict() {
        let agreement = idx(&[("f", entry(b"orig", 1))]);
        let mine = idx(&[("f", entry(b"mine-version", 10))]);
        let theirs = idx(&[("f", entry(b"their-version", 20))]);
        let plan = diff(&mine, &theirs, &agreement);
        assert_eq!(summarize(&plan)["f"], "conflict:theirs");
        assert_eq!(plan.pulls.len(), 1, "the winner's content is pulled");
    }

    #[test]
    fn equal_mtimes_use_content_hash_so_both_ends_pick_the_same_winner() {
        let agreement = idx(&[("f", entry(b"orig", 1))]);
        let mine = idx(&[("f", entry(b"mine-version", 10))]);
        let theirs = idx(&[("f", entry(b"their-version", 10))]);
        let plan = diff(&mine, &theirs, &agreement);
        let winner = plan.conflicts.iter().find(|c| c.path == "f").unwrap().winner.clone();
        let mirror = diff(&theirs, &mine, &agreement);
        let mirrored = mirror
            .conflicts
            .iter()
            .find(|c| c.path == "f")
            .unwrap()
            .winner
            .clone();
        assert_eq!(winner == "theirs", mirrored == "mine");
        assert_eq!(
            winner == "mine",
            mine.files["f"].blocks > theirs.files["f"].blocks
        );
    }

    #[test]
    fn peer_deletion_removes_my_untouched_copy() {
        let agreement = idx(&[("f", entry(b"data", 1))]);
        let mine = agreement.clone();
        let plan = diff(&mine, &EMPTY, &agreement);
        assert_eq!(summarize(&plan)["f"], "delete-local");
    }

    #[test]
    fn my_modification_beats_their_deletion() {
        let agreement = idx(&[("f", entry(b"data", 1))]);
        let mine = idx(&[("f", entry(b"edited", 9))]);
        let plan = diff(&mine, &EMPTY, &agreement);
        assert!(!summarize(&plan).contains_key("f"), "my newer content simply stays");
    }

    #[test]
    fn their_modification_beats_my_deletion() {
        let agreement = idx(&[("f", entry(b"data", 1))]);
        let theirs = idx(&[("f", entry(b"edited", 9))]);
        let plan = diff(&EMPTY, &theirs, &agreement);
        assert_eq!(summarize(&plan)["f"], "pull:1");
    }

    #[test]
    fn delta_pull_keeps_matching_blocks() {
        let old = FileIndexEntry { size: 3, mtime: 1, blocks: vec!["aa".into(), "bb".into()] };
        let new = FileIndexEntry { size: 3, mtime: 2, blocks: vec!["aa".into(), "cc".into()] };
        let agreement = idx(&[("f", old)]);
        let mine = agreement.clone();
        let theirs = idx(&[("f", new.clone())]);
        let plan = diff(&mine, &theirs, &agreement);
        assert_eq!(plan.pulls[0].needed_block_ids, vec![1], "only the changed block");
        assert_eq!(plan.pulls[0].peer_blocks, new.blocks);
    }
}
