use anyhow::{bail, Result};
use chrono::{DateTime, Duration, Utc};
use nearlink_strategy::{privacy, JOURNAL_FILE_NAME, RECORDS_FILE_NAME};
use serde_json::{json, Value};
use std::{fs, io, path::{Path, PathBuf}};

fn optional_text(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() || meta.file_type().is_symlink() => bail!("Invalid diagnostic file"),
        Ok(_) => Ok(Some(fs::read_to_string(path)?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn knowledge_files(root: &Path) -> Result<Vec<PathBuf>> {
    let directory = root.join("knowledge");
    match fs::symlink_metadata(&directory) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => bail!("Invalid knowledge directory"),
        other => { other?; }
    }
    let mut paths = vec![];
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some((date, hash)) = name.to_str().and_then(|n| n.strip_suffix(".json")).and_then(|n| n.rsplit_once('-')) else { continue };
        if chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok() && hash.len() == 16
            && hash.bytes().all(|c| c.is_ascii_hexdigit()) && entry.file_type()?.is_file() {
            paths.push(entry.path());
        }
    }
    Ok(paths)
}

fn within_day(value: &Value, now: DateTime<Utc>) -> bool {
    value.as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .is_some_and(|t| t >= now - Duration::hours(24) && t <= now)
}

fn run(root: &Path, action: &str, now: DateTime<Utc>) -> Result<Value> {
    let strategy = root.join("strategy");
    match action {
        "enable" | "disable" => privacy::set_private_at(root, action == "enable")?,
        "summary" | "export" | "clear" => (),
        _ => bail!("Unknown privacy action"),
    }
    let _lock = privacy::lock_strategy(&strategy)?;
    let records_path = strategy.join(RECORDS_FILE_NAME);
    let journal_path = strategy.join(JOURNAL_FILE_NAME);
    let units = knowledge_files(root)?;
    if action == "clear" {
        for path in units.iter().chain([&records_path, &journal_path]) {
            match fs::remove_file(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                result => result?,
            }
        }
        return Ok(json!({"private":privacy::private_at(root),"records":0,"journal":0,"units":0}));
    }

    let records: Value = match optional_text(&records_path)? {
        Some(raw) => serde_json::from_str(&raw)?,
        None => json!({}),
    };
    let groups = records.as_object().ok_or_else(|| anyhow::anyhow!("Invalid strategy records"))?;
    let mut recent = 0;
    for group in groups.values() {
        for entry in group.as_object().ok_or_else(|| anyhow::anyhow!("Invalid technique records"))?.values() {
            recent += usize::from(within_day(&entry["last_seen_at"], now));
        }
    }
    let export = action == "export";
    let mut journal = vec![];
    let mut recent_journal = 0;
    if let Some(lines) = optional_text(&journal_path)? {
        for line in lines.lines().filter(|line| !line.trim().is_empty()) {
            let row: Value = serde_json::from_str(line)?;
            recent_journal += usize::from(within_day(&row["at"], now));
            if export { journal.push(row); }
        }
    }
    let mut knowledge = vec![];
    let mut recent_units = 0;
    for path in units {
        let updated = DateTime::<Utc>::from(fs::metadata(&path)?.modified()?);
        recent_units += usize::from(updated >= now - Duration::hours(24) && updated <= now);
        if export {
            if let Some(raw) = optional_text(&path)? {
                knowledge.push(serde_json::from_str::<Value>(&raw)?);
            }
        }
    }
    let mut result = json!({"private":privacy::private_at(root),"records":recent,"journal":recent_journal,"units":recent_units});
    if export {
        result["exported_at"] = json!(now.to_rfc3339());
        result["data"] = json!({"connection_records":records,"strategy_journal":journal,"knowledge":knowledge});
    }
    Ok(result)
}

pub fn query(action: &str) -> String {
    crate::agent_face::align_data_dir_with_app_name();
    run(&nearlink_strategy::data_dir(), action, Utc::now())
        .unwrap_or_else(|e| json!({"error":e.to_string()})).to_string()
}

pub fn diagnosis() -> String {
    use nearlink_mcp::diagnosis::{diagnose, WindowsSource};
    let result = diagnose(&WindowsSource);
    json!({
        "status": result.status,
        "has_public_ipv6": result.network_environment.has_public_ipv6,
        "blockers": result.blockers.iter().map(|b| &b.kind).collect::<Vec<_>>()
    }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counts_the_last_day_and_clears_only_the_user_visible_records() {
        let root = std::env::temp_dir().join(format!("nd-privacy-{}-{}", std::process::id(), Utc::now().timestamp_micros()));
        let dir = root.join("strategy");
        fs::create_dir_all(&dir).unwrap();
        let now = DateTime::parse_from_rfc3339("2026-12-08T10:00:00Z").unwrap().to_utc();
        fs::write(dir.join(RECORDS_FILE_NAME), r#"{"a":{"new":{"last_seen_at":"2026-12-08T09:00:00Z"},"old":{"last_seen_at":"2026-12-06T09:00:00Z"}}}"#).unwrap();
        fs::write(dir.join(JOURNAL_FILE_NAME), r#"{"at":"2026-12-08T10:00:00Z"}"#).unwrap();
        fs::write(dir.join("composition.json"), "{}").unwrap();
        let summary = run(&root, "enable", now).unwrap();
        assert_eq!(summary, json!({"private":true,"records":1,"journal":1,"units":0}));
        assert!(run(&root,"export",now).unwrap()["data"]["connection_records"]["a"]["old"].is_object());
        run(&root, "clear", now).unwrap();
        assert!(!dir.join(RECORDS_FILE_NAME).exists());
        assert!(!dir.join(JOURNAL_FILE_NAME).exists());
        assert!(dir.join("composition.json").exists());
        assert!(privacy::private_at(&root));
        assert_eq!(run(&root, "disable", now).unwrap()["private"], false);
        fs::remove_dir_all(root).unwrap();
    }
}
