use super::*;

struct MeteredPeer {
    peer: Peer,
    progress: crate::sync::progress::TransferProgress,
    legacy: bool,
    sent: u64,
    received: u64,
    signatures: usize,
    change_donor: Option<PathBuf>,
    replace_donor_with_directory: Option<PathBuf>,
}

impl Default for MeteredPeer {
    fn default() -> Self {
        Self {
            peer: Peer {
                online: true,
                fail_write: false,
            },
            progress: Default::default(),
            legacy: false,
            sent: 0,
            received: 0,
            signatures: 0,
            change_donor: None,
            replace_donor_with_directory: None,
        }
    }
}

impl SyncPeer for MeteredPeer {
    fn folder_index(&mut self, root: &str) -> ResultType<FolderIndex> {
        self.peer.folder_index(root)
    }

    fn read_block(&mut self, root: &str, path: &str, block: usize) -> ResultType<Vec<u8>> {
        let data = self.peer.read_block(root, path, block)?;
        self.received += data.len() as u64;
        Ok(data)
    }
}

impl WorkspacePeer for MeteredPeer {
    fn witnesses(&mut self, command: &Mutation) -> ResultType<Vec<Option<Tombstone>>> {
        self.peer.witnesses(command)
    }

    fn transfer_progress(&self) -> Option<&crate::sync::progress::TransferProgress> {
        Some(&self.progress)
    }
    fn connected(&self) -> bool {
        true
    }

    fn mutate(&mut self, command: &Mutation, data: &[u8]) -> ResultType<()> {
        if matches!(command, Mutation::Write { .. }) {
            self.sent += data.len() as u64;
        }
        self.peer.mutate(command, data)
    }

    fn probe_block_reuse(&mut self) -> ResultType<bool> {
        self.mutate(&Mutation::Probe, &[])?;
        Ok(!self.legacy)
    }

    fn delta_reply(&mut self, command: &Mutation) -> ResultType<Vec<u8>> {
        assert!(!self.legacy);
        if matches!(command, Mutation::ChunkSignatures { .. }) {
            self.signatures += 1;
        } else if let Some(path) = self.replace_donor_with_directory.take() {
            fs::rename(&path, path.with_extension("moved"))?;
            fs::create_dir(&path)?;
        } else if let Some(path) = self.change_donor.take() {
            use std::io::Write;
            fs::OpenOptions::new()
                .write(true)
                .open(path)?
                .write_all(b"changed")?;
        }
        self.peer.delta_reply(command)
    }
}

impl MeteredPeer {
    fn round(&mut self, f: &Fixture, mode: Mode, deletions: bool) -> Report {
        self.progress = Default::default();
        self.sent = 0;
        self.received = 0;
        self.signatures = 0;
        let mut report = Report::default();
        run(&f.request(mode, deletions), &f.state, self, &mut report).unwrap();
        assert_eq!(report.bytes, self.sent + self.received);
        if let (staged, Some(total)) = self.progress.file_bytes() {
            assert_eq!(staged, total);
        }
        report
    }
}

#[test]
fn progress_counts_only_this_round_in_both_directions_even_when_blocks_are_reused() {
    let f = Fixture::new();
    let mut peer = MeteredPeer::default();
    write(&f.local, "unchanged", b"same");
    write(&f.remote, "unchanged", b"same");
    let bytes = data(2 * BLOCK_SIZE + 13);
    write(&f.remote, "old", &bytes);
    write(&f.local, "old", &bytes);
    peer.round(&f, Mode::Both, false);
    assert_eq!(peer.progress.file_bytes(), (0, Some(0)));

    write(&f.local, "copy", &bytes);
    write(&f.remote, "from-peer", b"12345");
    let report = peer.round(&f, Mode::Both, false);
    let total = bytes.len() as u64 + 5;
    assert_eq!(peer.progress.file_bytes(), (total, Some(total)));
    assert_eq!((report.sent, report.received, report.bytes), (1, 1, 5));
}

