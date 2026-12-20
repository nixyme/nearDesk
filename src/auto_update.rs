//! Signed component updates. Network/disk work runs on one worker; encoder selection only reads
//! a prepared generation. Host binaries remain staged until a restart transaction owns them.
use hbb_common::{config::Config, log, tokio::runtime::Runtime};
use neardesk_update::{
    atomic_write, checked_path, Activation, EncoderInput, HostRequest, HotGeneration, HotSlot,
    PollPermit, Result, Store, VerifiedRelease,
};

pub mod activity;
pub mod coordinator;
mod contact_inbox;
pub(crate) mod contact_release;
pub(crate) mod contact_source;
pub mod health;
mod host;
mod incoming;
mod forwarded;
mod network;
mod peer_host;
pub(crate) mod peer_sync;
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Sender},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

// Release builds must always carry the verified static publication endpoint: a shipped
// build without one can never receive a security update, and forgetting the build variable
// used to produce exactly such builds. Development builds keep the feed unset so they never
// touch the production endpoint unless explicitly pointed at it.
const UPDATE_BASE: &str = match option_env!("NEARDESK_UPDATE_BASE_URL") {
    Some(url) => url,
    None if cfg!(debug_assertions) => "",
    None => "https://119.45.50.106/neardesk/updates/stable",
};
const CHECK_INTERVAL: Duration = Duration::from_secs(10);
const RETRY_INTERVAL: Duration = Duration::from_secs(60);
const MAX_RETRY_INTERVAL: Duration = Duration::from_secs(15 * 60);
const APPLY_ACK_TIMEOUT: Duration = Duration::from_secs(65);
const ENABLED_OPTION: &str = "enable-auto-update";
// A local build may receive future signed releases but must not propagate itself.
pub(crate) const SHARE_HOST_RELEASE: bool = option_env!("NEARDESK_LOCAL_RELEASE").is_none();
const HOST_VERSION: &str = match option_env!("NEARDESK_RELEASE_VERSION") {
    Some(version) => version,
    None => crate::VERSION,
};

static DOWNLOAD_EPOCH: AtomicU64 = AtomicU64::new(0);

fn interrupt_download() {
    DOWNLOAD_EPOCH.fetch_add(1, Ordering::AcqRel);
}

// Only the IPC importer runs concurrently with the scheduler. Serialize its
// short writer sections with installation, never with a network download.
static HANDOFF: Mutex<()> = Mutex::new(());
static CONTROL: Mutex<Option<Sender<Message>>> = Mutex::new(None);
static HOT: OnceLock<HotSlot> = OnceLock::new();
static PREVIOUS: Mutex<Option<Arc<HotGeneration>>> = Mutex::new(None);
static STATUS: OnceLock<Mutex<UpdateStatus>> = OnceLock::new();

enum Message {
    Check,
    Apply(String, bool, mpsc::SyncSender<Result<String>>),
    Cancel(String, mpsc::SyncSender<Result<()>>),
    Rollback(String),
    Rejected(u64, String),
    SettingsChanged,
    IncomingStaged,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct UpdateStatus {
    state: String,
    host_version: String,
    target_version: Option<String>,
    downloaded_version: Option<String>,
    downloaded_digest: Option<String>,
    #[serde(default)]
    downloaded_bytes: u64,
    #[serde(default)]
    download_total: u64,
    #[serde(default)]
    queued_digest: Option<String>,
    #[serde(default)]
    waiting_for_session: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disconnect_attempt: Option<String>,
    running_digest: Option<String>,
    running_sequence: u64,
    previous_version: Option<String>,
    can_update: bool,
    can_rollback: bool,
    restart_required: bool,
    running_version: Option<String>,
    component_version: Option<String>,
    error: Option<String>,
    action_error: Option<String>,
    enabled: bool,
}

fn status() -> &'static Mutex<UpdateStatus> {
    STATUS.get_or_init(|| {
        Mutex::new(UpdateStatus {
            state: "idle".into(),
            host_version: HOST_VERSION.into(),
            target_version: None,
            downloaded_version: None,
            downloaded_digest: None,
            downloaded_bytes: 0,
            download_total: 0,
            queued_digest: None,
            waiting_for_session: None,
            disconnect_attempt: None,
            running_digest: None,
            running_sequence: 0,
            previous_version: None,
            can_update: false,
            can_rollback: false,
            restart_required: false,
            running_version: None,
            component_version: None,
            error: None,
            action_error: None,
            enabled: enabled(),
        })
    })
}

pub fn owns_product() -> bool {
    crate::get_app_name()
        .to_ascii_lowercase()
        .starts_with("neardesk")
}
pub fn host_version() -> &'static str {
    HOST_VERSION
}
pub fn enabled() -> bool {
    Config::get_option(ENABLED_OPTION) != "N"
}
pub(crate) fn contact_release_enabled() -> bool {
    static MANAGED: OnceLock<()> = OnceLock::new();
    if !enabled() || crate::get_app_name() != "NearDesk" {
        return false;
    }
    if MANAGED.get().is_none() {
        if !matches!(activity::managed_directory(), Ok(Some(_))) {
            return false;
        }
        let _ = MANAGED.set(());
    }
    matches!(activity::maintenance_requested(), Ok(false))
}
/// Paths for the unprivileged Agent's read-only view; the store may be owned by the service.
pub(crate) fn agent_store_directory() -> Result<std::path::PathBuf> {
    if let Some(directory) = activity::managed_directory().map_err(|error| error.to_string())? {
        checked_path(&directory, "downloads")
    } else {
        Ok(Config::path("updates"))
    }
}

