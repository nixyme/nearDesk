use serde_json::{json, Value};
use std::{fs, io::{self, Read, Write}, path::{Path, PathBuf}};
use toml_edit::{Array, Document, Item, Table};

const MAX_CONFIG: u64 = 4 * 1024 * 1024;

pub(crate) fn install(client: &str) -> Result<Value, String> {
    let home = hbb_common::config::Config::get_home();
    let path = match client {
        "codex" => std::env::var_os("CODEX_HOME").map(PathBuf::from)
            .unwrap_or_else(|| home.join(".codex")).join("config.toml"),
        "cursor" => home.join(".cursor/mcp.json"),
        #[cfg(windows)]
        "claude-desktop" => PathBuf::from(std::env::var_os("APPDATA").ok_or("缺少应用数据目录")?)
            .join("Claude/claude_desktop_config.json"),
        #[cfg(target_os = "macos")]
        "claude-desktop" => home.join("Library/Application Support/Claude/claude_desktop_config.json"),
        _ => return Err("不支持此客户端".into()),
    };
    let server = &super::registration()?["server"];
    let changed = merge_file(&path, client, server)?;
    Ok(json!({"client":client, "changed":changed, "config":path, "reload_required":true}))
}

fn read(path: &Path) -> io::Result<Option<String>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !metadata.file_type().is_file() || metadata.len() > MAX_CONFIG {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut text = String::new();
    fs::File::open(path)?.take(MAX_CONFIG + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_CONFIG { return Err(io::ErrorKind::InvalidInput.into()); }
    Ok(Some(text))
}

fn merge_file(path: &Path, client: &str, server: &Value) -> Result<bool, String> {
    let parent = path.parent().filter(|p| p.is_absolute()).ok_or("无效的客户端配置路径")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let _lease = neardesk_update::Lease::acquire(&parent.join(".neardesk-registration.lock")).map_err(|e| e.to_string())?;
    let original = read(path).map_err(|e| e.to_string())?;
    let text = if client == "codex" {
        let mut doc: Document = original.as_deref().unwrap_or("").parse().map_err(|_| "Codex 配置格式无效")?;
        let servers = doc.entry("mcp_servers").or_insert(Item::Table(Table::new()))
            .as_table_like_mut().ok_or("mcp_servers 格式无效")?;
        let command = server["command"].as_str().ok_or("缺少 MCP 程序路径")?;
        let mut args = Array::new();
        for arg in server["args"].as_array().ok_or("缺少 MCP 参数")? {
            args.push(arg.as_str().ok_or("无效的 MCP 参数")?);
        }
        let entry = servers.entry("neardesk").or_insert(Item::Table(Table::new()))
            .as_table_like_mut().ok_or("现有 NearDesk 配置格式无效")?;
        // Keep per-server tool allowlists, disabled flags and timeouts when updating the launcher.
        for key in ["url", "http_headers", "env_http_headers", "bearer_token_env_var"] {
            entry.remove(key);
        }
        entry.insert("command", toml_edit::value(command));
        entry.insert("args", toml_edit::value(args));
        doc.to_string()
    } else {
        let mut doc: Value = serde_json::from_str(original.as_deref().unwrap_or("{}").trim_start_matches('\u{feff}'))
            .map_err(|_| "客户端配置 JSON 无效")?;
        let servers = doc.as_object_mut().ok_or("客户端配置格式无效")?
            .entry("mcpServers").or_insert_with(|| json!({})).as_object_mut().ok_or("mcpServers 格式无效")?;
        let entry = servers.entry("neardesk").or_insert_with(|| json!({})).as_object_mut()
            .ok_or("现有 NearDesk 配置格式无效")?;
        let mut updated = entry.clone();
        for key in ["url", "serverUrl", "headers"] { updated.remove(key); }
        if updated.contains_key("type") { updated.insert("type".into(), json!("stdio")); }
        for (key, value) in server.as_object().ok_or("无效的 MCP 启动信息")? {
            updated.insert(key.clone(), value.clone());
        }
        if updated == *entry { return Ok(false); }
        *entry = updated;
        serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())? + "\n"
    };
    if original.as_deref() == Some(&text) { return Ok(false); }
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    temp.write_all(text.as_bytes()).and_then(|_| temp.as_file().sync_all()).map_err(|e| e.to_string())?;
    if read(path).map_err(|e| e.to_string())? != original { return Err("配置已被修改，请重试".into()); }
    if original.is_some() {
        temp.persist(path).map_err(|e| e.error.to_string())?;
    } else {
        temp.persist_noclobber(path).map_err(|e| e.error.to_string())?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registration_keeps_other_servers_comments_and_invalid_files() {
        let dir = tempfile::tempdir().unwrap();
        let server = super::super::server_entry("D:\\A B\\NearDesk.exe", "D:\\配置.json", None);
        for (client, old) in [("codex", "# keep\n[mcp_servers.other]\ncommand = 'other'\n"),
                               ("cursor", r#"{"theme":"dark","mcpServers":{"other":{"command":"other"}}}"#)] {
            let path = dir.path().join(client);
            fs::write(&path, old).unwrap();
            assert!(merge_file(&path, client, &server).unwrap());
            assert!(!merge_file(&path, client, &server).unwrap());
            let actual = fs::read_to_string(&path).unwrap();
            assert!(actual.contains("other"));
            assert!(actual.contains(if client == "codex" { "# keep" } else { "dark" }));
            fs::write(&path, "{broken").unwrap();
            assert!(merge_file(&path, client, &server).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), "{broken");
        }
    }

    #[test]
    fn refreshing_the_launcher_keeps_disabled_tools_and_server_settings() {
        let dir = tempfile::tempdir().unwrap();
        let server = super::super::server_entry("NearDesk.exe", "controller.json", None);
        for (client, original) in [
            ("codex", "[mcp_servers.neardesk]\nurl = 'http://localhost'\nenabled = false\ndisabled_tools = ['neardesk_send_file']\n"),
            ("cursor", r#"{"mcpServers":{"neardesk":{"url":"http://localhost","disabled":true,"disabledTools":["neardesk_send_file"]}}}"#),
        ] {
            let path = dir.path().join(client);
            fs::write(&path, original).unwrap();
            assert!(merge_file(&path, client, &server).unwrap());
            let actual = fs::read_to_string(&path).unwrap();
            assert!(actual.contains("neardesk_send_file"));
            assert!(!actual.contains("localhost"));
            if client == "codex" {
                assert_eq!(actual.parse::<Document>().unwrap()["mcp_servers"]["neardesk"]["enabled"].as_bool(), Some(false));
            } else {
                assert_eq!(serde_json::from_str::<Value>(&actual).unwrap()["mcpServers"]["neardesk"]["disabled"], true);
            }
            assert!(!merge_file(&path, client, &server).unwrap());
        }
    }
}
