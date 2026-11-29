use crate::{
    decode,
    files::{self, Landing, BLOCK_BYTES},
    receive, send, Message, Remote, Stream,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) async fn send_file(
    stream: &mut Stream,
    roots: Option<Vec<PathBuf>>,
    path: String,
    offset: u64,
    prefix: String,
    max_bytes: u64,
) -> Result<(), String> {
    let roots = roots.ok_or("file download is not granted to this controller")?;
    let (file, metadata, mut hash) = tokio::task::spawn_blocking(move || {
        let mut file = files::open_granted(std::path::Path::new(&path), &roots)?;
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        if metadata.len() > max_bytes || offset > metadata.len() {
            return Err("file exceeds the size limit or partial offset".to_owned());
        }
        let hash = files::hash_prefix(&mut file, offset)?;
        if hex::encode(hash.clone().finalize()) != prefix {
            return Err("remote file changed; partial prefix does not match".to_owned());
        }
        Ok((file, metadata, hash))
    })
    .await
    .map_err(|e| e.to_string())??;
    let size = metadata.len();
    send(stream, &Message::Ready { size, offset }).await?;
    let mut file = tokio::fs::File::from_std(file);
    let mut remaining = size - offset;
    while remaining > 0 {
        let take = remaining.min(BLOCK_BYTES as u64) as usize;
        let mut block = vec![1; take + 1];
        file.read_exact(&mut block[1..])
            .await
            .map_err(|e| e.to_string())?;
        hash.update(&block[1..]);
        remaining -= take as u64;
        stream
            .send_bytes(block.into())
            .await
            .map_err(|e| e.to_string())?;
    }
    let current = file.metadata().await.map_err(|e| e.to_string())?;
    if current.len() != size || current.modified().ok() != metadata.modified().ok() {
        return Err(
            "source changed while downloading; collect a closed log or archive and retry".into(),
        );
    }
    send(
        stream,
        &Message::End {
            size,
            sha256: hex::encode(hash.finalize()),
        },
    )
    .await?;
    match tokio::time::timeout(Duration::from_secs(30), crate::receive(stream)).await {
        Ok(Ok(Message::Received)) => Ok(()),
        _ => Err("receiver did not confirm the verified file".into()),
    }
}

impl Remote {
    pub(super) fn download(
        &self,
        path: &str,
        mut landing: Landing,
        max_bytes: u64,
        timeout: Duration,
    ) -> Result<Value, String> {
        let resumed = landing.offset;
        if resumed > max_bytes {
            return Err("partial file exceeds max_bytes".into());
        }
        self.with_session(timeout, |session, left| {
            session.runtime.block_on(async {
                tokio::time::timeout(left, async {
                    send(
                        &mut session.stream,
                        &Message::Get {
                            path: path.into(),
                            offset: resumed,
                            prefix_sha256: hex::encode(landing.hash.clone().finalize()),
                            max_bytes,
                        },
                    )
                    .await?;
                    let size = match crate::receive(&mut session.stream).await? {
                        Message::Ready { size, offset }
                            if offset == resumed && size >= offset && size <= max_bytes =>
                        {
                            size
                        }
                        Message::Error { message } => return Err(message),
                        _ => return Err("unexpected file manifest".into()),
                    };
                    let mut position = resumed;
                    let mut output = tokio::fs::File::from_std(
                        landing.file.try_clone().map_err(|e| e.to_string())?,
                    );
                    loop {
                        let bytes = session
                            .stream
                            .next()
                            .await
                            .ok_or("transfer disconnected; partial retained")?
                            .map_err(|e| e.to_string())?;
                        if bytes.first() == Some(&1) {
                            let data = &bytes[1..];
                            if data.is_empty()
                                || data.len() > BLOCK_BYTES
                                || position + data.len() as u64 > size
                            {
                                return Err("invalid file block size".into());
                            }
                            output.write_all(data).await.map_err(|e| e.to_string())?;
                            landing.hash.update(data);
                            position += data.len() as u64;
                            continue;
                        }
                        match decode(&bytes)? {
                            Message::End {
                                size: final_size,
                                sha256,
                            } if final_size == size && position == size => {
                                output.flush().await.map_err(|e| e.to_string())?;
                                drop(output);
                                // Publish outside the runtime worker: sync_all can take noticeable
                                // time on removable drives. The file is never visible under its final
                                // name until both size and hash match.
                                let destination = landing.destination.clone();
                                let verified_hash = sha256.clone();
                                tokio::task::spawn_blocking(move || landing.finish(&sha256, size))
                                    .await
                                    .map_err(|e| e.to_string())??;
                                let _ = send(&mut session.stream, &Message::Received).await;
                                return Ok(json!({"path":destination, "bytes":size,
                                "sha256":verified_hash, "resumed_bytes":resumed, "verified":true}));
                            }
                            Message::Error { message } => return Err(message),
                            _ => return Err("unexpected end of file transfer".into()),
                        }
                    }
                })
                .await
                .map_err(|_| {
                    "file transfer deadline elapsed; partial retained for retry".to_owned()
                })?
            })
        })
    }
}

