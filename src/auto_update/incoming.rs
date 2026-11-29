//! Releases pushed into this machine's inbox (task 31 S3).
//!
//! The transport owns the bytes, and it is not allowed to decide what they mean. Two decisions
//! stay here, and both are the update core's rather than this module's: a directory counts as
//! arrived through `Arrival::open` (pinned key + every object present), and it becomes a release
//! through `Arrival::adopt` (the store rehashes what it writes). A channel that lies therefore
//! cannot smuggle bytes past the manifest, and the publisher's identity is decided by the
//! signature, never by which channel carried the files.
//!
//! What this module adds is the trigger and the local signal. The trigger is a scan of the inbox
//! on the update worker's local cadence; the signal is an entry in the task-30 conversation event
//! log — a structured, local record the agent can read back, not a new channel. The remote end
//! never asks for authorization: the push is an execution signal, and the signature is the trust.

use hbb_common::{config::Config, log};
use neardesk_update::{Arrival, Store};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Where a pushed release lands: one directory per release, renamed into its final name by the
/// sender only when every file is on disk, so a scan never sees a half-written push.
pub fn inbox_dir() -> PathBuf {
    Config::path("updates-incoming")
}

/// The verdict directories a judged push is retired into.
const ACCEPTED: &str = "accepted";
const REJECTED: &str = "rejected";

/// What one scan did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Ingested {
    /// Releases staged (or found already installed) by this scan.
    pub accepted: Vec<String>,
    /// Directories that failed verification, sequence checks, or staging.
    pub rejected: Vec<String>,
}

/// Scans the configured inbox with this process's store.
pub fn ingest_ready(rpc: &hbb_common::tokio::runtime::Runtime) -> crate::auto_update::Result<Ingested> {
    // The controller's authorization decides whether a push may be sent; this machine's own
    // automatic-update switch still decides whether an arriving one is consumed. Leaving it in the
    // inbox while disabled means turning the switch back on applies the release that already
    // arrived, instead of the push being silently dropped.
    if !super::enabled() {
        return Ok(Ingested::default());
    }
    let store = super::open_store()?;
    // The user cannot write the managed store, and the service cannot discover a
    // user's inbox through its own Config path. Move bounded bytes through authenticated
    // local IPC; only the service verifies and stages into its protected store.
    if !store.is_writer() {
        return super::forwarded::ingest(&inbox_dir(), &store, rpc);
    }
    ingest_from(&inbox_dir(), &store)
}

/// The scan itself, with the inbox and store passed in so a test needs neither the real config
/// directory nor the release machine's network.
pub fn ingest_from(root: &Path, store: &Store) -> crate::auto_update::Result<Ingested> {
    let mut deliver = |event| {
        if let Err(error) = crate::conversation::event_log::post(event) {
            // Delivery of the signal is best effort on purpose: a failed bookkeeping write must not
            // turn an arrived, verified release into a failed one.
            log::warn!("update arrival signal not recorded: {error}");
        }
    };
    ingest_with(root, store, &mut deliver)
}

