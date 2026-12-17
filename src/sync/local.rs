//! Local folder-pair rounds: both ends of the pair live on this computer.
//!
//! The sync core is transport-agnostic: `workspace::execute` drives a pair through
//! `WorkspacePeer`, and the network implementation serves the remote root over a
//! file-transfer session. A local mirror pair uses the same orchestration with a peer
//! that reads and mutates another local directory, so diff, conflicts, deletion
//! propagation and atomic landing are identical to a remote pair.
//!
//! The Flutter scheduler starts a job, polls it and may cancel it. The round runs on a
//! worker thread because the first mirror of a large folder takes minutes; the UI thread
//! must keep painting.

use super::{
    mutation,
    scan::FolderIndex,
    session::SyncPeer,
    wire,
    workspace::{self, Mutation, WorkspacePeer},
};
use hbb_common::{anyhow::anyhow, bail, config::Config, ResultType};
use std::{
    collections::HashMap,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

const MAX_JOB_ID: usize = 128;
const JOB_TTL: Duration = Duration::from_secs(60 * 60);

struct LocalPeer {
    staging: super::staging::Staging,
    cancel: Arc<AtomicBool>,
    progress: Arc<super::progress::TransferProgress>,
}

impl LocalPeer {
    fn alive(&self) -> ResultType<()> {
        if self.cancel.load(Ordering::Acquire) {
            bail!("local sync cancelled");
        }
        Ok(())
    }
}

impl SyncPeer for LocalPeer {
    fn folder_index(&mut self, remote_root: &str) -> ResultType<FolderIndex> {
        self.alive()?;
        wire::scan_wire_index_while(remote_root, &|| self.connected())
    }

    fn read_block(
        &mut self,
        remote_root: &str,
        path: &str,
        block_id: usize,
    ) -> ResultType<Vec<u8>> {
        self.alive()?;
        let block = wire::read_wire_block(remote_root, path, block_id)?;
        self.progress.download(block.len());
        Ok(block)
    }
}

impl WorkspacePeer for LocalPeer {
    fn transfer_progress(&self) -> Option<&super::progress::TransferProgress> {
        Some(&self.progress)
    }

    fn connected(&self) -> bool {
        !self.cancel.load(Ordering::Acquire)
    }

    fn mutate(&mut self, command: &Mutation, data: &[u8]) -> ResultType<()> {
        self.alive()?;
        mutation::apply_staged(command, data, &self.staging)?;
        if matches!(command, Mutation::Write { .. }) {
            self.progress.upload(data.len());
        }
        Ok(())
    }

    fn witnesses(
        &mut self,
        command: &Mutation,
    ) -> ResultType<Vec<Option<super::protection::Tombstone>>> {
        Ok(serde_json::from_slice(&self.delta_reply(command)?)?)
    }

    /// The local receiver supports the same block-reuse mutations as the network
    /// receiver; the trait default advertises false and would make every changed
    /// large file a whole-file push into the mirror.
    fn probe_block_reuse(&mut self) -> ResultType<bool> {
        self.alive()?;
        self.mutate(&Mutation::Probe, &[])?;
        Ok(true)
    }

    fn delta_reply(&mut self, command: &Mutation) -> ResultType<Vec<u8>> {
        self.alive()?;
        mutation::receive_staged(&serde_json::to_string(command)?, &[], None, &self.staging)
    }

    /// Fail before the coordinator hashes the primary folder when the mirror is
    /// missing or not a directory. Without this, an unplugged mirror root makes
    /// every retry walk the whole primary first.
    fn begin_folder_index(&mut self, root: &str) -> ResultType<Option<workspace::PendingIndex>> {
        self.alive()?;
        let meta = std::fs::metadata(root)
            .map_err(|e| anyhow!("sync mirror unavailable ({root}): {e}"))?;
        if !meta.is_dir() {
            bail!("sync mirror is not a folder: {root}");
        }
        Ok(None)
    }
}

enum JobState {
    Running,
    Done(String),
}

struct Job {
    state: Arc<Mutex<JobState>>,
    progress: Arc<super::progress::TransferProgress>,
    cancel: Arc<AtomicBool>,
    started: Instant,
}

fn jobs() -> &'static Mutex<HashMap<String, Job>> {
    static JOBS: OnceLock<Mutex<HashMap<String, Job>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn valid_job_id(job: &str) -> bool {
    !job.is_empty()
        && job.len() <= MAX_JOB_ID
        && job
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Starts one local pair round on a worker thread. `request` is the same JSON the
/// network path sends to `workspace::execute`; both roots are local paths.
pub(crate) fn start(job: &str, request: &str) -> ResultType<()> {
    if !valid_job_id(job) {
        bail!("invalid local sync job id");
    }
    let mut map = jobs()
        .lock()
        .map_err(|_| anyhow!("local sync registry poisoned"))?;
    // A running worker still owns the pair's native lock; evicting its job would
    // make the next poll fail and start a second worker for the same pair.
    map.retain(|_, entry| {
        let running = entry
            .state
            .lock()
            .map(|state| matches!(&*state, JobState::Running))
            .unwrap_or(false);
        running || entry.started.elapsed() < JOB_TTL
    });
    if map.contains_key(job) {
        bail!("local sync job already exists");
    }
    let state = Arc::new(Mutex::new(JobState::Running));
    let progress = Arc::new(super::progress::TransferProgress::default());
    let cancel = Arc::new(AtomicBool::new(false));
    map.insert(
        job.to_owned(),
        Job {
            state: state.clone(),
            progress: progress.clone(),
            cancel: cancel.clone(),
            started: Instant::now(),
        },
    );
    drop(map);
    let request = request.to_owned();
    let spawned = std::thread::Builder::new()
        .name("nearDesk-local-sync".into())
        .spawn(move || {
            let mut peer = LocalPeer { cancel, progress, staging: Default::default() };
            let report = catch_unwind(AssertUnwindSafe(|| {
                workspace::execute(&request, &Config::get_id(), &mut peer)
            }))
            .unwrap_or_else(|_| {
                serde_json::json!({ "error": "local sync worker panicked" }).to_string()
            });
            if let Ok(mut state) = state.lock() {
                *state = JobState::Done(report);
            }
        });
    if let Err(error) = spawned {
        if let Ok(mut map) = jobs().lock() {
            map.remove(job);
        }
        bail!("start local sync worker: {error}");
    }
    Ok(())
}

/// Returns `{"state":"running"}` while the round runs, then
/// `{"state":"done","report":{...}}` once and forgets the job.
pub(crate) fn poll(job: &str) -> String {
    let done = {
        let Ok(map) = jobs().lock() else {
            return serde_json::json!({ "state": "missing" }).to_string();
        };
        let Some(entry) = map.get(job) else {
            return serde_json::json!({ "state": "missing" }).to_string();
        };
        let Ok(state) = entry.state.lock() else {
            return serde_json::json!({ "state": "missing" }).to_string();
        };
        match &*state {
            JobState::Running => {
                let (uploaded, downloaded) = entry.progress.totals();
                let (staged, total) = entry.progress.file_bytes();
                return serde_json::json!({
                    "state": "running", "uploaded_bytes": uploaded, "downloaded_bytes": downloaded,
                    "staged_bytes": staged, "total_bytes": total,
                }).to_string();
            }
            JobState::Done(report) => Some(report.clone()),
        }
    };
    let Some(report) = done else {
        return serde_json::json!({ "state": "running" }).to_string();
    };
    if let Ok(mut map) = jobs().lock() {
        map.remove(job);
    }
    let report = serde_json::from_str::<serde_json::Value>(&report)
        .unwrap_or_else(|_| serde_json::json!({ "error": "invalid local sync report" }));
    serde_json::json!({ "state": "done", "report": report }).to_string()
}

pub(crate) fn cancel(job: &str) {
    if let Ok(map) = jobs().lock() {
        if let Some(entry) = map.get(job) {
            entry.cancel.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::session::{sync_folder, SyncPair, SyncReport};
    use std::{fs, path::PathBuf};

    fn temp_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "nd-local-peer-{}-{name}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn pull(local: &std::path::Path, remote: &std::path::Path, peer: &mut LocalPeer) -> SyncReport {
        sync_folder(
            &SyncPair {
                local_root: local.to_string_lossy().into_owned(),
                peer_id: "local".into(),
                remote_root: remote.to_string_lossy().into_owned(),
            },
            peer,
            "test",
        )
    }

    #[test]
    fn local_peer_pulls_between_two_directories() {
        let left = temp_dir("left");
        let right = temp_dir("right");
        fs::write(left.join("from-left.txt"), b"left").unwrap();
        fs::write(right.join("from-right.txt"), b"right").unwrap();
        let mut peer = LocalPeer {
            staging: Default::default(),
            progress: Default::default(),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let first = pull(&left, &right, &mut peer);
        assert!(first.ok(), "{:?}", first.errors);
        assert_eq!(fs::read(left.join("from-right.txt")).unwrap(), b"right");
        let second = pull(&right, &left, &mut peer);
        assert!(second.ok(), "{:?}", second.errors);
        assert_eq!(fs::read(right.join("from-left.txt")).unwrap(), b"left");
        let settled = pull(&left, &right, &mut peer);
        assert!(settled.ok(), "{:?}", settled.errors);
        assert_eq!(settled.files_pulled, 0);
        let _ = fs::remove_dir_all(&left);
        let _ = fs::remove_dir_all(&right);
    }
}
