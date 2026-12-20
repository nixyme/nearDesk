//! A release is downloaded, verified, prepared, then activated. Those are different states.
//!
//! This crate owns the trust and disk boundaries. The application owns scheduling, session
//! admission and the decision whether a component can be activated without a process restart.
//! In particular, a publisher cannot grant hot-loading capability by putting a flag in JSON.

/// Windows ERROR_IO_PENDING. A verified install request is queued for the recovery task.
pub const INSTALL_UPDATE_PENDING: i32 = 997;

/// An installer could not acquire its leases before admitting a request.
#[derive(Debug)]
pub struct InstallUpdateBusy(pub &'static str);

impl InstallUpdateBusy {
    pub const EXIT_CODE: i32 = 170; // Windows ERROR_BUSY
}

impl std::fmt::Display for InstallUpdateBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Another installation or download is in progress. Please try again shortly. ({})", self.0)
    }
}

impl std::error::Error for InstallUpdateBusy {}

mod activity;
mod disk;
mod host;
pub mod host_download;
mod local_source;
mod manifest;
mod managed;
mod plugin;
mod plugin_bundle;
mod poll;
mod push;
mod ipc_push;
mod store;

pub use activity::{ActivityGate, ActivityGuard, QuiescenceGuard};
pub use disk::{atomic_write, checked_path, Lease};
pub use host::{HostInstallation, HostPhase};
pub use local_source::DirectorySource;
#[cfg(windows)]
pub use managed::{check_recovery_task, start_recovery_task};
pub use managed::{HostHealthChallenge, HostHealthReceipt, HostRequest, ManagedHost};
pub use manifest::{
    sha256, Component, ComponentKind, FileEntry, Manifest, VerifiedRelease, MAX_MANIFEST_BYTES,
};
pub use plugin::{EncoderInput, EncoderPolicy, HotGeneration, HotSlot};
pub use plugin_bundle::{export_active_plugins, MAX_PLUGIN_OBJECT_BYTES};
pub use poll::PollPermit;
pub use push::{mark_arrived, Arrival};
pub use ipc_push::{append_object_block, receive_ipc_push, IpcPush, IPC_PUSH_BLOCK};
pub use store::{Activation, Store};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

pub const PUBLIC_KEY: [u8; 32] = [
    0xd8, 0xa1, 0x71, 0x71, 0xff, 0xc4, 0x83, 0xee, 0xde, 0xc6, 0x21, 0x97, 0x60, 0xfc, 0x12, 0xe9,
    0x59, 0x60, 0x17, 0x71, 0x58, 0x71, 0x6d, 0xb8, 0xdb, 0xe3, 0x1a, 0xd4, 0x41, 0x74, 0xf2, 0xc7,
];

#[cfg(test)]
mod tests;
