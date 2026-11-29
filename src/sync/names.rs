//! Reconcile spelling changes separately from file contents. Each rename preserves the object.
use super::journal::Object;
use super::workspace::{vault_mutation, Mode, Mutation, Request, WorkspacePeer};
use super::{mutation, scan::FolderIndex};
use hbb_common::{anyhow::anyhow, bail, ResultType};
use std::{collections::BTreeMap, fs, io, path::Path};

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn unique_names<'a>(names: impl Iterator<Item = &'a String>) -> BTreeMap<String, Option<&'a str>> {
    let mut unique = BTreeMap::new();
    for path in names {
        unique
            .entry(path.to_uppercase())
            .and_modify(|v| *v = None)
            .or_insert(Some(path.as_str()));
    }
    unique
}

// Concurrent spelling-only edits need the same winner whichever endpoint initiates.
// Resolve each component independently so a parent and a child can both be renamed.
fn prefer_left(mode: Mode, original: &str, left: &str, right: &str) -> bool {
    match mode {
        Mode::Send => true,
        Mode::Receive => false,
        Mode::Both if left == original => false,
        Mode::Both if right == original => true,
        Mode::Both => left <= right,
    }
}

pub(super) fn reconcile(
    request: &Request,
    local: &FolderIndex,
    remote: &FolderIndex,
    old: &mut FolderIndex,
    peer: &mut dyn WorkspacePeer,
) -> ResultType<bool> {
    let (Some(a), Some(b)) = (&local.observation, &remote.observation) else {
        return Ok(false);
    };
    if !a.safety_v2 || !b.safety_v2 {
        return Ok(false);
    }
    let (Some(old_a), Some(old_b)) = (&old.observation, &old.peer_observation) else {
        return Ok(false);
    };
    if !a.same_root(old_a) || !b.same_root(old_b) {
        bail!("同步目录或设备身份已改变");
    }
    // Fast path for the usual scan: only fold names when one endpoint has lost a known spelling.
    if !old_a
        .objects
        .keys()
        .any(|p| !a.objects.contains_key(p) || !b.objects.contains_key(p))
    {
        return Ok(false);
    }
    let left = unique_names(a.objects.keys());
    let right = unique_names(b.objects.keys());
    let previous = unique_names(old_a.objects.keys());
    let mut vaults = super::vault::repository_roots(old);
    vaults.extend(super::vault::repository_roots(local));
    vaults.extend(super::vault::repository_roots(remote));
    let in_vault = |p: &str| {
        vaults.contains("")
            || vaults.contains(p)
            || p.match_indices('/').any(|(i, _)| vaults.contains(&p[..i]))
    };
    let mut operations = Vec::new();
    let mut renamed = BTreeMap::new();
    for (fold, original) in previous {
        let Some(original) = original else { continue };
        let (Some(x), Some(y)) = (
            left.get(&fold).copied().flatten(),
            right.get(&fold).copied().flatten(),
        ) else {
            continue;
        };
        if in_vault(original)
            || in_vault(x)
            || in_vault(y)
            || !old_b.objects.contains_key(original)
            || local.files.contains_key(x) != remote.files.contains_key(y)
            || (x != original && a.objects.get(x) != old_a.objects.get(original))
            || (y != original && b.objects.get(y) != old_b.objects.get(original))
        {
            continue;
        }
        let original_leaf = split(original).1;
        let push = prefer_left(request.mode, original_leaf, split(x).1, split(y).1);
        let (from, to, observed) = if push { (y, x, b) } else { (x, y, a) };
        let (parent, leaf) = split(from);
        let target_leaf = split(to).1;
        if from != to
            && (a.objects.get(x) != old_a.objects.get(original)
                || b.objects.get(y) != old_b.objects.get(original))
        {
            continue;
        }
        if from != to && leaf != target_leaf {
            let target = if parent.is_empty() {
                target_leaf.to_owned()
            } else {
                format!("{parent}/{target_leaf}")
            };
            operations.push((
                push,
                from.to_owned(),
                target,
                observed.root,
                observed.objects[from],
            ));
        }
        if original != x || original != y {
            let final_path = original.split('/').zip(x.split('/')).zip(y.split('/'))
                .map(|((base, l), r)| if prefer_left(request.mode, base, l, r) { l } else { r })
                .collect::<Vec<_>>().join("/");
            if original != final_path {
                renamed.insert(original.to_owned(), final_path);
            }
        }
    }
    operations.sort_by_key(|(_, name, _, _, _)| std::cmp::Reverse(name.matches('/').count()));
    for (push, from, to, root_id, expected) in &operations {
        vault_mutation(
            peer,
            *push,
            &Mutation::RenameCase {
                root: if *push {
                    request.remote_root.clone()
                } else {
                    request.local_root.clone()
                },
                from: from.clone(),
                to: to.clone(),
                root_id: *root_id,
                expected: *expected,
            },
        )?;
    }
    for (from, to) in renamed {
        fn rekey<T>(map: &mut BTreeMap<String, T>, from: &str, to: &str) {
            if let Some(v) = map.remove(from) {
                map.insert(to.to_owned(), v);
            }
        }
        rekey(&mut old.files, &from, &to);
        rekey(&mut old.pending_missing, &from, &to);
        if old.vault_dirs.remove(&from) {
            old.vault_dirs.insert(to.clone());
        }
        for o in old.observation.iter_mut().chain(&mut old.peer_observation) {
            rekey(&mut o.objects, &from, &to);
            rekey(&mut o.modified, &from, &to);
            rekey(&mut o.pending_cursors, &from, &to);
            if o.local_children.remove(&from) { o.local_children.insert(to.clone()); }
        }
    }
    Ok(!operations.is_empty())
}