fn open_store() -> Result<Store> {
    if let Some(directory) = activity::managed_directory().map_err(|error| error.to_string())? {
        let root = checked_path(&directory, "downloads")?;
        if crate::is_server() {
            Store::open(&root)
        } else {
            Store::view(&root)
        }
    } else {
        Store::open(&Config::path("updates"))
    }
}

pub fn set_enabled(value: bool) {
    interrupt_download();
    let text = if value { "Y" } else { "N" }.to_owned();
    Config::set_option(ENABLED_OPTION.into(), text.clone());
    crate::ui_interface::set_option(ENABLED_OPTION.into(), text);
    if let Some(sender) = CONTROL.lock().unwrap().as_ref() {
        if let Err(error) = sender.send(Message::SettingsChanged) {
            log::warn!("update settings notification: {error}");
        }
    }
}

pub fn status_json() -> String {
    if !owns_product() {
        return "{\"state\":\"unsupported\"}".into();
    }
    let mut current = status().lock().unwrap().clone();
    current.enabled = enabled();
    if crate::is_server() { current.disconnect_attempt = host::disconnect_attempt(); }
    if let Some(active) = HOT.get_or_init(HotSlot::default).snapshot() {
        if active.sequence >= current.running_sequence {
            current.running_version = Some(active.version.clone());
        }
        current.component_version = Some(active.component_version.clone());
    }
    serde_json::to_string(&current).unwrap_or_else(|_| "{}".into())
}

fn report(state: &str, target: Option<String>, error: Option<String>) {
    {
        let mut current = status().lock().unwrap();
        current.state = state.into();
        current.target_version = target;
        current.error = error;
        if state != "downloading" {
            current.downloaded_bytes = 0;
            current.download_total = 0;
        }
    }
    #[cfg(feature = "flutter")]
    publish_status();
}

fn report_download_progress(downloaded_bytes: u64, download_total: u64) {
    {
        let mut current = status().lock().unwrap();
        current.downloaded_bytes = downloaded_bytes.min(download_total);
        current.download_total = download_total;
    }
    #[cfg(feature = "flutter")]
    publish_status();
}

#[cfg(feature = "flutter")]
fn publish_status() {
    static LAST: Mutex<String> = Mutex::new(String::new());
    if crate::is_server() {
        return; // Managed servers expose status via IPC and have no Flutter stream.
    }
    let current = status_json();
    let mut last = LAST.lock().unwrap();
    if *last == current {
        return;
    }
    let event = serde_json::json!({"name": "auto_update", "status": current});
    if crate::flutter::push_global_event(crate::flutter::APP_TYPE_MAIN, event.to_string()) == Some(true) {
        *last = current;
    }
}

pub fn start_scheduler() {
    if !owns_product() {
        return;
    }
    let mut control = CONTROL.lock().unwrap();
    if control.is_some() {
        return;
    }
    let (sender, receiver) = mpsc::channel();
    match std::thread::Builder::new()
        .name("neardesk-update".into())
        .spawn(move || {
            // IPC runs only on this dedicated worker, outside the application's async/UI
            // runtimes. The runtime is explicit here and is reused for every local request.
            let rpc = match hbb_common::tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    log::error!("cannot create update IPC runtime: {error}");
                    return;
                }
            };
            if let Err(error) = restore_local() {
                log::warn!("update restore: {error}");
            }
            let mut automatic_retry = Instant::now();
            let mut resume_download = true;
            let mut network = network::Network::default();
            let mut network_retry = RETRY_INTERVAL;
            let mut due = Instant::now() + Duration::from_secs(2);
            let mut local_due = Instant::now();
            let mut rejections: VecDeque<(u64, String)> = VecDeque::new();
            loop {
                let wake = if !rejections.is_empty() {
                    local_due
                } else {
                    due.min(local_due)
                };
                let message = receiver.recv_timeout(wake.saturating_duration_since(Instant::now()));
                let manual = match message {
                    Ok(Message::Check) => true,
                    Ok(Message::IncomingStaged) => {
                        automatic_retry = Instant::now();
                        if rejections.is_empty() {
                            run_automatic_update(&mut automatic_retry, true);
                        }
                        local_due = Instant::now();
                        continue;
                    },
                    Ok(Message::Apply(digest, disconnect, reply)) => {
                        let result = dispatch_apply(digest, disconnect, &rpc);
                        if let Err(error) = &result {
                            let target = status().lock().unwrap().target_version.clone();
                            report("action-error", target, Some(error.to_string()));
                        }
                        let _ = reply.send(result);
                        local_due = Instant::now();
                        continue;
                    }
                    Ok(Message::Cancel(digest, reply)) => {
                        let _ = reply.send(dispatch(coordinator::Command::Cancel { digest }, &rpc));
                        local_due = Instant::now();
                        continue;
                    }
                    Ok(Message::Rollback(digest)) => {
                        finish_action(dispatch(coordinator::Command::Rollback { digest }, &rpc));
                        continue;
                    }
                    Ok(Message::SettingsChanged) => {
                        due = Instant::now() + Duration::from_secs(1);
                        continue;
                    }
                    Ok(Message::Rejected(sequence, reason)) => {
                        rejections.push_back((sequence, reason));
                        local_due = Instant::now();
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if Instant::now() >= local_due {
                            if let Some((sequence, reason)) = rejections.front() {
                                match process_rejection(*sequence, reason, &rpc) {
                                    Ok(_) => {
                                        report("rolled-back", None, Some(reason.clone()));
                                        rejections.pop_front();
                                    }
                                    Err(error) => log::warn!("plugin rollback deferred: {error}"),
                                }
                            } else if let Err(error) = restore_local() {
                                log::debug!("local update synchronization deferred: {error}");
                            }
                            if let Err(error) = incoming::ingest_ready(&rpc) {
                                log::debug!("update inbox scan deferred: {error}");
                            }
                            if let Err(error) = host::refresh_recovery_helper() {
                                log::debug!("recovery helper refresh deferred: {error}");
                            }
                            if let Err(error) = refresh_service_status(&rpc) {
                                log::debug!("update service status: {error}");
                            }
                            if rejections.is_empty() {
                                run_automatic_update(&mut automatic_retry, std::mem::take(&mut resume_download));
                            }
                            local_due = Instant::now() + Duration::from_secs(5);
                        }
                        if Instant::now() < due || !rejections.is_empty() {
                            continue;
                        }
                        false
                    }
                };
                let result = if manual || enabled() {
                    match coordinator::is_follower() {
                        Ok(true) if manual => dispatch(coordinator::Command::Check, &rpc),
                        Ok(true) => Ok(()),
                        Ok(false) => check_and_download(manual, &mut network),
                        Err(error) => Err(error),
                    }
                } else {
                    Ok(())
                };
                // New downloads already post IncomingStaged, just like contact
                // arrivals. Unchanged feeds need no second idle check here.
                due = Instant::now()
                    + if result.is_ok() {
                        network_retry = RETRY_INTERVAL;
                        CHECK_INTERVAL
                    } else {
                        let delay = network_retry;
                        network_retry = (network_retry * 2).min(MAX_RETRY_INTERVAL);
                        delay
                    };
                if let Err(error) = result {
                    log::info!("update deferred: {error}");
                    let target = status().lock().unwrap().target_version.clone();
                    report("deferred", target, Some(error.to_string()));
                }
            }
        }) {
        Ok(_) => *control = Some(sender),
        Err(error) => log::error!("cannot start update worker: {error}"),
    }
}

