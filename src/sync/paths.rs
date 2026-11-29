//! Portable names for the sync protocol. The wire uses nonempty `/`-separated relative paths;
//! accepting Windows aliases on one host and treating them as ordinary names on another is unsafe.

use std::io;

pub(super) fn validate(rel: &str) -> io::Result<()> {
    use super::limits::{MAX_DEPTH, MAX_PATH_LEN};
    if rel.len() > MAX_PATH_LEN {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("同步路径超过 {MAX_PATH_LEN} 字节的上限")));
    }
    if rel.split('/').count() > MAX_DEPTH {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("同步路径超过 {MAX_DEPTH} 层的上限")));
    }
    if rel.is_empty()
        || rel.split('/').any(|part| {
            let base = part
                .split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            part.is_empty()
                || part == "."
                || part == ".."
                || part.ends_with(['.', ' '])
                || part
                    .chars()
                    .any(|c| c.is_control() || "\\:<>\"|?*".contains(c))
                || matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                || ((base.starts_with("COM") || base.starts_with("LPT"))
                    && matches!(
                        &base[3..],
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    ))
                || super::scan::is_reserved(part)
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid sync-relative path: {rel:?}"),
        ));
    }
    Ok(())
}

pub(super) fn is_link(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes junctions and other reparse points, not just symbolic links.
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_absolute_traversal_aliases_and_reserved_state_paths() {
        for path in [
            "",
            "/a",
            "\\a",
            "C:/a",
            "C:a",
            "//server/share/a",
            "a/../b",
            "./a",
            "a//b",
            "a\\b",
            "a/",
            "a.",
            "a ",
            "a:stream",
            "NUL.txt",
            "COM1",
            "LPT¹.txt",
            ".sync-ignore",
            ".SYNC-IGNORE",
            "a/.Sync-Ignore",
            "a.sync-partial-tag",
            "a.SYNC-PARTIAL-tag",
            ".folder.sync-index-agreed.json",
            ".folder.SYNC-INDEX-agreed.json",
        ] {
            assert!(validate(path).is_err(), "accepted {path:?}");
        }
        for path in ["文档/报告.txt", "a/b", "a..b", "COM10.txt", "normal.txt"] {
            assert!(validate(path).is_ok(), "rejected {path:?}");
        }
    }
}
