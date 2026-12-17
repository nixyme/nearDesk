use super::*;
use hbb_common::sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom};

#[derive(Debug)]
pub(super) struct Stage {
    pub(super) path: PathBuf,
    destination: PathBuf,
    size: u64,
    modified: u64,
    offered: u64,
    pub(super) pending: bool,
}

fn prefix_hash(file: &mut std::fs::File, length: u64) -> ResultType<Bytes> {
    file.rewind()?;
    let mut hash = Sha256::new();
    if std::io::copy(&mut Read::take(file, length), &mut hash)? != length {
        bail!("Quick transfer prefix changed");
    }
    Ok(Bytes::copy_from_slice(&hash.finalize()))
}

fn open_stage(path: &Path) -> ResultType<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(windows)]
    options.share_mode(winapi::um::winnt::FILE_SHARE_DELETE)
        .custom_flags(winapi::um::winbase::FILE_FLAG_OPEN_REPARSE_POINT);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() { bail!("Invalid quick transfer partial"); }
    #[cfg(windows)]
    {
        use winapi::um::fileapi::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), info.as_mut_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let info = unsafe { info.assume_init() };
        if info.nNumberOfLinks != 1 || meta.file_attributes() & 0x400 != 0 {
            bail!("Linked quick transfer partial");
        }
    }
    #[cfg(unix)]
    {
        use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
        if meta.nlink() != 1 { bail!("Linked quick transfer partial"); }
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(file)
}

impl TransferJob {
    pub async fn offer_quick_resume(&mut self, mut digest: FileTransferDigest) -> ResultType<FileTransferDigest> {
        let owner = self.quick_resume_owner.as_ref().ok_or_else(|| anyhow!("Missing file identity"))?;
        let DataSource::FilePath(base) = &self.data_source else { bail!("Missing quick destination") };
        let entry = self.files.get(digest.file_num as usize).ok_or_else(|| anyhow!("Invalid file number"))?;
        let destination = join_validated_path(base, &entry.name)?;
        let name = destination.file_name().ok_or_else(|| anyhow!("Missing filename"))?;
        let mut hash = Sha256::new();
        hash.update(owner.as_bytes());
        hash.update([0]);
        hash.update(name.as_encoded_bytes());
        hash.update(digest.file_size.to_le_bytes());
        hash.update(digest.last_modified.to_le_bytes());
        let path = destination.with_file_name(format!(".sync-partial-quick-{:x}", hash.finalize()));
        self.finish_write().await?;
        let size = digest.file_size;
        let (file, path, offered, prefix) = tokio::task::spawn_blocking(move || -> ResultType<_> {
            if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
            let mut file = open_stage(&path)?;
            let len = file.metadata()?.len();
            let offered = if len <= size { len } else { 0 };
            let prefix = prefix_hash(&mut file, offered)?;
            Ok((file, path, offered, prefix))
        }).await??;
        self.file_num = digest.file_num;
        self.current_dedup = None;
        self.data_stream = Some(DataStream::FileStream(File::from_std(file)));
        self.quick_stage = Some(Stage { path, destination, size, modified: digest.last_modified, offered, pending: true });
        digest.transferred_size = offered;
        digest.is_upload = true;
        digest.quick_prefix_sha256 = prefix;
        Ok(digest)
    }

    pub async fn confirm_quick_source(&mut self, digest: &FileTransferDigest) -> ResultType<FileTransferSendConfirmRequest> {
        if self.file_num != digest.file_num || !self.file_is_waiting || !self.remote.starts_with(":quick-inbox/") {
            bail!("Unexpected quick transfer digest");
        }
        let Some(DataStream::FileStream(file)) = &mut self.data_stream else { bail!("Missing quick transfer source") };
        let offered = digest.transferred_size;
        let mut offset = 0;
        if offered > 0 && offered <= file.metadata().await?.len() {
            let mut source = file.try_clone().await?.into_std().await;
            let prefix = tokio::task::spawn_blocking(move || prefix_hash(&mut source, offered)).await??;
            if prefix == digest.quick_prefix_sha256 { offset = offered; }
        }
        file.seek(SeekFrom::Start(offset)).await?;
        self.finished_size += offset;
        self.set_file_confirmed(true);
        let mut reply = FileTransferSendConfirmRequest { id: self.id, file_num: self.file_num, ..Default::default() };
        reply.set_quick_offset(offset);
        Ok(reply)
    }

    pub async fn accept_quick_offset(&mut self, file_num: i32, offset: u64) -> ResultType<()> {
        let stage = self.quick_stage.as_mut().ok_or_else(|| anyhow!("Missing quick transfer partial"))?;
        if !stage.pending || file_num != self.file_num || (offset != 0 && offset != stage.offered) {
            bail!("Unexpected quick transfer offset");
        }
        let Some(DataStream::FileStream(file)) = &mut self.data_stream else { bail!("Missing quick transfer file") };
        file.set_len(offset).await?;
        file.seek(SeekFrom::Start(offset)).await?;
        self.finished_size += offset;
        stage.pending = false;
        Ok(())
    }

    pub(super) async fn finish_quick_stage(&mut self) -> ResultType<()> {
        let stage = self.quick_stage.as_ref().ok_or_else(|| anyhow!("Missing quick transfer partial"))?;
        let Some(DataStream::FileStream(file)) = &mut self.data_stream else { bail!("Missing quick transfer file") };
        file.flush().await?;
        if stage.pending || file.metadata().await?.len() != stage.size { bail!("Incomplete quick transfer"); }
        file.sync_all().await?;
        let source = stage.path.clone();
        let destination = stage.destination.clone();
        let modified = stage.modified;
        let handle = file.try_clone().await?.into_std().await;
        let saved = tokio::task::spawn_blocking(move || -> ResultType<PathBuf> {
            filetime::set_file_handle_times(&handle, None, Some(filetime::FileTime::from_unix_time(modified as _, 0)))?;
            let mut path = destination.clone();
            loop {
                match publish_new(&source, &path) {
                    Ok(()) => return Ok(path),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => path = dedup_with_timestamp(&destination),
                    Err(e) => return Err(e.into()),
                }
            }
        }).await??;
        self.finalized = Some((self.file_num, saved));
        self.data_stream.take();
        self.quick_stage.take();
        Ok(())
    }
}

#[cfg(windows)]
fn publish_new(source: &Path, target: &Path) -> std::io::Result<()> {
    let source: Vec<_> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<_> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe { winapi::um::winbase::MoveFileExW(source.as_ptr(), target.as_ptr(), 0) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn publish_new(source: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::hard_link(source, target)?;
    std::fs::remove_file(source)
}