fn notify_staged() {
    if let Some(control) = CONTROL.lock().unwrap().as_ref() {
        if let Err(error) = control.send(Message::IncomingStaged) {
            log::warn!("update install notification: {error}");
        }
    }
}

pub fn check_now() {
    start_scheduler();
    if let Some(sender) = CONTROL.lock().unwrap().as_ref() {
        if let Err(error) = sender.send(Message::Check) {
            log::warn!("manual update check: {error}");
        }
    }
}

pub fn apply_now(digest: String, disconnect: bool) -> Result<String> {
    interrupt_download();
    start_scheduler();
    let (reply, receipt) = mpsc::sync_channel(1);
    CONTROL.lock().unwrap().as_ref().ok_or("update worker is unavailable")?
        .send(Message::Apply(digest, disconnect, reply)).map_err(|_| "update worker stopped")?;
    receipt.recv_timeout(APPLY_ACK_TIMEOUT).map_err(|error| match error {
        mpsc::RecvTimeoutError::Timeout => "installation request has not been confirmed; check the update status",
        mpsc::RecvTimeoutError::Disconnected => "update worker stopped before acknowledging installation",
    })?
}
pub fn rollback_now(digest: String) {
    request_action(Message::Rollback(digest));
}

pub fn cancel_waiting(digest: String) -> Result<()> {
    if !coordinator::is_follower()? {
        return host::cancel_waiting(&digest);
    }
    start_scheduler();
    let (reply, receipt) = mpsc::sync_channel(1);
    CONTROL.lock().unwrap().as_ref().ok_or("update worker is unavailable")?
        .send(Message::Cancel(digest, reply)).map_err(|_| "update worker stopped")?;
    receipt.recv_timeout(APPLY_ACK_TIMEOUT).map_err(|error| match error {
        mpsc::RecvTimeoutError::Timeout => "cancellation has not been confirmed; check the update status",
        mpsc::RecvTimeoutError::Disconnected => "update worker stopped before acknowledging cancellation",
    })?
}

fn request_action(message: Message) {
    interrupt_download();
    start_scheduler();
    if let Some(sender) = CONTROL.lock().unwrap().as_ref() {
        if let Err(error) = sender.send(message) {
            log::warn!("update action notification: {error}");
        }
    }
}

fn finish_action(result: Result<()>) {
    if let Err(error) = result {
        let target = status().lock().unwrap().target_version.clone();
        report("action-error", target, Some(error.to_string()));
    }
}

fn dispatch(command: coordinator::Command, rpc: &Runtime) -> Result<()> {
    if coordinator::is_follower()? {
        rpc.block_on(coordinator::request(command))?;
        return Ok(());
    }
    match command {
        coordinator::Command::Cancel { digest } => host::cancel_waiting(&digest),
        coordinator::Command::Rollback { digest } => rollback_running(&digest),
        _ => Err("unsupported local update action".into()),
    }
}

