//! Keep the original vault inventory across interrupted publication and verify it before reuse.
use super::*;
use crate::sync::{ignore::IgnoreRules, protection::digest, scan};

fn contents(tree: &Path) -> ResultType<Option<FolderIndex>> {
    match fs::symlink_metadata(tree) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(meta) if crate::sync::paths::is_link(&meta) || !meta.is_dir() => {
            bail!("invalid vault root")
        }
        Ok(_) => (),
    }
    let mut index = scan::scan(tree, &IgnoreRules::default())?;
    if !index.unreadable.is_empty() {
        bail!("加密库历史版本有内容暂时无法读取，已停止校验");
    }
    if let Some(observed) = index.observation.take() {
        // A missing configuration file must not make empty ciphertext directories disappear from verification.
        index.vault_dirs.extend(
            observed
                .objects
                .into_keys()
                .filter(|p| !index.files.contains_key(p)),
        );
    }
    Ok(Some(index))
}

fn same_contents(a: &FolderIndex, b: &FolderIndex) -> bool {
    a.vault_dirs == b.vault_dirs
        && a.files.len() == b.files.len()
        && a.files.iter().all(|(p, e)| {
            b.files
                .get(p)
                .is_some_and(|v| v.size == e.size && v.blocks == e.blocks)
        })
}

fn subtree(root: &Path, relative: &str) -> ResultType<PathBuf> {
    Ok(if relative.is_empty() {
        root.to_owned()
    } else {
        apply::safe_join(root, relative)?
    })
}

fn legacy_generation(relative: &str, index: &FolderIndex) -> ResultType<String> {
    let prefix = if relative.is_empty() {
        String::new()
    } else {
        format!("{relative}/")
    };
    let files: Vec<_> = index
        .files
        .iter()
        .map(|(p, e)| (format!("{prefix}{p}"), e))
        .collect();
    let dirs: Vec<_> = index
        .vault_dirs
        .iter()
        .map(|p| format!("{prefix}{p}"))
        .collect();
    digest(&(relative, files, dirs))
}

pub fn vault(root: &Path, relative: &str, generation: &str) -> ResultType<()> {
    if generation.len() != 64 || !generation.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("invalid vault version");
    }
    let live = subtree(root, relative)?;
    let base = directory(root)?;
    let pointer = format!("vault-{generation}");
    let proof = format!("vault-inventory-{generation}");
    let records = base.join(".records");
    let saved = record(root, &pointer)?
        .map(|name| -> ResultType<PathBuf> {
            let name = std::str::from_utf8(&name)?;
            if !name.contains("-vault-")
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                bail!("无效的整库恢复记录");
            }
            let path = if relative.is_empty() {
                name.to_owned()
            } else {
                format!("{name}/{relative}")
            };
            Ok(apply::safe_join(&base, &path)?)
        })
        .transpose()?;
    let archive = saved.as_deref().map(contents).transpose()?.flatten();
    let seal = record(root, &proof)?;
    let expected = if let Some(hash) = &seal {
        let hash = std::str::from_utf8(hash)?;
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("无效的加密库清单摘要");
        }
        let index = scan::load_optional_index(&records, hash)?
            .ok_or_else(|| anyhow!("找不到原始加密库清单"))?;
        if digest(&index)? != hash {
            bail!("加密库恢复清单校验失败");
        }
        index
    } else if saved.is_some() {
        // Older receipts named only a directory. Bootstrap only from a tree matching the prior agreement.
        match archive.as_ref() {
            Some(index) if legacy_generation(relative, index)? == generation => index.clone(),
            _ => contents(&live)?
                .filter(|index| legacy_generation(relative, index).is_ok_and(|g| g == generation))
                .ok_or_else(|| anyhow!("旧版加密库归档与上次一致的清单不符，已保留现有文件"))?,
        }
    } else {
        contents(&live)?.ok_or_else(|| anyhow!("保存加密库旧版前目录已经消失"))?
    };
    if seal.is_none() {
        let hash = digest(&expected)?;
        scan::store_index(&records, &expected, &hash)?;
        remember(root, &proof, hash.as_bytes())?;
    }
    if archive
        .as_ref()
        .is_some_and(|index| same_contents(&expected, index))
    {
        return Ok(());
    }

    let repaired = snapshot(root, "vault", |dir| {
        let destination = dir.join(relative);
        fs::create_dir_all(&destination)?;
        for path in &expected.vault_dirs {
            fs::create_dir_all(destination.join(path))?;
        }
        for (path, entry) in &expected.files {
            let source = if archive
                .as_ref()
                .and_then(|index| index.files.get(path))
                .is_some_and(|e| e.size == entry.size && e.blocks == entry.blocks)
            {
                saved.as_deref().ok_or_else(|| anyhow!("缺少归档目录"))?
            } else {
                &live
            };
            copy_verified(source, path, entry, &destination.join(path))?;
        }
        let check = contents(&destination)?.ok_or_else(|| anyhow!("恢复目录已经消失"))?;
        if !same_contents(&check, &expected) {
            bail!("加密库恢复版本不完整");
        }
        if seal.is_none()
            && saved.is_none()
            && !contents(&live)?.is_some_and(|v| same_contents(&v, &expected))
        {
            bail!("加密库在保存可恢复版本时发生变化");
        }
        Ok(())
    })?;
    let name = repaired
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("invalid recovery name"))?;
    write_record(root, &pointer, name.as_bytes(), true)
}
