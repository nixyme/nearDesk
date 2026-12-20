use super::*;
use crate::{host_download, store::read_bounded, HostRequest, ManagedHost, Store};
use serde_json::{json, Value};

impl HostInstallation {
    fn request_record<T: serde::de::DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let path = checked_path(&self.state, name)?;
        if !path.try_exists()? { return Ok(None); }
        Ok(Some(serde_json::from_slice(&read_bounded(&path, 8192)?)?))
    }

    fn settled(&self) -> Result<bool> {
        Ok(matches!(self.phase()?, Some(HostPhase::Committed | HostPhase::RolledBack)))
    }

    // Called under the shared activity guard. Keep the request queued so the
    // worker can take exclusive ownership as soon as all sessions finish. Use
    // the request time because each retry rewrites the waiting receipt.
    pub(super) fn waiting_for_idle_too_long(&self, request: &Path) -> Result<bool> {
        const DRAIN_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);
        let age = fs::metadata(request)?.modified()?.elapsed().unwrap_or_default();
        if age < DRAIN_LIMIT || !self.settled()? {
            return Ok(false);
        }
        let Some(HostRequest::Apply { digest }) = self.request_record("request.json")? else {
            return Ok(false);
        };
        Ok(self.request_record::<Value>("result.json")?.is_some_and(|receipt| {
            receipt["state"] == "waiting-idle" && receipt["digest"] == digest
        }))
    }

    pub fn try_request_lease(&self) -> Result<Option<Lease>> {
        match Lease::acquire(&checked_path(&self.state, "request.lock")?) {
            Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                e.kind() == std::io::ErrorKind::WouldBlock ||
                    cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33))
            }) => Ok(None),
            result => result.map(Some),
        }
    }

    fn finish_request(&self, receipt: &Value) -> Result<()> {
        atomic_write(&checked_path(&self.state, "result.json")?, &serde_json::to_vec(receipt)?)?;
        fs::remove_file(checked_path(&self.state, "request.json")?)?;
        Ok(())
    }

    /// Move only an unstarted apply to a newer signed download. Keep request.lock
    /// and the download writer until the exact verified identity is on disk.
    pub fn retarget_waiting_apply(&self, owner: &Lease, expected: Option<&str>, now: u64) -> Result<Option<HostRequest>> {
        if !owner.holds(&checked_path(&self.state, "request.lock")?) {
            return Err("installation request lease required".into());
        }
        let Some(HostRequest::Apply { digest }) = self.request_record("request.json")? else { return Ok(None) };
        if !self.settled()? { return Ok(None); }
        let Some(mut receipt) = self.request_record::<Value>("result.json")? else { return Ok(None) };
        if receipt["digest"] != digest || !matches!(receipt["state"].as_str(), Some("queued" | "waiting-idle")) {
            return Ok(None);
        }
        let store = Store::open(&checked_path(&self.state, "downloads")?)?;
        let Some(staged) = store.staged()? else { return Ok(None) };
        if staged.digest == digest || expected.is_some_and(|d| d != staged.digest) { return Ok(None); }
        let installed = self.installed_release()?.ok_or("host update has no installed baseline")?;
        let target = host_download::select_downloaded_host(&store, &digest, &self.public_key, now,
            true, &installed.manifest().components[0].version)?;
        if target.digest() != staged.digest || self.quarantines_candidate(&target)?
            || !host_download::strictly_newer(&installed, &target)? { return Ok(None); }
        let config = ManagedHost::read(&self.state)?;
        let files = &target.manifest().components[0].files;
        if !files.iter().any(|file| file.path == config.executable)
            || !files.iter().any(|file| file.path == config.library) {
            return Err("host release does not contain the managed executable and library".into());
        }
        Self::validate_payload(&target)?;
        store.verify_staged(&target)?;
        let request = HostRequest::Apply { digest: staged.digest };
        atomic_write(&checked_path(&self.state, "request.json")?, &serde_json::to_vec(&request)?)?;
        receipt["digest"] = json!(request.digest());
        receipt["manual"] = json!(false);
        atomic_write(&checked_path(&self.state, "result.json")?, &serde_json::to_vec(&receipt)?)?;
        Ok(Some(request))
    }

    pub fn launch_request(&self, owner: Lease, request: &HostRequest, start: impl FnOnce() -> Result<()>) -> Result<()> {
        self.launch(owner, request, false, |_| start())
    }

    /// Manual installs pin the reviewed release for this launch only. The attempt
    /// id correlates a live service response, it never authorizes a disconnect.
    pub fn launch_manual_apply(&self, owner: Lease, request: &HostRequest, start: impl FnOnce(&str) -> Result<()>) -> Result<()> {
        if !matches!(request, HostRequest::Apply { .. }) { return Err("expected a host update".into()); }
        self.launch(owner, request, true, start)
    }

    fn launch(&self, owner: Lease, request: &HostRequest, manual: bool, start: impl FnOnce(&str) -> Result<()>) -> Result<()> {
        use ring::rand::{SecureRandom, SystemRandom};
        if !owner.holds(&checked_path(&self.state, "request.lock")?) ||
            self.request_record::<HostRequest>("request.json")?.as_ref() != Some(request) {
            return Err("the selected installation request changed".into());
        }
        if !self.settled()? {
            if manual { return Err("installation worker is recovering the previous update".into()); }
            drop(owner);
            return start("");
        }
        // A launch (including Install now) requests a new drain window. The
        // periodic recovery task only updates the receipt and never extends it.
        if matches!(request, HostRequest::Apply { .. })
            && self.request_record::<Value>("result.json")?.is_some_and(|r| {
                r["state"] == "waiting-idle" && r["digest"] == request.digest()
            })
        {
            atomic_write(&checked_path(&self.state, "request.json")?, &serde_json::to_vec(request)?)?;
        }
        let mut attempt = [0; 16];
        SystemRandom::new().fill(&mut attempt).map_err(|_| "could not identify installation attempt")?;
        let attempt = crate::manifest::encode_hex(&attempt);
        let queued = json!({"state":"queued", "error":null, "digest":request.digest(),
            "attempt":attempt, "manual":manual});
        atomic_write(&checked_path(&self.state, "result.json")?, &serde_json::to_vec(&queued)?)?;
        drop(owner);
        let Err(error) = start(&attempt) else { return Ok(()) };
        if let Some(_owner) = self.try_request_lease()? {
            if self.settled()? && self.request_record::<HostRequest>("request.json")?.as_ref() == Some(request)
                && self.request_record::<Value>("result.json")?.as_ref() == Some(&queued) {
                self.finish_request(&json!({"state":"failed","error":error.to_string(),"digest":request.digest()}))?;
            }
        }
        Err(error)
    }

    /// The recovery host holds request.lock from before writing "installing" through its final receipt.
    pub fn recover_abandoned_request(&self) -> Result<bool> {
        let Some(_owner) = self.try_request_lease()? else { return Ok(false) };
        let Some(request) = self.request_record::<HostRequest>("request.json")? else { return Ok(false) };
        if !self.settled()? { return Ok(false); }
        let Some(mut receipt) = self.request_record::<Value>("result.json")? else { return Ok(false) };
        if receipt["digest"] != request.digest() { return Ok(false); }
        match receipt["state"].as_str() {
            Some("failed" | "cancelled") => (),
            Some("installing") => {
                receipt["state"] = json!("failed");
                receipt["error"] = json!("Installation worker exited before confirming the update");
            }
            _ => return Ok(false),
        }
        self.finish_request(&receipt)?;
        Ok(true)
    }

    pub fn cancel_waiting_request(&self, digest: &str) -> Result<()> {
        let _owner = self.try_request_lease()?.ok_or("installation worker is active")?;
        let request = self.request_record::<HostRequest>("request.json")?;
        let receipt = self.request_record::<Value>("result.json")?.unwrap_or(Value::Null);
        if !matches!(request, Some(HostRequest::Apply { digest: ref queued }) if queued == digest)
            || receipt["digest"] != digest || !matches!(receipt["state"].as_str(), Some("queued" | "waiting-idle"))
            || !self.settled()? {
            return Err("this update is no longer waiting for installation".into());
        }
        self.finish_request(&json!({"state":"cancelled","error":null,"digest":digest}))
    }
}
