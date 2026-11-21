use crate::{
    decode,
    files::{self, Landing, BLOCK_BYTES},
    send, Message, Remote, Stream,
};
use serde_json::{json, Value};
use sha2::Digest;
use std::{path::PathBuf, time::Duration};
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