fn data(len: usize) -> Vec<u8> {
    let mut state = 42u64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect()
}

#[test]
fn a_4kib_overwrite_in_4mib_sends_one_128kib_block_in_both_directions() {
    for legacy in [false, true] {
        for mode in [Mode::Send, Mode::Receive] {
            let f = Fixture::new();
            let (src, dst) = if mode == Mode::Send {
                (&f.local, &f.remote)
            } else {
                (&f.remote, &f.local)
            };
            let mut bytes = data(4 * 1024 * 1024);
            write(src, "image", &bytes);
            let mut peer = MeteredPeer {
                legacy,
                ..Default::default()
            };
            assert_eq!(peer.round(&f, mode, false).bytes, bytes.len() as u64);
            bytes[BLOCK_SIZE..BLOCK_SIZE + 4096].fill(0);
            write(src, "image", &bytes);
            let want = if legacy && mode == Mode::Send {
                bytes.len()
            } else {
                BLOCK_SIZE
            };
            assert_eq!(peer.round(&f, mode, false).bytes, want as u64);
            assert_eq!(peer.signatures, 0);
            assert_eq!(fs::read(dst.join("image")).unwrap(), bytes);
            assert_eq!(peer.round(&f, mode, false).bytes, 0);
        }
    }
}

#[test]
fn renamed_file_and_a_second_copy_use_no_file_payload() {
    for mode in [Mode::Send, Mode::Receive] {
        let f = Fixture::new();
        let (src, dst) = if mode == Mode::Send {
            (&f.local, &f.remote)
        } else {
            (&f.remote, &f.local)
        };
        let bytes = data(3 * BLOCK_SIZE + 79);
        write(src, "a-old", &bytes);
        let mut peer = MeteredPeer::default();
        peer.round(&f, mode, true);
        fs::create_dir(src.join("moved")).unwrap();
        fs::rename(src.join("a-old"), src.join("moved/new")).unwrap();
        write(src, "z-copy", &bytes);
        assert_eq!(peer.round(&f, mode, true).bytes, 0);
        assert!(!dst.join("a-old").exists());
        for path in ["moved/new", "z-copy"] {
            assert_eq!(fs::read(dst.join(path)).unwrap(), bytes);
        }
    }
}

#[test]
fn insertions_at_two_different_offsets_reuse_shifted_data_in_both_directions() {
    for mode in [Mode::Send, Mode::Receive] {
        let f = Fixture::new();
        let (src, dst) = if mode == Mode::Send {
            (&f.local, &f.remote)
        } else {
            (&f.remote, &f.local)
        };
        let original = data(8 * 1024 * 1024);
        write(src, "image", &original);
        let mut peer = MeteredPeer::default();
        peer.round(&f, mode, false);
        let mut changed = b"new header".to_vec();
        changed.extend_from_slice(&original[..3 * 1024 * 1024]);
        changed.extend_from_slice(b"middle insertion");
        changed.extend_from_slice(&original[3 * 1024 * 1024..]);
        write(src, "image", &changed);
        let transferred = peer.round(&f, mode, false).bytes;
        eprintln!(
            "{mode:?}: two insertions, {transferred} file bytes for {} bytes on disk",
            changed.len()
        );
        assert_eq!(peer.signatures, 1);
        assert!(
            transferred > 0 && transferred < 2 * 1024 * 1024,
            "sent {transferred} bytes"
        );
        assert_eq!(fs::read(dst.join("image")).unwrap(), changed);
    }
}

