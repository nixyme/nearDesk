//! Configuration input for the transport host, before any plugins or settings are consulted.
//!
//! Missing input, an explicit empty mount list, and a failed read have different meanings. Keep
//! that distinction until the host builds its report; logging in the parser would lose it for
//! diagnostic callers. Parsing preserves the existing permissive mount-list format.

use std::{io, path::Path};

#[derive(Debug, Default)]
pub(super) struct RequestedComposition {
    pub names: Option<Vec<String>>,
    /// The whole file was rejected and the host will use its built-in composition.
    pub problem: Option<String>,
    /// Individual entries were ignored while the rest of the file remains in force.
    pub warnings: Vec<String>,
}

impl RequestedComposition {
    pub fn from_names(names: Option<Vec<String>>) -> Self {
        Self {
            names,
            ..Self::default()
        }
    }

    fn rejected(problem: String) -> Self {
        Self {
            problem: Some(problem),
            ..Self::default()
        }
    }

    fn from_read(contents: io::Result<String>) -> Self {
        let raw = match contents {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(error) => return Self::rejected(format!("could not be read: {error}")),
        };
        let value = match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(value) => value,
            Err(error) => return Self::rejected(format!("is not readable as JSON: {error}")),
        };
        match value.get("mount") {
            None => Self::default(),
            Some(serde_json::Value::Array(items)) => {
                let mut names = Vec::with_capacity(items.len());
                let mut warnings = Vec::new();
                for (index, item) in items.iter().enumerate() {
                    match item.as_str() {
                        Some(name) => names.push(name.to_owned()),
                        None => warnings.push(format!(
                            "mount[{index}] is not a string and was ignored"
                        )),
                    }
                }
                Self {
                    names: Some(names),
                    problem: None,
                    warnings,
                }
            }
            Some(other) => Self::rejected(format!(
                "`mount` must be an array of names, found {other}"
            )),
        }
    }
}

pub(super) fn load(path: &Path) -> RequestedComposition {
    let mut requested = RequestedComposition::from_read(std::fs::read_to_string(path));
    if let Some(problem) = &mut requested.problem {
        *problem = format!("{}: {problem}", path.display());
    }
    requested
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &str) -> RequestedComposition {
        RequestedComposition::from_read(Ok(raw.to_owned()))
    }

    #[test]
    fn missing_file_is_a_clean_default_but_an_unreadable_file_is_not() {
        let absent = RequestedComposition::from_read(Err(io::Error::from(io::ErrorKind::NotFound)));
        assert!(absent.names.is_none());
        assert!(absent.problem.is_none());

        let unreadable = RequestedComposition::from_read(Err(io::Error::from(
            io::ErrorKind::PermissionDenied,
        )));
        assert!(unreadable.names.is_none());
        assert!(unreadable.problem.is_some());
    }

    #[test]
    fn absent_mount_and_empty_mount_remain_distinct() {
        assert!(parse(r#"{"version":1}"#).names.is_none());
        let empty = parse(r#"{"version":1,"mount":[]}"#);
        assert_eq!(empty.names, Some(Vec::<String>::new()));
        assert!(empty.problem.is_none());
    }

    #[test]
    fn malformed_json_and_wrong_mount_shape_preserve_the_fallback_reason() {
        for raw in ["{", r#"{"mount":"nearlink"}"#, r#"{"mount":null}"#] {
            let requested = parse(raw);
            assert!(requested.names.is_none(), "{raw}");
            assert!(requested.problem.is_some(), "{raw}");
        }
    }

    #[test]
    fn bad_entries_do_not_discard_valid_names_or_hide_the_warning() {
        let requested = parse(r#"{"mount":["nearlink",false,"tcp-punch",null]}"#);
        assert_eq!(requested.names, Some(vec!["nearlink".to_owned(), "tcp-punch".to_owned()]));
        assert!(requested.problem.is_none());
        assert_eq!(requested.warnings.len(), 2);
        assert!(requested.warnings[0].contains("mount[1]"));
        assert!(requested.warnings[1].contains("mount[3]"));

        // An explicitly supplied list must never become the built-in set merely because all
        // its entries were malformed: the previous parser mounted nothing in this case.
        assert_eq!(parse(r#"{"mount":[false]}"#).names, Some(Vec::<String>::new()));
    }

    #[test]
    fn names_are_not_normalized_or_resolved_by_the_file_parser() {
        let requested = parse(r#"{"mount":["nearlink","NearLink","unknown","nearlink"]}"#);
        assert_eq!(
            requested.names,
            Some(vec![
                "nearlink".to_owned(),
                "NearLink".to_owned(),
                "unknown".to_owned(),
                "nearlink".to_owned(),
            ])
        );
        assert!(requested.warnings.is_empty());
    }

    #[test]
    fn legacy_fields_keep_the_existing_parsing_behavior() {
        // Version enforcement is a separate schema migration, not an incidental side effect
        // of extracting the loader. The transport parser historically read only `mount`.
        let requested = parse(r#"{"version":2,"note":"legacy input","mount":[]}"#);
        assert_eq!(requested.names, Some(Vec::<String>::new()));
        assert!(requested.problem.is_none());
    }
}
