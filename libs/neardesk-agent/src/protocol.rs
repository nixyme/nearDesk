//! Wire revisions supported by the NearDesk stdio adapter.
use serde_json::{json, Value};

pub(crate) const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const CLIENT_KEY: &str = "io.modelcontextprotocol/clientInfo";
const SERVER_KEY: &str = "io.modelcontextprotocol/serverInfo";
pub(crate) const SUBSCRIPTION_KEY: &str = "io.modelcontextprotocol/subscriptionId";
// Application-defined error outside the ranges reserved by MCP and JSON-RPC.
pub(crate) const BUSY: i32 = -31999;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Revision {
    Nov2024,
    Jun2025,
    Nov2025,
    Jul2026,
}

pub(crate) const SUPPORTED: &[Revision] = &[
    Revision::Jul2026,
    Revision::Nov2025,
    Revision::Jun2025,
    Revision::Nov2024,
];

impl Revision {
    pub(crate) fn date(self) -> &'static str {
        match self {
            Self::Nov2024 => "2024-11-05",
            Self::Jun2025 => "2025-06-18",
            Self::Nov2025 => "2025-11-25",
            Self::Jul2026 => "2026-07-28",
        }
    }

    pub(crate) fn modern(self) -> bool {
        self == Self::Jul2026
    }

    pub(crate) fn result(self, mut response: Value) -> Value {
        if self.modern() {
            if let Some(result) = response.get_mut("result") {
                result["resultType"] = json!("complete");
                result["_meta"][SERVER_KEY] = server_info();
            }
        }
        response
    }
}

pub(crate) fn versions() -> Vec<&'static str> {
    SUPPORTED.iter().map(|r| r.date()).collect()
}

pub(crate) fn server_info() -> Value {
    json!({"name":"neardesk","version":env!("CARGO_PKG_VERSION")})
}

pub(crate) fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

pub(crate) fn unassociated_error(legacy: bool, code: i32, message: &str) -> Value {
    let mut response = json!({"jsonrpc":"2.0","error":{"code":code,"message":message}});
    if legacy {
        response["id"] = Value::Null;
    }
    response
}

pub(crate) fn valid_id(id: &Value) -> bool {
    id.is_string() || id.is_i64() || id.is_u64()
}

/// Invalid notifications have no response and must not affect an outstanding request.
pub(crate) fn cancelled_request(message: &Value) -> Option<&Value> {
    if message["jsonrpc"] != "2.0"
        || message["method"] != "notifications/cancelled"
        || message.get("id").is_some()
    {
        return None;
    }
    let params = message["params"].as_object()?;
    if params
        .get("reason")
        .is_some_and(|reason| !reason.is_string())
    {
        return None;
    }
    if let Some(meta) = params.get("_meta") {
        let meta = meta.as_object()?;
        if meta.get(SUBSCRIPTION_KEY).is_some_and(|id| !valid_id(id)) {
            return None;
        }
    }
    params.get("requestId").filter(|id| valid_id(id))
}

pub(crate) fn classify(message: &Value, legacy: Option<Revision>) -> Result<Revision, Value> {
    let id = message
        .get("id")
        .filter(|id| valid_id(id))
        .unwrap_or(&Value::Null);
    let invalid = |why| error(id, -32602, why);
    let meta = &message["params"]["_meta"];
    let current_request = message["method"] == "server/discover"
        || [VERSION_KEY, CAPABILITIES_KEY, CLIENT_KEY]
            .iter()
            .any(|key| meta.get(*key).is_some());
    if id.is_null() {
        return Err(unassociated_error(
            legacy.is_some() && !current_request,
            -32600,
            "Invalid JSON-RPC request ID",
        ));
    }
    if message["jsonrpc"] != "2.0" || !message["method"].is_string() {
        return Err(error(id, -32600, "Invalid JSON-RPC request"));
    }
    let params = &message["params"];
    if message.get("params").is_some() && !params.is_object() {
        return Err(invalid("params must be an object"));
    }
    if params.get("_meta").is_some() && !meta.is_object() {
        return Err(invalid("_meta must be an object"));
    }
    let method = message["method"].as_str().unwrap_or_default();
    if method.starts_with("notifications/") {
        return Err(error(id, -32600, "Notifications must omit the request ID"));
    }
    if current_request {
        let requested = meta[VERSION_KEY]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("Missing or invalid protocolVersion metadata"))?;
        if requested != Revision::Jul2026.date() {
            let mut reply = error(id, -32022, "Unsupported protocol version");
            reply["error"]["data"] = json!({"requested":requested,"supported":versions()});
            return Err(reply);
        }
        if !meta[CAPABILITIES_KEY].is_object() {
            return Err(invalid("Missing or invalid clientCapabilities metadata"));
        }
        if let Some(info) = meta.get(CLIENT_KEY) {
            if !info["name"].is_string() || !info["version"].is_string() {
                return Err(invalid("clientInfo must include a name and version"));
            }
        }
        return Ok(Revision::Jul2026);
    }
    if method == "initialize" {
        let version = params["protocolVersion"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("initialize requires protocolVersion"))?;
        if !params["capabilities"].is_object()
            || !params["clientInfo"]["name"].is_string()
            || !params["clientInfo"]["version"].is_string()
        {
            return Err(invalid(
                "initialize requires capabilities and clientInfo with name and version",
            ));
        }
        let selected = match version {
            "2024-11-05" | "2025-03-26" => Revision::Nov2024,
            "2025-06-18" => Revision::Jun2025,
            _ => Revision::Nov2025,
        };
        if legacy.is_some_and(|active| active != selected) {
            return Err(invalid(
                "A different legacy revision is already active on this stdio connection",
            ));
        }
        return Ok(selected);
    }
    legacy
        .or_else(|| (method == "ping").then_some(Revision::Nov2024))
        .ok_or_else(|| {
            invalid("Supply per-request protocol metadata or send legacy initialize first")
        })
}
