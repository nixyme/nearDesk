use crate::{files::opened_path, lock};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
const MAX_BYTES: usize = 256 * 1024;
const MAX_FILE: u64 = 256 * 1024 * 1024;

// Pin directories while operating. Linux resolves relative to directory descriptors;
// Windows holds ancestors without FILE_SHARE_DELETE and rejects reparse points.
struct Directory {
    path: PathBuf,
    _handles: Vec<File>,
}
impl Directory {
    fn open(root: &Path, parts: &[String]) -> Result<Self, String> {
        let mut handles = vec![open_dir(root)?];
        if opened_path(&handles[0]).map_err(|e| e.to_string())? != root {
            return Err("project root redirected".into());
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let mut path = PathBuf::from(format!("/proc/self/fd/{}", handles[0].as_raw_fd()));
            for part in parts {
                let file = open_dir(&path.join(part))?;
                path = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
                handles.push(file);
            }
            Ok(Self {
                path,
                _handles: handles,
            })
        }
        #[cfg(windows)]
        {
            let mut path = root.to_owned();
            for part in parts {
                path.push(part);
                handles.push(open_dir(&path)?);
            }
            Ok(Self {
                path,
                _handles: handles,
            })
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = parts;
            Err("project file operations require Windows or Linux".into())
        }
    }
}
fn open_dir(path: &Path) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::*;
        options
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_dir() {
        return Err("path is not a directory".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return Err("directory reparse points are not allowed".into());
        }
    }
    Ok(file)
}
pub(super) fn parts(value: &str) -> Result<Vec<String>, String> {
    if value.is_empty() || value == "." {
        return Ok(vec![]);
    }
    if value.starts_with(['/', '\\']) || value.contains([':', '\0']) {
        return Err("path must be relative to the project".into());
    }
    let normalized = value.replace('\\', "/");
    let parts: Vec<_> = normalized.split('/').map(str::to_owned).collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || p == "." || p == ".." || p.ends_with([' ', '.']))
    {
        return Err("invalid relative path component".into());
    }
    Ok(parts)
}
fn leaf(root: &Path, path: &str) -> Result<(Directory, String), String> {
    let mut parts = parts(path)?;
    let name = parts
        .pop()
        .ok_or("operation requires a file/directory below the project root")?;
    Ok((Directory::open(root, &parts)?, name))
}
fn open_file(path: &Path) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::*;
        options
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return Err("operation requires a regular file of at most 256 MiB".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return Err("file reparse points are not allowed".into());
        }
    }
    Ok(file)
}
fn digest(file: &mut File) -> Result<String, String> {
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 32768];
    let mut count = 0u64;
    loop {
        let n = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        count += n as u64;
        if count > MAX_FILE {
            return Err("file grew past limit".into());
        }
        hash.update(&buffer[..n]);
    }
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    Ok(hex::encode(hash.finalize()))
}
fn expected(path: &Path, expected: Option<&str>) -> Result<String, String> {
    let expected =
        expected.ok_or("existing files require expected_sha256 (or absent for a new file)")?;
    if expected == "absent" {
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok("absent".into()),
            Ok(_) => return Err("destination exists".into()),
            Err(e) => return Err(e.to_string()),
        }
    }
    if expected.len() != 64 || hex::decode(expected).is_err() {
        return Err("expected_sha256 must be a SHA-256 hex digest or absent".into());
    }
    let actual = digest(&mut open_file(path)?)?;
    if actual != expected.to_ascii_lowercase() {
        return Err("file changed: expected_sha256 mismatch".into());
    }
    Ok(actual)
}
struct Temporary {
    path: PathBuf,
}
impl Temporary {
    fn create(dir: &Path) -> Result<(Self, File), String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let path = dir.join(format!(
            ".neardesk-edit-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| e.to_string())?;
        Ok((Self { path }, file))
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_file(&self.path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                eprintln!("NearDesk temporary file cleanup: {e}");
            }
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    project: String,
    action: String,
    path: String,
    destination: Option<String>,
    expected_sha256: Option<String>,
    data_hex: Option<String>,
    #[serde(default)]
    offset: u64,
    #[serde(default = "size")]
    max_bytes: usize,
}
fn size() -> usize {
    8192
}
pub(super) fn execute(root: &Path, state: &Path, args: &Value) -> Result<Value, String> {
    let args: Args = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
    let _project = &args.project;
    if args.max_bytes == 0 || args.max_bytes > MAX_BYTES {
        return Err("max_bytes must be 1..262144".into());
    }
    let _lock = lock::acquire(&state.join(format!(
        "files-{}.lock",
        hex::encode(Sha256::digest(root.to_string_lossy().as_bytes()))
    )))?;
    if args.action == "list" {
        let dir = Directory::open(root, &parts(&args.path)?)?;
        let mut entries = Vec::new();
        for item in fs::read_dir(&dir.path).map_err(|e| e.to_string())? {
            let item = item.map_err(|e| e.to_string())?;
            let meta = fs::symlink_metadata(item.path()).map_err(|e| e.to_string())?;
            if entries.len() >= 4096 {
                return Err("directory has more than 4096 entries; narrow the path".into());
            }
            entries.push(json!({"name":item.file_name().to_string_lossy(),"directory":meta.is_dir(),"symlink":meta.file_type().is_symlink(),"size":meta.len()}));
        }
        return Ok(json!({"entries":entries}));
    }
    let (parent, name) = leaf(root, &args.path)?;
    let path = parent.path.join(name);
    match args.action.as_str() {
        "mkdir" => {
            fs::create_dir(&path).map_err(|e| e.to_string())?;
            Ok(json!({"created":true}))
        }
        "read" | "stat" => {
            let mut file = open_file(&path)?;
            let sha = digest(&mut file)?;
            let len = file.metadata().map_err(|e| e.to_string())?.len();
            if args.action == "stat" {
                return Ok(json!({"size":len,"sha256":sha}));
            }
            if args.offset > len {
                return Err("offset past end of file".into());
            }
            file.seek(SeekFrom::Start(args.offset))
                .map_err(|e| e.to_string())?;
            let mut bytes = Vec::new();
            file.take(args.max_bytes as u64)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            Ok(
                json!({"size":len,"sha256":sha,"offset":args.offset,"next_offset":args.offset+bytes.len() as u64,"data_hex":hex::encode(&bytes),"text":String::from_utf8_lossy(&bytes)}),
            )
        }
        "write" => {
            let encoded = args.data_hex.as_deref().ok_or("data_hex is required")?;
            if encoded.len() > MAX_BYTES * 2 {
                return Err("write exceeds 256 KiB; upload an artifact instead".into());
            }
            let bytes = hex::decode(encoded).map_err(|e| e.to_string())?;
            let before = expected(&path, args.expected_sha256.as_deref())?;
            let (temporary, mut file) = Temporary::create(&parent.path)?;
            file.write_all(&bytes)
                .and_then(|()| file.sync_all())
                .map_err(|e| e.to_string())?;
            drop(file);
            expected(&path, args.expected_sha256.as_deref())?;
            if before == "absent" {
                fs::hard_link(&temporary.path, &path).map_err(|e| e.to_string())?;
            } else {
                fs::rename(&temporary.path, &path).map_err(|e| e.to_string())?;
            }
            Ok(json!({"written":bytes.len(),"sha256":hex::encode(Sha256::digest(&bytes))}))
        }
        "remove" => {
            expected(&path, args.expected_sha256.as_deref())?;
            fs::remove_file(&path).map_err(|e| e.to_string())?;
            Ok(json!({"removed":true}))
        }
        "copy" | "move" => {
            if args.action == "move" {
                expected(&path, args.expected_sha256.as_deref())?;
            }
            let mut source = open_file(&path)?;
            let sha = digest(&mut source)?;
            if let Some(wanted) = &args.expected_sha256 {
                if wanted.to_ascii_lowercase() != sha {
                    return Err("source hash mismatch".into());
                }
            }
            let (dest_parent, dest_name) = leaf(
                root,
                args.destination
                    .as_deref()
                    .ok_or("destination is required")?,
            )?;
            let dest = dest_parent.path.join(dest_name);
            expected(&dest, Some("absent"))?;
            let (temporary, mut file) = Temporary::create(&dest_parent.path)?;
            let bytes = std::io::copy(
                &mut std::io::Read::by_ref(&mut source).take(MAX_FILE + 1),
                &mut file,
            )
            .map_err(|e| e.to_string())?;
            if bytes > MAX_FILE {
                return Err("source grew past limit".into());
            }
            file.sync_all().map_err(|e| e.to_string())?;
            drop(file);
            drop(source);
            if digest(&mut open_file(&temporary.path)?)? != sha {
                return Err("source changed during copy".into());
            }
            fs::hard_link(&temporary.path, &dest).map_err(|e| e.to_string())?;
            if args.action == "move" {
                expected(&path, args.expected_sha256.as_deref())?;
                fs::remove_file(&path)
                    .map_err(|e| format!("destination copied, source removal failed: {e}"))?;
            }
            Ok(json!({"bytes":bytes,"sha256":sha,"moved":args.action=="move"}))
        }
        _ => Err("unknown project file action".into()),
    }
}
