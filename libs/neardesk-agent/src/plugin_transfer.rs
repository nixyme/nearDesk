//! Optional delta transfer for plugin objects. Legacy release pushes retain their wire path.
use crate::{
    files, receive, send,
    transfer::{self, Upload, UploadFile},
    Message, Remote, Stream,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(crate) const MAX_OBJECT_BYTES: u64 = 16 * 1024 * 1024;

fn cached(store: &Path, hash: &str, size: u64) -> Option<Vec<u8>> {
    let root = store.canonicalize().ok()?;
    let file = files::open_granted(&root.join("objects").join(hash), &[root]).ok()?;
    if file.metadata().ok()?.len() != size {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(size + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 == size && hex::encode(Sha256::digest(&bytes)) == hash).then_some(bytes)
}

pub(crate) async fn receive_object(
    stream: &mut Stream,
    base: &Path,
    store: PathBuf,
    upload: &mut Option<Upload>,
    release: String,
    size: u64,
    sha256: String,
) -> Result<(), String> {
    if size > MAX_OBJECT_BYTES
        || sha256.len() != 64
        || !sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("invalid plugin object size or SHA-256".into());
    }
    let hash = sha256.clone();
    let bytes = tokio::task::spawn_blocking(move || cached(&store, &hash, size))
        .await
        .map_err(|e| e.to_string())?;
    let Some(bytes) = bytes else {
        return transfer::receive_file(
            stream,
            base,
            upload,
            release,
            format!("objects/{sha256}"),
            size,
            sha256,
        )
        .await;
    };
    match upload {
        Some(active) if active.release() != release => {
            return Err("one push session may only carry one release".into())
        }
        None => *upload = Some(Upload::start(base, &release)?),
        _ => (),
    }
    let active = upload.as_mut().ok_or("plugin upload state was lost")?;
    let mut target = active.create_file(Path::new(&format!("objects/{sha256}")), size)?;
    target.write_all(&bytes).await.map_err(|e| e.to_string())?;
    target.sync_all().await.map_err(|e| e.to_string())?;
    drop(target);
    send(stream, &Message::Ready { size, offset: size }).await?;
    match receive(stream).await? {
        Message::End {
            size: actual,
            sha256: hash,
        } if actual == size && hash == sha256 => send(stream, &Message::Received).await,
        _ => Err("cached plugin confirmation does not match the signed object".into()),
    }
}

impl Remote {
    pub(crate) fn upload_plugins(
        &self,
        release: &str,
        files: &[UploadFile],
        timeout: Duration,
    ) -> Result<Value, String> {
        let mut sent = 0u64;
        let mut reused = 0u64;
        self.with_session(timeout, |session,left| session.runtime.block_on(async {
            tokio::time::timeout(left,async {
                for file in files {
                    let object=file.relative.strip_prefix("objects/");
                    let message=match object {
                        Some(hash) if hash==file.sha256 && file.size<=MAX_OBJECT_BYTES => Message::PutObject{
                            release:release.into(),size:file.size,sha256:file.sha256.clone()},
                        Some(_) => return Err("invalid local plugin object".into()),
                        None if file.relative=="manifest.json" => Message::Put{
                            release:release.into(),path:file.relative.clone(),size:file.size,sha256:file.sha256.clone()},
                        None => return Err("plugin bundles contain only a manifest and content-addressed objects".into()),
                    };
                    send(&mut session.stream,&message).await?;
                    let offset=match receive(&mut session.stream).await? {
                        Message::Ready{size,offset} if size==file.size && (offset==0 || (object.is_some() && offset==size)) => offset,
                        Message::Error{message} => return Err(message),
                        _ => return Err("peer did not accept the plugin object".into()),
                    };
                    if offset==0 {
                        let mut source=tokio::fs::File::open(&file.path).await.map_err(|e|e.to_string())?;
                        let mut left=file.size;
                        let mut hash=Sha256::new();
                        while left>0 {
                            let length=left.min(files::BLOCK_BYTES as u64) as usize;
                            let mut block=vec![1;length+1];
                            source.read_exact(&mut block[1..]).await.map_err(|e|e.to_string())?;
                            hash.update(&block[1..]);
                            session.stream.send_bytes(block.into()).await.map_err(|e|e.to_string())?;
                            left-=length as u64;
                        }
                        if hex::encode(hash.finalize())!=file.sha256 {return Err("plugin source changed during transfer".into());}
                        sent+=file.size;
                    } else { reused+=offset; }
                    send(&mut session.stream,&Message::End{size:file.size,sha256:file.sha256.clone()}).await?;
                    match receive(&mut session.stream).await? {
                        Message::Received => (),
                        Message::Error{message} => return Err(message),
                        _ => return Err("peer did not verify the plugin object".into()),
                    }
                }
                send(&mut session.stream,&Message::PutDone{release:release.into()}).await?;
                match receive(&mut session.stream).await? {
                    Message::Received=>Ok(()),
                    Message::Error{message}=>Err(message),
                    _=>Err("peer did not confirm plugin arrival".into()),
                }
            }).await.map_err(|_|"plugin transfer deadline elapsed; retry after reconnecting".to_owned())?
        }))?;
        Ok(json!({"arrived":true,"bytes_sent":sent,"bytes_reused":reused,"files":files.len()}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn cached_objects_are_rehashed_and_corruption_is_a_cache_miss() {
        let root = std::env::temp_dir().join(format!(
            "neardesk-plugin-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("objects")).unwrap();
        let hash = hex::encode(Sha256::digest(b"plugin"));
        let path = root.join("objects").join(&hash);
        fs::write(&path, b"plugin").unwrap();
        assert_eq!(cached(&root, &hash, 6), Some(b"plugin".to_vec()));
        fs::write(&path, b"broken").unwrap();
        assert_eq!(cached(&root, &hash, 6), None);
        fs::remove_dir_all(root).unwrap();
    }
}