fn dispatch_apply(digest: String, disconnect: bool, rpc: &Runtime) -> Result<String> {
    if coordinator::is_follower()? {
        return rpc.block_on(coordinator::request(coordinator::Command::Apply { digest, disconnect }));
    }
    let _handoff = HANDOFF.lock().unwrap();
    let mode = if disconnect { InstallMode::Confirmed } else { InstallMode::Manual };
    Ok(apply_downloaded(&digest, mode)?.to_owned())
}

fn refresh_service_status(rpc: &Runtime) -> Result<()> {
    if coordinator::is_follower()? {
        let serialized = rpc.block_on(coordinator::request(coordinator::Command::Status))?;
        let mut remote: UpdateStatus = serde_json::from_str(&serialized)?;
        if let Some(attempt) = remote.disconnect_attempt.take() {
            activity::close_sessions(&attempt);
        }
        *status().lock().unwrap() = remote;
        // Managed installations download in --server. Only the follower
        // in the main process can notify the workspace's Flutter stream.
        #[cfg(feature = "flutter")]
        publish_status();
    }
    Ok(())
}

fn process_rejection(sequence: u64, reason: &str, rpc: &Runtime) -> Result<()> {
    let store = open_store()?;
    if store.is_writer() {
        store.reject_active(sequence)?;
    } else if !store.is_rejected(sequence)? {
        rpc.block_on(coordinator::request(coordinator::Command::Reject {
            sequence,
            reason: reason.chars().take(128).collect(),
        }))?;
        return Err("waiting for the update service to complete rollback".into());
    }
    sync_active(&store)?;
    record_runtime(&store)
}

fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn restore_local() -> Result<()> {
    let store = open_store()?;
    if store.is_writer() {
        store.recover_activation()?;
    }
    sync_active(&store)?;
    if let Some(staged) = store.staged()? {
        let changed = status().lock().unwrap().downloaded_digest.as_ref() != Some(&staged.digest);
        if changed {
            let release = local_release(&store, &staged)?;
            record_download(&release);
        }
    }
    refresh_choices(&store)?;
    record_runtime(&store)
}

fn refresh_choices(store: &Store) -> Result<()> {
    let pending = host::pending_request()?;
    if host::switching_files()? {
        let mut current = status().lock().unwrap();
        current.state = if matches!(pending, Some(HostRequest::Rollback { .. })) {
            "rolling-back"
        } else { "applying" }.into();
        current.can_update = false;
        current.can_rollback = false;
        return Ok(());
    }
    let active = store.active()?;
    let installed_host = host::installed()?;
    let outcome = host::action_result()?;
    let waiting_for_session = if pending.is_some() {
        activity::interactive_session_active().ok()
    } else {
        None
    };
    let staged = store.staged()?;
    let previous = store
        .previous()?
        .as_ref()
        .map(|previous| local_release(store, previous))
        .transpose()?;
    let can_rollback = store.can_rollback()?;
    let (can_update, restart_required) = if let Some(staged) = &staged {
        let release = local_release(store, staged)?;
        let hot = HotGeneration::supports(&release);
        let newer = active.as_ref().is_none_or(|active| staged.sequence > active.sequence)
            && installed_host.as_ref().is_none_or(|installed| staged.sequence > installed.sequence);
        let installable = newer
            && (hot || (host::supports(&release)? && !host::quarantined(&release)?))
            && !store.is_rejected(staged.sequence)?
            && can_install_with_request(pending.as_ref(), !hot);
        (installable, installable && !hot)
    } else {
        (false, false)
    };
    let mut current = status().lock().unwrap();
    current.running_sequence = active.as_ref().map_or(0, |active| active.sequence);
    let awaiting_idle = pending.is_none() && current.queued_digest.is_none()
        && current.state == "waiting-idle" && restart_required && enabled();
    current.queued_digest = pending.as_ref().and_then(|r| match r {
        HostRequest::Apply { digest } => Some(digest.clone()),
        HostRequest::Rollback { .. } => None,
    });
    if !awaiting_idle {
        current.waiting_for_session = waiting_for_session;
    }
    if current.queued_digest.is_some() && current.queued_digest == current.downloaded_digest {
        current.target_version = current.downloaded_version.clone();
    }
    current.running_digest = active.map(|active| active.digest);
    current.previous_version = previous.map(|release| release.manifest().version.clone());
    current.can_update = can_update;
    current.can_rollback = can_rollback;
    current.restart_required = restart_required;
    current.action_error = outcome.as_ref().and_then(|r| r["error"].as_str()).map(str::to_owned);
    if let Some(installed) = installed_host {
        if installed.sequence > current.running_sequence {
            current.running_sequence = installed.sequence;
            current.running_digest = Some(installed.digest);
            current.running_version = Some(installed.version);
            current.can_rollback = installed.can_rollback;
            current.previous_version = installed.previous_version;
        }
    }
    if let Some(request) = pending {
        current.state = match request {
            HostRequest::Apply { ref digest } if outcome.as_ref().is_some_and(|r|
                r["state"] == "waiting-idle" && r["digest"].as_str() == Some(digest.as_str())) => "waiting-idle",
            HostRequest::Apply { .. } => "queued",
            HostRequest::Rollback { .. } => "waiting-idle",
        }.into();
        current.can_rollback = false;
    } else if staged.as_ref().is_some_and(|s| Some(&s.digest) == current.running_digest.as_ref()) {
        if matches!(current.state.as_str(), "ready" | "queued" | "applying" | "waiting-idle" | "idle") {
            current.state = "applied".into();
        }
    } else if !awaiting_idle && matches!(current.state.as_str(), "waiting-idle" | "queued" | "applying") {
        current.state = if current.action_error.is_some() {
            "action-error"
        } else if can_update {
            "ready"
        } else {
            "idle"
        }
        .into();
    }
    Ok(())
}

