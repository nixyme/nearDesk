//! Desktop windows, background sync and the Agent may write the same peer profile
//! from different processes. Metadata writes retain the on-disk password choice.
use super::{
    decrypt_vec_or_original, encrypt_vec_or_original, store_path, PeerConfig, ENCRYPT_MAX_LEN,
    PASSWORD_ENC_VERSION,
};
use crate::ResultType;
use std::{fs, io, path::Path};

const REMEMBER: &str = "remember-password";
pub(super) const REVISION: &str = "password-choice-revision";

fn lock(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(windows)]
    {
        use std::{
            os::windows::fs::OpenOptionsExt,
            time::{Duration, Instant},
        };
        options.share_mode(0);
        let start = Instant::now();
        loop {
            match options.open(path) {
                Err(e)
                    if e.raw_os_error() == Some(32) && start.elapsed() < Duration::from_secs(2) =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                result => return result,
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd};
        let file = options.mode(0o600).open(path)?;
        loop {
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                return Ok(file);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
    #[cfg(not(any(windows, unix)))]
    options.open(path)
}

fn encode(value: &[u8]) -> ResultType<Vec<u8>> {
    if value.is_empty() {
        return Ok(Vec::new());
    }
    let encoded = encrypt_vec_or_original(value, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
    if encoded.is_empty() || encoded == value {
        anyhow::bail!("could not encrypt saved peer password");
    }
    Ok(encoded)
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Change {
    Metadata,
    Preference,
    Credential,
    Confirmed,
}

pub(super) fn store(path: &Path, mut config: PeerConfig, change: Change) -> ResultType<bool> {
    fs::create_dir_all(
        path.parent()
            .ok_or_else(|| anyhow::anyhow!("missing peer directory"))?,
    )?;
    let _lock = lock(&path.with_extension("password.lock"))?;
    let current = match fs::read_to_string(path) {
        Ok(stored) => toml::from_str::<PeerConfig>(&stored)
            .map_err(|_| anyhow::anyhow!("existing peer configuration could not be decoded"))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => PeerConfig::default(),
        Err(e) => return Err(e.into()),
    };
    let accepted = change != Change::Confirmed
        || current.options.get(REVISION) == config.options.get(REVISION);
    let change = if accepted { change } else { Change::Metadata };
    if matches!(change, Change::Credential | Change::Confirmed) {
        config.password = encode(&config.password)?;
    } else {
        // Migrate legacy plaintext once. Ordinary metadata keeps the original ciphertext.
        let (old, _, migrate) = decrypt_vec_or_original(&current.password, PASSWORD_ENC_VERSION);
        config.password = if migrate {
            encode(&old)?
        } else {
            current.password
        };
    }
    if change == Change::Metadata {
        for name in [REMEMBER, REVISION] {
            match current.options.get(name) {
                Some(value) => {
                    config.options.insert(name.into(), value.clone());
                }
                None => {
                    config.options.remove(name);
                }
            }
        }
    } else {
        config
            .options
            .insert(REVISION.into(), uuid::Uuid::new_v4().to_string());
    }
    store_path(path.to_owned(), config)?;
    Ok(accepted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_metadata_cannot_replace_a_new_password_or_undo_forget() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("contact.toml");
        let mut stale = PeerConfig::default();
        stale.password = vec![1; 32];
        stale.options.insert(REMEMBER.into(), "Y".into());
        store(&path, stale.clone(), Change::Credential).unwrap();
        let mut manual = stale.clone();
        manual.password = vec![2; 32];
        store(&path, manual.clone(), Change::Credential).unwrap();
        let read = || toml::from_str::<PeerConfig>(&fs::read_to_string(&path).unwrap()).unwrap();
        let ciphertext = read().password;
        assert_ne!(ciphertext, manual.password);
        store(&path, stale.clone(), Change::Metadata).unwrap();
        assert_eq!(read().password, ciphertext);
        assert_eq!(read().options[REMEMBER], "Y");
        // The user made a newer choice while this login was waiting for its reply.
        assert!(!store(&path, stale.clone(), Change::Confirmed).unwrap());
        assert_eq!(read().password, ciphertext);
        manual.password.clear();
        manual.options.insert(REMEMBER.into(), "N".into());
        store(&path, manual, Change::Credential).unwrap();
        store(&path, stale.clone(), Change::Metadata).unwrap();
        assert!(read().password.is_empty());
        assert_eq!(read().options[REMEMBER], "N");
        // Turning remembering back on changes only the choice. A stale window
        // may still have the forgotten credential in memory.
        store(&path, stale, Change::Preference).unwrap();
        assert!(read().password.is_empty());
        assert_eq!(read().options[REMEMBER], "Y");
    }
}
