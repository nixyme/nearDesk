#[cfg(windows)]
use std::os::windows::prelude::*;
use std::{
    fmt::{Debug, Display},
    io::Cursor,
    path::{Path, PathBuf},
    sync::atomic::{AtomicI32, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_derive::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    fs::{File, OpenOptions},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufStream as TokioBufStream},
};

use crate::message_proto::*;
// https://doc.rust-lang.org/std/os/windows/fs/trait.MetadataExt.html
use hbb_common::{
    anyhow::anyhow,
    bail,
    bytes::{Bytes, BytesMut},
    compress::{compress, decompress_into},
    config::Config,
    get_version_number, ResultType, Stream,
};

static NEXT_JOB_ID: AtomicI32 = AtomicI32::new(1);
mod quick_resume;

pub fn get_next_job_id() -> i32 {
    NEXT_JOB_ID.fetch_add(1, Ordering::SeqCst)
}

pub fn update_next_job_id(id: i32) {
    NEXT_JOB_ID.store(id, Ordering::SeqCst);
}

pub fn read_dir(path: &Path, include_hidden: bool) -> ResultType<FileDirectory> {
    let mut dir = FileDirectory {
        path: get_string(path),
        ..Default::default()
    };
    #[cfg(windows)]
    if "/" == &get_string(path) {
        let drives = unsafe { winapi::um::fileapi::GetLogicalDrives() };
        for i in 0..32 {
            if drives & (1 << i) != 0 {
                let name = format!(
                    "{}:",
                    std::char::from_u32('A' as u32 + i as u32).unwrap_or('A')
                );
                dir.entries.push(FileEntry {
                    name,
                    entry_type: FileType::DirDrive.into(),
                    ..Default::default()
                });
            }
        }
        return Ok(dir);
    }
    for entry in path.read_dir()?.flatten() {
        let p = entry.path();
        let name = p
            .file_name()
            .map(|p| p.to_str().unwrap_or(""))
            .unwrap_or("")
            .to_owned();
        if name.is_empty() {
            continue;
        }
        let mut is_hidden = false;
        let meta;
        if let Ok(tmp) = std::fs::symlink_metadata(&p) {
            meta = tmp;
        } else {
            continue;
        }
        // docs.microsoft.com/en-us/windows/win32/fileio/file-attribute-constants
        #[cfg(windows)]
        if meta.file_attributes() & 0x2 != 0 {
            is_hidden = true;
        }
        #[cfg(not(windows))]
        if name.find('.').unwrap_or(usize::MAX) == 0 {
            is_hidden = true;
        }
        if is_hidden && !include_hidden {
            continue;
        }
        let (entry_type, size) = {
            if p.is_dir() {
                if meta.file_type().is_symlink() {
                    (FileType::DirLink.into(), 0)
                } else {
                    (FileType::Dir.into(), 0)
                }
            } else if meta.file_type().is_symlink() {
                (FileType::FileLink.into(), 0)
            } else {
                (FileType::File.into(), meta.len())
            }
        };
        let modified_time = meta
            .modified()
            .map(|x| {
                x.duration_since(std::time::SystemTime::UNIX_EPOCH)
                    .map(|x| x.as_secs())
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        dir.entries.push(FileEntry {
            name: get_file_name(&p),
            entry_type,
            is_hidden,
            size,
            modified_time,
            ..Default::default()
        });
    }
    Ok(dir)
}

#[inline]
pub fn get_file_name(p: &Path) -> String {
    p.file_name()
        .map(|p| p.to_str().unwrap_or(""))
        .unwrap_or("")
        .to_owned()
}

#[inline]
pub fn get_string(path: &Path) -> String {
    path.to_str().unwrap_or("").to_owned()
}

#[inline]
pub fn get_path(path: &str) -> PathBuf {
    Path::new(path).to_path_buf()
}

#[inline]
pub fn get_home_as_string() -> String {
    get_string(&Config::get_home())
}

/// The destination marker of a quick transfer: the sender names the *inbox* rather than any
/// real directory, because it does not — and should not — know the receiving machine's layout.
/// The receiver resolves this to [`inbox_dir`] and the two never confuse it with a path: `:`
/// cannot appear in a portable path component's first byte.
pub const QUICK_INBOX: &str = ":quick-inbox";
pub const FILE_BLOCK_BYTES: usize = 128 * 1024;

/// Where quick transfers land on this machine: the OS download folder when it names one, the
/// home directory otherwise. Decided receiver-side on purpose; a sender never sees the result.
pub fn inbox_dir() -> PathBuf {
    let configured = Config::get_option(crate::config::keys::OPTION_QUICK_RECEIVE_DIRECTORY);
    if !configured.is_empty() && Path::new(&configured).is_absolute() { return PathBuf::from(configured); }
    if let Some(d) = dirs_next::download_dir() {
        return d;
    }
    Config::get_home()
}

/// `report.pdf` → `report-20260929-153001.pdf`, first free variant of that shape.
///
/// The timestamp is local time, minute resolution — its job is "humanly distinguishable, arrived
/// just now", not uniqueness arbitration; two collisions of the same name within one minute get
/// a numeric suffix.
pub fn dedup_with_timestamp(path: &Path) -> PathBuf {
    let ts = chrono::Local::now().format("%Y%m%d-%H%M");
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
        _ => (name.clone(), String::new()),
    };
    for n in 0.. {
        let candidate = if n == 0 {
            format!("{stem}-{ts}{ext}")
        } else {
            format!("{stem}-{ts}-{n}{ext}")
        };
        let candidate = path.with_file_name(candidate);
        if !candidate.exists() {
            return candidate;
        }
    }
    path.to_path_buf()
}

fn read_dir_recursive(
    path: &Path,
    prefix: &Path,
    include_hidden: bool,
) -> ResultType<Vec<FileEntry>> {
    let mut files = Vec::new();
    if path.is_dir() {
        // to-do: symbol link handling, cp the link rather than the content
        // to-do: file mode, for unix
        let fd = read_dir(path, include_hidden)?;
        for entry in fd.entries.iter() {
            match entry.entry_type.enum_value() {
                Ok(FileType::File) => {
                    let mut entry = entry.clone();
                    entry.name = get_string(&prefix.join(entry.name));
                    files.push(entry);
                }
                Ok(FileType::Dir) => {
                    if let Ok(mut tmp) = read_dir_recursive(
                        &path.join(&entry.name),
                        &prefix.join(&entry.name),
                        include_hidden,
                    ) {
                        for entry in tmp.drain(0..) {
                            files.push(entry);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(files)
    } else if path.is_file() {
        let (size, modified_time) = if let Ok(meta) = std::fs::metadata(path) {
            (
                meta.len(),
                meta.modified()
                    .map(|x| {
                        x.duration_since(std::time::SystemTime::UNIX_EPOCH)
                            .map(|x| x.as_secs())
                            .unwrap_or(0)
                    })
                    .unwrap_or(0),
            )
        } else {
            (0, 0)
        };
        files.push(FileEntry {
            entry_type: FileType::File.into(),
            size,
            modified_time,
            ..Default::default()
        });
        Ok(files)
    } else {
        bail!("Not exists");
    }
}

pub fn get_recursive_files(path: &str, include_hidden: bool) -> ResultType<Vec<FileEntry>> {
    read_dir_recursive(&get_path(path), &get_path(""), include_hidden)
}

fn read_empty_dirs_recursive(
    path: &Path,
    prefix: &Path,
    include_hidden: bool,
) -> ResultType<Vec<FileDirectory>> {
    let mut dirs = Vec::new();
    if path.is_dir() {
        // to-do: symbol link handling, cp the link rather than the content
        // to-do: file mode, for unix
        let fd = read_dir(path, include_hidden)?;
        if fd.entries.is_empty() {
            dirs.push(fd);
        } else {
            for entry in fd.entries.iter() {
                match entry.entry_type.enum_value() {
                    Ok(FileType::Dir) => {
                        if let Ok(mut tmp) = read_empty_dirs_recursive(
                            &path.join(&entry.name),
                            &prefix.join(&entry.name),
                            include_hidden,
                        ) {
                            for entry in tmp.drain(0..) {
                                dirs.push(entry);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(dirs)
    } else if path.is_file() {
        Ok(dirs)
    } else {
        bail!("Not exists");
    }
}

pub fn get_empty_dirs_recursive(
    path: &str,
    include_hidden: bool,
) -> ResultType<Vec<FileDirectory>> {
    read_empty_dirs_recursive(&get_path(path), &get_path(""), include_hidden)
}

#[inline]
pub fn is_file_exists(file_path: &str) -> bool {
    return Path::new(file_path).exists();
}

#[inline]
pub fn can_enable_overwrite_detection(version: i64) -> bool {
    version >= get_version_number("1.1.10")
}

#[repr(i32)]
#[derive(Copy, Clone, Serialize, Debug, PartialEq)]
pub enum JobType {
    Generic = 0,
    Printer = 1,
}

impl Default for JobType {
    fn default() -> Self {
        JobType::Generic
    }
}

impl From<JobType> for file_transfer_send_request::FileType {
    fn from(t: JobType) -> Self {
        match t {
            JobType::Generic => file_transfer_send_request::FileType::Generic,
            JobType::Printer => file_transfer_send_request::FileType::Printer,
        }
    }
}

impl From<i32> for JobType {
    fn from(value: i32) -> Self {
        match value {
            0 => JobType::Generic,
            1 => JobType::Printer,
            _ => JobType::Generic,
        }
    }
}

impl Into<i32> for JobType {
    fn into(self) -> i32 {
        self as i32
    }
}

impl JobType {
    pub fn from_proto(t: ::protobuf::EnumOrUnknown<file_transfer_send_request::FileType>) -> Self {
        match t.enum_value() {
            Ok(file_transfer_send_request::FileType::Generic) => JobType::Generic,
            Ok(file_transfer_send_request::FileType::Printer) => JobType::Printer,
            _ => JobType::Generic,
        }
    }
}

#[derive(Debug)]
pub enum DataSource {
    FilePath(PathBuf),
    MemoryCursor(Cursor<Vec<u8>>),
}

impl Default for DataSource {
    fn default() -> Self {
        DataSource::FilePath(PathBuf::new())
    }
}

impl serde::Serialize for DataSource {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            DataSource::FilePath(p) => serializer.serialize_str(p.to_str().unwrap_or("")),
            DataSource::MemoryCursor(_) => serializer.serialize_str(""),
        }
    }
}

impl Display for DataSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DataSource::FilePath(p) => write!(f, "File: {}", p.to_string_lossy().to_string()),
            DataSource::MemoryCursor(_) => write!(f, "Bytes"),
        }
    }
}

impl DataSource {
    fn to_meta(&self) -> String {
        match self {
            DataSource::FilePath(p) => p.to_string_lossy().to_string(),
            DataSource::MemoryCursor(_) => "".to_string(),
        }
    }
}

enum DataStream {
    FileStream(File),
    BufStream(TokioBufStream<Cursor<Vec<u8>>>),
}

impl Debug for DataStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DataStream::FileStream(fs) => write!(f, "{:?}", fs),
            DataStream::BufStream(_) => write!(f, "BufStream"),
        }
    }
}

impl DataStream {
    async fn write_all(&mut self, buf: &[u8]) -> ResultType<()> {
        match self {
            DataStream::FileStream(fs) => fs.write_all(buf).await?,
            DataStream::BufStream(bs) => bs.write_all(buf).await?,
        }
        Ok(())
    }

    async fn read_block(&mut self, buf: &mut BytesMut) -> std::io::Result<usize> {
        let remaining = (FILE_BLOCK_BYTES - buf.len()) as u64;
        match self {
            DataStream::FileStream(fs) => fs.take(remaining).read_buf(buf).await,
            DataStream::BufStream(bs) => bs.take(remaining).read_buf(buf).await,
        }
    }
}

#[derive(Default, Serialize, Deserialize, Debug)]
pub struct FileDigest {
    pub size: u64,
    pub modified: u64,
}

#[derive(Default, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TransferJob {
    pub id: i32,
    pub r#type: JobType,
    pub remote: String,
    pub data_source: DataSource,
    pub show_hidden: bool,
    pub is_remote: bool,
    pub is_last_job: bool,
    pub is_resume: bool,
    /// An upload can be paused between blocks: the open file cursor and the peer's write job
    /// both stay where they are, so resuming continues at the same byte instead of restarting.
    #[serde(skip_serializing)]
    pub paused: bool,
    pub file_num: i32,
    #[serde(skip_serializing)]
    files: Vec<FileEntry>,
    pub conn_id: i32, // server only

    #[serde(skip_serializing)]
    data_stream: Option<DataStream>,
    #[serde(skip_serializing)]
    opened_source: bool,
    #[serde(skip_serializing)]
    // Read jobs fill this from disk. Write jobs reuse it for bounded decompression.
    block_buffer: BytesMut,
    #[serde(skip_serializing)]
    compression_skip: u8,
    #[serde(skip_serializing)]
    finalized: Option<(i32, PathBuf)>,
    pub total_size: u64,
    finished_size: u64,
    transferred: u64,
    enable_overwrite_detection: bool,
    file_confirmed: bool,
    // indicating the last file is skipped
    file_skipped: bool,
    file_is_waiting: bool,
    default_overwrite_strategy: Option<bool>,
    /// Quick-transfer semantics: a name collision at completion neither overwrites nor asks —
    /// the finished file takes a timestamp suffix ([`dedup_with_timestamp`]). Off for regular
    /// transfers, whose collision policy belongs to the overwrite-detection flow.
    pub auto_dedup: bool,
    /// The final path decided for the file currently being written (quick transfers only), set
    /// when its `.download` was created so the completing rename lands on exactly the name the
    /// write decided. `None` when no dedup was needed or the job is not a quick one.
    #[serde(skip_serializing)]
    current_dedup: Option<PathBuf>,
    #[serde(skip_serializing)]
    pub quick_resume_owner: Option<String>,
    #[serde(skip_serializing)]
    quick_stage: Option<quick_resume::Stage>,
    #[serde(skip_serializing)]
    digest: FileDigest,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct TransferJobMeta {
    #[serde(default)]
    pub id: i32,
    #[serde(default)]
    pub remote: String,
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub show_hidden: bool,
    #[serde(default)]
    pub file_num: i32,
    #[serde(default)]
    pub is_remote: bool,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct RemoveJobMeta {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub is_remote: bool,
    #[serde(default)]
    pub no_confirm: bool,
}

#[inline]
fn get_ext(name: &str) -> &str {
    if let Some(i) = name.rfind('.') {
        return &name[i + 1..];
    }
    ""
}

#[inline]
fn is_compressed_file(name: &str) -> bool {
    let compressed_exts = ["xz", "gz", "zip", "7z", "rar", "bz2", "tgz", "zst",
        "png", "jpg", "jpeg", "webp", "avif", "mp4", "m4v", "mov", "mkv", "webm", "mp3", "flac"];
    let ext = get_ext(name);
    compressed_exts.iter().any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

// After a full block fails to compress, cheaply check for a content change.
// A low-diversity sample (e.g. a text or zero-filled region) resumes compression
// immediately. Reprobe after at most 1 MiB even for high-diversity patterns.
fn try_compression(skip: &mut u8, data: &[u8]) -> bool {
    if *skip == 0 || data.len() != FILE_BLOCK_BYTES {
        return true;
    }
    for start in [0, data.len() / 2, data.len() - 512] {
        let mut seen = [0u64; 4];
        for &byte in &data[start..start + 512] {
            seen[usize::from(byte) >> 6] |= 1u64 << (byte & 63);
        }
        if seen.iter().map(|s| s.count_ones()).sum::<u32>() < 192 {
            return true;
        }
    }
    *skip -= 1;
    false
}

pub fn validate_file_name_no_traversal(name: &str) -> ResultType<()> {
    if name.bytes().any(|b| b == 0) {
        bail!("file name contains null bytes");
    }
    let has_traversal = name
        .split(|c: char| c == '/' || (cfg!(windows) && c == '\\'))
        .filter(|s| !s.is_empty())
        .any(|s| s == "..");
    if has_traversal {
        bail!("path traversal detected in file name");
    }
    #[cfg(windows)]
    {
        if name.len() >= 2 {
            let bytes = name.as_bytes();
            if bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                bail!("absolute path detected in file name");
            }
        }
        if name.starts_with('/') || name.starts_with('\\') {
            bail!("absolute path detected in file name");
        }
    }
    #[cfg(not(windows))]
    if name.starts_with('/') {
        bail!("absolute path detected in file name");
    }
    Ok(())
}

fn validate_transfer_file_names(files: &[FileEntry]) -> ResultType<()> {
    // Single-file transfer may use an empty relative name, because
    // the destination file path is carried by transfer metadata.
    if files.len() == 1 && files.first().map_or(false, |f| f.name.is_empty()) {
        return Ok(());
    }
    for file in files {
        if file.name.is_empty() {
            bail!("empty file name in multi-file transfer");
        }
        validate_file_name_no_traversal(&file.name)?;
    }
    Ok(())
}

#[inline]
fn validate_fs_path_argument(path: &str, arg_name: &str) -> ResultType<()> {
    if path.is_empty() {
        bail!("{arg_name} cannot be empty");
    }
    if path.bytes().any(|b| b == 0) {
        bail!("{arg_name} contains null bytes");
    }
    Ok(())
}

fn validate_no_symlink_components(base: &PathBuf, name: &str) -> ResultType<()> {
    if name.is_empty() {
        return Ok(());
    }
    let mut current = base.clone();
    for component in Path::new(name).components() {
        match component {
            std::path::Component::Normal(seg) => {
                current.push(seg);
                // Best-effort guard: path-based checks are inherently TOCTOU-prone
                // if local filesystem state changes between validation and write.
                match std::fs::symlink_metadata(&current) {
                    Ok(meta) => {
                        // This is inherent to filesystem-based checks and acknowledged as a limitation.
                        // For true protection, you'd need openat(2) / O_NOFOLLOW at write time.
                        if meta.file_type().is_symlink() {
                            bail!("symlink path component is not allowed");
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        // Component does not exist yet, continue best-effort validation.
                    }
                    Err(err) => {
                        bail!(
                            "failed to validate path component '{}': {}",
                            current.display(),
                            err
                        );
                    }
                }
            }
            std::path::Component::CurDir => {}
            _ => {
                bail!("invalid file name component");
            }
        }
    }
    Ok(())
}

/// Validate an untrusted relative file name and existing path components before joining it.
pub fn join_validated_path(base: &PathBuf, name: &str) -> ResultType<PathBuf> {
    validate_file_name_no_traversal(name)?;
    validate_no_symlink_components(base, name)?;
    Ok(TransferJob::join(base, name))
}

impl TransferJob {
    #[allow(clippy::too_many_arguments)]
    pub fn new_write(
        id: i32,
        r#type: JobType,
        remote: String,
        data_source: DataSource,
        file_num: i32,
        show_hidden: bool,
        is_remote: bool,
        enable_overwrite_detection: bool,
    ) -> Self {
        log::info!("new write {}", data_source);
        Self {
            id,
            r#type,
            remote,
            data_source,
            file_num,
            show_hidden,
            is_remote,
            files: Vec::new(),
            total_size: 0,
            enable_overwrite_detection,
            ..Default::default()
        }
    }

    pub fn with_files(mut self, files: Vec<FileEntry>) -> ResultType<Self> {
        self.set_files(files)?;
        Ok(self)
    }

    pub fn new_read(
        id: i32,
        r#type: JobType,
        remote: String,
        data_source: DataSource,
        file_num: i32,
        show_hidden: bool,
        is_remote: bool,
        enable_overwrite_detection: bool,
    ) -> ResultType<Self> {
        log::info!("new read {}", data_source);
        let (files, total_size) = match &data_source {
            DataSource::FilePath(p) => {
                let p = p.to_str().ok_or(anyhow!("Invalid path"))?;
                let files = get_recursive_files(p, show_hidden)?;
                let total_size = files.iter().map(|x| x.size).sum();
                (files, total_size)
            }
            DataSource::MemoryCursor(c) => (Vec::new(), c.get_ref().len() as u64),
        };
        Ok(Self {
            id,
            r#type,
            remote,
            data_source,
            file_num,
            show_hidden,
            is_remote,
            files,
            total_size,
            enable_overwrite_detection,
            ..Default::default()
        })
    }

    pub async fn get_buf_data(self) -> ResultType<Option<Vec<u8>>> {
        match self.data_stream {
            Some(DataStream::BufStream(mut bs)) => {
                bs.flush().await?;
                Ok(Some(bs.into_inner().into_inner()))
            }
            _ => Ok(None),
        }
    }

    /// Only this open file may supply bytes for the authorized one-file job.
    pub fn from_open_file(id: i32, remote: String, path: PathBuf, file: std::fs::File,
        enable_overwrite_detection: bool) -> ResultType<Self> {
        let metadata = file.metadata()?;
        if !metadata.is_file() { bail!("Expected a regular file"); }
        let size = metadata.len();
        let entry = FileEntry { entry_type: FileType::File.into(), size,
            modified_time: metadata.modified()?.duration_since(SystemTime::UNIX_EPOCH)?.as_secs(), ..Default::default() };
        Ok(Self { id, r#type: JobType::Generic, remote, data_source: DataSource::FilePath(path),
            files: vec![entry], total_size: size, enable_overwrite_detection, opened_source: true,
            data_stream: Some(DataStream::FileStream(File::from_std(file))), ..Default::default() })
    }

    pub fn can_restore_from_path(&self) -> bool { !self.opened_source }

    #[inline]
    pub fn files(&self) -> &Vec<FileEntry> {
        &self.files
    }

    #[inline]
    pub fn set_files(&mut self, files: Vec<FileEntry>) -> ResultType<()> {
        validate_transfer_file_names(&files)?;
        if let DataSource::FilePath(base) = &self.data_source {
            for file in &files {
                validate_no_symlink_components(base, &file.name)?;
            }
        }
        self.total_size = files.iter().map(|x| x.size).sum();
        self.files = files;
        Ok(())
    }

    #[inline]
    pub fn set_digest(&mut self, size: u64, modified: u64) {
        self.digest.size = size;
        self.digest.modified = modified;
    }

    #[inline]
    pub fn id(&self) -> i32 {
        self.id
    }

    #[inline]
    pub fn total_size(&self) -> u64 {
        self.total_size
    }

    #[inline]
    pub fn finished_size(&self) -> u64 {
        self.finished_size
    }

    #[inline]
    pub fn transferred(&self) -> u64 {
        self.transferred
    }

    #[inline]
    pub fn file_num(&self) -> i32 {
        self.file_num
    }

    fn resolve_entry_path(&self, base: &PathBuf, name: &str) -> Option<PathBuf> {
        if self.r#type == JobType::Generic {
            match join_validated_path(base, name) {
                Ok(path) => Some(path),
                Err(err) => {
                    log::error!("Invalid file name in transfer job {}: {}", self.id, err);
                    None
                }
            }
        } else {
            Some(Self::join(base, name))
        }
    }

    pub fn modify_time(&self) {
        if self.r#type == JobType::Printer {
            return;
        }
        if let DataSource::FilePath(p) = &self.data_source {
            let file_num = self.file_num as usize;
            if file_num < self.files.len() {
                let entry = &self.files[file_num];
                let Some(path) = self.resolve_entry_path(p, &entry.name) else {
                    return;
                };
                let path = self.final_path_for_current_file(path);
                let download_path = format!("{}.download", get_string(&path));
                let digest_path = format!("{}.digest", get_string(&path));
                std::fs::remove_file(digest_path).ok();
                std::fs::rename(download_path, &path).ok();
                filetime::set_file_mtime(
                    &path,
                    filetime::FileTime::from_unix_time(entry.modified_time as _, 0),
                )
                .ok();
            }
        }
    }

    /// Finish the disk write before reporting success or opening the next file.
    pub async fn finish_write(&mut self) -> ResultType<()> {
        if self.quick_stage.is_some() {
            return self.finish_quick_stage().await;
        }
        if self.r#type == JobType::Printer || self.data_stream.is_none() {
            return Ok(());
        }
        let DataSource::FilePath(base) = &self.data_source else { return Ok(()); };
        let entry = self.files.get(self.file_num as usize)
            .ok_or_else(|| anyhow!("Wrong file number"))?;
        let path = self.resolve_entry_path(base, &entry.name)
            .ok_or_else(|| anyhow!("Invalid receive path"))?;
        let path = self.final_path_for_current_file(path);
        let modified = entry.modified_time;
        if let Some(DataStream::FileStream(file)) = self.data_stream.as_mut() {
            file.flush().await?;
            file.sync_all().await?;
        }
        // Windows may refuse the final rename while the download handle is open.
        self.data_stream.take();
        let download = format!("{}.download", get_string(&path));
        let digest = format!("{}.digest", get_string(&path));
        tokio::fs::rename(download, &path).await?;
        let path = tokio::task::spawn_blocking(move || {
            filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(modified as _, 0))?;
            Ok::<_, std::io::Error>(path)
        }).await??;
        match tokio::fs::remove_file(digest).await {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        self.finalized = Some((self.file_num, path));
        Ok(())
    }

    /// Published only after a successful rename, including a last-minute collision.
    pub fn finalized_destination(&self) -> Option<&(i32, PathBuf)> {
        self.finalized.as_ref()
    }

    /// The destination actually selected by the receiver, including collision renames.
    pub fn current_receive_path(&self) -> Option<PathBuf> {
        if self.data_stream.is_none() || self.file_skipped || self.r#type == JobType::Printer {
            return None;
        }
        let DataSource::FilePath(base) = &self.data_source else { return None; };
        let entry = self.files.get(self.file_num as usize)?;
        self.resolve_entry_path(base, &entry.name).map(|path| self.final_path_for_current_file(path))
    }

    /// The completing path for the file being finalized: the deduped name decided at write
    /// start when there was one, the resolved name otherwise.
    fn final_path_for_current_file(&self, resolved: PathBuf) -> PathBuf {
        self.current_dedup.as_ref().unwrap_or(&resolved).clone()
    }

    pub fn remove_download_file(&self) {
        if let Some(stage) = &self.quick_stage {
            let _ = std::fs::remove_file(&stage.path);
            return;
        }
        if self.r#type == JobType::Printer {
            return;
        }
        if let DataSource::FilePath(p) = &self.data_source {
            let file_num = self.file_num as usize;
            if file_num < self.files.len() {
                let entry = &self.files[file_num];
                let Some(path) = self.resolve_entry_path(p, &entry.name) else {
                    return;
                };
                let path = self.final_path_for_current_file(path);
                let download_path = format!("{}.download", get_string(&path));
                let digest_path = format!("{}.digest", get_string(&path));
                std::fs::remove_file(download_path).ok();
                std::fs::remove_file(digest_path).ok();
            }
        }
    }

    #[inline]
    pub fn set_finished_size_on_resume(&mut self) {
        if self.is_resume && self.file_num > 0 {
            let finished_size: u64 = self
                .files
                .iter()
                .take(self.file_num as usize)
                .map(|file| file.size)
                .sum();
            self.finished_size = finished_size;
        }
    }

    pub async fn write(&mut self, block: FileTransferBlock) -> ResultType<()> {
        if block.id != self.id {
            bail!("Wrong id");
        }
        if self.quick_stage.as_ref().is_some_and(|stage| stage.pending || block.file_num != self.file_num) {
            bail!("Quick transfer block arrived before its digest was confirmed");
        }
        if matches!(self.data_source, DataSource::FilePath(_))
            && (block.file_num < 0 || block.file_num as usize >= self.files.len()) {
            bail!("Wrong file number");
        }
        if block.file_num != self.file_num || self.data_stream.is_none() {
            if self.r#type == JobType::Printer {
                if let Some(DataStream::FileStream(file)) = self.data_stream.as_mut() {
                    file.sync_all().await?;
                }
            } else {
                self.finish_write().await?;
            }
        }
        match &self.data_source {
            DataSource::FilePath(p) => {
                let file_num = block.file_num as usize;
                if file_num >= self.files.len() {
                    bail!("Wrong file number");
                }
                if file_num != self.file_num as usize || self.data_stream.is_none() {
                    self.file_num = block.file_num;
                    let entry = &self.files[file_num];
                    let (path, digest_path) = if self.r#type == JobType::Printer {
                        (p.to_string_lossy().to_string(), None)
                    } else {
                        let path = join_validated_path(p, &entry.name)?;
                        // A quick transfer decides its collision-free final name once, here,
                        // where the destination first becomes real; `modify_time` renames onto
                        // this exact name, so the two can never disagree.
                        let path = if self.auto_dedup && path.exists() {
                            let deduped = dedup_with_timestamp(&path);
                            self.current_dedup = Some(deduped.clone());
                            deduped
                        } else {
                            if self.auto_dedup {
                                self.current_dedup = None;
                            }
                            path
                        };
                        // NOTE: We intentionally keep path-based validation + regular file open here.
                        // This still has a known TOCTOU window for symlink races, but avoids a large
                        // cross-platform rewrite for now.
                        // Revisit with descriptor/handle-based no-follow open in future hardening.
                        if let Some(pp) = path.parent() {
                            std::fs::create_dir_all(pp).ok();
                        }
                        let file_path = get_string(&path);
                        (
                            format!("{}.download", &file_path),
                            Some(format!("{}.digest", &file_path)),
                        )
                    };
                    if let Some(dp) = digest_path.as_ref() {
                        if Path::new(dp).exists() {
                            std::fs::remove_file(dp)?;
                        }
                    }
                    self.data_stream = Some(DataStream::FileStream(File::create(&path).await?));
                    if let Some(dp) = digest_path.as_ref() {
                        std::fs::write(dp, json!(self.digest).to_string()).ok();
                    }
                }
            }
            DataSource::MemoryCursor(c) => {
                if self.data_stream.is_none() {
                    self.data_stream = Some(DataStream::BufStream(TokioBufStream::new(c.clone())));
                }
            }
        }
        let wire_bytes = block.data.len();
        let payload = if block.compressed {
            let data = block.data;
            let mut buffer = std::mem::take(&mut self.block_buffer);
            let (buffer, len) = tokio::task::spawn_blocking(move || {
                buffer.resize(FILE_BLOCK_BYTES, 0);
                let len = decompress_into(&data, &mut buffer[..])?;
                Ok::<_, std::io::Error>((buffer, len))
            }).await??;
            self.block_buffer = buffer;
            &self.block_buffer[..len]
        } else {
            &block.data[..]
        };
        self.data_stream
            .as_mut()
            .ok_or_else(|| anyhow!("data stream is None"))?
            .write_all(payload)
            .await?;
        self.finished_size += payload.len() as u64;
        self.transferred += wire_bytes as u64;
        Ok(())
    }

    #[inline]
    pub fn join(p: &PathBuf, name: &str) -> PathBuf {
        if name.is_empty() {
            p.clone()
        } else {
            p.join(name)
        }
    }

    /// Open the data stream for the current file.
    /// Returns Ok(true) if job is done, Ok(false) otherwise.
    async fn open_data_stream(&mut self) -> ResultType<bool> {
        let file_num = self.file_num as usize;
        match &mut self.data_source {
            DataSource::FilePath(p) => {
                if file_num >= self.files.len() {
                    // job done
                    self.data_stream.take();
                    return Ok(true);
                };
                if self.data_stream.is_none() {
                    self.compression_skip = 0;
                    if self.opened_source { bail!("Authorized source handle is no longer available"); }
                    match File::open(Self::join(p, &self.files[file_num].name)).await {
                        Ok(file) => {
                            self.data_stream = Some(DataStream::FileStream(file));
                            self.file_confirmed = false;
                            self.file_is_waiting = false;
                        }
                        // On open error, behave the same as validation failure: advance
                        // to next file and return the error.
                        Err(err) => {
                            self.file_num += 1;
                            self.file_confirmed = false;
                            self.file_is_waiting = false;
                            return Err(err.into());
                        }
                    }
                }
            }
            DataSource::MemoryCursor(c) => {
                if self.data_stream.is_none() {
                    let mut t = std::io::Cursor::new(Vec::new());
                    std::mem::swap(&mut t, c);
                    self.data_stream = Some(DataStream::BufStream(TokioBufStream::new(t)));
                }
            }
        }
        Ok(false)
    }

    /// Get current file's digest (last_modified, file_size) for overwrite detection.
    async fn get_current_digest(&self) -> ResultType<(u64, u64)> {
        let meta = match self.data_stream.as_ref().ok_or(anyhow!("file is None"))? {
            DataStream::FileStream(file) => file.metadata().await?,
            DataStream::BufStream(_) => bail!("No digest for buf stream"),
        };
        let last_modified = meta
            .modified()?
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_secs();
        Ok((last_modified, meta.len()))
    }

    async fn init_data_stream(&mut self, stream: &mut hbb_common::Stream) -> ResultType<()> {
        if self.open_data_stream().await? {
            return Ok(());
        }
        if self.r#type == JobType::Generic
            && self.enable_overwrite_detection
            && !self.file_confirmed()
            && !self.file_is_waiting()
        {
            self.send_current_digest(stream).await?;
            self.set_file_is_waiting(true);
        }
        Ok(())
    }

    /// Initialize data stream for CM (Connection Manager) scenario.
    /// Returns digest info (last_modified, file_size) if overwrite detection is enabled,
    /// so caller can send it via IPC instead of network stream.
    /// Returns Ok(None) if job is done or already initialized.
    pub async fn init_data_stream_for_cm(&mut self) -> ResultType<Option<(u64, u64)>> {
        if self.open_data_stream().await? {
            return Ok(None);
        }
        // For overwrite detection, return digest info instead of sending via stream
        if self.r#type == JobType::Generic
            && self.enable_overwrite_detection
            && !self.file_confirmed()
            && !self.file_is_waiting()
        {
            let digest = self.get_current_digest().await?;
            self.set_file_is_waiting(true);
            return Ok(Some(digest));
        }
        Ok(None)
    }

    pub fn read_block_ready(&self) -> bool {
        !self.paused
            && self.data_stream.is_some()
            && (self.r#type != JobType::Generic
                || !self.enable_overwrite_detection
                || self.file_confirmed())
    }

    #[inline]
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn set_paused(&mut self, paused: bool) {
        log::info!("id: {}, paused: {}", self.id, paused);
        self.paused = paused;
    }

    pub async fn read(&mut self) -> ResultType<Option<FileTransferBlock>> {
        if self.r#type == JobType::Generic {
            if self.enable_overwrite_detection && !self.file_confirmed() {
                return Ok(None);
            }
        }

        let file_num = self.file_num as usize;
        let name = match &self.data_source {
            DataSource::FilePath(p) => {
                if file_num >= self.files.len() {
                    self.data_stream.take();
                    return Ok(None);
                };
                if self.files.len() == 1 && self.files[file_num].name.is_empty() {
                    p.file_name()
                        .map(|p| p.to_str().unwrap_or(""))
                        .unwrap_or("")
                } else {
                    &self.files[file_num].name
                }
            }
            DataSource::MemoryCursor(..) => "",
        };
        self.block_buffer.clear();
        if self.block_buffer.capacity() < FILE_BLOCK_BYTES {
            self.block_buffer.reserve(2 * FILE_BLOCK_BYTES);
        }
        loop {
            match self
                .data_stream
                .as_mut()
                .ok_or(anyhow!("data stream is None"))?
                .read_block(&mut self.block_buffer)
                .await
            {
                Err(err) => {
                    self.file_num += 1;
                    self.data_stream = None;
                    self.file_confirmed = false;
                    self.file_is_waiting = false;
                    return Err(err.into());
                }
                Ok(n) => {
                    if n == 0 || self.block_buffer.len() == FILE_BLOCK_BYTES {
                        break;
                    }
                }
            }
        }
        let offset = self.block_buffer.len();
        let mut buf = self.block_buffer.split_to(offset).freeze();
        let mut compressed = false;
        if offset == 0 {
            if matches!(self.data_source, DataSource::MemoryCursor(_)) {
                self.data_stream.take();
                return Ok(None);
            }
            self.file_num += 1;
            self.data_stream = None;
            self.file_confirmed = false;
            self.file_is_waiting = false;
        } else {
            self.finished_size += offset as u64;
            if matches!(self.data_source, DataSource::FilePath(_)) && !is_compressed_file(name)
                && try_compression(&mut self.compression_skip, &buf)
            {
                (buf, compressed) = tokio::task::spawn_blocking(move || {
                    let tmp = compress(&buf);
                    if !tmp.is_empty() && tmp.len() < buf.len() {
                        (Bytes::from(tmp), true)
                    } else {
                        (buf, false)
                    }
                }).await?;
                self.compression_skip = if !compressed && offset == FILE_BLOCK_BYTES { 7 } else { 0 };
            }
            self.transferred += buf.len() as u64;
        }
        Ok(Some(FileTransferBlock {
            id: self.id,
            file_num: file_num as _,
            data: buf,
            compressed,
            ..Default::default()
        }))
    }

    // Only for generic job and file stream
    async fn send_current_digest(&mut self, stream: &mut Stream) -> ResultType<()> {
        let (last_modified, file_size) = self.get_current_digest().await?;
        let mut msg = Message::new();
        let mut resp = FileResponse::new();
        resp.set_digest(FileTransferDigest {
            id: self.id,
            file_num: self.file_num,
            last_modified,
            file_size,
            is_resume: self.is_resume,
            ..Default::default()
        });
        msg.set_file_response(resp);
        stream.send(&msg).await?;
        log::info!(
            "id: {}, file_num: {}, digest message is sent. waiting for confirm. msg: {:?}",
            self.id,
            self.file_num,
            msg
        );
        Ok(())
    }

    pub fn set_overwrite_strategy(&mut self, overwrite_strategy: Option<bool>) {
        self.default_overwrite_strategy = overwrite_strategy;
    }

    pub fn default_overwrite_strategy(&self) -> Option<bool> {
        self.default_overwrite_strategy
    }

    pub fn set_file_confirmed(&mut self, file_confirmed: bool) {
        log::info!("id: {}, file_confirmed: {}", self.id, file_confirmed);
        self.file_confirmed = file_confirmed;
        self.file_skipped = false;
    }

    pub fn set_file_is_waiting(&mut self, file_is_waiting: bool) {
        self.file_is_waiting = file_is_waiting;
    }

    #[inline]
    pub fn file_is_waiting(&self) -> bool {
        self.file_is_waiting
    }

    #[inline]
    pub fn file_confirmed(&self) -> bool {
        self.file_confirmed
    }

    /// Indicating whether the last file is skipped
    #[inline]
    pub fn file_skipped(&self) -> bool {
        self.file_skipped
    }

    /// Indicating whether the whole task is skipped
    #[inline]
    pub fn job_skipped(&self) -> bool {
        self.file_skipped() && self.files.len() == 1
    }

    /// Check whether the job is completed after `read` returns `None`
    /// This is a helper function which gives additional lifecycle when the job reads `None`.
    /// If returns `true`, it means we can delete the job automatically. `False` otherwise.
    ///
    /// [`Note`]
    /// Conditions:
    /// 1. Files are not waiting for confirmation by peers.
    #[inline]
    pub fn job_completed(&self) -> bool {
        // has no error, Condition 2
        !self.enable_overwrite_detection || (!self.file_confirmed && !self.file_is_waiting)
    }

    /// Get job error message, useful for getting status when job had finished
    pub fn job_error(&self) -> Option<String> {
        if self.job_skipped() {
            return Some("skipped".to_string());
        }
        None
    }

    pub fn set_file_skipped(&mut self) -> bool {
        log::debug!("skip file {} in job {}", self.file_num, self.id);
        self.data_stream.take();
        self.set_file_confirmed(false);
        self.set_file_is_waiting(false);
        self.file_num += 1;
        self.file_skipped = true;
        true
    }

    async fn set_stream_offset(&mut self, file_num: usize, offset: u64) {
        if file_num >= self.files.len() {
            return;
        }
        if self.opened_source {
            if let Some(DataStream::FileStream(file)) = self.data_stream.as_mut() {
                if offset <= self.total_size && file.seek(std::io::SeekFrom::Start(offset)).await.is_ok() {
                    self.finished_size += offset;
                }
            }
            return;
        }
        if let DataSource::FilePath(p) = &self.data_source {
            let entry = &self.files[file_num];
            let Some(path) = self.resolve_entry_path(p, &entry.name) else {
                return;
            };
            let file_path = get_string(&path);
            let download_path = format!("{}.download", &file_path);
            let digest_path = format!("{}.digest", &file_path);

            let mut f = if Path::new(&download_path).exists() && Path::new(&digest_path).exists() {
                // If both download and digest files exist, seek (writer) to the offset
                // NOTE: same as write path: best-effort symlink validation happened earlier,
                // but this reopen remains TOCTOU-prone by design for now.
                match OpenOptions::new()
                    .create(true)
                    .write(true)
                    .open(&download_path)
                    .await
                {
                    Ok(f) => f,
                    Err(e) => {
                        log::warn!("Failed to open file {}: {}", download_path, e);
                        return;
                    }
                }
            } else if Path::new(&file_path).exists() {
                // If `file_path` exists, seek (reader) to the offset
                match File::open(&file_path).await {
                    Ok(f) => f,
                    Err(e) => {
                        log::warn!("Failed to open file {}: {}", file_path, e);
                        return;
                    }
                }
            } else {
                log::warn!(
                    "File {} not found, cannot seek to offset {}",
                    file_path,
                    offset
                );
                return;
            };
            if f.seek(std::io::SeekFrom::Start(offset)).await.is_ok() {
                self.data_stream = Some(DataStream::FileStream(f));
                // The existing prefix advances completion without crossing the connection.
                self.finished_size += offset;
            }
        }
    }

    pub async fn confirm(&mut self, r: &FileTransferSendConfirmRequest) -> bool {
        if self.file_num() != r.file_num {
            // This branch will always be hit if:
            // 1. `confirm()` is called in `ui_cm_interface.rs`
            // 2. Not resuming
            //
            // It is ok. Because `confirm()` in `ui_cm_interface.rs` is only used for resuming.
            log::info!("file num truncated, ignoring");
        } else {
            match r.union {
                Some(file_transfer_send_confirm_request::Union::Skip(s)) => {
                    if s {
                        self.set_file_skipped();
                    } else {
                        self.set_file_confirmed(true);
                    }
                }
                Some(file_transfer_send_confirm_request::Union::OffsetBlk(offset)) => {
                    self.set_file_confirmed(true);
                    // If offset is greater than 0, we need to seek to the offset
                    if offset > 0 {
                        self.set_stream_offset(r.file_num as usize, offset as u64)
                            .await;
                    }
                }
                _ => {}
            }
        }
        true
    }

    #[inline]
    pub fn gen_meta(&self) -> TransferJobMeta {
        TransferJobMeta {
            id: self.id,
            remote: self.remote.to_string(),
            to: self.data_source.to_meta(),
            file_num: self.file_num,
            show_hidden: self.show_hidden,
            is_remote: self.is_remote,
        }
    }
}

