//! The local diagnosis and MCP surface, started with the client (task 23 ①).
//!
//! It lives in `base` and is started from the tray path rather than from `core_main` because
//! it must start exactly when the user-facing client starts. The service process must not open a
//! second listener in its own session, and a user who hides the tray still deserves the surface.
//!
//! Loopback only, port 9876 with backoff, one listener per user session. A failure to bind is
//! logged and the client carries on: a diagnosis surface that could prevent the product from
//! starting would be worse than not having one.

use log::{info, warn};

/// Starts the surface on a background thread. Called once at client startup.
pub fn spawn() {
    align_data_dir_with_app_name();
    std::thread::spawn(|| match nearlink_mcp::http::bind_local(nearlink_mcp::MCP_PORT, 10) {
        Ok((listener, port)) => {
            info!("agent face listening on http://127.0.0.1:{port}");
            if let Err(error) = nearlink_mcp::http::serve_on(listener) {
                warn!("agent face stopped: {error}");
            }
        }
        Err(error) => warn!("agent face could not bind a loopback port: {error}"),
    });
}

pub fn policy_directory() -> std::path::PathBuf {
    align_data_dir_with_app_name();
    nearlink_strategy::data_dir()
}

/// Use the same probes and the same revocable grant as the user's local agent face.
pub fn network_diagnosis() -> Result<serde_json::Value, String> {
    use nearlink_mcp::diagnosis::{diagnose, WindowsSource};
    align_data_dir_with_app_name();
    serde_json::to_value(diagnose(&WindowsSource)).map_err(|e| e.to_string())
}

pub fn tune_network(request: &serde_json::Value) -> Result<serde_json::Value, String> {
    align_data_dir_with_app_name();
    let permitted = nearlink_mcp::auth::Authorization::load()
        .is_some_and(|grant| grant.permits("write_strategy"));
    apply_tuning(&nearlink_strategy::strategy_dir(), permitted, request)
}

fn apply_tuning(root: &std::path::Path, permitted: bool, request: &serde_json::Value)
    -> Result<serde_json::Value, String>
{
    use nearlink_strategy as strategy;
    use serde_json::json;
    if !permitted {
        return Err("authorization_required: write_strategy".into());
    }
    let args = request.as_object().ok_or("bad_args: expected an object")?;
    let now = strategy::now_iso8601();
    match (args.get("rule"), args.get("rollback_id")) {
        (Some(value), None) if args.len() == 1 => {
            let mut value = value.clone();
            let rule = value.as_object_mut().ok_or("bad_args: expected a rule")?;
            rule.insert("source".into(), json!("local_agent"));
            let rule: strategy::AdaptationRule = serde_json::from_value(value).map_err(|e| e.to_string())?;
            if rule.id.trim().is_empty() || rule.id.len() > 128 || rule.params.is_empty() {
                return Err("bad_args: specify a rule id and at least one parameter".into());
            }
            let before = strategy::load_strategy(strategy::StrategyParams::default(),
                &root.join(strategy::LAYERS_DIR_NAME), &strategy::environment(Vec::new(), false, None), &now);
            let written = strategy::write_adaptation(root, rule, &before.params, "agent:mcp", &now)
                .map_err(|e| e.to_string())?;
            Ok(json!({"status":"written","rule":written}))
        }
        (None, Some(id)) if args.len() == 1 => {
            let id = id.as_str().filter(|s| !s.trim().is_empty() && s.len() <= 128)
                .ok_or("bad_args: expected a rule id")?;
            let entry = strategy::rollback_adaptation(root, Some(id.into()), "agent:mcp", &now)
                .map_err(|e| e.to_string())?;
            Ok(json!({"status":if entry.is_some() {"rolled_back"} else {"no_change"},"entry":entry}))
        }
        _ => Err("bad_args: specify either rule or rollback_id".into()),
    }
}

/// One product directory for the user.
///
/// The strategy layers and the authorization file belong beside this application's own
/// configuration, not in a second directory named after a component the user never installed.
pub(crate) fn align_data_dir_with_app_name() {
    if std::env::var_os("NEARLINK_APP_NAME").is_some() {
        return;
    }
    let name = hbb_common::config::APP_NAME
        .read()
        .map(|name| name.clone())
        .unwrap_or_else(|_| "NearDesk".to_owned());
    std::env::set_var("NEARLINK_APP_NAME", name);
}

#[cfg(test)]
mod tests {
    #[test]
    fn tuning_needs_a_current_grant_and_records_the_actual_actor() {
        use serde_json::json;
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let temp = std::env::temp_dir().join(format!("neardesk-tuning-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&temp).unwrap();
        let root = temp.join("strategy");
        let rule = json!({"rule":{"id":"office","why":"manual","params":{"direct_timeout_ms":2000}}});
        assert!(super::apply_tuning(&root, false, &rule).unwrap_err().starts_with("authorization_required"));
        assert!(!root.exists());
        assert!(super::apply_tuning(&root, true, &json!({"rollback_id":""})).is_err());
        let result = super::apply_tuning(&root, true, &rule).unwrap();
        assert_eq!(result["status"], "written");
        assert_eq!(result["rule"]["id"], "office");
        let rollback = json!({"rollback_id":"office"});
        assert!(super::apply_tuning(&root, false, &rollback).is_err());
        assert_eq!(super::apply_tuning(&root, true, &rollback).unwrap()["status"], "rolled_back");
        assert_eq!(result["rule"]["entry"]["actor"], "agent:mcp");
        std::fs::remove_dir_all(temp).unwrap();
    }
    #[test]
    fn the_face_answers_the_manifest_on_a_loopback_port() {
        super::spawn();
        // Binding happens on the spawned thread, so a probe may run before it is ready.
        let mut answered = None;
        for _ in 0..40 {
            for port in nearlink_mcp::MCP_PORT..nearlink_mcp::MCP_PORT + 10 {
                if manifest_from(port).unwrap_or(false) {
                    answered = Some(port);
                    break;
                }
            }
            if answered.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            answered.is_some(),
            "the agent face must answer /agent-manifest.txt on a loopback port"
        );
    }

    fn manifest_from(port: u16) -> std::io::Result<bool> {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))?;
        let request = format!(
            "GET /agent-manifest.txt HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes())?;
        let mut response = String::new();
        stream.read_to_string(&mut response)?;
        Ok(response.contains("200") && response.contains("I am NearLink"))
    }

    #[test]
    fn the_app_name_comes_from_the_host_identity() {
        // The environment is process-wide, so assert the derivation rather than set it.
        let name = hbb_common::config::APP_NAME
            .read()
            .map(|name| name.clone())
            .unwrap_or_default();
        assert!(!name.is_empty());
    }
}