fn can_install_with_request(pending: Option<&HostRequest>, host_release: bool) -> bool {
    match pending {
        None => true,
        Some(HostRequest::Apply { .. }) => host_release,
        Some(HostRequest::Rollback { .. }) => false,
    }
}

fn run_automatic_update(retry: &mut Instant, fresh_download: bool) {
    if Instant::now() < *retry {
        return;
    }
    // A transfer in progress will wake us on durable staging. A busy chunk
    // must not turn a normal installation into a minute-long error backoff.
    let Ok(_handoff) = HANDOFF.try_lock() else { return };
    if let Err(error) = apply_automatically(fresh_download, retry) {
        *retry = Instant::now() + RETRY_INTERVAL;
        log::warn!("automatic update deferred: {error}");
        let target = status().lock().unwrap().target_version.clone();
        report("action-error", target, Some(error.to_string()));
    }
}

fn apply_automatically(fresh_download: bool, retry: &mut Instant) -> Result<()> {
    if coordinator::is_follower()? {
        return Ok(());
    }
    if host::pending_request()?.is_some() {
        if host::recover_abandoned()? { return Ok(()); }
        if fresh_download { host::refresh_pending_target()?; }
        let outcome = host::action_result()?;
        if host::switching_files()? || should_resume_request(fresh_download, outcome.as_ref(), has_activity)? {
            host::resume_pending()?;
            *retry = Instant::now() + RETRY_INTERVAL;
        }
        return Ok(());
    }
    if !enabled() {
        return Ok(());
    }
    let store = open_store()?;
    // Read installed identities afresh: a startup worker can run while the helper is still
    // confirming health. Never use a UI status snapshot to decide which release to replace.
    let running_sequence = store.active()?.map_or(0, |a| a.sequence)
        .max(host::installed()?.map_or(0, |host| host.sequence));
    let Some(candidate) = store.automatic_candidate(true, running_sequence)? else {
        return Ok(());
    };
    if host::failed_digest()?.as_deref() == Some(candidate.digest.as_str()) {
        return Ok(()); // A failed installation needs a newer release or an explicit retry.
    }
    let release = local_release(&store, &candidate)?;
    release.compatible_with(HOST_VERSION, 1)?;
    let hot = HotGeneration::supports(&release);
    if !hot && (!host::supports(&release)? || host::quarantined(&release)?) {
        return Ok(());
    }
    match automatic_action(hot, activity::interactive_session_active, activity::desktop_idle)? {
        AutomaticAction::ActivateHot => return apply_hot(&store, &release).map(|_| ()),
        AutomaticAction::Restart => (),
        waiting => {
            status().lock().unwrap().waiting_for_session =
                (waiting == AutomaticAction::WaitForSession).then_some(true);
            report("waiting-idle", Some(release.manifest().version.clone()), None);
            return Ok(());
        }
    }
    // Both the download owner and poll lease must be released before the independent helper
    // opens the same store. It takes the exclusive activity gate again, closing the idle race.
    drop(store);
    log::info!("automatically applying verified update {}", release.manifest().version);
    apply_downloaded(&candidate.digest, InstallMode::Automatic).map(|_| ())
}

#[derive(Debug, PartialEq, Eq)]
enum AutomaticAction {
    ActivateHot,
    WaitForSession,
    WaitForIdle,
    Restart,
}

fn automatic_action(
    hot: bool,
    session_active: impl FnOnce() -> Result<bool>,
    desktop_idle: impl FnOnce() -> Result<bool>,
) -> Result<AutomaticAction> {
    // Existing encoders retain their generation. A host request, in contrast,
    // asks background sync to yield and must wait for interactive work first.
    Ok(if hot {
        AutomaticAction::ActivateHot
    } else if session_active()? {
        AutomaticAction::WaitForSession
    } else if !desktop_idle()? {
        AutomaticAction::WaitForIdle
    } else {
        AutomaticAction::Restart
    })
}

fn should_resume_request(fresh: bool, receipt: Option<&serde_json::Value>,
    activity: impl FnOnce() -> Result<bool>,
) -> Result<bool> {
    let pending = matches!(receipt.and_then(|r| r["state"].as_str()), None | Some("queued" | "waiting-idle"));
    Ok((fresh || pending) && !activity()?)
}

fn install_receipt(digest: &str, receipt: Option<&serde_json::Value>) -> Result<&'static str> {
    let Some(receipt) = receipt.filter(|r| r["digest"].as_str() == Some(digest)) else {
        return Ok("queued");
    };
    match receipt["state"].as_str() {
        Some("waiting-idle") => Ok("waiting-idle"),
        Some("installing") => Ok("applying"),
        Some("applied") => Ok("applied"),
        Some("failed" | "rolled-back") => Err(receipt["error"].as_str()
            .unwrap_or("installation failed; the previous version is active").to_owned().into()),
        _ => Ok("queued"),
    }
}

#[cfg(test)]
mod scheduling_tests {
    use super::{automatic_action, can_install_with_request, install_receipt, managed_activity,
        should_resume_request, AutomaticAction, HostRequest};
    use neardesk_update::ActivityGate;
    use serde_json::json;