#[test]
fn rename_and_prefix_insertion_reuse_the_old_file_in_both_directions() {
    let original = data(4 * 1024 * 1024);
    let mut changed = vec![111];
    changed.extend_from_slice(&original);
    for mode in [Mode::Send, Mode::Receive] {
        for change in ["rename", "atomic save", "copy"] {
            let f = Fixture::new();
            let (src, dst) = if mode == Mode::Send {
                (&f.local, &f.remote)
            } else {
                (&f.remote, &f.local)
            };
            let mut peer = MeteredPeer::default();
            write(src, "old.bin", &original);
            peer.round(&f, mode, false);
            if change == "rename" {
                fs::rename(src.join("old.bin"), src.join("new.bin")).unwrap();
            }
            write(src, "new.bin", &changed);
            if change == "atomic save" {
                fs::remove_file(src.join("old.bin")).unwrap();
            }
            let bytes = peer.round(&f, mode, false).bytes;
            eprintln!("{mode:?} {change} + 1 byte: {bytes}/{}", changed.len());
            assert!(bytes > 0 && bytes < 1024 * 1024, "transferred {bytes}");
            assert_eq!(fs::read(dst.join("new.bin")).unwrap(), changed);
            assert_eq!(fs::read(dst.join("old.bin")).unwrap(), original);
            assert_eq!(peer.round(&f, mode, false).bytes, 0);
        }
    }
}

#[test]
fn a_donor_replaced_by_a_directory_falls_back_in_the_same_round() {
    let f = Fixture::new();
    let bytes = data(2 * BLOCK_SIZE + 7);
    write(&f.local, "new.bin", &bytes);
    write(&f.remote, "optional.bin", &bytes);
    let mut peer = MeteredPeer {
        replace_donor_with_directory: Some(f.remote.join("optional.bin")),
        ..Default::default()
    };
    assert_eq!(peer.round(&f, Mode::Send, false).bytes, bytes.len() as u64);
    assert_eq!(fs::read(f.remote.join("new.bin")).unwrap(), bytes);
    assert!(f.remote.join("optional.bin").is_dir());
    assert_eq!(peer.round(&f, Mode::Send, false).bytes, 0);
}

#[cfg(windows)]
#[test]
fn case_only_rename_preserves_content_and_settles_in_one_round() {
    for mode in [Mode::Send, Mode::Receive, Mode::Both] {
        let f = Fixture::new();
        let (src, dst) = if mode == Mode::Receive {
            (&f.remote, &f.local)
        } else {
            (&f.local, &f.remote)
        };
        write(src, "Report.txt", b"report body");
        let mut peer = MeteredPeer::default();
        peer.round(&f, mode, true);
        fs::rename(src.join("Report.txt"), src.join("report.txt")).unwrap();
        let r = peer.round(&f, mode, true);
        assert_eq!((r.held, r.deleted, r.conflicts, r.bytes), (0, 0, 0, 0));
        let names: Vec<_> = fs::read_dir(dst)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(names.iter().any(|n| n == "report.txt"));
        assert!(!names.iter().any(|n| n == "Report.txt"));
        assert_eq!(fs::read(dst.join("report.txt")).unwrap(), b"report body");
        assert_eq!(peer.round(&f, mode, true).bytes, 0);
    }
}

#[cfg(windows)]
#[test]
fn moved_file_can_leave_a_directory_at_its_former_name() {
    for mode in [Mode::Send, Mode::Receive] {
        let f = Fixture::new();
        let (src, dst) = if mode == Mode::Receive {
            (&f.remote, &f.local)
        } else {
            (&f.local, &f.remote)
        };
        write(src, "archive", b"moved content");
        let mut peer = MeteredPeer::default();
        peer.round(&f, mode, true);
        fs::rename(src.join("archive"), src.join("restored")).unwrap();
        write(src, "archive/note", b"new child");
        let r = peer.round(&f, mode, true);
        assert_eq!((r.held, r.conflicts), (0, 0));
        assert_eq!(fs::read(dst.join("restored")).unwrap(), b"moved content");
        assert_eq!(fs::read(dst.join("archive/note")).unwrap(), b"new child");
        assert_eq!(peer.round(&f, mode, true).bytes, 0);
    }
}