pub(super) fn rename_case(
    root: &str,
    from: &str,
    to: &str,
    root_id: Object,
    expected: Object,
) -> ResultType<()> {
    let (parent, leaf) = split(from);
    let (new_parent, new_leaf) = split(to);
    if parent != new_parent
        || leaf == new_leaf
        || leaf.to_uppercase() != new_leaf.to_uppercase()
        || super::journal::object(Path::new(root))? != root_id
    {
        bail!("invalid case-only rename");
    }
    let old = mutation::target(root, from)?;
    let new = mutation::target(root, to)?;
    let parent = old
        .parent()
        .ok_or_else(|| anyhow!("missing rename parent"))?;
    let (mut has_old, mut has_new) = (false, false);
    for entry in fs::read_dir(parent)? {
        let name = entry?.file_name();
        has_old |= name == leaf;
        has_new |= name == new_leaf;
    }
    if has_new {
        if !has_old && super::journal::object(&new)? == expected {
            return Ok(());
        }
        bail!("大小写改名目标已存在");
    }
    if !has_old || super::journal::object(&old)? != expected {
        bail!("大小写改名来源已改变");
    }
    rename_noreplace(&old, &new, expected)?;
    Ok(())
}

#[cfg(windows)]
fn rename_noreplace(from: &Path, to: &Path, expected: Object) -> io::Result<()> {
    use std::os::windows::{ffi::OsStrExt, io::AsRawHandle};
    use winapi::um::{
        fileapi::{SetFileInformationByHandle, FILE_RENAME_INFO},
        minwinbase::FileRenameInfo,
    };
    let file = super::journal::lock_file(from, expected)?;
    let name: Vec<u16> = to.as_os_str().encode_wide().collect();
    let bytes = std::mem::size_of::<FILE_RENAME_INFO>() + name.len() * 2;
    // FILE_RENAME_INFO ends in a variable-length, non-NUL-terminated UTF-16 name.
    let mut storage = vec![0usize; bytes.div_ceil(std::mem::size_of::<usize>())];
    let info = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    unsafe {
        (*info).FileNameLength = (name.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(name.as_ptr(), (*info).FileName.as_mut_ptr(), name.len());
        if SetFileInformationByHandle(
            file.as_raw_handle().cast(),
            FileRenameInfo,
            info.cast(),
            bytes as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
))]
fn rename_noreplace(from: &Path, to: &Path, _: Object) -> io::Result<()> {
    use hbb_common::libc;
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            1u32,
        )
    };
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
)))]
fn rename_noreplace(_: &Path, _: &Path, _: Object) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic case rename unavailable",
    ))
}
