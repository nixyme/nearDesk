use super::*;

fn round(request: &Request, state: &Path) -> Report {
    let mut result = Report::default();
    run(
        request,
        state,
        &mut Peer {
            online: true,
            fail_write: false,
        },
        &mut result,
    )
    .unwrap();
    result
}

#[test]
fn directory_tree_and_single_file_deletion_reach_an_offline_third_replica() {
    let f = Fixture::new();
    let third = f.base.join("third");
    let state = f.base.join("second-pair");
    fs::create_dir(&third).unwrap();
    fs::create_dir(&state).unwrap();
    let ab = f.request(Mode::Both, true);
    let bc = Request {
        local_root: ab.remote_root.clone(),
        remote_root: third.to_str().unwrap().into(),
        pair_id: "second-pair".into(),
        ..f.request(Mode::Both, true)
    };
    fs::create_dir_all(f.local.join("资料/空目录")).unwrap();
    write(&f.local, "工作/唯一文件", b"v1");
    round(&ab, &f.state);
    round(&bc, &state);
    for root in [&f.remote, &third] {
        assert!(root.join("资料/空目录").is_dir());
        assert_eq!(fs::read(root.join("工作/唯一文件")).unwrap(), b"v1");
    }
    fs::remove_file(f.local.join("工作/唯一文件")).unwrap();
    fs::rename(f.local.join("资料"), f.local.join("归档")).unwrap();
    for (request, state) in [(&ab, &f.state), (&bc, &state)] {
        // The second scheduled scan supplies evidence on filesystems without a change journal.
        for _ in 0..2 {
            assert!(round(request, state).review.is_none());
        }
    }
    for root in [&f.local, &f.remote, &third] {
        assert!(root.join("归档/空目录").is_dir());
        assert!(!root.join("资料").exists());
        assert!(root.join("工作").is_dir());
        assert!(!root.join("工作/唯一文件").exists());
    }
}

#[test]
fn deleting_a_directory_preserves_new_remote_children_including_empty_or_excluded_ones() {
    let f = Fixture::new();
    for dir in ["sub/old", "hidden"] {
        fs::create_dir_all(f.local.join(dir)).unwrap();
    }
    write(&f.local, ".sync-ignore", b"*.local");
    f.round(Mode::Both, true);
    fs::remove_dir_all(f.local.join("sub")).unwrap();
    fs::remove_dir(f.local.join("hidden")).unwrap();
    fs::create_dir(f.remote.join("sub/added")).unwrap();
    write(&f.remote, "hidden/private.local", b"untouched");
    write(&f.remote, ".sync-ignore", b"*.local");
    for _ in 0..2 {
        f.round(Mode::Both, true);
    }
    for root in [&f.local, &f.remote] {
        assert!(root.join("sub/added").is_dir());
        assert!(!root.join("sub/old").exists());
        assert!(root.join("hidden").is_dir());
    }
    assert!(!f.local.join("hidden/private.local").exists());
    assert_eq!(
        fs::read(f.remote.join("hidden/private.local")).unwrap(),
        b"untouched"
    );
}

#[test]
fn older_directory_observations_cannot_authorize_directory_removal() {
    let f = Fixture::new();
    fs::create_dir(f.local.join("empty")).unwrap();
    f.round(Mode::Both, true);
    let mut old = scan::load_index(&f.state, "agreed").unwrap();
    old.peer_observation.as_mut().unwrap().sync_directories = false;
    scan::store_index(&f.state, &old, "agreed").unwrap();
    fs::remove_dir(f.local.join("empty")).unwrap();
    f.round(Mode::Both, true);
    assert!(f.local.join("empty").is_dir());
    assert!(f.remote.join("empty").is_dir());
}

#[test]
fn a_peer_without_directory_support_only_receives_file_operations() {
    let f = Fixture::new();
    fs::create_dir(f.local.join("only-a")).unwrap();
    let mine = wire::scan_wire_index(f.local.to_str().unwrap()).unwrap();
    let remote = wire::scan_wire_index(f.remote.to_str().unwrap()).unwrap();
    // Decode the same observation envelope as a pre-upgrade peer, without either new field.
    let mut legacy = serde_json::to_value(&remote).unwrap();
    let obs = legacy["observation"].as_object_mut().unwrap();
    obs.remove("sync_directories");
    obs.remove("local_children");
    let theirs: FolderIndex = serde_json::from_value(legacy).unwrap();
    let theirs = wire::from_wire(&wire::to_wire(1, &theirs)).unwrap();
    let old = FolderIndex::default();
    let vaults = crate::sync::vault::Plans::new(&mine, &theirs, &old, Mode::Both, true).unwrap();
    let dirs = directories::Plan::new(&mine, &theirs, &old, &vaults, Mode::Both, true);
    assert!(!dirs.supported);
    dirs.apply(
        &f.request(Mode::Both, true),
        &mine,
        &theirs,
        &safety_plan::Safety::default(),
        &mut Peer {
            online: true,
            fail_write: false,
        },
    )
    .unwrap();
    assert!(!f.remote.join("only-a").exists());
}