/// The scan with the signal sink passed in, so a test can read what would have been recorded
/// without writing the developer's real event log.
fn ingest_with(
    root: &Path,
    store: &Store,
    deliver: &mut dyn FnMut(crate::conversation::event_log::Event),
) -> crate::auto_update::Result<Ingested> {
    let mut outcome = Ingested::default();
    let mut names: Vec<String> = match fs::read_dir(root) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_type().map_or(false, |t| t.is_dir()))
            .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
            // Verdicts are evidence, not new arrivals. On Windows the bucket names are
            // case-insensitive too; rescanning them would move a bucket inside itself.
            .filter(|name| !name.eq_ignore_ascii_case(ACCEPTED) && !name.eq_ignore_ascii_case(REJECTED))
            .collect(),
        // No inbox means nothing was pushed. Creating it here would turn a read path into a write.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(outcome),
        Err(error) => return Err(error.into()),
    };
    names.sort();
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();

    for name in names {
        let path = root.join(&name);
        let arrival = match Arrival::open(&path, &super::platform(), now) {
            Ok(arrival) => arrival,
            Err(error) => {
                let reason = error.to_string();
                retire(root, &path, REJECTED, &reason)?;
                deliver(signal_event("blocked", &name, None, &reason));
                outcome.rejected.push(name);
                continue;
            }
        };
        // The same compatibility gate the HTTP source applies. A pushed directory is not a more
        // privileged source than a fetched one: a build for another host line is refused here, not
        // adopted and then discovered at activation time.
        if let Err(error) = arrival.release().compatible_with(super::HOST_VERSION, 1) {
            let reason = error.to_string();
            retire(root, &path, REJECTED, &reason)?;
            deliver(signal_event("blocked", &name, None, &reason));
            outcome.rejected.push(name);
            continue;
        }
        let sequence = arrival.release().manifest().sequence;
        if store
            .active()?
            .as_ref()
            .is_some_and(|active| active.sequence >= sequence)
        {
            retire(root, &path, ACCEPTED, "already installed")?;
            outcome.accepted.push(name);
            continue;
        }
        if store.is_rejected(sequence)? {
            let reason = "release is quarantined on this machine";
            retire(root, &path, REJECTED, reason)?;
            deliver(signal_event("blocked", &name, None, reason));
            outcome.rejected.push(name);
            continue;
        }
        match arrival.adopt(store) {
            Ok(release) => {
                let version = release.manifest().version.clone();
                super::record_download(&release);
                super::notify_staged();
                retire(root, &path, ACCEPTED, "staged")?;
                // Staging already succeeded and is durable; a failure to offer it for activation
                // must not turn the whole scan (or the arrival) into a failure.
                if let Err(error) = super::refresh_choices(store) {
                    log::warn!("staged release is not offered for activation yet: {error}");
                }
                super::report("ready", Some(version.clone()), None);
                deliver(signal_event(
                    "progress",
                    &name,
                    Some((sequence, version.clone())),
                    &format!("signed release {version} (sequence {sequence}) arrived and is staged"),
                ));
                outcome.accepted.push(name);
            }
            Err(error) => {
                let reason = error.to_string();
                retire(root, &path, REJECTED, &reason)?;
                deliver(signal_event("blocked", &name, None, &reason));
                outcome.rejected.push(name);
            }
        }
    }
    Ok(outcome)
}

/// Moves a judged directory out of the inbox, into the verdict bucket.
///
/// Out of the inbox matters: a directory left in place would be re-judged on every scan, and a
/// release that failed verification would keep a warning every local cadence. The bucket records
/// why it was retired, so a person can still see what arrived.
pub(super) fn retire(root: &Path, path: &Path, verdict: &str, reason: &str) -> crate::auto_update::Result<()> {
    let bucket = root.join(verdict);
    fs::create_dir_all(&bucket)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("release")
        .to_owned();
    let mut destination = bucket.join(&name);
    for suffix in 1.. {
        if !destination.exists() {
            break;
        }
        destination = bucket.join(format!("{name}-{suffix}"));
    }
    fs::rename(path, &destination)?;
    // The verdict is evidence, not a second copy of the release: the store holds the objects,
    // while a bucket that kept them would retain one full tree per judged push.
    let objects = destination.join("objects");
    if objects.is_dir() {
        if let Err(error) = fs::remove_dir_all(&objects) {
            log::warn!("retired update payload not removed: {error}");
        }
    }
    fs::write(destination.join("verdict.txt"), reason)?;
    Ok(())
}

