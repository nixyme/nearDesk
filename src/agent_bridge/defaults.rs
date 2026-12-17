use std::{fs, io::{self, Write}, path::Path};

/// The user's grants may be edited while a second window is starting.
pub(super) fn create_missing(path: &Path, bytes: &[u8]) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => return Ok(()),
        Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected a configuration file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    let parent = path.parent().filter(|p| p.is_absolute()).ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists &&
            fs::symlink_metadata(path)?.file_type().is_file() => Ok(()),
        Err(e) => Err(e.error),
    }
}

pub(super) fn initialize(host: &Path, policy_dir: &Path) -> io::Result<()> {
    // New contacts must be paired before a host policy can be used.
    create_missing(&policy_dir.join("fleet-policy.json"), b"{\n  \"sys\": {}\n}\n")?;
    let config = serde_json::json!({"transport": "native",
        "listen_port": neardesk_agent::native::DEFAULT_PORT, "contact_system_info":true, "controllers": {}});
    create_missing(host, &serde_json::to_vec_pretty(&config)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_run_is_atomic_and_preserves_user_grants() {
        let dir = tempfile::tempdir().unwrap();
        let host = dir.path().join("config/agent-host.json");
        let policy = dir.path().join("fleet-policy.json");
        std::thread::scope(|s| {
            for _ in 0..4 { s.spawn(|| initialize(&host, dir.path()).unwrap()); }
        });
        let value = neardesk_agent::native::check_host(&host).unwrap();
        assert_eq!(value["controllers"], 0);
        assert_eq!(value["contact_system_info"], true);
        assert_eq!(value["network_started"], false);
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&fs::read(&policy).unwrap()).unwrap(),
                   serde_json::json!({"sys": {}}));
        fs::write(&policy, b"{}").unwrap();
        fs::write(&host, b"custom").unwrap();
        initialize(&host, dir.path()).unwrap();
        assert_eq!(fs::read(&host).unwrap(), b"custom");
        assert_eq!(fs::read(&policy).unwrap(), b"{}");
    }
}
