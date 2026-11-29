//! A local developer can leave an issue for the central AI without installing an AI.
use super::project_files;
use crate::development::valid_name;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
const DIRECTORY: &str = ".neardesk-issues";
fn timestamp() -> Result<u64, String> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_millis() as u64)
}
fn file(root: &Path, action: &str, path: &str, extra: Value) -> Result<Value, String> {
    let mut args = json!({"project":"local","action":action,"path":path,"max_bytes":262144});
    if let (Some(args), Some(extra)) = (args.as_object_mut(), extra.as_object()) {
        args.extend(extra.clone());
    }
    project_files::execute(root, root, &args)
}
fn read(root: &Path, id: &str) -> Result<(Value, String), String> {
    valid_name(id)?;
    let result = file(root, "read", &format!("{DIRECTORY}/{id}.json"), json!({}))?;
    let bytes = hex::decode(result["data_hex"].as_str().ok_or("missing issue bytes")?)
        .map_err(|e| e.to_string())?;
    Ok((
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())?,
        result["sha256"]
            .as_str()
            .ok_or("missing issue hash")?
            .to_owned(),
    ))
}
fn roots(config: &Path, project: &str) -> Result<PathBuf, String> {
    valid_name(project)?;
    let raw = fs::read(config).map_err(|e| e.to_string())?;
    let value: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let controllers = value["development"]["controllers"]
        .as_object()
        .ok_or("no development projects configured")?;
    let mut roots = BTreeSet::new();
    for grant in controllers.values() {
        let p = &grant["embedded"]["projects"][project];
        if p["issues"] == true {
            let path = Path::new(p["workspace"].as_str().ok_or("missing project workspace")?);
            if !path.is_absolute() {
                return Err("project workspace must be absolute".into());
            }
            roots.insert(path.canonicalize().map_err(|e| e.to_string())?);
        }
    }
    if roots.len() != 1 {
        return Err("project issue workspace is missing or ambiguous".into());
    }
    roots
        .into_iter()
        .next()
        .ok_or_else(|| "missing project workspace".into())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    request_id: String,
    title: String,
    description: String,
    #[serde(default)]
    attachments: Vec<String>,
}
pub(crate) fn report(config: &Path, project: &str, source: &Path) -> Result<Value, String> {
    let bytes = fs::read(source).map_err(|e| e.to_string())?;
    if bytes.len() > 32 * 1024 {
        return Err("issue report exceeds 32 KiB".into());
    }
    let report: Report = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    valid_name(&report.request_id)?;
    if report.title.is_empty()
        || report.title.len() > 512
        || report.description.is_empty()
        || report.description.len() > 16 * 1024
        || report.attachments.len() > 16
    {
        return Err("issue needs a title and description; at most 16 attachment references".into());
    }
    for path in &report.attachments {
        super::project_files::parts(path)?;
    }
    let root = roots(config, project)?;
    if let Err(error) = file(&root, "mkdir", DIRECTORY, json!({})) {
        // Existing must be an actual granted directory, never a symlink.
        file(&root, "list", DIRECTORY, json!({})).map_err(|_| error)?;
    }
    let input = json!({"request_id":report.request_id,"project":project,"title":report.title,"description":report.description,"attachments":report.attachments});
    if let Ok((existing, _)) = read(&root, &report.request_id) {
        if existing["report"] == input {
            return Ok(existing);
        }
        return Err("issue request_id already belongs to another report".into());
    }
    let listing = file(&root, "list", DIRECTORY, json!({}))?;
    if listing["entries"].as_array().map_or(0, Vec::len) >= 256 {
        return Err("issue inbox full; archive resolved issues locally".into());
    }
    let record = json!({"report":input,"state":"open","created_ms":timestamp()?,"reply":null});
    file(
        &root,
        "write",
        &format!("{DIRECTORY}/{}.json", report.request_id),
        json!({"expected_sha256":"absent","data_hex":hex::encode(record.to_string())}),
    )?;
    Ok(record)
}
pub(crate) fn local_status(config: &Path, project: &str, id: &str) -> Result<Value, String> {
    read(&roots(config, project)?, id).map(|(record, _)| record)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    project: String,
    action: String,
    request_id: Option<String>,
    reply: Option<String>,
    state: Option<String>,
}
pub(super) fn respond(root: &Path, args: &Value) -> Result<Value, String> {
    let query: Query = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
    let _project = &query.project;
    if query.action == "list" {
        if !root
            .join(DIRECTORY)
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            return Ok(json!({"issues":[]}));
        }
        let listing = file(root, "list", DIRECTORY, json!({}))?;
        let mut issues = Vec::new();
        for item in listing["entries"]
            .as_array()
            .ok_or("missing issue entries")?
        {
            if let Some(id) = item["name"].as_str().and_then(|n| n.strip_suffix(".json")) {
                let (record, _) = read(root, id)?;
                issues.push(json!({"request_id":record["report"]["request_id"],"project":record["report"]["project"],"title":record["report"]["title"],"state":record["state"],"created_ms":record["created_ms"]}));
            }
            if issues.len() > 256 {
                return Err("issue inbox exceeds limit".into());
            }
        }
        return Ok(json!({"issues":issues}));
    }
    let id = query
        .request_id
        .as_deref()
        .ok_or("request_id is required")?;
    let (mut record, sha) = read(root, id)?;
    match query.action.as_str() {
        "read" => Ok(record),
        "reply" => {
            let reply = query.reply.ok_or("reply is required")?;
            if reply.is_empty() || reply.len() > 16 * 1024 {
                return Err("reply must contain 1..16384 bytes".into());
            }
            let state = query.state.as_deref().unwrap_or("open");
            if !["open", "working", "resolved"].contains(&state) {
                return Err("state must be open, working or resolved".into());
            }
            record["state"] = json!(state);
            record["reply"] = json!({"text":reply,"updated_ms":timestamp()?});
            file(
                root,
                "write",
                &format!("{DIRECTORY}/{id}.json"),
                json!({"expected_sha256":sha,"data_hex":hex::encode(record.to_string())}),
            )?;
            Ok(record)
        }
        _ => Err("unknown issue operation".into()),
    }
}