/// The signal for one judged directory: an event in the task-30 conversation log, never a new
/// channel. Who wrote the release is not claimed here — the signature already decided that.
pub(super) fn signal_event(
    kind: &str,
    name: &str,
    release: Option<(u64, String)>,
    message: &str,
) -> crate::conversation::event_log::Event {
    let id = Config::get_id();
    let peer = if id.trim().is_empty() {
        "local".to_owned()
    } else {
        id
    };
    crate::conversation::event_log::Event::agent(peer, kind, message)
        .at_step("update-arrival")
        .with_data(json!({
            "inbox": name,
            "sequence": release.as_ref().map(|(sequence, _)| *sequence),
            "version": release.as_ref().map(|(_, version)| version.clone()),
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Scratch {
        root: PathBuf,
    }

    impl Scratch {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join(format!(
                    "update-incoming-{tag}-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).expect("scratch root");
            Self { root }
        }

        fn store(&self) -> Store {
            Store::open(&self.root.join("store")).expect("open the update store")
        }

        fn inbox(&self) -> PathBuf {
            let inbox = self.root.join("incoming");
            fs::create_dir_all(&inbox).expect("inbox");
            inbox
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_missing_inbox_is_not_an_error() {
        let scratch = Scratch::new("missing");
        let store = scratch.store();
        let mut inbox = scratch.inbox();
        inbox.push("absent");
        assert_eq!(
            ingest_from(&inbox, &store).expect("a missing inbox is an empty scan"),
            Ingested::default()
        );
    }

    #[test]
    fn a_directory_that_is_not_a_verified_release_is_retired_not_staged() {
        let scratch = Scratch::new("reject");
        let store = scratch.store();
        let inbox = scratch.inbox();
        let push = inbox.join("bogus");
        fs::create_dir_all(push.join("objects")).expect("pushed directory");
        fs::write(push.join("manifest.json"), b"{not json}").expect("bad manifest");
        fs::write(push.join("objects/payload"), b"bulk").expect("pushed payload");

        let mut events = Vec::new();
        let outcome = ingest_with(&inbox, &store, &mut |event| events.push(event))
            .expect("scan");

        assert_eq!(outcome.rejected, vec!["bogus".to_owned()], "{outcome:?}");
        assert!(outcome.accepted.is_empty(), "{outcome:?}");
        assert!(!push.exists(), "a judged push must leave the inbox");
        let retired = inbox.join(REJECTED).join("bogus");
        assert!(retired.is_dir(), "the verdict bucket keeps what arrived");
        assert!(retired.join("verdict.txt").is_file(), "the verdict says why");
        assert!(!retired.join("objects").exists(), "the payload stays only in the store");
        assert!(
            store.staged().expect("staged").is_none(),
            "an unverified directory must never reach the store"
        );
        assert_eq!(events.len(), 1, "one verdict, one signal: {events:?}");
        assert_eq!(events[0].kind, "blocked");
        assert_eq!(events[0].step.as_deref(), Some("update-arrival"));
        assert!(!events[0].message.is_empty(), "the signal says why");
    }

    #[test]
    fn repeated_scans_preserve_verdicts_and_consume_later_arrivals() {
        let scratch = Scratch::new("repeat");
        let store = scratch.store();
        let inbox = scratch.inbox();
        let accepted = inbox.join(ACCEPTED).join("old-release");
        fs::create_dir_all(&accepted).unwrap();
        fs::write(accepted.join("verdict.txt"), "staged").unwrap();
        let mut events = Vec::new();
        for name in ["broken-first", "release-later"] {
            fs::create_dir_all(inbox.join(name)).unwrap();
            let outcome = ingest_with(&inbox, &store, &mut |event| events.push(event)).unwrap();
            assert_eq!(outcome.rejected, vec![name.to_owned()]);
            assert!(outcome.accepted.is_empty());
            assert!(inbox.join(REJECTED).join(name).join("verdict.txt").is_file());
            assert_eq!(ingest_with(&inbox, &store, &mut |event| events.push(event)).unwrap(), Ingested::default());
            assert_eq!(fs::read_to_string(accepted.join("verdict.txt")).unwrap(), "staged");
        }
        assert_eq!(events.len(), 2, "retired releases must not emit duplicate signals");
        assert!(!inbox.join(REJECTED).join(ACCEPTED).exists());
    }

    #[test]
    #[ignore = "needs a real signed release directory; see task 31 S2/S3 acceptance"]
    fn a_signed_push_is_staged_without_asking_this_machine() {
        let source = std::env::var("NEARDESK_SIGNED_RELEASE_DIR")
            .expect("NEARDESK_SIGNED_RELEASE_DIR must point at a signed release directory");
        let scratch = Scratch::new("signed");
        let store = scratch.store();
        let inbox = scratch.inbox();
        let name = "pushed-1";
        copy_tree(Path::new(&source), &inbox.join(name));

        let mut events = Vec::new();
        let outcome = ingest_with(&inbox, &store, &mut |event| events.push(event))
            .expect("scan");

        assert_eq!(outcome.accepted, vec![name.to_owned()], "{outcome:?}");
        let staged = store.staged().expect("staged").expect("a staged release");
        assert!(staged.sequence > 0, "the staged release must carry its sequence");
        assert!(inbox.join(ACCEPTED).join(name).is_dir());
        assert_eq!(events.len(), 1, "the arrival is signalled once: {events:?}");
        assert_eq!(events[0].kind, "progress");
        assert_eq!(events[0].data.as_ref().and_then(|d| d.get("sequence")).and_then(|v| v.as_u64()), Some(staged.sequence));
    }

    fn copy_tree(from: &Path, to: &Path) {
        fs::create_dir_all(to).expect("create destination");
        for entry in fs::read_dir(from).expect("read source") {
            let entry = entry.expect("entry");
            let destination = to.join(entry.file_name());
            if entry.file_type().expect("file type").is_dir() {
                copy_tree(&entry.path(), &destination);
            } else {
                fs::copy(entry.path(), &destination).expect("copy file");
            }
        }
    }
}