#[test]
fn renaming_a_tree_of_empty_folders_does_not_require_batch_deletion_review() {
    let f = Fixture::new();
    for child in 0..16 {
        fs::create_dir_all(f.local.join(format!("before/sub-{child}"))).unwrap();
    }
    f.round(Mode::Both, true);
    fs::rename(f.local.join("before"), f.local.join("after")).unwrap();
    for _ in 0..2 {
        assert!(f.round(Mode::Both, true).review.is_none());
    }
    assert_eq!(fs::read_dir(f.remote.join("after")).unwrap().count(), 16);
    assert!(!f.remote.join("before").exists());
}

#[test]
fn new_direct_pair_applies_old_empty_folder_deletions_and_preserves_new_local_children() {
    use crate::sync::lineage;
    let f = Fixture::new();
    let c = f.base.join("third");
    let folder = "team";
    let base_a = f.base.join("state-a");
    let base_c = f.base.join("state-c");
    for root in [&f.local, &f.remote, &c] {
        for directory in ["gone/nested", "keep", "recreated"] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        write(root, "removed-file", b"declared in both former pairs");
        write(root, "recreated-file", b"recreated and kept");
    }
    let root_b = f.remote.to_str().unwrap();
    let ab = pair_state(
        &base_a,
        "100002",
        &f.local.canonicalize().unwrap(),
        root_b,
        Mode::Both,
    )
    .unwrap();
    let cb = pair_state(
        &base_c,
        "100002",
        &c.canonicalize().unwrap(),
        root_b,
        Mode::Both,
    )
    .unwrap();
    let scan = |root: &Path| wire::scan_wire_index(root.to_str().unwrap()).unwrap();
    let store = |state: &Path, root: &Path| {
        fs::create_dir_all(state).unwrap();
        let mut saved = scan(root);
        saved.peer_observation = scan(&f.remote).observation;
        saved.pair_id = format!("{folder}/100002");
        scan::store_index(state, &saved, "agreed").unwrap();
    };
    store(&ab, &f.local);
    store(&cb, &c);
    let before = scan::load_index(&ab, "agreed").unwrap();
    for root in [&f.local, &f.remote] {
        for dir in ["gone", "keep", "recreated"] {
            fs::remove_dir_all(root.join(dir)).unwrap();
        }
        fs::remove_file(root.join("removed-file")).unwrap();
        fs::remove_file(root.join("recreated-file")).unwrap();
    }
    store(&ab, &f.local);
    lineage::remember(&ab, &before, &scan::load_index(&ab, "agreed").unwrap()).unwrap();

    fs::rename(c.join("recreated-file"), f.base.join("old-file")).unwrap();
    write(&c, "recreated-file", b"recreated and kept");
    fs::rename(c.join("recreated"), f.base.join("old-dir")).unwrap();
    fs::create_dir(c.join("recreated")).unwrap();
    fs::create_dir(c.join("standalone")).unwrap();
    fs::create_dir(c.join("keep/offline-empty")).unwrap();
    write(&c, "keep/offline-file", b"new on laptop");
    let local = scan(&f.local);
    let remote = scan(&c);
    let present = remote.observation.as_ref().unwrap();
    let record = serde_json::json!({"id":folder, "participants":[
        {"peer":"100001","root":f.local}, {"peer":"100002","root":f.remote}, {"peer":"100003","root":c}
    ]});
    let mut candidates: Vec<_> = present
        .objects
        .keys()
        .filter(|path| present.is_directory(path))
        .map(|path| (path.clone(), lineage::directory_content().unwrap()))
        .collect();
    candidates.extend(remote.files.iter().map(|(path, entry)| {
        (
            path.clone(),
            crate::sync::protection::digest(&(entry.size, &entry.blocks)).unwrap(),
        )
    }));
    let local_history =
        lineage::lookup(&base_a, &record, "100001", "100003", &f.local, &candidates).unwrap();
    let remote_history =
        lineage::lookup(&base_c, &record, "100003", "100001", &c, &candidates).unwrap();
    let mut ac = FolderIndex::default();
    lineage::seed(&mut ac, &local, &remote, &local_history, &remote_history).unwrap();
    assert!(lineage::agreed_directory(&ac, "gone/nested"));
    assert!(lineage::agreed_directory(&ac, "keep"));
    assert!(!lineage::agreed_directory(&ac, "recreated"));
    assert!(!lineage::agreed_directory(&ac, "standalone"));
    let request = Request {
        remote_root: c.to_str().unwrap().into(),
        ..f.request(Mode::Both, true)
    };
    ac.pair_id = request.pair_id.clone();
    scan::store_index(&f.state, &ac, "agreed").unwrap();
    for _ in 0..2 {
        assert!(round(&request, &f.state).review.is_none());
    }
    for root in [&f.local, &c] {
        assert!(!root.join("gone").exists());
        assert!(!root.join("removed-file").exists());
        assert_eq!(
            fs::read(root.join("recreated-file")).unwrap(),
            b"recreated and kept"
        );
        assert!(root.join("recreated").is_dir());
        assert!(root.join("standalone").is_dir());
        assert!(root.join("keep/offline-empty").is_dir());
        assert_eq!(
            fs::read(root.join("keep/offline-file")).unwrap(),
            b"new on laptop"
        );
    }
}