/// One file read from a locally published release directory, ready to be pushed.
#[derive(Clone)]
pub(super) struct UploadFile {
    pub(super) relative: String,
    pub(super) path: PathBuf,
    pub(super) size: u64,
    pub(super) sha256: String,
}

/// Limits shared by the sender and the receiver, so a release that cannot arrive fails before
/// any byte crosses the link instead of halfway through.
const MAX_PUSH_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_PUSH_FILES: usize = 4096;
const MAX_PATH_COMPONENTS: usize = 8;

/// Whether the name can be created inside the inbox as one directory or file name.
///
/// A name is a name, never a path: separators, drive letters and alternate data streams would
/// turn a relative receiver path into a write outside the staging directory. Windows device
/// names are refused too, because opening CON or NUL is not opening a file.
pub(super) fn safe_component(name: &str) -> Result<(), String> {
    if name.is_empty() || name == "." || name == ".." || name.len() > 128 {
        return Err(format!("{name:?} is not one safe path component"));
    }
    if name.chars().any(|c| {
        c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return Err(format!("{name:?} is not a safe path component"));
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err(format!("{name:?} is not a safe path component"));
    }
    let reserved = name.to_ascii_uppercase();
    let stem = reserved.split('.').next().unwrap_or_default();
    if matches!(stem, "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
    {
        return Err(format!("{name:?} is a reserved Windows device name"));
    }
    Ok(())
}

/// Validates a release name: exactly one safe path component.
fn release_name(name: &str) -> Result<(), String> {
    if name.eq_ignore_ascii_case("accepted") || name.eq_ignore_ascii_case("rejected") {
        return Err("release name is reserved for an inbox verdict bucket".into());
    }
    safe_component(name)
        .map_err(|_| "release name must be one non-empty safe path component".to_owned())
}

/// Validates a path inside an arrived release. The wire uses a forward slash, which is also the
/// only separator accepted: a backslash would be a separator only on the receiver's platform, and
/// agreeing to disagree about what a path is is how traversal gets through.
fn relative_path(path: &str) -> Result<PathBuf, String> {
    if path.len() > 256 || path.contains('\\') {
        return Err("uploaded path must be a short, forward-slash relative path".into());
    }
    let components: Vec<&str> = path.split('/').collect();
    if components.len() > MAX_PATH_COMPONENTS {
        return Err("uploaded path has too many components".into());
    }
    let mut result = PathBuf::new();
    for component in components {
        safe_component(component)?;
        result.push(component);
    }
    Ok(result)
}

/// Reads a local signed release directory: manifest.json plus objects/<sha256>.
///
/// This is a transport, not a publisher: the files are copied byte for byte and never parsed.
/// Signatures are the receiver's decision, so a directory that cannot be verified there still
/// leaves here if it is structurally a release.
pub(super) fn release_files(directory: &Path) -> Result<(String, Vec<UploadFile>), String> {
    if !directory.is_absolute() {
        return Err("release must be an absolute local directory path".into());
    }
    let directory = directory
        .canonicalize()
        .map_err(|e| format!("release directory: {e}"))?;
    if !directory.is_dir() {
        return Err("release must be a directory".into());
    }
    let release = directory
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("release directory name must be UTF-8")?
        .to_owned();
    release_name(&release)?;
    let mut files = Vec::new();
    collect_upload_file(
        &directory,
        &directory.join("manifest.json"),
        "manifest.json".to_owned(),
        &mut files,
    )?;
    let objects = directory.join("objects");
    match fs::symlink_metadata(&objects) {
        Ok(metadata) if metadata.is_dir() => {
            let mut entries = Vec::new();
            for entry in
                fs::read_dir(&objects).map_err(|e| format!("{}: {e}", objects.display()))?
            {
                let entry = entry.map_err(|e| e.to_string())?;
                let kind = entry.file_type().map_err(|e| e.to_string())?;
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| "object file name must be UTF-8")?;
                if !kind.is_file() {
                    return Err(format!("objects/{name} is not a regular file"));
                }
                safe_component(&name)?;
                entries.push((name, entry.path()));
            }
            entries.sort();
            if files.len() + entries.len() > MAX_PUSH_FILES {
                return Err(format!("release has more than {MAX_PUSH_FILES} files"));
            }
            for (name, path) in entries {
                collect_upload_file(&directory, &path, format!("objects/{name}"), &mut files)?;
            }
        }
        Ok(_) => return Err("objects must be a directory".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("objects: {error}")),
    }
    Ok((release, files))
}

fn collect_upload_file(
    root: &Path,
    path: &Path,
    relative: String,
    files: &mut Vec<UploadFile>,
) -> Result<(), String> {
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !canonical.starts_with(root) {
        return Err(format!("{relative} escapes the release directory"));
    }
    let metadata = fs::metadata(&canonical).map_err(|e| format!("{relative}: {e}"))?;
    if !metadata.is_file() {
        return Err(format!("{relative} is not a regular file"));
    }
    if metadata.len() > MAX_PUSH_BYTES {
        return Err(format!("{relative} exceeds the push size limit"));
    }
    let mut file = fs::File::open(&canonical).map_err(|e| format!("{relative}: {e}"))?;
    let hash =
        files::hash_prefix(&mut file, metadata.len()).map_err(|e| format!("{relative}: {e}"))?;
    files.push(UploadFile {
        relative,
        path: canonical,
        size: metadata.len(),
        sha256: hex::encode(hash.finalize()),
    });
    Ok(())
}

/// Stages one push beside the inbox, never inside it.
///
/// The update worker scans the inbox for finished directories; a staging directory under the
/// inbox would be judged as a push and retired while it was still being written. The rename into
/// the inbox stays on one volume because the staging root is a sibling.
pub(super) struct Upload {
    release: String,
    staging: PathBuf,
    arrived: PathBuf,
    files: usize,
    bytes: u64,
}

impl Upload {
    pub(super) fn start(identity_dir: &Path, release: &str) -> Result<Self, String> {
        release_name(release)?;
        let inbox = identity_dir.join("updates-incoming");
        let arrived = inbox.join(release);
        fs::create_dir_all(&inbox).map_err(|e| format!("cannot create the update inbox: {e}"))?;
        if fs::symlink_metadata(&arrived).is_ok() {
            return Err(format!(
                "release {release:?} already arrived on this peer; a second push must not replace it"
            ));
        }
        let root = identity_dir.join(".neardesk-push-staging");
        fs::create_dir_all(&root)
            .map_err(|e| format!("cannot create the push staging root: {e}"))?;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..16 {
            let tag = NEXT.fetch_add(1, Ordering::Relaxed);
            let staging = root.join(format!("{release}-{}-{tag}", std::process::id()));
            match fs::create_dir(&staging) {
                Ok(()) => {
                    return Ok(Self {
                        release: release.to_owned(),
                        staging,
                        arrived,
                        files: 0,
                        bytes: 0,
                    })
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(format!("cannot create the push staging directory: {error}"))
                }
            }
        }
        Err("cannot create a unique push staging directory".into())
    }

    pub(super) fn release(&self) -> &str {
        &self.release
    }

    pub(super) fn create_file(&mut self, relative: &Path, size: u64) -> Result<tokio::fs::File, String> {
        if size > MAX_PUSH_BYTES {
            return Err(format!(
                "{} exceeds the push size limit",
                relative.display()
            ));
        }
        if self.files >= MAX_PUSH_FILES {
            return Err(format!("a push may carry at most {MAX_PUSH_FILES} files"));
        }
        if self.bytes.saturating_add(size) > MAX_PUSH_BYTES {
            return Err("the release exceeds the push size limit".into());
        }
        let target = self.staging.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "cannot create {} in the staging directory: {e}",
                    relative.display()
                )
            })?;
        }
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| format!("{}: {e}", relative.display()))?;
        self.files += 1;
        self.bytes += size;
        Ok(tokio::fs::File::from_std(file))
    }

    /// Atomically publishes the finished release under its arrival name.
    pub(super) fn finish(self) -> Result<(), String> {
        if fs::symlink_metadata(&self.arrived).is_ok() {
            return Err("release arrived while this push was running; not replacing it".into());
        }
        fs::rename(&self.staging, &self.arrived)
            .map_err(|e| format!("cannot publish the arrived release: {e}"))
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        // A published release was renamed away, so this only removes an incomplete push. It is
        // discarded rather than merged: a later push starts from an empty staging directory.
        let _ = fs::remove_dir_all(&self.staging);
    }
}

