//! Capability discovery describes this caller's client runtime, not a machine role.
use super::{resources, tools, Grant};
use serde_json::{json, Value};
use std::path::Path;

pub(super) fn read(directory: &Path, grant: &Grant, args: &Value) -> Result<Value, String> {
    let mut snapshot = resources::read(directory, grant, args)?;
    snapshot["api"] = json!({"namespace":"development","revision":1});
    snapshot["supported_operations"] = json!(tools::supported_operations());
    snapshot["authorization"] = json!({"scope":"caller","inventory":grant.inventory,
        "operation_rechecks_grant":true});
    snapshot["session_contract"] = json!({
        "owner":"client_runtime", "survives_connection_loss":true,
        "executor_restart":"completion_unknown", "automatic_action_retry":false,
        "request_id":"caller_scoped_idempotency", "output":"byte_cursor",
        "process_exit_is_device_verification":false
    });
    snapshot["delivery"] = json!({"provider":"builtin","requires_host_update":true});
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn discovery_cannot_promote_support_into_authority_or_hide_invalid_queries() {
        let grant = Grant::default();
        let result = read(Path::new("."), &grant, &json!({})).unwrap();
        assert_eq!(result["authorization"]["inventory"], false);
        assert_eq!(result["hardware_probed"], false);
        assert!(result["projects"].as_array().unwrap().is_empty());
        let definitions = tools::definitions();
        let names: BTreeSet<_> = definitions.iter().map(|d| d["name"].as_str().unwrap()).collect();
        let reported: BTreeSet<_> = result["supported_operations"].as_array().unwrap().iter()
            .map(|d| d["tool"].as_str().unwrap()).collect();
        assert_eq!(reported, names);
        assert_eq!(definitions.len(), names.len());
        assert!(read(Path::new("."), &grant, &json!({"project":"not-granted"})).is_err());
        assert!(read(Path::new("."), &grant, &json!({"unknown":true})).is_err());
        assert_eq!(result["delivery"]["requires_host_update"], true);
    }
}