#[inline]
pub fn new_error<T: std::string::ToString>(id: i32, err: T, file_num: i32) -> Message {
    let mut resp = FileResponse::new();
    resp.set_error(FileTransferError {
        id,
        error: err.to_string(),
        file_num,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn new_dir(id: i32, path: String, files: Vec<FileEntry>) -> Message {
    let mut resp = FileResponse::new();
    resp.set_dir(FileDirectory {
        id,
        path,
        entries: files,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn new_block(block: FileTransferBlock) -> Message {
    let mut resp = FileResponse::new();
    resp.set_block(block);
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn new_send_confirm(r: FileTransferSendConfirmRequest) -> Message {
    let mut msg_out = Message::new();
    let mut action = FileAction::new();
    action.set_send_confirm(r);
    msg_out.set_file_action(action);
    msg_out
}

#[inline]
pub fn new_receive(
    id: i32,
    path: String,
    file_num: i32,
    files: Vec<FileEntry>,
    total_size: u64,
) -> Message {
    let mut action = FileAction::new();
    action.set_receive(FileTransferReceiveRequest {
        id,
        path,
        files,
        file_num,
        total_size,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_action(action);
    msg_out
}

#[inline]
pub fn new_send(
    id: i32,
    r#type: JobType,
    path: String,
    file_num: i32,
    include_hidden: bool,
) -> Message {
    log::info!("new send: {}, id: {}", path, id);
    let mut action = FileAction::new();
    let t: file_transfer_send_request::FileType = r#type.into();
    action.set_send(FileTransferSendRequest {
        id,
        path,
        include_hidden,
        file_num,
        file_type: t.into(),
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_action(action);
    msg_out
}

#[inline]
pub fn new_done(id: i32, file_num: i32) -> Message {
    let mut resp = FileResponse::new();
    resp.set_done(FileTransferDone {
        id,
        file_num,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn remove_job(id: i32, jobs: &mut Vec<TransferJob>) -> Option<TransferJob> {
    jobs.iter()
        .position(|x| x.id() == id)
        .map(|index| jobs.remove(index))
}

#[inline]
pub fn get_job(id: i32, jobs: &mut [TransferJob]) -> Option<&mut TransferJob> {
    jobs.iter_mut().find(|x| x.id() == id)
}

#[inline]
pub fn get_job_immutable(id: i32, jobs: &[TransferJob]) -> Option<&TransferJob> {
    jobs.iter().find(|x| x.id() == id)
}

async fn init_jobs(jobs: &mut Vec<TransferJob>, stream: &mut hbb_common::Stream) -> ResultType<()> {
    for job in jobs.iter_mut() {
        if job.is_last_job || job.paused {
            continue;
        }
        if let Err(err) = job.init_data_stream(stream).await {
            stream
                .send(&new_error(job.id(), err, job.file_num()))
                .await?;
        }
    }
    Ok(())
}

pub async fn handle_read_jobs(
    jobs: &mut Vec<TransferJob>,
    stream: &mut hbb_common::Stream,
) -> ResultType<String> {
    handle_read_jobs_with_completion(jobs, stream, |_| {}).await
}

pub async fn handle_read_jobs_with_completion(
    jobs: &mut Vec<TransferJob>,
    stream: &mut hbb_common::Stream,
    mut completed: impl FnMut(&TransferJob),
) -> ResultType<String> {
    init_jobs(jobs, stream).await?;

    let mut job_log = Default::default();
    let mut finished = Vec::new();
    for job in jobs.iter_mut() {
        if job.is_last_job || job.paused {
            continue;
        }
        match job.read().await {
            Err(err) => {
                stream
                    .send(&new_error(job.id(), err, job.file_num()))
                    .await?;
            }
            Ok(Some(block)) => {
                stream.send(&new_block(block)).await?;
            }
            Ok(None) => {
                if job.job_completed() {
                    completed(job);
                    job_log = serialize_transfer_job(job, true, false, "");
                    finished.push(job.id());
                    match job.job_error() {
                        Some(err) => {
                            job_log = serialize_transfer_job(job, false, false, &err);
                            stream
                                .send(&new_error(job.id(), err, job.file_num()))
                                .await?
                        }
                        None => stream.send(&new_done(job.id(), job.file_num())).await?,
                    }
                } else {
                    // waiting confirmation.
                }
            }
        }
        // Break to handle jobs one by one.
        break;
    }
    for id in finished {
        let _ = remove_job(id, jobs);
    }
    Ok(job_log)
}

pub fn remove_all_empty_dir(path: &Path) -> ResultType<()> {
    let fd = read_dir(path, true)?;
    for entry in fd.entries.iter() {
        match entry.entry_type.enum_value() {
            Ok(FileType::Dir) => {
                remove_all_empty_dir(&path.join(&entry.name)).ok();
            }
            Ok(FileType::DirLink) | Ok(FileType::FileLink) => {
                std::fs::remove_file(path.join(&entry.name)).ok();
            }
            _ => {}
        }
    }
    std::fs::remove_dir(path).ok();
    Ok(())
}

#[inline]
pub fn remove_file(file: &str) -> ResultType<()> {
    validate_fs_path_argument(file, "file path")?;
    std::fs::remove_file(get_path(file))?;
    Ok(())
}

#[inline]
pub fn create_dir(dir: &str) -> ResultType<()> {
    validate_fs_path_argument(dir, "directory path")?;
    std::fs::create_dir_all(get_path(dir))?;
    Ok(())
}

#[inline]
pub fn rename_file(path: &str, new_name: &str) -> ResultType<()> {
    validate_fs_path_argument(path, "path")?;
    if new_name.is_empty() {
        bail!("new file name cannot be empty");
    }
    validate_file_name_no_traversal(new_name)?;
    let path = std::path::Path::new(&path);
    if path.exists() {
        let dir = path
            .parent()
            .ok_or(anyhow!("Parent directoy of {path:?} not exists"))?;
        let new_path = dir.join(&new_name);
        std::fs::rename(&path, &new_path)?;
        Ok(())
    } else {
        bail!("{path:?} not exists");
    }
}

#[inline]
pub fn transform_windows_path(entries: &mut Vec<FileEntry>) {
    for entry in entries {
        entry.name = entry.name.replace('\\', "/");
    }
}

pub enum DigestCheckResult {
    IsSame,
    NeedConfirm(FileTransferDigest),
    NoSuchFile,
}

#[inline]
pub fn is_write_need_confirmation(
    is_resume: bool,
    file_path: &str,
    digest: &FileTransferDigest,
) -> ResultType<DigestCheckResult> {
    let path = Path::new(file_path);
    let digest_file = format!("{}.digest", file_path);
    let download_file = format!("{}.download", file_path);
    if is_resume && Path::new(&digest_file).exists() && Path::new(&download_file).exists() {
        // If the digest file exists, it means the file was transferred before.
        // We can use the digest file to check whether the file is the same.
        if let Ok(content) = std::fs::read_to_string(digest_file) {
            if let Ok(local_digest) = serde_json::from_str::<FileDigest>(&content) {
                let is_identical = local_digest.modified == digest.last_modified
                    && local_digest.size == digest.file_size;
                if is_identical {
                    if let Ok(download_metadata) = std::fs::metadata(download_file) {
                        // Get the file size of the local file
                        // Only send confirmation if the file is not empty.
                        let transferred_size = download_metadata.len();
                        if transferred_size > 0 {
                            return Ok(DigestCheckResult::NeedConfirm(FileTransferDigest {
                                id: digest.id,
                                file_num: digest.file_num,
                                last_modified: digest.last_modified,
                                file_size: digest.file_size,
                                is_identical,
                                transferred_size,
                                ..Default::default()
                            }));
                        }
                    }
                }
            }
        }
    }

    if path.exists() && path.is_file() {
        let metadata = std::fs::metadata(path)?;
        let modified_time = metadata.modified()?;
        let remote_mt = Duration::from_secs(digest.last_modified);
        let local_mt = modified_time.duration_since(UNIX_EPOCH)?;
        // [Note]
        // We decide to give the decision whether to override the existing file to users,
        // which obey the behavior of the file manager in our system.
        let mut is_identical = false;
        if remote_mt == local_mt && digest.file_size == metadata.len() {
            is_identical = true;
        }
        Ok(DigestCheckResult::NeedConfirm(FileTransferDigest {
            id: digest.id,
            file_num: digest.file_num,
            last_modified: local_mt.as_secs(),
            file_size: metadata.len(),
            is_identical,
            ..Default::default()
        }))
    } else {
        // If the file does not exist, or the digest file and download file do not exist, we return NoSuchFile.
        Ok(DigestCheckResult::NoSuchFile)
    }
}

pub fn serialize_transfer_jobs(jobs: &[TransferJob]) -> String {
    let mut v = vec![];
    for job in jobs {
        let value = serde_json::to_value(job).unwrap_or_default();
        v.push(value);
    }
    serde_json::to_string(&v).unwrap_or_default()
}

pub fn serialize_transfer_job(job: &TransferJob, done: bool, cancel: bool, error: &str) -> String {
    let mut value = serde_json::to_value(job).unwrap_or_default();
    value["done"] = json!(done);
    value["cancel"] = json!(cancel);
    value["error"] = json!(error);
    serde_json::to_string(&value).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    struct TestTempDir {
        path: PathBuf,
    }

    impl TestTempDir {
        fn new(prefix: &str) -> Self {
            Self {
                path: unique_temp_dir(prefix),
            }
        }

        fn join(&self, path: &str) -> PathBuf {
            self.path.join(path)
        }
    }

    #[test]
    fn authorized_transfer_keeps_the_open_file_after_a_rename() {
        let dir = TestTempDir::new("pinned-source");
        std::fs::create_dir(&dir.path).unwrap();
        let path = dir.join("selected.zip");
        std::fs::write(&path, b"original").unwrap();
        let handle = std::fs::File::open(&path).unwrap();
        let mut job = TransferJob::from_open_file(1, ":quick-inbox/selected.zip".into(),
            path.clone(), handle, false).unwrap();
        std::fs::rename(&path, dir.join("old.zip")).unwrap();
        std::fs::write(&path, b"replaced").unwrap();
        assert!(!job.can_restore_from_path());
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            assert!(!job.open_data_stream().await.unwrap());
            job.set_stream_offset(0, 3).await;
            assert_eq!(&job.read().await.unwrap().unwrap().data[..], b"ginal");
        });
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!("{}_{}_{}", prefix, std::process::id(), timestamp))
    }

    fn new_file_entry(name: &str) -> FileEntry {
        let mut entry = FileEntry::new();
        entry.name = name.to_string();
        entry
    }

    fn new_validation_job(id: i32) -> TransferJob {
        TransferJob::new_write(
            id,
            JobType::Generic,
            "/fake/remote".to_string(),
            DataSource::FilePath(std::env::temp_dir().join(format!("rustdesk_validation_{id}"))),
            0,
            false,
            true,
            false,
        )
    }

    fn new_write_job(id: i32, download_dir: PathBuf, name: &str) -> ResultType<TransferJob> {
        let job = TransferJob::new_write(
            id,
            JobType::Generic,
            "/fake/remote".to_string(),
            DataSource::FilePath(download_dir),
            0,
            false,
            true,
            false,
        )
        .with_files(vec![new_file_entry(name)])?;
        Ok(job)
    }

    fn assert_err_contains(err: anyhow::Error, expected: &str) {
        assert!(
            err.to_string().contains(expected),
            "expected error containing '{}', got: {}",
            expected,
            err
        );
    }

    #[test]
    fn path_traversal_e2e_write_rejects_relative_escape() {
        let tmp_root = TestTempDir::new("rustdesk_e2e_relative");
        let downloads = tmp_root.join("downloads");
        std::fs::create_dir_all(&downloads).expect("create downloads dir");

        let err = new_write_job(1, downloads, "../traversal_proof.txt")
            .expect_err("relative path traversal must be rejected");
        assert_err_contains(err, "path traversal");
        assert!(!tmp_root.join("traversal_proof.txt").exists());
    }

    #[test]
    fn path_traversal_e2e_write_rejects_absolute_path() {
        let tmp_root = TestTempDir::new("rustdesk_e2e_absolute");
        let downloads = tmp_root.join("downloads");
        let absolute_target = tmp_root.join("fake_ssh").join("authorized_keys");
        std::fs::create_dir_all(&downloads).expect("create downloads dir");

        let err = new_write_job(2, downloads, &absolute_target.to_string_lossy())
            .expect_err("absolute path must be rejected");
        assert_err_contains(err, "absolute path");
        assert!(!absolute_target.exists());
    }

    #[test]
    #[cfg_attr(windows, ignore = "requires symlink privilege to create test symlink")]
    fn path_traversal_e2e_write_rejects_symlink_escape() {
        let tmp_root = TestTempDir::new("rustdesk_e2e_symlink");
        let downloads = tmp_root.join("downloads");
        let outside = tmp_root.join("outside");
        let escaped_target = outside.join("escape.txt");
        std::fs::create_dir_all(&downloads).expect("create downloads dir");
        std::fs::create_dir_all(&outside).expect("create outside dir");

        let symlink_path = downloads.join("link");
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&outside, &symlink_path).expect("create symlink for test");
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::symlink_dir;
            symlink_dir(&outside, &symlink_path).expect("create directory symlink for test");
        }

        let err = new_write_job(3, downloads, "link/escape.txt")
            .expect_err("symlink traversal must be rejected");
        assert_err_contains(err, "symlink");
        assert!(!escaped_target.exists());
    }

    #[test]
    fn set_files_allows_single_empty_name_for_single_file_transfer() {
        let mut job = new_validation_job(101);
        assert!(job.set_files(vec![new_file_entry("")]).is_ok());
    }

    #[test]
    fn set_files_rejects_empty_name_in_multi_file_transfer() {
        let mut job = new_validation_job(102);
        let err = job
            .set_files(vec![new_file_entry(""), new_file_entry("ok.txt")])
            .expect_err("empty name in multi-file transfer must be rejected");
        assert_err_contains(err, "empty file name");
    }

    #[test]
    fn set_files_rejects_null_byte_name() {
        let mut job = new_validation_job(103);
        let err = job
            .set_files(vec![new_file_entry("bad\0name.txt")])
            .expect_err("null byte in file name must be rejected");
        assert_err_contains(err, "null bytes");
    }

    #[test]
    fn set_files_rejects_mixed_entries_when_one_is_traversal() {
        let mut job = new_validation_job(104);
        let err = job
            .set_files(vec![
                new_file_entry("safe/file.txt"),
                new_file_entry("../../escape.txt"),
            ])
            .expect_err("any traversal entry must reject the full file list");
        assert_err_contains(err, "path traversal");
    }

    #[cfg(windows)]
    #[test]
    fn set_files_rejects_unc_absolute_path() {
        let mut job = new_validation_job(105);
        let err = job
            .set_files(vec![new_file_entry("\\\\server\\share\\payload.txt")])
            .expect_err("UNC absolute path must be rejected");
        assert_err_contains(err, "absolute path");
    }

    #[cfg(not(windows))]
    #[test]
    fn set_files_allows_backslash_prefixed_name_on_unix() {
        let mut job = new_validation_job(105);
        assert!(job
            .set_files(vec![new_file_entry("\\\\server\\share\\payload.txt")])
            .is_ok());
    }

    #[test]
    fn remove_file_rejects_empty_path() {
        let err = remove_file("").expect_err("empty file path must be rejected");
        assert_err_contains(err, "cannot be empty");
    }

    #[test]
    fn remove_file_rejects_null_byte_path() {
        let err = remove_file("bad\0path").expect_err("null byte path must be rejected");
        assert_err_contains(err, "null bytes");
    }

    #[test]
    fn create_dir_rejects_empty_path() {
        let err = create_dir("").expect_err("empty directory path must be rejected");
        assert_err_contains(err, "cannot be empty");
    }

    #[test]
    fn create_dir_rejects_null_byte_path() {
        let err = create_dir("bad\0path").expect_err("null byte path must be rejected");
        assert_err_contains(err, "null bytes");
    }

    #[test]
    fn rename_file_rejects_invalid_new_name() {
        let tmp_root = TestTempDir::new("rustdesk_rename_invalid");
        let src = tmp_root.join("source.txt");
        std::fs::create_dir_all(&tmp_root.path).expect("create temp dir");
        std::fs::write(&src, b"content").expect("create source file");

        let src_str = src.to_string_lossy().to_string();

        let err_empty =
            rename_file(&src_str, "").expect_err("empty new file name must be rejected");
        assert_err_contains(err_empty, "cannot be empty");

        let err_traversal = rename_file(&src_str, "../escape.txt")
            .expect_err("traversal new file name must be rejected");
        assert_err_contains(err_traversal, "path traversal");

        let err_null = rename_file(&src_str, "bad\0name.txt")
            .expect_err("null byte in new file name must be rejected");
        assert_err_contains(err_null, "null bytes");

        #[cfg(windows)]
        {
            let err_abs = rename_file(&src_str, "C:\\Windows\\Temp\\payload.txt")
                .expect_err("absolute new file name must be rejected");
            assert_err_contains(err_abs, "absolute path");
        }
        #[cfg(not(windows))]
        {
            let err_abs = rename_file(&src_str, "/tmp/payload.txt")
                .expect_err("absolute new file name must be rejected");
            assert_err_contains(err_abs, "absolute path");
        }
    }

    #[test]
    fn rename_file_accepts_valid_new_name() {
        let tmp_root = TestTempDir::new("rustdesk_rename_ok");
        let src = tmp_root.join("rename_src.txt");
        let dst = tmp_root.join("renamed.txt");
        std::fs::create_dir_all(&tmp_root.path).expect("create temp dir");
        std::fs::write(&src, b"content").expect("create source file");

        let src_str = src.to_string_lossy().to_string();
        rename_file(&src_str, "renamed.txt").expect("rename should succeed");

        assert!(!src.exists());
        assert!(dst.exists());
    }

    #[cfg(windows)]
    #[test]
    fn set_files_rejects_windows_drive_absolute_path() {
        let mut job = new_validation_job(106);
        let err = job
            .set_files(vec![new_file_entry("C:\\Windows\\Temp\\payload.txt")])
            .expect_err("drive-letter absolute path must be rejected");
        assert_err_contains(err, "absolute path");
    }

    #[cfg(windows)]
    #[test]
    fn set_files_rejects_windows_verbatim_drive_absolute_path() {
        let mut job = new_validation_job(1061);
        let err = job
            .set_files(vec![new_file_entry(r"\\?\C:\Windows\Temp\x.txt")])
            .expect_err("verbatim drive absolute path must be rejected");
        assert_err_contains(err, "absolute path");
    }

    #[test]
    fn dedup_name_keeps_extension_and_differs() {
        let dir = TestTempDir::new("dedup_name");
        std::fs::create_dir_all(&dir.path).expect("create temp dir");
        let original = dir.join("report.pdf");
        std::fs::write(&original, b"old").expect("seed collision");
        let deduped = dedup_with_timestamp(&original);
        let name = deduped.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.starts_with("report-"), "stem preserved: {name}");
        assert!(name.ends_with(".pdf"), "extension preserved: {name}");
        assert_ne!(deduped, original);
        // A free variant is returned even when the first timestamp shape is taken.
        std::fs::write(&deduped, b"first").expect("take the first variant");
        let second = dedup_with_timestamp(&original);
        assert_ne!(second, deduped);
    }

    #[tokio::test]
    async fn read_block_ready_waits_for_each_files_confirmation() {
        let dir = TestTempDir::new("confirmed_read");
        std::fs::create_dir_all(&dir.path).unwrap();
        for name in ["first.zip", "second.zip"] {
            std::fs::write(dir.join(name), b"payload").unwrap();
        }
        let mut job = TransferJob::new_read(
            7,
            JobType::Generic,
            String::new(),
            DataSource::FilePath(dir.path.clone()),
            0,
            false,
            false,
            true,
        )
        .unwrap();

        for _ in 0..2 {
            assert!(!job.read_block_ready());
            assert!(job.init_data_stream_for_cm().await.unwrap().is_some());
            assert!(!job.read_block_ready());
            assert!(job.read().await.unwrap().is_none());
            job.set_file_confirmed(true);
            assert!(job.read_block_ready());
            assert_eq!(job.read().await.unwrap().unwrap().data.as_ref(), b"payload");
            assert!(job.read_block_ready());
            assert!(job.read().await.unwrap().unwrap().data.is_empty());
        }
        assert!(!job.read_block_ready());
        assert!(job.init_data_stream_for_cm().await.unwrap().is_none());
        assert!(!job.read_block_ready());
    }

    #[test]
    fn compression_sampling_restarts_on_text_short_blocks_and_periodic_probe() {
        let mut skip = 7;
        let mut bytes: Vec<_> = (0..FILE_BLOCK_BYTES).map(|i| i as u8).collect();
        for _ in 0..7 { assert!(!try_compression(&mut skip, &bytes)); }
        assert!(try_compression(&mut skip, &bytes));
        skip = 7;
        assert!(try_compression(&mut skip, &bytes[..1024]));
        bytes[FILE_BLOCK_BYTES / 2..].fill(b'a');
        assert!(try_compression(&mut skip, &bytes));
    }

    #[tokio::test]
    #[ignore = "throughput measurement with a synthetic 64 MiB file"]
    async fn file_block_benchmark() {
        let dir = TestTempDir::new("block_bench");
        std::fs::create_dir_all(&dir.path).unwrap();
        let mut data = vec![0u8; 64 << 20];
        let mut seed = 0x9e3779b9u32;
        for chunk in data.chunks_exact_mut(4) {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            chunk.copy_from_slice(&seed.to_le_bytes());
        }
        std::fs::write(dir.join("synthetic.bin"), &data).unwrap();
        // Alternate the order to avoid attributing a warm file cache to either policy.
        for order in 0..8 {
            let adaptive = matches!(order % 4, 1 | 2);
            let mut job = TransferJob::new_read(7, JobType::Generic, String::new(),
                DataSource::FilePath(dir.path.clone()), 0, false, false, false).unwrap();
            job.init_data_stream_for_cm().await.unwrap();
            let start = std::time::Instant::now();
            for expected in data.chunks(FILE_BLOCK_BYTES) {
                if !adaptive { job.compression_skip = 0; }
                let block = job.read().await.unwrap().unwrap();
                assert!(!block.compressed);
                assert_eq!(&block.data[..], expected);
            }
            println!("file block read + encode + verify adaptive={adaptive}: {:.1} MiB/s", 64.0 / start.elapsed().as_secs_f64());
        }
    }

    #[tokio::test]
    async fn compressed_receive_reuses_storage_and_commits_only_valid_bytes() {
        let dir = TestTempDir::new("compressed_bounds");
        let mut job = TransferJob::new_write(1, JobType::Generic, "".into(),
            DataSource::FilePath(dir.path.clone()), 0, false, false, false);
        job.set_files(vec![new_file_entry("test.data")]).unwrap();
        let block = |raw: &[u8]| FileTransferBlock {
            id: 1, file_num: 0, compressed: true, data: compress(raw).into(), ..Default::default()
        };
        let mut expected = vec![0xab; FILE_BLOCK_BYTES];
        let first = block(&expected);
        let tail = block(b"tail");
        let wire = first.data.len() + tail.data.len();
        job.write(first).await.unwrap();
        let ptr = job.block_buffer.as_ptr();
        job.write(tail).await.unwrap();
        assert_eq!(job.block_buffer.as_ptr(), ptr);
        expected.extend_from_slice(b"tail");
        assert!(job.write(block(&vec![1; FILE_BLOCK_BYTES + 1])).await.is_err());
        assert_eq!(job.finished_size, expected.len() as u64);
        assert_eq!(job.transferred, wire as u64);
        job.finish_write().await.unwrap();
        assert!(std::fs::read(dir.join("test.data")).unwrap() == expected);
    }

    #[tokio::test]
    #[ignore = "file receive throughput including worker handoff and disk writes"]
    async fn compressed_file_receive_benchmark() {
        let dir = TestTempDir::new("compressed_receive");
        let mut job = TransferJob::new_write(1, JobType::Generic, "".into(),
            DataSource::FilePath(dir.path.clone()), 0, false, false, false);
        job.set_files(vec![new_file_entry("compressed.data")]).unwrap();
        let raw: Vec<_> = (0..FILE_BLOCK_BYTES).map(|i| (i % 251) as u8).collect();
        let data = Bytes::from(compress(&raw));
        let start = std::time::Instant::now();
        for _ in 0..512 {
            job.write(FileTransferBlock { id: 1, file_num: 0, compressed: true,
                data: data.clone(), ..Default::default() }).await.unwrap();
        }
        job.finish_write().await.unwrap();
        let elapsed = start.elapsed().as_secs_f64();
        let bytes = std::fs::read(dir.join("compressed.data")).unwrap();
        assert_eq!(bytes.len(), 512 * raw.len());
        assert!(bytes.chunks(raw.len()).all(|chunk| chunk == raw));
        println!("compressed_receive_mib_s={:.1}", 64.0 / elapsed);
    }

    #[tokio::test]
    async fn paused_read_job_keeps_its_offset_for_resume() {
        // A paused upload must not restart: the open file cursor is the resume point, and the
        // peer's write job is still waiting for the very next block.
        let dir = TestTempDir::new("paused_read");
        std::fs::create_dir_all(&dir.path).unwrap();
        let data: Vec<u8> = (0..300 * 1024).map(|i| (i % 251) as u8).collect();
        // A compressed extension keeps `read` from compressing and changing the byte layout.
        std::fs::write(dir.join("big.zip"), &data).unwrap();
        let mut job = TransferJob::new_read(
            7,
            JobType::Generic,
            String::new(),
            DataSource::FilePath(dir.path.clone()),
            0,
            false,
            false,
            false,
        )
        .unwrap();
        assert!(job.init_data_stream_for_cm().await.unwrap().is_none());

        let first = job.read().await.unwrap().expect("first block");
        assert_eq!(first.data.as_ref(), &data[..128 * 1024]);
        job.set_paused(true);
        assert!(!job.read_block_ready());
        job.set_paused(false);
        assert!(job.read_block_ready());

        let second = job.read().await.unwrap().expect("second block");
        assert_eq!(second.data.as_ref(), &data[128 * 1024..256 * 1024]);
        let rest = job.read().await.unwrap().expect("last block");
        assert_eq!(rest.data.as_ref(), &data[256 * 1024..]);
    }

    #[tokio::test]
    async fn quick_transfer_collision_lands_timestamped_not_overwritten() {
        // The DragTo-semantic promise: dropping a file that already exists at the receiver
        // never overwrites and never asks; a second, timestamped copy arrives instead.
        let dir = TestTempDir::new("quick_dedup");
        std::fs::create_dir_all(&dir.path).expect("create temp dir");
        let existing = dir.join("notes.txt");
        std::fs::write(&existing, b"original").expect("seed the collision");

        let mut job = TransferJob::new_write(
            7,
            JobType::Generic,
            "".to_string(),
            DataSource::FilePath(dir.path.clone()),
            0,
            false,
            false,
            false, // no overwrite detection: the headless sender cannot answer it
        );
        job.auto_dedup = true;
        job.set_files(vec![new_file_entry("notes.txt")])
            .expect("valid file list");

        let mut block = FileTransferBlock::new();
        block.id = 7;
        block.file_num = 0;
        block.data = Bytes::from_static(b"new content");
        job.write(block).await.expect("write the block");
        let received_path = job.current_receive_path().expect("record actual receive destination");
        job.finish_write().await.expect("finish received file");

        assert_eq!(
            std::fs::read(&existing).expect("original survives"),
            b"original",
            "the pre-existing file must not be touched"
        );
        // Exactly one timestamped arrival exists, carrying the new content.
        let mut arrivals: Vec<_> = std::fs::read_dir(&dir.path)
            .expect("read inbox")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().starts_with("notes-"))
                    .unwrap_or(false)
            })
            .collect();
        arrivals.sort();
        assert_eq!(arrivals.len(), 1, "one timestamped copy: {arrivals:?}");
        assert_eq!(received_path, arrivals[0]);
        assert_eq!(
            std::fs::read(&arrivals[0]).expect("read arrival"),
            b"new content"
        );
    }

    #[tokio::test]
    async fn quick_resume_validates_the_prefix_and_lands_beside_a_collision() {
        for change_source in [false, true] {
            let dir = TestTempDir::new("quick_resume");
            std::fs::create_dir_all(&dir.path).unwrap();
            let source = dir.join("source.zip");
            let target = dir.join("target.zip");
            let mut bytes = vec![42u8; FILE_BLOCK_BYTES + 1024];
            std::fs::write(&source, &bytes).unwrap();
            std::fs::write(&target, b"keep").unwrap();
            let sender = || TransferJob::new_read(8, JobType::Generic, ":quick-inbox/target.zip".into(),
                DataSource::FilePath(source.clone()), 0, false, false, true).unwrap();
            let receiver = |job: &TransferJob| {
                let mut out = TransferJob::new_write(8, JobType::Generic, String::new(),
                    DataSource::FilePath(target.clone()), 0, false, false, true);
                out.set_files(job.files().clone()).unwrap();
                out.quick_resume_owner = Some("verified-source-key".into());
                out.auto_dedup = true;
                out
            };
            let digest = FileTransferDigest { id: 8, file_size: bytes.len() as u64, last_modified: 100, ..Default::default() };
            let mut send = sender();
            let mut receive = receiver(&send);
            send.init_data_stream_for_cm().await.unwrap();
            let first = receive.offer_quick_resume(digest.clone()).await.unwrap();
            let ack = send.confirm_quick_source(&first).await.unwrap();
            receive.accept_quick_offset(0, ack.quick_offset()).await.unwrap();
            receive.write(send.read().await.unwrap().unwrap()).await.unwrap();
            if let Some(DataStream::FileStream(file)) = &mut receive.data_stream { file.flush().await.unwrap(); }
            drop(receive);
            drop(send);
            if change_source {
                bytes[0] = 7;
                std::fs::write(&source, &bytes).unwrap();
            }
            let mut send = sender();
            let mut receive = receiver(&send);
            send.init_data_stream_for_cm().await.unwrap();
            let offer = receive.offer_quick_resume(digest).await.unwrap();
            assert_eq!(offer.transferred_size, FILE_BLOCK_BYTES as u64);
            let ack = send.confirm_quick_source(&offer).await.unwrap();
            assert_eq!(ack.quick_offset(), if change_source { 0 } else { FILE_BLOCK_BYTES as u64 });
            receive.accept_quick_offset(0, ack.quick_offset()).await.unwrap();
            while let Some(block) = send.read().await.unwrap() { receive.write(block).await.unwrap(); }
            receive.finish_write().await.unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), b"keep");
            let (number, path) = receive.finalized_destination().unwrap();
            assert_eq!(*number, 0);
            assert_ne!(path, &target);
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
    }

    #[tokio::test]
    async fn quick_transfer_fresh_name_lands_as_itself() {
        let dir = TestTempDir::new("quick_plain");
        let mut job = TransferJob::new_write(
            8,
            JobType::Generic,
            "".to_string(),
            DataSource::FilePath(dir.path.clone()),
            0,
            false,
            false,
            false,
        );
        job.auto_dedup = true;
        job.set_files(vec![new_file_entry("fresh.txt")])
            .expect("valid file list");
        let mut block = FileTransferBlock::new();
        block.id = 8;
        block.file_num = 0;
        block.data = Bytes::from_static(b"hello");
        job.write(block).await.expect("write the block");
        job.finish_write().await.expect("finish received file");
        assert_eq!(
            std::fs::read(dir.join("fresh.txt")).expect("read arrival"),
            b"hello"
        );
    }

    #[tokio::test]
    async fn finalization_reports_destination_errors_and_retains_download() {
        let dir = TestTempDir::new("finalize_error");
        let mut job = TransferJob::new_write(9, JobType::Generic, "".into(),
            DataSource::FilePath(dir.path.clone()), 0, false, false, false);
        job.set_files(vec![new_file_entry("file.bin")]).unwrap();
        job.write(FileTransferBlock { id: 9, file_num: 0,
            data: Bytes::from_static(b"complete bytes"), ..Default::default() }).await.unwrap();
        std::fs::create_dir(dir.join("file.bin")).unwrap();
        assert!(job.finish_write().await.is_err());
        assert_eq!(std::fs::read(dir.join("file.bin.download")).unwrap(), b"complete bytes");
    }

    #[tokio::test]
    async fn switching_files_flushes_the_previous_file_before_reusing_the_handle() {
        let dir = TestTempDir::new("finalize_multi");
        let mut job = TransferJob::new_write(10, JobType::Generic, "".into(),
            DataSource::FilePath(dir.path.clone()), 0, false, false, false);
        job.set_files(vec![new_file_entry("a.bin"), new_file_entry("b.bin")]).unwrap();
        for number in 0..2 {
            job.write(FileTransferBlock { id: 10, file_num: number,
                data: Bytes::from_static(b"payload"), ..Default::default() }).await.unwrap();
        }
        assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), b"payload");
        job.finish_write().await.unwrap();
        assert_eq!(std::fs::read(dir.join("b.bin")).unwrap(), b"payload");
    }

    #[test]
    fn inbox_marker_is_not_a_portable_path() {
        // The marker's safety property: it cannot be mistaken for (or resolved as) a directory
        // on any supported platform, so a receiver can always tell "named the inbox" from
        // "named a path" before anything touches the filesystem.
        assert!(QUICK_INBOX.starts_with(':'));
        assert!(!QUICK_INBOX.contains('/') && !QUICK_INBOX.contains('\\'));
    }
}