#[test]
fn changed_donor_falls_back_to_only_the_missing_literal() {
    let f = Fixture::new();
    let bytes = data(3 * BLOCK_SIZE);
    write(&f.local, "new", &bytes);
    write(&f.remote, "donor", &bytes);
    let mut peer = MeteredPeer {
        change_donor: Some(f.remote.join("donor")),
        ..Default::default()
    };
    assert_eq!(peer.round(&f, Mode::Send, false).bytes, BLOCK_SIZE as u64);
    assert_eq!(fs::read(f.remote.join("new")).unwrap(), bytes);
    assert!(fs::read(f.remote.join("donor"))
        .unwrap()
        .starts_with(b"changed"));
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[test]
fn wire_negotiation_and_copy_acknowledgements_drive_a_real_push() {
    use crate::sync::{wire_client::SessionReplies, workspace};
    use base::message_proto::{
        file_action, file_response, message, FileResponse, Message, SyncMutationReply,
    };
    use hbb_common::protobuf::Message as _;
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };

    for legacy in [false, true] {
        let f = Fixture::new();
        let mut bytes = data(2 * BLOCK_SIZE + 13);
        write(&f.local, "file", &bytes);
        write(&f.remote, "file", &bytes);
        f.round(Mode::Send, false);
        bytes[BLOCK_SIZE] ^= 1;
        write(&f.local, "file", &bytes);

        let replies = Arc::new(SessionReplies::new());
        let router = replies.clone();
        let payload = Arc::new(AtomicU64::new(0));
        let transferred = payload.clone();
        let progress = Arc::new(crate::sync::progress::TransferProgress::default());
        let mut peer = replies.peer(progress.clone(), Box::new(move |message| {
            let decode =
                |m: Message| Message::parse_from_bytes(&m.write_to_bytes().unwrap()).unwrap();
            let Some(message::Union::FileAction(action)) = decode(message).union else {
                panic!("expected file action")
            };
            let reply = match action.union.unwrap() {
                file_action::Union::SyncIndexRequest(r) => {
                    let mut reply = FileResponse::new();
                    reply.set_sync_index(wire::to_wire(
                        r.id,
                        &wire::scan_wire_index(&r.path).unwrap(),
                    ));
                    let mut msg = Message::new();
                    msg.set_file_response(reply);
                    msg
                }
                file_action::Union::SyncMutationRequest(r) => {
                    transferred.fetch_add(r.data.len() as u64, Ordering::Relaxed);
                    let result = if legacy && matches!(serde_json::from_str::<Mutation>(&r.command).unwrap(), Mutation::Probe) {
                        Ok(Vec::new()) // Older builds answered the availability probe with an empty payload.
                    } else {
                        workspace::receive(&r.command, &r.data, None)
                    };
                    if legacy {
                        assert!(result.unwrap().is_empty());
                        let mut ack = SyncMutationReply::new();
                        ack.id = r.id;
                        let mut reply = FileResponse::new();
                        reply.set_sync_mutation_reply(ack);
                        let mut msg = Message::new();
                        msg.set_file_response(reply);
                        msg
                    } else {
                        workspace::response(r.id, result)
                    }
                }
                _ => panic!("unexpected push request"),
            };
            let Some(message::Union::FileResponse(reply)) = decode(reply).union else {
                panic!("expected file response")
            };
            assert!(match reply.union.unwrap() {
                file_response::Union::SyncIndex(r) => router.route_index(r),
                file_response::Union::SyncMutationReply(r) => router.route_mutation(r),
                _ => panic!("unexpected push response"),
            });
        }));
        let mut report = Report::default();
        run(
            &f.request(Mode::Send, false),
            &f.state,
            &mut peer,
            &mut report,
        )
        .unwrap();
        assert_eq!(
            payload.load(Ordering::Relaxed),
            if legacy {
                bytes.len() as u64
            } else {
                BLOCK_SIZE as u64
            }
        );
        assert_eq!(report.bytes, payload.load(Ordering::Relaxed));
        assert_eq!(progress.totals(), (report.bytes, 0));
        assert_eq!(progress.file_bytes(), (bytes.len() as u64, Some(bytes.len() as u64)));
        assert_eq!(fs::read(f.remote.join("file")).unwrap(), bytes);
    }
}