    #[test]
    fn only_host_replacement_needs_an_idle_desktop_and_no_sessions() {
        use AutomaticAction::*;
        assert_eq!(automatic_action(true, || panic!(), || panic!()).unwrap(), ActivateHot);
        assert_eq!(automatic_action(false, || Ok(true), || panic!()).unwrap(), WaitForSession);
        assert_eq!(automatic_action(false, || Ok(false), || Ok(false)).unwrap(), WaitForIdle);
        assert_eq!(automatic_action(false, || Ok(false), || Ok(true)).unwrap(), Restart);
        assert!(automatic_action(false, || Err("activity unavailable".into()), || Ok(true)).is_err());
        assert!(automatic_action(false, || Ok(false), || Err("no input state".into())).is_err());
    }

    #[test]
    fn a_new_download_can_wake_an_older_host_request_without_overwriting_a_rollback() {
        let apply = HostRequest::Apply { digest: "previous".into() };
        let rollback = HostRequest::Rollback { digest: "selected".into() };
        assert!(can_install_with_request(None, true));
        assert!(can_install_with_request(Some(&apply), true));
        assert!(!can_install_with_request(Some(&apply), false));
        assert!(!can_install_with_request(Some(&rollback), true));
    }

    #[test]
    fn a_queued_retry_waits_for_the_actual_activity_lease_to_be_released() {
        let directory = std::env::temp_dir().join(format!("NearDesk-update-click-{}", uuid::Uuid::new_v4()));
        let gate = ActivityGate::open(&directory).unwrap();
        let session = gate.enter().unwrap();
        for state in ["queued", "waiting-idle"] {
            assert!(!should_resume_request(false, Some(&json!({"state":state})), || managed_activity(&directory)).unwrap());
        }
        drop(session);
        for state in ["queued", "waiting-idle"] {
            assert!(should_resume_request(false, Some(&json!({"state":state})), || managed_activity(&directory)).unwrap());
        }
        assert!(!should_resume_request(false, Some(&json!({"state":"failed"})), || Ok(false)).unwrap());
        assert!(should_resume_request(false, None, || Err(std::io::Error::from_raw_os_error(5).into())).is_err());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn install_click_reports_only_the_receipt_for_the_selected_release() {
        let waiting = json!({"state":"waiting-idle","digest":"selected"});
        let installing = json!({"state":"installing","digest":"selected"});
        let applied = json!({"state":"applied","digest":"selected"});
        let failed = json!({"state":"failed","digest":"selected","error":"service task unavailable"});
        assert_eq!(install_receipt("selected", Some(&waiting)).unwrap(), "waiting-idle");
        assert_eq!(install_receipt("selected", Some(&installing)).unwrap(), "applying");
        assert_eq!(install_receipt("selected", Some(&applied)).unwrap(), "applied");
        assert_eq!(install_receipt("selected", Some(&failed)).unwrap_err().to_string(), "service task unavailable");
        assert_eq!(install_receipt("another", Some(&applied)).unwrap(), "queued");
        assert_eq!(install_receipt("selected", None).unwrap(), "queued");
    }

}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InstallMode {
    Automatic,
    Manual,
    Confirmed,
}

fn apply_downloaded(digest: &str, mode: InstallMode) -> Result<&'static str> {
    let store = open_store()?;
    let staged = store.staged()?.ok_or("no downloaded update is ready")?;
    if staged.digest != digest {
        return Err("downloaded version changed; review the new update before applying".into());
    }
    if store
        .active()?
        .as_ref()
        .is_some_and(|active| active.digest == digest)
    {
        refresh_choices(&store)?;
        return Ok("applied");
    }
    let release = local_release(&store, &staged)?;
    if !HotGeneration::supports(&release) {
        if !host::supports(&release)? {
            return Err("this installation does not yet support host replacement".into());
        }
        if mode == InstallMode::Manual && activity::interactive_session_active()? {
            return Ok("confirm-disconnect");
        }
        let target = Some(release.manifest().version.clone());
        drop(store);
        host::queue(HostRequest::Apply { digest: digest.to_owned() }, mode)?;
        report("queued", target, None);
        return install_receipt(digest, host::action_result()?.as_ref());
    }
    apply_hot(&store, &release)
}

fn apply_hot(store: &Store, release: &VerifiedRelease) -> Result<&'static str> {
    report("applying", Some(release.manifest().version.clone()), None);
    activate_hot(store, release)?;
    refresh_choices(store)?;
    Ok("applied")
}

fn rollback_running(digest: &str) -> Result<()> {
    let store = open_store()?;
    if let Some(installed) = host::installed()? {
        if installed.digest == digest {
            if !installed.can_rollback {
                return Err("no previous host version is eligible for rollback".into());
            }
            store.hold_automatic_updates_through(installed.sequence)?;
            drop(store);
            host::queue(HostRequest::Rollback { digest: digest.to_owned() }, InstallMode::Automatic)?;
            report("waiting-idle", installed.previous_version, None);
            return Ok(());
        }
    }
    let active = store.active()?.ok_or("no running update to roll back")?;
    if active.digest != digest {
        return Err("running version changed; review the rollback target".into());
    }
    // Prepare the exact old generation before changing any pointer. A damaged backup cannot
    // turn an explicit rollback into an accidental fallback to built-in behavior.
    if let Some(previous) = store.previous()? {
        load_generation(&store, &previous)?;
    }
    report("rolling-back", None, None);
    store.rollback_active(active.sequence)?;
    sync_active(&store)?;
    refresh_choices(&store)?;
    report("rolled-back", None, None);
    Ok(())
}

