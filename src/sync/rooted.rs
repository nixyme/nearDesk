//! Open a wire name one component at a time, relative to the selected directory.
use std::{fs::File, io, path::Path};

/// Start at the volume root so the configured directory itself cannot hide a junction.
/// Compare directory identities as the walk proceeds, including aliases of private stores.
pub(crate) fn open_agent_file(path: &Path, allowed: &[std::path::PathBuf], private: &[std::path::PathBuf])
    -> io::Result<(File, [u64; 3])> {
    use std::path::Component;
    let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
    if !path.is_absolute() || !allowed.iter().any(|root| root.is_absolute() && path.starts_with(root)) {
        return Err(denied());
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_))) {
        return Err(denied());
    }
    let anchor = path.ancestors().last().ok_or_else(denied)?;
    let relative = path.strip_prefix(anchor).map_err(|_| denied())?;
    let mut parts = relative.components().peekable();
    let mut parent = os::root(anchor)?;
    let mut walked = anchor.to_path_buf();
    let mut boundary = None;
    let protected: Vec<_> = private.iter().filter(|p| !p.as_os_str().is_empty())
        .filter_map(|p| match p.canonicalize().and_then(|p| super::journal::object(&p)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            result => Some(result),
        }).collect::<io::Result<_>>()?;
    while let Some(part) = parts.next() {
        let identity = handle_identity(&parent)?;
        if protected.contains(&identity) { return Err(denied()); }
        if allowed.contains(&walked) { boundary.get_or_insert(mount_id(&parent, identity.0)?); }
        if let Some(mount) = boundary {
            if mount_id(&parent, identity.0)? != mount { return Err(denied()); }
        }
        let Component::Normal(part) = part else { return Err(denied()) };
        let name = part.to_str().ok_or_else(denied)?;
        if name.contains(['/', '\\', ':']) || name.ends_with(['.', ' ']) { return Err(denied()); }
        if parts.peek().is_none() {
            let mount = boundary.ok_or_else(denied)?;
            let file = (Entry { parent, name: name.to_owned() }).read()?;
            let id = handle_identity(&file)?;
            if !file.metadata()?.is_file() || os::links(&file)? != 1 || mount_id(&file, id.0)? != mount {
                return Err(denied());
            }
            return Ok((file, [id.0, id.1, id.2]));
        }
        walked.push(part);
        parent = os::directory(&parent, name, false)?;
    }
    Err(denied())
}

fn handle_identity(file: &File) -> io::Result<super::journal::Object> {
    #[cfg(windows)]
    { super::journal::handle_object(file) }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        Ok(super::journal::Object(meta.dev(), meta.ino(), 0))
    }
}

fn mount_id(file: &File, volume: u64) -> io::Result<u64> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let _ = volume;
        // Same-filesystem bind mounts share st_dev, but have their own mount ID.
        let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
        info.lines().find_map(|line| line.strip_prefix("mnt_id:")?.trim().parse().ok())
            .ok_or_else(|| io::ErrorKind::InvalidData.into())
    }
    #[cfg(not(target_os = "linux"))]
    { let _ = file; Ok(volume) }
}

#[cfg(unix)]
#[path = "rooted/unix.rs"]
mod os;
#[cfg(windows)]
#[path = "rooted/windows.rs"]
mod os;

pub(super) struct Entry {
    pub(super) parent: File,
    pub(super) name: String,
}

impl Entry {
    pub(super) fn new(root: &Path, relative: &str, create_parents: bool) -> io::Result<Self> {
        super::paths::validate(relative)?;
        Self::walk(os::root(root)?, relative, create_parents)
    }

    pub(super) fn beneath(directory: &File, relative: &str, create_parents: bool) -> io::Result<Self> {
        super::paths::validate(relative)?;
        Self::walk(directory.try_clone()?, relative, create_parents)
    }

    /// Internal staging names are reserved on the wire and derived by the caller.
    pub(super) fn staging(root: &Path, partial: &Path, create_parents: bool) -> io::Result<Self> {
        let canonical = root.canonicalize()?;
        let relative = partial.strip_prefix(&canonical).or_else(|_| partial.strip_prefix(root)).map_err(|_| io::ErrorKind::InvalidInput)?;
        let parts = relative.components().map(|c| match c {
            std::path::Component::Normal(part) => part.to_str().ok_or(io::ErrorKind::InvalidInput),
            _ => Err(io::ErrorKind::InvalidInput),
        }).collect::<Result<Vec<_>, _>>()?;
        Self::walk(os::root(root)?, &parts.join("/"), create_parents)
    }

    fn walk(mut parent: File, path: &str, create: bool) -> io::Result<Self> {
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            if part.is_empty() || part == "." || part == ".." || part.contains(['/', '\\', ':', '\0']) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            if parts.peek().is_none() {
                return Ok(Self { parent, name: part.to_owned() });
            }
            parent = os::directory(&parent, part, create)?;
        }
        Err(io::ErrorKind::InvalidInput.into())
    }

    pub(super) fn read(&self) -> io::Result<File> { os::file(self, false, false) }
    pub(super) fn directory(&self, create: bool) -> io::Result<File> {
        os::directory(&self.parent, &self.name, create)
    }
    pub(super) fn partial(&self, create: bool) -> io::Result<File> {
        let file = os::file(self, true, create)?;
        if os::links(&file)? != 1 { return Err(io::Error::other("linked sync staging file")); }
        Ok(file)
    }
    pub(super) fn sized_partial(&self, size: u64) -> io::Result<File> {
        let file = self.partial(true)?;
        if file.metadata()?.len() != size {
            file.set_len(size)?;
        }
        Ok(file)
    }
    pub(super) fn replace(&self, verified: File, dest: &Self) -> io::Result<()> {
        os::replace(self, verified, dest)
    }
}

pub(super) fn read(root: &Path, relative: &str) -> io::Result<File> {
    Entry::new(root, relative, false)?.read()
}