/// Receives one Put: the sender has announced size and SHA-256 and waits for a Ready.
///
/// Files are written into the staging directory and verified before the sender is told they
/// arrived. The release becomes visible only in finish, after every file.
pub(super) async fn receive_file(
    stream: &mut Stream,
    identity_dir: &Path,
    upload: &mut Option<Upload>,
    release: String,
    path: String,
    size: u64,
    sha256: String,
) -> Result<(), String> {
    let relative = relative_path(&path)?;
    if size > MAX_PUSH_BYTES {
        return Err(format!("{path} exceeds the push size limit"));
    }
    if sha256.len() != 64
        || !sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(format!(
            "{path}: sha256 must be 64 lowercase hexadecimal characters"
        ));
    }
    match upload {
        Some(active) if active.release() != release => {
            return Err("one push session may only carry one release".into())
        }
        Some(_) => {}
        None => *upload = Some(Upload::start(identity_dir, &release)?),
    }
    let active = upload.as_mut().ok_or("the push staging state was lost")?;
    let mut file = active.create_file(&relative, size)?;
    send(stream, &Message::Ready { size, offset: 0 }).await?;

    let mut remaining = size;
    let mut hash = Sha256::new();
    let mut write_error: Option<String> = None;
    while remaining > 0 {
        let frame = stream
            .next()
            .await
            .ok_or_else(|| format!("{path}: peer closed the stream mid-upload"))?
            .map_err(|e| e.to_string())?;
        if frame.first() != Some(&1) {
            return Err(format!("{path}: expected file data, got a control frame"));
        }
        let data = &frame[1..];
        if data.is_empty() || data.len() > BLOCK_BYTES || data.len() as u64 > remaining {
            return Err(format!("{path}: invalid upload block size"));
        }
        hash.update(data);
        // Keep consuming after a local write failure: the sender is still streaming, and
        // answering its End is what lets it read the refusal instead of a broken stream.
        if write_error.is_none() {
            if let Err(error) = file.write_all(data).await {
                write_error = Some(error.to_string());
            }
        }
        remaining -= data.len() as u64;
    }
    match crate::receive(stream).await? {
        Message::End {
            size: end_size,
            sha256: end_sha,
        } if end_size == size => {
            if end_sha != sha256 || hex::encode(hash.finalize()) != end_sha {
                return Err(format!(
                    "{path}: SHA-256 mismatch; the release was not published"
                ));
            }
        }
        Message::Error { message } => return Err(message),
        _ => return Err(format!("{path}: unexpected end of the pushed file")),
    }
    if let Some(error) = write_error {
        return Err(format!("{path}: cannot store the pushed file: {error}"));
    }
    file.flush().await.map_err(|e| e.to_string())?;
    file.sync_all().await.map_err(|e| e.to_string())?;
    drop(file);
    send(stream, &Message::Received).await?;
    Ok(())
}

