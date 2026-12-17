#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod agent_bridge;
#[cfg(any(test, not(target_os = "linux")))]
mod audio_resampler;
#[cfg(any(test, not(target_os = "linux")))]
mod audio_pcm_queue;
mod keyboard;
/// cbindgen:ignore
pub mod platform;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use platform::{
    clip_cursor, get_cursor, get_cursor_data, get_cursor_pos, get_focused_display,
    set_cursor_pos, start_os_service,
};
#[cfg(not(any(target_os = "ios")))]
/// cbindgen:ignore
mod server;
#[cfg(not(any(target_os = "ios")))]
pub use self::server::*;
mod client;
mod lan;
mod peer_history;
#[cfg(not(any(target_os = "ios")))]
mod rendezvous_mediator;
#[cfg(not(any(target_os = "ios")))]
pub use self::rendezvous_mediator::*;
/// cbindgen:ignore
pub mod common;
mod composition_reload;
#[cfg(not(any(target_os = "ios")))]
pub mod ipc;
#[cfg(not(any(
    target_os = "android",
    target_os = "ios",
    feature = "flutter"
)))]
pub mod ui;
mod version;
pub use version::*;
#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
mod bridge_generated;
#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
pub mod flutter;
#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
pub mod flutter_ffi;
use common::*;
mod auth_2fa;
#[cfg(not(target_os = "ios"))]
mod clipboard;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod core_main;
mod custom_server;
mod lang;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod port_forward;
mod port_forward_mux;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod tray;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod whiteboard;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod updater;

#[cfg(windows)]
mod auto_update;

mod ui_cm_interface;
mod ui_interface;
mod ui_session_interface;

mod hbbs_http;

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub mod clipboard_file;

pub mod privacy_mode;
pub mod video_instrument;
mod video_capacity;
mod desktop_blocks;
mod latest_desktop;

#[cfg(windows)]
pub mod virtual_display_manager;

mod kcp_stream;

/// The switch that makes a session run over nearLink instead of RustDesk's own transports.
///
/// A module of its own rather than edits inside `client` and `rendezvous_mediator`, because the
/// question it answers — *which transport, and is that allowed* — is one question, and splitting it
/// across the two call sites is how the two ends end up disagreeing about it.
mod nearlink_transport;
mod connection_policy;
// This machine's transport composition: the catalogue and the file that decides which of
// them are mounted. Public because the diagnosis and the tests ask it questions.
pub mod transport_composition;
// Which encoder this machine uses, as a composed preference order (`encoder-composition.json`).
// Per-peer conversation history (quick transfer's log): JSONL under config/peers/, folded
// last-wins. The UI reads it through the FFI wrappers in `flutter_ffi`.
pub mod conversation;
mod contact_access;
// Folder synchronization engine (task 20): scan/index/diff/ignore/landing are the pure core;
// transport (S2), watching (S3) and UI (S4) drive it from outside.
pub mod sync;
pub mod encoder_composition;
