use super::{bootstrap, windows};
use neardesk_update::{checked_path, HostInstallation, HostPhase, Lease, ManagedHost, Result, Store};
use std::path::Path;

// Reuse the existing privileged recovery task. Holding its request lease prevents
// starting a partial installation while another updater replaces files.
pub(super) fn maintain(root: &Path, host: &HostInstallation, config: &ManagedHost) -> Result<()> {
    if config.service != "NearDesk" {
        return Ok(());
    }
    let _owner = Lease::acquire(&checked_path(host.activity_directory(), "request.lock")?)?;
    if !matches!(host.phase()?, Some(HostPhase::Committed | HostPhase::RolledBack))
        || checked_path(host.activity_directory(), "request.json")?.exists()
        || checked_path(host.activity_directory(), "bootstrap-pending")?.exists()
    {
        return Ok(());
    }
    if let Err(error) = prune_update_state(host) {
        eprintln!("update retention: {error}");
    }
    let running = windows::Service::open(root, config).and_then(|service| service.running());
    if !matches!(running, Ok(true)) {
        let release = host.installed_release()?.ok_or("no signed installed baseline")?;
        bootstrap::verify_installed(root, &release)?;
    }
    let service = windows::Service::open_automatic(root, config)?;
    service.start()?;
    if let Err(error) = super::installation::maintain(root, host, config) {
        eprintln!("installation maintenance deferred: {error}");
    }
    Ok(())
}

/// Maintenance already owns the request lease, so no preparation can gain a new transaction
/// while superseded material is removed. A busy download store means the service is working:
/// the next maintenance run retries instead of failing the recovery task.
fn prune_update_state(host: &HostInstallation) -> Result<()> {
    host.prune_superseded_transactions()?;
    let downloads = checked_path(host.activity_directory(), "downloads")?;
    let store = match Store::open(&downloads) {
        Ok(store) => store,
        Err(error) if super::install_update::share_conflict(&error) => return Ok(()),
        Err(error) => return Err(error),
    };
    store.prune(&host.pinned_releases()?)
}
