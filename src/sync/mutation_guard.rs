use super::Mutation;
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Condvar, Mutex},
};

// A pair may select a subdirectory of another pair. Serialize intersecting trees as well
// as aliases of the same root. Rootless namespace operations retain exclusive access.
static HELD: Mutex<Vec<Option<PathBuf>>> = Mutex::new(Vec::new());
static RELEASED: Condvar = Condvar::new();

pub(super) struct Guard(Option<PathBuf>);

impl Guard {
    pub(super) fn for_command(command: &Mutation) -> io::Result<Option<Self>> {
        let root = match command {
            Mutation::BindProtection { root, .. } | Mutation::Witness { root, .. }
            | Mutation::ProtectedDelete { root, .. } | Mutation::SyncDirectories { root, .. }
            | Mutation::ArchiveVault { root, .. } | Mutation::RenameCase { root, .. }
            | Mutation::CopyBlocks { root, .. } | Mutation::ClearVaultStage { root, .. }
            | Mutation::VaultDirectory { root, .. } | Mutation::VaultDelete { root, .. }
            | Mutation::ConfirmAbsent { root, .. } | Mutation::Write { root, .. }
            | Mutation::Commit { root, .. } | Mutation::Delete { root, .. } => {
                Some(Path::new(root).canonicalize()?)
            }
            Mutation::Probe | Mutation::ProbeVault | Mutation::ChunkSignatures { .. } => return Ok(None),
            _ => None,
        };
        let mut held = RELEASED.wait_while(HELD.lock().unwrap(), |entries| {
            entries.iter().any(|entry| match (entry, &root) {
                (Some(a), Some(b)) => a.starts_with(b) || b.starts_with(a),
                _ => true,
            })
        }).unwrap();
        held.push(root.clone());
        Ok(Some(Self(root)))
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        HELD.lock().unwrap().retain(|path| path != &self.0);
        RELEASED.notify_all();
    }
}