impl Remote {
    /// Pushes one release's files to the peer and waits for its arrival confirmation.
    pub(super) fn upload(
        &self,
        release: &str,
        files: &[UploadFile],
        timeout: Duration,
    ) -> Result<Value, String> {
        let mut pushed = 0u64;
        self.with_session(timeout, |session, left| {
            session.runtime.block_on(async {
                tokio::time::timeout(left, async {
                    for file in files {
                        send(
                            &mut session.stream,
                            &Message::Put {
                                release: release.to_owned(),
                                path: file.relative.clone(),
                                size: file.size,
                                sha256: file.sha256.clone(),
                            },
                        )
                        .await?;
                        match receive(&mut session.stream).await? {
                            Message::Ready { size, offset } if size == file.size && offset == 0 => {
                            }
                            Message::Error { message } => return Err(message),
                            _ => {
                                return Err(format!(
                                    "{}: the peer did not accept the upload",
                                    file.relative
                                ))
                            }
                        }
                        let mut source = tokio::fs::File::open(&file.path)
                            .await
                            .map_err(|e| format!("{}: {e}", file.relative))?;
                        let mut remaining = file.size;
                        let mut hash = Sha256::new();
                        while remaining > 0 {
                            let take = remaining.min(BLOCK_BYTES as u64) as usize;
                            let mut block = vec![1; take + 1];
                            source
                                .read_exact(&mut block[1..])
                                .await
                                .map_err(|e| format!("{}: {e}", file.relative))?;
                            hash.update(&block[1..]);
                            remaining -= take as u64;
                            session
                                .stream
                                .send_bytes(block.into())
                                .await
                                .map_err(|e| e.to_string())?;
                        }
                        if hex::encode(hash.finalize()) != file.sha256 {
                            return Err(format!(
                                "{} changed while being pushed; nothing was published",
                                file.relative
                            ));
                        }
                        send(
                            &mut session.stream,
                            &Message::End {
                                size: file.size,
                                sha256: file.sha256.clone(),
                            },
                        )
                        .await?;
                        match receive(&mut session.stream).await? {
                            Message::Received => {}
                            Message::Error { message } => return Err(message),
                            _ => {
                                return Err(format!(
                                    "{}: the peer did not verify the file",
                                    file.relative
                                ))
                            }
                        }
                        pushed += file.size;
                    }
                    send(
                        &mut session.stream,
                        &Message::PutDone {
                            release: release.to_owned(),
                        },
                    )
                    .await?;
                    match receive(&mut session.stream).await? {
                        Message::Received => Ok(()),
                        Message::Error { message } => Err(message),
                        _ => Err("the peer did not confirm the release arrival".to_owned()),
                    }
                })
                .await
                .map_err(|_| {
                    "push deadline elapsed; the peer discards an incomplete push".to_owned()
                })?
            })
        })?;
        Ok(json!({"release": release, "files": files.len(), "bytes": pushed, "arrived": true}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_names_must_be_one_safe_component() {
        for name in ["release-1.5.33", "2026.11.21", "release_x", "a b"] {
            assert!(release_name(name).is_ok(), "{name}");
        }
        for name in [
            "", ".", "..", "a/b", "a\\b", "C:evil", "a.", "a ", "NUL", "con.txt", "accepted", "Rejected",
        ] {
            assert!(release_name(name).is_err(), "{name:?} must be refused");
        }
    }

    #[test]
    fn uploaded_paths_cannot_escape_the_release_directory() {
        for path in [
            "../escape",
            "/absolute",
            "objects/../../escape",
            "C:/windows/evil",
            "objects\\escape",
            "objects/",
            "",
            "objects//x",
            "objects/CON",
            "objects/x.",
        ] {
            assert!(relative_path(path).is_err(), "{path:?} must be refused");
        }
        assert_eq!(
            relative_path("objects/deadbeef").unwrap(),
            PathBuf::from("objects").join("deadbeef")
        );
        assert_eq!(
            relative_path("manifest.json").unwrap(),
            PathBuf::from("manifest.json")
        );
    }

    #[test]
    fn an_existing_arrival_is_refused_and_leaves_no_staging_behind() {
        let root = std::env::temp_dir().join(format!(
            "neardesk-push-unit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let inbox = root.join("updates-incoming");
        std::fs::create_dir_all(inbox.join("signed-1")).unwrap();
        let error = Upload::start(&root, "signed-1").map(|_| ()).unwrap_err();
        assert!(error.contains("already arrived"), "{error}");
        let staging_root = root.join(".neardesk-push-staging");
        assert!(
            !staging_root.exists(),
            "a refused push must not leave a staging directory"
        );

        // A second release may be staged, and discarding it removes the staging directory.
        let active = Upload::start(&root, "signed-2").unwrap();
        let staging = active.staging.clone();
        assert!(staging.is_dir());
        drop(active);
        assert!(!staging.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
