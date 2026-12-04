//! Public contracts for small host discovery results and durable receipts.
use serde_json::{json, Value};

#[derive(Clone, Copy)]
enum Kind {
    Text,
    Strings,
    List,
    Flag,
    Count,
}

impl Kind {
    fn schema(self) -> Value {
        match self {
            Self::Text => json!({"type":"string"}),
            Self::Strings => json!({"type":"array","items":{"type":"string"}}),
            Self::List => json!({"type":"array"}),
            Self::Flag => json!({"type":"boolean"}),
            Self::Count => json!({"type":"integer","minimum":0}),
        }
    }

    fn accepts(self, v: &Value) -> bool {
        match self {
            Self::Text => v.is_string(),
            Self::Strings => v.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
            Self::List => v.is_array(),
            Self::Flag => v.is_boolean(),
            Self::Count => v.as_u64().is_some(),
        }
    }
}

fn fields(name: &str) -> Option<&'static [(&'static str, Kind)]> {
    use Kind::*;
    Some(match name {
        "fleet_peers" => &[("peers", Strings), ("connectivity", Text)],
        "fleet_preflight" => &[
            ("peer", Text),
            ("status", Text),
            ("configuration", Text),
            ("agent_api", Text),
        ],
        "fleet_operation_status" | "fleet_upload_file" => {
            &[("operation_id", Text), ("state", Text), ("verified", Flag)]
        }
        "fleet_device_logs" => &[("peer", Text), ("request_id", Text), ("state", Text), ("phase", Text), ("transfer_verified", Flag)],
        "neardesk_host_status" => &[
            ("ok", Flag),
            ("configuration", Text),
            ("network_probed", Flag),
        ],
        "neardesk_catalog" => &[("schema_version", Count), ("areas", List)],
        "neardesk_mcp_status" => &[
            ("server_instance_id", Text),
            ("initialize_observed", Flag),
            ("tool_calls_observed", Count),
        ],
        _ => return None,
    })
}

pub(crate) fn describe(tool: &mut Value) {
    let name = tool["name"].as_str().unwrap_or_default();
    if name == "fleet_peers" {
        tool["description"] = json!("List explicitly configured Fleet executors. An empty list does not mean paired computers are offline or SSH is unavailable. Use neardesk_contacts to discover paired SSH contacts and neardesk_host_status to distinguish registration from connectivity and grants.");
    }
    let name = tool["name"].as_str().unwrap_or_default();
    let local_read = matches!(
        name,
        "fleet_peers"
            | "fleet_operation_status"
            | "neardesk_operations"
            | "neardesk_mcp_status"
            | "neardesk_catalog"
    );
    let read_only = local_read
        || matches!(
            name,
            "fleet_preflight" | "neardesk_host_status" | "fleet_hosts"
        );
    let fields = fields(name);
    if let Some(fields) = fields {
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();
        for &(key, kind) in fields {
            properties.insert(key.into(), kind.schema());
            required.push(key);
        }
        tool["outputSchema"] = json!({"type":"object","properties":properties,"required":required});
    }
    if read_only {
        tool["annotations"]["readOnlyHint"] = json!(true);
        tool["annotations"]["openWorldHint"] = json!(!local_read);
    }
}

pub(crate) fn structure(name: &str, result: &mut Value) {
    let Some(fields) = fields(name) else { return };
    let matches = |value: &Value| {
        value.is_object() && fields.iter().all(|(key, kind)| kind.accepts(&value[*key]))
    };
    if result.get("structuredContent").is_some_and(&matches) {
        return;
    }
    let value = result
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    if let Some(value) = value.filter(matches) {
        result["structuredContent"] = value;
        return;
    }
    if let Some(original) = result
        .as_object_mut()
        .and_then(|fields| fields.remove("structuredContent"))
    {
        if let Some(content) = result["content"].as_array_mut() {
            content.push(json!({"type":"text","text":original.to_string()}));
        }
    }
    if result["isError"] != true {
        result["isError"] = json!(true);
        if let Some(content) = result["content"].as_array_mut() {
            content.push(json!({"type":"text","text":"Result does not match the advertised output schema. Inspect the original receipt before retrying."}));
        }
    }
}
