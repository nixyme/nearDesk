//! The displayed connection password survives restarts and changes only on refresh.
use sodiumoxide::base64;
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u8,
    encrypted: String,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Invalid saved connection password",
    )
}

pub(super) fn load_or_create(path: &Path, generate: impl FnOnce() -> String) -> io::Result<String> {
    match load(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        result => return result,
    }
    let password = generate();
    match encrypted_file(path, &password)?.persist_noclobber(path) {
        Ok(_) => Ok(password),
        // Another server can initialize the same profile during startup.
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => load(path),
        Err(error) => Err(error.error),
    }
}

fn load(path: &Path) -> io::Result<String> {
    let file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err(invalid());
    }
    let stored: Stored = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if stored.version != 1 {
        return Err(invalid());
    }
    let bytes =
        base64::decode(&stored.encrypted, base64::Variant::Original).map_err(|_| invalid())?;
    let plain = super::symmetric_crypt(&bytes, false).map_err(|_| invalid())?;
    let password = String::from_utf8(plain).map_err(|_| invalid())?;
    if password.is_empty() || password.len() > 128 {
        return Err(invalid());
    }
    Ok(password)
}

pub(super) fn refresh(path: &Path, mut generate: impl FnMut() -> String) -> io::Result<()> {
    let current = match load(path) {
        Ok(password) => Some(password),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidData
            ) =>
        {
            None
        }
        Err(error) => return Err(error),
    };
    let mut next = generate();
    while current.as_ref() == Some(&next) {
        next = generate();
    }
    encrypted_file(path, &next)?.persist(path)?;
    Ok(())
}

fn encrypted_file(path: &Path, password: &str) -> io::Result<NamedTempFile> {
    let parent = path.parent().ok_or_else(invalid)?;
    fs::create_dir_all(parent)?;
    let encrypted = super::symmetric_crypt(password.as_bytes(), true).map_err(|_| invalid())?;
    let stored = Stored {
        version: 1,
        encrypted: base64::encode(&encrypted, base64::Variant::Original),
    };
    let mut file = NamedTempFile::new_in(parent)?;
    file.write_all(&serde_json::to_vec(&stored).map_err(|_| invalid())?)?;
    file.as_file().sync_all()?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restarts_reuse_encrypted_password_and_refresh_replaces_it() {
        let root = std::env::temp_dir().join(format!("neardesk-password-{}", uuid::Uuid::new_v4()));
        let path = root.join("password.json");
        assert_eq!(
            load_or_create(&path, || "test-first".into()).unwrap(),
            "test-first"
        );
        assert!(!fs::read_to_string(&path).unwrap().contains("test-first"));
        assert_eq!(
            load_or_create(&path, || panic!("must reuse saved password")).unwrap(),
            "test-first"
        );
        let mut candidates = ["test-first", "test-refreshed"].iter().copied();
        refresh(&path, || candidates.next().unwrap().to_owned()).unwrap();
        assert_eq!(
            load_or_create(&path, || panic!("must reuse refreshed password")).unwrap(),
            "test-refreshed"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_first_starts_return_the_same_password() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("password.json");
        let barrier = std::sync::Barrier::new(2);
        let start = |candidate: &str| {
            load_or_create(&path, || {
                barrier.wait();
                candidate.to_owned()
            })
            .unwrap()
        };
        std::thread::scope(|scope| {
            let first = scope.spawn(|| start("test-first"));
            let second = start("test-second");
            assert_eq!(first.join().unwrap(), second);
            assert_eq!(load(&path).unwrap(), second);
        });
    }

    #[test]
    fn corrupt_storage_does_not_silently_rotate() {
        let root = std::env::temp_dir().join(format!("neardesk-password-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("password.json");
        fs::write(&path, "broken").unwrap();
        assert!(load_or_create(&path, || panic!("must not rotate")).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "broken");
        refresh(&path, || "test-recovered".into()).unwrap();
        assert_eq!(load(&path).unwrap(), "test-recovered");
        fs::remove_dir_all(root).unwrap();
    }
}