fn local_release(store: &Store, active: &Activation) -> Result<VerifiedRelease> {
    // Expiry limits new network releases, not an installed component's offline lifetime.
    let release = VerifiedRelease::verify(&store.read_manifest(active)?, &platform(), 0)?;
    if release.digest() != active.digest || release.manifest().sequence != active.sequence {
        return Err("active release identity does not match its signed manifest".into());
    }
    Ok(release)
}

fn load_generation(store: &Store, active: &Activation) -> Result<Arc<HotGeneration>> {
    let release = local_release(store, active)?;
    let root = checked_path(store.root(), &format!("releases/{}", active.directory))?;
    Ok(Arc::new(HotGeneration::prepare(
        &root,
        &release,
        HOST_VERSION,
    )?))
}

fn sync_active(store: &Store) -> Result<()> {
    let active = store.active()?;
    let slot = HOT.get_or_init(HotSlot::default);
    if slot.snapshot().as_ref().map(|g| g.sequence) == active.as_ref().map(|a| a.sequence) {
        return Ok(());
    }
    let mut previous = PREVIOUS.lock().unwrap();
    let next = match active {
        Some(active) => match load_generation(store, &active) {
            Ok(generation) => Some(generation),
            Err(error) => {
                store.reject_active(active.sequence)?;
                log::warn!("installed plugin rejected: {error}");
                store
                    .active()?
                    .as_ref()
                    .map(|a| load_generation(store, a))
                    .transpose()?
            }
        },
        None => None,
    };
    *previous = match store
        .previous()?
        .as_ref()
        .map(|a| load_generation(store, a))
        .transpose()
    {
        Ok(previous) => previous,
        Err(error) => {
            log::warn!("previous plugin cannot be retained: {error}");
            None
        }
    };
    let target = next.as_ref().map(|g| g.version.clone());
    slot.replace(next);
    if let Err(error) = record_runtime(store) {
        log::warn!("cannot record running update generation: {error}");
    }
    report("applied", target, None);
    Ok(())
}

