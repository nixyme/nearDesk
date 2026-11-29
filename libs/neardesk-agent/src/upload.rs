//! Binary artifact delivery to an explicitly writable directory on the paired machine.
use crate::{
    decode,
    files::{self, Landing, BLOCK_BYTES},
    receive, send, Message, Remote, Stream,
};
use serde_json::{json, Value};
use sha2::Digest;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// Older peers accept the same Error frame. Only a receiver that knows publication failed emits this marker.
const NOT_PUBLISHED: &str = "upload_not_published: ";

fn unpublished(error: impl std::fmt::Display) -> String {
    format!("{NOT_PUBLISHED}{error}")
}

const MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;

pub(super) async fn accept(
    stream: &mut Stream,
    roots: Vec<PathBuf>,
    controller: [u8; 32],
    destination: String,
    size: u64,
    sha256: String,
) -> Result<(), String> {
    if size > MAX_BYTES
        || sha256.len() != 64
        || !sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("invalid upload size or SHA-256".into());
    }
    let expected = sha256.clone();
    let mut landing = tokio::task::spawn_blocking(move || {
        let destination = Path::new(&destination);
        crate::transfer::safe_component(
            destination
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or("invalid artifact filename")?,
        )?;
        let parent = destination
            .parent()
            .ok_or("destination has no parent")?
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let root = roots
            .iter()
            .find(|root| parent.starts_with(root))
            .ok_or("file upload is outside this controller's upload_roots")?;
        let source = format!("upload:{}:{size}:{expected}", hex::encode(controller));
        Landing::open(root, destination, &source)
    })
    .await
    .map_err(|e| e.to_string())??;
    let resumed = landing.offset;
    if resumed > size {
        return Err("partial is larger than the artifact; choose a new destination".into());
    }
    send(
        stream,
        &Message::UploadReady {
            offset: resumed,
            prefix_sha256: hex::encode(landing.hash.clone().finalize()),
        },
    )
    .await?;
    let mut position = resumed;
    let mut output =
        tokio::fs::File::from_std(landing.file.try_clone().map_err(|e| e.to_string())?);
    let mut write_error = None;
    loop {
        let bytes = stream
            .next()
            .await
            .ok_or("upload disconnected; partial retained")?
            .map_err(|e| e.to_string())?;
        if bytes.first() == Some(&1) {
            let data = &bytes[1..];
            if data.is_empty() || data.len() > BLOCK_BYTES || position + data.len() as u64 > size {
                return Err("invalid artifact block size".into());
            }
            if write_error.is_none() {
                if let Err(error) = output.write_all(data).await {
                    write_error = Some(error.to_string());
                } else {
                    landing.hash.update(data);
                }
            }
            position += data.len() as u64;
            continue;
        }
        match decode(&bytes)? {
            Message::End {
                size: final_size,
                sha256: final_hash,
            } if final_size == size && final_hash == sha256 && position == size => {
                if let Some(error) = write_error {
                    return Err(unpublished(error));
                }
                output.flush().await.map_err(unpublished)?;
                drop(output);
                let destination = landing.destination.to_string_lossy().into_owned();
                let hash = sha256.clone();
                tokio::task::spawn_blocking(move || landing.finish(&hash, size))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(unpublished)?;
                return send(
                    stream,
                    &Message::Uploaded {
                        path: destination,
                        size,
                        sha256,
                        resumed_bytes: resumed,
                    },
                )
                .await;
            }
            Message::Error { message } => return Err(message),
            _ => return Err("artifact stream ended without matching size and SHA-256".into()),
        }
    }
}

#[derive(Debug)]
pub(super) enum UploadFailure {
    Failed(String),
    Unconfirmed(String),
}

impl From<String> for UploadFailure {
    fn from(message: String) -> Self { Self::Failed(message) }
}

impl From<&str> for UploadFailure {
    fn from(message: &str) -> Self { Self::Failed(message.to_owned()) }
}

impl Remote {
    pub(super) fn upload_file(
        &self,
        source: &Path,
        destination: &str,
        timeout: Duration,
    ) -> Result<Value, UploadFailure> {
        if !source.is_absolute() {
            return Err("source must be an absolute file path".into());
        }
        let canonical = source.canonicalize().map_err(|e| e.to_string())?;
        let root = canonical.parent().ok_or("source has no parent")?.to_owned();
        let mut input = files::open_granted(&canonical, &[root])?;
        let size = input.metadata().map_err(|e| e.to_string())?.len();
        if size > MAX_BYTES {
            return Err("artifact exceeds 4 GiB".into());
        }
        let sha256 = hex::encode(files::hash_prefix(&mut input, size)?.finalize());
        // The receiver publishes only after End. A lost reply before that point can leave a partial file.
        let mut publication_possible = false;
        self.with_session(timeout, |session, left| session.runtime.block_on(async {
            tokio::time::timeout(left, async {
                send(&mut session.stream, &Message::Upload {
                    destination: destination.into(), size, sha256: sha256.clone(),
                }).await?;
                let (offset, prefix) = match receive(&mut session.stream).await? {
                    Message::UploadReady {offset, prefix_sha256} if offset <= size => (offset, prefix_sha256),
                    Message::Error {message} => return Err(message),
                    _ => return Err("peer did not accept the artifact".into()),
                };
                let (input, mut hash) = tokio::task::spawn_blocking(move || {
                    let hash = files::hash_prefix(&mut input, offset)?;
                    if hex::encode(hash.clone().finalize()) != prefix {
                        return Err("remote partial prefix differs; choose a new destination".to_owned());
                    }
                    Ok((input, hash))
                }).await.map_err(|e| e.to_string())??;
                let mut input = tokio::fs::File::from_std(input);
                let mut position = offset;
                while position < size {
                    let take = (size - position).min(BLOCK_BYTES as u64) as usize;
                    let mut block = vec![1; take + 1];
                    input.read_exact(&mut block[1..]).await.map_err(|e| e.to_string())?;
                    hash.update(&block[1..]);
                    position += take as u64;
                    session.stream.send_bytes(block.into()).await.map_err(|e| e.to_string())?;
                }
                if hex::encode(hash.finalize()) != sha256
                    || input.metadata().await.map_err(|e| e.to_string())?.len() != size
                {
                    let _ = send(&mut session.stream, &Message::Error {message: "source changed during upload".into()}).await;
                    return Err("source changed during upload; artifact was not published".into());
                }
                publication_possible = true;
                send(&mut session.stream, &Message::End {size, sha256: sha256.clone()}).await?;
                match receive(&mut session.stream).await? {
                    Message::Uploaded {path, size: received, sha256: received_hash, resumed_bytes}
                        if received == size && received_hash == sha256 && resumed_bytes == offset =>
                        Ok(json!({"path":path,"bytes":size,"sha256":sha256,"resumed_bytes":offset,"verified":true})),
                    Message::Error {message} => match message.strip_prefix(NOT_PUBLISHED) {
                        Some(reason) => {
                            publication_possible = false;
                            Err(reason.to_owned())
                        }
                        None => Err(message),
                    },
                    _ => Err("peer did not confirm the verified artifact".into()),
                }
            }).await.map_err(|_| "upload deadline elapsed".to_owned())?
        })).map_err(|error| {
            if publication_possible { UploadFailure::Unconfirmed(error) } else { UploadFailure::Failed(error) }
        })
    }
}
