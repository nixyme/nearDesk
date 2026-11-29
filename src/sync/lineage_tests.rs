use super::{lookup, retain_removed, seed};
use crate::sync::{
    journal, protection,
    scan::{self, FolderIndex},
    workspace::{pair_state, Mode},
};
use std::{fs, path::Path};

fn snapshot(root: &Path, device_key: &str) -> FolderIndex {
    let mut current = scan::scan(root, &Default::default()).unwrap();
    current.observation.as_mut().unwrap().key = device_key.repeat(32);
    current
}

fn agreement(mine: &FolderIndex, theirs: &FolderIndex, peer: &str) -> FolderIndex {
    let mut saved = mine.clone();
    saved.peer_observation = theirs.observation.clone();
    saved.pair_id = format!("work-folder/{peer}");
    saved
}

#[test]
fn first_direct_pair_recognizes_only_the_generation_both_offline_pairs_had() {
    let temp = tempfile::tempdir().unwrap();
    let [a, b, c] = ["a", "b", "c"].map(|name| temp.path().join(name));
    let paths = [
        "work/gone",
        "work/recreated",
        "work/edited",
        "work/different-bridge",
        "replaced-parent/moved-file",
    ];
    for root in [&a, &b, &c] {
        fs::create_dir_all(root.join("work")).unwrap();
        fs::create_dir_all(root.join("replaced-parent")).unwrap();
        for path in paths {
            fs::write(root.join(path), b"agreed bytes").unwrap();
        }
    }

    let record = serde_json::json!({
        "id": "work-folder", "owner": "100001", "mode": "both", "paused": false, "deleted": false,
        "deletions": true, "participants": [
            {"peer": "100001", "root": a}, {"peer": "100002", "root": b}, {"peer": "100003", "root": c},
        ],
    });
    let a_state = temp.path().join("state-a");
    let c_state = temp.path().join("state-c");
    let ab = pair_state(
        &a_state,
        "100002",
        &a.canonicalize().unwrap(),
        b.to_str().unwrap(),
        Mode::Both,
    )
    .unwrap();
    let cb = pair_state(
        &c_state,
        "100002",
        &c.canonicalize().unwrap(),
        b.to_str().unwrap(),
        Mode::Both,
    )
    .unwrap();
    fs::create_dir_all(&ab).unwrap();
    fs::create_dir_all(&cb).unwrap();
    let old_a = snapshot(&a, "aa");
    let old_b = snapshot(&b, "bb");
    scan::store_index(&ab, &agreement(&old_a, &old_b, "100002"), "agreed").unwrap();

    // This intermediary held different objects with the same name and bytes for its two
    // agreements. Matching content alone cannot connect their generations.
    fs::rename(b.join(paths[3]), temp.path().join("old-b-file")).unwrap();
    fs::write(b.join(paths[3]), b"agreed bytes").unwrap();
    let later_b = snapshot(&b, "bb");
    let old_c = snapshot(&c, "cc");
    scan::store_index(&cb, &agreement(&old_c, &later_b, "100002"), "agreed").unwrap();

    // The deletion already crossed A–B, overwriting their common agreement, while C was offline.
    for root in [&a, &b] {
        for path in paths {
            fs::remove_file(root.join(path)).unwrap();
        }
    }
    let mine = snapshot(&a, "aa");
    let new_ab = agreement(&mine, &snapshot(&b, "bb"), "100002");
    retain_removed(&ab, &new_ab).unwrap();
    scan::store_index(&ab, &new_ab, "agreed").unwrap();
    assert!(scan::load_index(&ab, "agreed").unwrap().files.is_empty());

    // Keep the old object alive on this volume so its identifier cannot be reused.
    fs::rename(c.join(paths[1]), temp.path().join("old-c-file")).unwrap();
    fs::write(c.join(paths[1]), b"agreed bytes").unwrap();
    fs::write(c.join(paths[2]), b"new offline edit").unwrap();
    let previous_parent = temp.path().join("prior-parent");
    fs::rename(c.join("replaced-parent"), &previous_parent).unwrap();
    fs::create_dir(c.join("replaced-parent")).unwrap();
    fs::rename(previous_parent.join("moved-file"), c.join(paths[4])).unwrap();
    let theirs = snapshot(&c, "cc");
    let historical = old_c.observation.as_ref().unwrap();
    let present = theirs.observation.as_ref().unwrap();
    assert_ne!(
        historical.objects["replaced-parent"],
        present.objects["replaced-parent"]
    );
    assert_eq!(historical.objects[paths[4]], present.objects[paths[4]]);
    assert_ne!(historical.objects[paths[1]], present.objects[paths[1]]);
    assert_eq!(historical.objects[paths[2]], present.objects[paths[2]]);
    assert_eq!(old_c.files[paths[1]].blocks, theirs.files[paths[1]].blocks);
    assert_ne!(old_c.files[paths[2]].blocks, theirs.files[paths[2]].blocks);

    let candidates: Vec<_> = theirs
        .files
        .iter()
        .map(|(name, entry)| {
            (
                name.clone(),
                protection::digest(&(entry.size, &entry.blocks)).unwrap(),
            )
        })
        .collect();
    let local = lookup(&a_state, &record, "100001", "100003", &a, &candidates).unwrap();
    let remote = lookup(&c_state, &record, "100003", "100001", &c, &candidates).unwrap();
    let mut ac = FolderIndex::default();
    seed(&mut ac, &mine, &theirs, &local, &remote).unwrap();
    ac.validate().unwrap();

    assert_eq!(
        ac.files.keys().map(String::as_str).collect::<Vec<_>>(),
        [paths[0]]
    );
    let source = ac.observation.as_ref().unwrap();
    let target = ac.peer_observation.as_ref().unwrap();
    assert!(source.same_root(mine.observation.as_ref().unwrap()));
    assert!(target.same_root(present));
    assert_eq!(
        journal::edges(source, paths[0]),
        journal::edges(old_a.observation.as_ref().unwrap(), paths[0])
    );
    assert_eq!(
        journal::edges(target, paths[0]),
        journal::edges(present, paths[0])
    );
    assert_eq!(ac.files[paths[0]].blocks, theirs.files[paths[0]].blocks);

    let mut ca = FolderIndex::default();
    seed(&mut ca, &theirs, &mine, &remote, &local).unwrap();
    ca.validate().unwrap();
    assert_eq!(ca.files, ac.files);
    assert_eq!(ca.observation, ac.peer_observation);
    assert_eq!(ca.peer_observation, ac.observation);
}