fn check_and_download(manual: bool, network: &mut network::Network) -> Result<()> {
    let store = open_store()?;
    // Check after acquiring the download lease so an accepted request keeps its candidate.
    if !store.is_writer() || host::requested()? {
        return Ok(());
    }
    sync_active(&store)?;
    let raw_base = Config::get_option("update-base-url");
    let base = if raw_base.trim().is_empty() {
        UPDATE_BASE
    } else {
        raw_base.trim()
    }
    .trim_end_matches('/');
    if base.is_empty() {
        report(
            "unconfigured",
            None,
            Some("Update source is not configured for this build".into()),
        );
        return Ok(());
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let Some(permit) = PollPermit::acquire(store.root(), base, now, manual)? else {
        return Ok(());
    };
    let result = fetch_and_download(&store, base, manual, network);
    let interval = if result.is_ok() {
        CHECK_INTERVAL
    } else {
        RETRY_INTERVAL
    };
    permit.finish(now + interval.as_secs())?;
    result
}

fn fetch_and_download(
    store: &Store,
    base: &str,
    manual: bool,
    network: &mut network::Network,
) -> Result<()> {
    let epoch = DOWNLOAD_EPOCH.load(Ordering::Acquire);
    if manual {
        report("checking", None, None);
    }
    ensure_enabled(manual)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let release = network.fetch(base, &platform(), now)?;
    release.compatible_with(HOST_VERSION, 1)?;
    let hot = HotGeneration::supports(&release);
    let target = Some(release.manifest().version.clone());
    if store
        .active()?
        .as_ref()
        .is_some_and(|active| active.digest == release.digest())
        || host::installed()?.is_some_and(|installed| installed.digest == release.digest())
    {
        sync_active(&store)?;
        report("applied", target, None);
        refresh_choices(store)?;
        return Ok(());
    }
    if store.is_rejected(release.manifest().sequence)? || (!hot && host::quarantined(&release)?) {
        let reason = if hot { None } else { host::action_error()? };
        report("rolled-back", target, Some(reason.unwrap_or_else(|| "release is quarantined".into())));
        return Ok(());
    }
    // The static feed can keep returning the same verified release throughout
    // a long session. Leave the immutable staging tree alone until activation
    // rechecks it. An explicit check can still repair missing or damaged files.
    if !manual && store.staged()?.is_some_and(|stage| stage.digest == release.digest()) {
        return Ok(());
    }
    let client = network.client()?;
    report("downloading", target.clone(), None);
    let mut last_progress = Instant::now() - Duration::from_secs(1);
    let mut last_bytes = 0u64;
    store.stage_resumable_with_progress(&release, |file, offset| {
        ensure_enabled(manual)?;
        Ok(Box::new(network::ObjectDownload::new(
            client.clone(),
            format!("{base}/objects/{}", file.sha256),
            file.size,
            offset,
            move || DOWNLOAD_EPOCH.load(Ordering::Acquire) == epoch && (manual || enabled()),
            || has_activity().unwrap_or(true),
        )))
    }, |downloaded, total| {
        if downloaded == total
            || downloaded.saturating_sub(last_bytes) >= 256 * 1024
            || last_progress.elapsed() >= Duration::from_millis(250)
        {
            report_download_progress(downloaded, total);
            last_progress = Instant::now();
            last_bytes = downloaded;
        }
    })?;
    record_download(&release);
    notify_staged();
    ensure_enabled(manual)?;
    refresh_choices(store)?;
    report(
        if hot || host::supports(&release)? {
            "ready"
        } else {
            "staged-unsupported"
        },
        target,
        None,
    );
    Ok(())
}

fn record_download(release: &VerifiedRelease) {
    let mut current = status().lock().unwrap();
    current.downloaded_version = Some(release.manifest().version.clone());
    current.downloaded_digest = Some(release.digest().to_owned());
}

fn activate_hot(store: &Store, release: &VerifiedRelease) -> Result<()> {
    if release.manifest().expires_unix <= SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() {
        return Err("release expired before activation".into());
    }
    let root = store.verify_staged(release)?;
    let next = Arc::new(HotGeneration::prepare(&root, release, HOST_VERSION)?);
    store.begin_activation(release)?;
    let slot = HOT.get_or_init(HotSlot::default);
    {
        let mut retained = PREVIOUS.lock().unwrap();
        let previous = slot.replace(Some(next));
        if let Err(error) = store.confirm_activation(release) {
            slot.replace(previous);
            store.recover_activation()?;
            return Err(error);
        }
        *retained = previous;
    }
    if let Err(error) = record_runtime(store) {
        log::warn!("cannot record running update generation: {error}");
    }
    report("applied", Some(release.manifest().version.clone()), None);
    Ok(())
}

fn record_runtime(store: &Store) -> Result<()> {
    let active = HOT.get_or_init(HotSlot::default).snapshot();
    let receipt = serde_json::json!({
        "pid": std::process::id(),
        "process_start": neardesk_agent::process_identity::running(std::process::id()).ok(),
        "host_release": host::running_release()?,
        "reported_unix": SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        "generation_digest": active.as_ref().map(|g| &g.digest),
        "host_version": HOST_VERSION,
        "build_date": crate::BUILD_DATE,
        "sequence": active.as_ref().map(|g| g.sequence),
        "release_version": active.as_ref().map(|g| &g.version),
        "component_version": active.as_ref().map(|g| &g.component_version),
        "activated_unix": SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    });
    let directory = if store.is_writer() {
        store.root().to_owned()
    } else {
        Config::path("updates-runtime")
    };
    std::fs::create_dir_all(&directory)?;
    atomic_write(
        &checked_path(&directory, &format!("runtime-{}.json", std::process::id()))?,
        &serde_json::to_vec(&receipt)?,
    )
}

fn ensure_enabled(manual: bool) -> Result<()> {
    if !manual && !enabled() {
        return Err("automatic updates disabled".into());
    }
    Ok(())
}

fn has_activity() -> Result<bool> {
    if let Some(directory) = activity::managed_directory().map_err(|error| error.to_string())? {
        return managed_activity(&directory);
    }
    if !crate::updater::has_no_active_conns() {
        return Ok(true);
    }
    #[cfg(feature = "flutter")]
    if !crate::flutter::sessions::get_sessions().is_empty() {
        return Ok(true);
    }
    Ok(false)
}

fn managed_activity(directory: &std::path::Path) -> Result<bool> {
    match neardesk_update::ActivityGate::open(directory)?.quiesce() {
        Ok(_) => Ok(false),
        Err(error) if error.downcast_ref::<std::io::Error>()
            .is_some_and(|error| matches!(error.raw_os_error(), Some(32 | 33))) => Ok(true),
        Err(error) => Err(error),
    }
}

pub fn encoder_mask(request: &crate::encoder_composition::EncoderRequest<'_>) -> u8 {
    use scrap::CodecFormat;
    let slot = HOT.get_or_init(HotSlot::default);
    let Some(generation) = slot.snapshot() else {
        return 0;
    };
    let input = EncoderInput {
        codec: match request.negotiated {
            CodecFormat::VP8 => 0,
            CodecFormat::VP9 => 1,
            CodecFormat::AV1 => 2,
            CodecFormat::H264 => 3,
            CodecFormat::H265 => 4,
            _ => 5,
        },
        width: i32::try_from(request.width).unwrap_or(i32::MAX),
        height: i32::try_from(request.height).unwrap_or(i32::MAX),
        flags: i32::from(request.is_gdi)
            | (i32::from(request.portable_service) << 1)
            | (i32::from(request.device.is_some()) << 2),
    };
    match generation.evaluate(input) {
        Ok(mask) => mask,
        Err(error) => {
            let mut retained = PREVIOUS.lock().unwrap();
            let previous = retained.clone();
            if slot.restore_if_current(generation.sequence, previous.clone()) {
                *retained = None;
                interrupt_download();
                if let Some(sender) = CONTROL.lock().unwrap().as_ref() {
                    if let Err(send_error) =
                        sender.send(Message::Rejected(generation.sequence, error.to_string()))
                    {
                        log::error!("cannot report plugin failure: {send_error}");
                    }
                }
            }
            match previous.map(|g| g.evaluate(input)) {
                Some(Ok(mask)) => mask,
                Some(Err(error)) => {
                    log::warn!("previous encoder policy failed; using built-in providers: {error}");
                    0
                }
                None => 0,
            }
        }
    }
}
