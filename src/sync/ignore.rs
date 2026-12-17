//! `.sync-ignore`: which paths never enter the index, and therefore never sync.
//!
//! Syncthing's `.stignore` semantics, kept small: one pattern per line, `#` comments,
//! `*` and `?` wildcards matched against the `/`-separated relative path (and against the
//! file name alone, so `*.tmp` needs no leading `**/`). No negation, no regex — a sync
//! ignore list that can surprise its user is worse than a small one.

/// Loaded from `.sync-ignore` at the folder root when present.
#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct IgnoreRules {
    patterns: Vec<String>,
}

impl IgnoreRules {
    pub(super) fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    pub(super) fn validate(&self) -> std::io::Result<()> {
        use super::limits::{LEGACY_FILES as MAX_FILES, LEGACY_PATH_BYTES as MAX_PATH_BYTES, MAX_PATH_LEN};
        use std::io::{Error, ErrorKind::InvalidData};
        if self.patterns.len() > MAX_FILES {
            return Err(Error::new(InvalidData, format!("同步忽略规则超过 {MAX_FILES} 条的上限")));
        }
        if self.patterns.iter().any(|p| p.len() > MAX_PATH_LEN) {
            return Err(Error::new(InvalidData, format!("单条同步忽略规则超过 {MAX_PATH_LEN} 字节的上限")));
        }
        if self.patterns.iter().map(String::len).sum::<usize>() > MAX_PATH_BYTES {
            return Err(Error::new(InvalidData, format!("同步忽略规则总长度超过 {MAX_PATH_BYTES} 字节的上限")));
        }
        Ok(())
    }
    pub fn from_folder(root: &std::path::Path) -> std::io::Result<Self> {
        match std::fs::read_to_string(root.join(crate::sync::IGNORE_FILE)) {
            Ok(text) => Ok(Self::from_text(&text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    pub fn from_text(text: &str) -> Self {
        let patterns = text
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| l.to_string())
            .collect();
        Self { patterns }
    }

    /// Whether a `/`-separated relative path is ignored.
    pub fn is_ignored(&self, rel: &str) -> bool {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        self.patterns
            .iter()
            .any(|p| glob_match(p, rel) || glob_match(p, name))
    }

    /// A subtree skipped by the scanner must also be excluded on the receiving side.
    pub(super) fn excludes_path(&self, rel: &str) -> bool {
        !rel.is_empty()
            && !self.patterns.is_empty()
            && (self.is_ignored(rel)
                || rel
                    .match_indices('/')
                    .any(|(i, _)| self.is_ignored(&rel[..i])))
    }
}

/// Glob with `*` (any run, including `/`) and `?` (one char, not `/`). `*` crossing `/` is
/// deliberate: `docs*` ignoring `docs/inner/x` is the less surprising reading for the small
/// pattern language this file promises.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut wildcard = None;
    while ti < t.len() {
        if p.get(pi) == Some(&'*') {
            pi += 1;
            wildcard = Some((pi, ti));
        } else if p.get(pi).is_some_and(|&c| if c == '?' { t[ti] != '/' } else { c == t[ti] }) {
            pi += 1;
            ti += 1;
        } else if let Some((resume, start)) = wildcard {
            ti = start + 1;
            pi = resume;
            wildcard = Some((resume, ti));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(text: &str) -> IgnoreRules {
        IgnoreRules::from_text(text)
    }

    #[test]
    fn comments_and_blanks_are_not_patterns() {
        let r = rules("# a note\n\n*.tmp\n");
        assert_eq!(r.patterns.len(), 1);
    }

    #[test]
    fn name_pattern_matches_at_any_depth() {
        let r = rules("*.tmp");
        assert!(r.is_ignored("a.tmp"));
        assert!(r.is_ignored("deep/dir/b.tmp"));
        assert!(!r.is_ignored("a.tmpx"));
    }

    #[test]
    fn path_pattern_matches_whole_path() {
        let r = rules("build/*");
        assert!(r.is_ignored("build/x.obj"));
        assert!(!r.is_ignored("build"));
        assert!(!r.is_ignored("src/build/x.obj"));
    }

    #[test]
    fn star_crosses_directories() {
        let r = rules("docs*");
        assert!(r.is_ignored("docs/inner/x.md"));
        assert!(r.is_ignored("docs"));
    }

    #[test]
    fn question_mark_is_one_non_separator_char() {
        let r = rules("a?c");
        assert!(r.is_ignored("abc"));
        assert!(!r.is_ignored("a/c"));
        assert!(!r.is_ignored("ac"));
    }
}
