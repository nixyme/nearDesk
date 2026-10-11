//! `.sync-ignore`: which paths never enter the index, and therefore never sync.
//!
//! Syncthing's `.stignore` semantics, kept small: one pattern per line, `#` comments,
//! `*` and `?` wildcards matched against the `/`-separated relative path (and against the
//! file name alone, so `*.tmp` needs no leading `**/`). No negation, no regex — a sync
//! ignore list that can surprise its user is worse than a small one.

/// Loaded from `.sync-ignore` at the folder root when present.
#[derive(Debug, Default, Clone)]
pub struct IgnoreRules {
    patterns: Vec<String>,
}

impl IgnoreRules {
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
}

/// Glob with `*` (any run, including `/`) and `?` (one char, not `/`). `*` crossing `/` is
/// deliberate: `docs*` ignoring `docs/inner/x` is the less surprising reading for the small
/// pattern language this file promises.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    matches_at(&p, 0, &t, 0)
}

fn matches_at(p: &[char], pi: usize, t: &[char], ti: usize) -> bool {
    let (mut pi, mut ti) = (pi, ti);
    loop {
        if pi == p.len() {
            return ti == t.len();
        }
        match p[pi] {
            '*' => {
                // try consuming 0..=n chars; recursion depth bounded by pattern length
                for skip in ti..=t.len() {
                    if matches_at(p, pi + 1, t, skip) {
                        return true;
                    }
                }
                return false;
            }
            '?' => {
                if ti == t.len() || t[ti] == '/' {
                    return false;
                }
                pi += 1;
                ti += 1;
            }
            c => {
                if ti == t.len() || t[ti] != c {
                    return false;
                }
                pi += 1;
                ti += 1;
            }
        }
    }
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
