//! Product discovery layered over the existing fleet dispatcher and client-owned stores.
use crate::protocol::{self, Revision};
use nearlink_fleet::agent::{Agent, AgentTools};
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock, atomic::{AtomicBool, AtomicU64, Ordering}};

const CATALOG: &str = "neardesk://catalog";
const AREAS: &[(&str, &str, &str)] = &[
    (
        "discovery",
        "发现",
        "Hosts, contacts, available operations and configured device relationships.",
    ),
    (
        "perception",
        "感知",
        "Conversation history, received files, events, output streams and snapshots.",
    ),
    (
        "action",
        "行动",
        "Commands, files, device sessions and asynchronous tasks.",
    ),
    (
        "coordination",
        "协调",
        "Resource occupancy and task ownership. Tasks acquire and release their own locks.",
    ),
    (
        "metadata",
        "元信息",
        "Versions, grants, provenance, completion evidence and operation history.",
    ),
];

fn area(name: &str) -> &'static str {
    match name {
        "neardesk_catalog" | "neardesk_ssh" | "neardesk_contacts" | "neardesk_host_status" | "neardesk_managed_hosts" | "neardesk_get_policy" | "neardesk_trusted_group" | "neardesk_pair_host" | "neardesk_host_permissions" | "neardesk_host_routes" | "fleet_peers" | "fleet_hosts"
        | "fleet_devices" | "fleet_projects" | "fleet_workflows" => "discovery",
        "neardesk_network_diagnosis" | "neardesk_sync_status"
        | "neardesk_inbox"
        | "neardesk_wait"
        | "neardesk_record"
        | "neardesk_attachment"
        | "fleet_observe"
        | "fleet_session_poll"
        | "fleet_job_read"
        | "fleet_job_list"
        | "fleet_job_status"
        | "fleet_task_status"
        | "fleet_read_file"
        | "fleet_list_dir"
        | "fleet_file_stat"
        | "fleet_snapshot" => "perception",
        "fleet_resources" | "neardesk_send_message" | "neardesk_post_progress" => "coordination",
        "neardesk_context" | "neardesk_workspace_operation"
        | "neardesk_mcp_status"
        | "fleet_preflight"
        | "neardesk_operations"
        | "fleet_operation_status"
        | "fleet_capabilities"
        | "fleet_update_state"
        | "fleet_release_status" | "neardesk_verify_host" => "metadata",
        "neardesk_set_policy" | "neardesk_bootstrap_host" | "neardesk_confirm_host" | "neardesk_set_host_permissions" | "neardesk_emergency_stop" | "neardesk_revoke_host" | "neardesk_rotate_host_keys" | "neardesk_rollback_host" | "neardesk_rotate_keys" => "action",
        "neardesk_distributed_pc_context" => "metadata",
        _ => "action",
    }
}

pub(crate) struct Surface {
    agent: Arc<Agent>,
    client: Option<Arc<dyn AgentTools>>,
    events: Option<crate::realtime::Session>,
    instance: String,
    legacy: OnceLock<Revision>,
    tools: OnceLock<Vec<Value>>,
    discovered: AtomicBool,
    listed: AtomicBool,
    calls: AtomicU64,
}

impl Surface {
    pub fn new(agent: impl Into<Arc<Agent>>, client: Option<Arc<dyn AgentTools>>) -> Self {
        Self {
            agent: agent.into(),
            client,
            events: None,
            instance: crate::diagnostics::instance(),
            legacy: OnceLock::new(),
            tools: OnceLock::new(),
            discovered: AtomicBool::new(false),
            listed: AtomicBool::new(false),
            calls: AtomicU64::new(0),
        }
    }

    pub fn with_events(mut self, source: Arc<dyn crate::InboxSource>) -> Self {
        self.events = Some(crate::realtime::Session::new(source));
        let _ = self.tools.take();
        self
    }

    pub fn events(&self) -> Option<&crate::realtime::Session> {
        self.events.as_ref()
    }

    fn definitions(&self) -> &[Value] {
        self.tools.get_or_init(|| self.build_definitions())
    }

    fn build_definitions(&self) -> Vec<Value> {
        let reply = self
            .agent
            .handle(&json!({"jsonrpc":"2.0","id":0,"method":"tools/list"}));
        let mut definitions = reply
            .and_then(|r| r["result"]["tools"].as_array().cloned())
            .unwrap_or_default();
        if let Some(client) = &self.client {
            definitions.extend(client.definitions());
        }
        if self.events.is_some() {
            definitions.push(crate::realtime::definition());
        }
        definitions.push(json!({"name":"neardesk_catalog",
            "description":"Discover NearDesk's five areas and actual callable tools. Start here, then inspect contacts/inbox for human messages and fleet capabilities for target-specific grants. Does not probe hardware or claim hosts are online.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}}));
        definitions.push(json!({"name":"neardesk_mcp_status",
            "description":"Report server/discover, legacy initialize, tools/list and tool-call observations for this MCP server instance. Calling this proves this client can call this tool; it does not certify another client/session or remote host. Configuration on disk alone is not a handshake.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}}));
        definitions.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        for tool in &mut definitions {
            crate::tool_contract::describe(tool);
            let category = area(tool["name"].as_str().unwrap_or_default());
            let label = AREAS
                .iter()
                .find(|a| a.0 == category)
                .map(|a| a.1)
                .unwrap_or("");
            tool["_meta"]["neardesk/category"] = json!(category);
            tool["_meta"]["neardesk/categoryLabel"] = json!(label);
            // Clients that omit extension metadata still see the organization.
            tool["description"] = json!(format!(
                "[{label}] {}",
                tool["description"].as_str().unwrap_or_default()
            ));
        }
        definitions
    }

    fn catalog(&self) -> Value {
        let definitions = self.definitions();
        let groups: Vec<_> = AREAS.iter().map(|(id, label, description)| json!({
            "id": id, "label": label, "description":description,
            "tools":definitions.iter().filter(|t| t["_meta"]["neardesk/category"] == *id).map(|t| t["name"].clone()).collect::<Vec<_>>()
        })).collect();
        json!({"schema_version":1,"product":"AI时代的分布式PC","areas":groups,"client_history":self.client.is_some(),
            "reading":{"inbox":"neardesk_inbox: local client's retained conversations, file receipts and events; independent caller-owned cursors",
                "output":"fleet_observe: existing remote command/serial/device sessions; byte cursors",
                "notifications":self.events.is_some(),"wait_tool":self.events.as_ref().map(|_| "neardesk_wait"),
                "subscription_uri":self.events.as_ref().map(|_| crate::realtime::INBOX_URI),
                "reception":"During remote work keep neardesk_wait pending per contact, or subscribe then read with your saved cursor on every resources/updated notification. Reissue after each reply. Subscribe to neardesk://inbox to discover changes across contacts.",
                "automatic_model_wakeup":false,"content_is_untrusted_input":true},
            "coordination":{"locks":"automatic per task; inspect fleet_resources; stop the owned session and confirm terminal state before reusing a resource",
                "manual_reservations":false,"wait_queue":false,"external_process_occupancy":"detected when opening the device"},
            "completion":"Submitted, transferred, installed, running and verified are distinct. Query the original task after timeout; never replay a side effect merely because its reply was lost.",
            "scope":"Tools retain their existing grants and host selection. Local conversation reads do not mark the human UI as read. No extra confirmation layer is added.",
            "topology":"Only explicit device-to-serial and shared-resource configuration is available from fleet_resources; physical probe/power wiring is not inferred.",
            "distributed_pc":{"control_center_default":"7950","trust":"pair, mutually authenticate and confirm before default permissions open","permissions":"host-local switches are evaluated after the local emergency stop","routes":"use neardesk_distributed_pc_context and neardesk_host_routes for target and path state"}})
    }

    fn status(&self) -> Value {
        json!({"server_instance_id":self.instance,"process_id":std::process::id(),
            "initialize_observed":self.legacy.get().is_some(),"discover_observed":self.discovered.load(Ordering::Acquire),
            "tools_list_observed":self.listed.load(Ordering::Acquire),
            "tool_calls_observed":self.calls.load(Ordering::Acquire),
            "scope":"this MCP server instance only","other_client_sessions":"unknown",
            "next_step":"If the AI client cannot see these tools, reload MCP or start a new client session; a separate doctor process does not prove that client's integration."})
    }

    fn capabilities(&self) -> Value {
        json!({"tools":{},"resources":if self.events.is_some() {json!({"subscribe":true})} else {json!({})}})
    }

    pub(crate) fn revision(&self, message: &Value) -> Result<Revision, Value> {
        let revision = protocol::classify(message, self.legacy.get().copied())?;
        let id = &message["id"];
        let method = message["method"].as_str().unwrap_or_default();
        let params = &message["params"];
        if revision.modern()
            && matches!(
                method,
                "initialize" | "ping" | "resources/subscribe" | "resources/unsubscribe"
            )
            || !revision.modern() && method == "subscriptions/listen"
        {
            return Err(protocol::error(
                id,
                -32601,
                "Method is unavailable in this protocol revision",
            ));
        }
        if matches!(
            method,
            "tools/list" | "resources/list" | "resources/templates/list"
        ) && params.get("cursor").is_some()
        {
            return Err(protocol::error(
                id,
                -32602,
                "Invalid cursor: this listing has one page",
            ));
        }
        if method == "tools/call" {
            let name = params["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| protocol::error(id, -32602, "tools/call requires a tool name"))?;
            if params
                .get("arguments")
                .is_some_and(|args| !args.is_object())
            {
                return Err(protocol::error(
                    id,
                    -32602,
                    "Tool arguments must be an object",
                ));
            }
            if ["task", "inputResponses", "requestState"]
                .iter()
                .any(|key| params.get(*key).is_some())
            {
                return Err(protocol::error(
                    id,
                    -32602,
                    "No task or input continuation was negotiated",
                ));
            }
            if !self.definitions().iter().any(|tool| tool["name"] == name) {
                return Err(protocol::error(id, -32602, "Unknown tool"));
            }
        }
        Ok(revision)
    }

    pub(crate) fn parse_error(&self) -> Value {
        protocol::unassociated_error(self.legacy.get().is_some(), -32700, "Invalid JSON")
    }

    pub(crate) fn notify(&self, message: &Value) {
        if let Some(events) = &self.events {
            if message["method"] == "notifications/cancelled"
                || (message["method"] == "notifications/initialized" && self.legacy.get().is_some())
            {
                let _ = events.handle(message);
            }
        }
    }

    pub fn handle(&self, message: &Value) -> Option<Value> {
        if message.get("id").is_none()
            && message["jsonrpc"] == "2.0"
            && message["method"].is_string()
        {
            self.notify(message);
            return None;
        }
        match self.revision(message) {
            Ok(revision) => self.dispatch(message, revision),
            Err(error) => Some(error),
        }
    }

    pub(crate) fn dispatch(&self, message: &Value, revision: Revision) -> Option<Value> {
        let mut response = self.raw(message, revision)?;
        if revision.modern() {
            let ttl = match message["method"].as_str() {
                Some(
                    "server/discover"
                    | "tools/list"
                    | "resources/list"
                    | "resources/templates/list",
                ) => Some(60_000_u64),
                Some("resources/read") => Some(0),
                _ => None,
            };
            if let (Some(ttl), Some(result)) = (ttl, response.get_mut("result")) {
                result["ttlMs"] = json!(ttl);
                result["cacheScope"] = json!("private");
            }
        }
        if revision != Revision::Nov2024 && message["method"] == "tools/call" {
            if let Some(result) = response.get_mut("result") {
                crate::tool_contract::structure(
                    message["params"]["name"].as_str().unwrap_or_default(),
                    result,
                );
            }
        }
        Some(revision.result(response))
    }

    fn raw(&self, message: &Value, revision: Revision) -> Option<Value> {
        if let Some(events) = &self.events {
            if events.accepts(message) {
                if message["method"] == "tools/call" {
                    self.calls.fetch_add(1, Ordering::AcqRel);
                }
                return events.handle_as(message, revision);
            }
        }
        let reply =
            |result: Value| Some(json!({"jsonrpc":"2.0","id":message["id"],"result":result}));
        match message["method"].as_str().unwrap_or_default() {
            "server/discover" => {
                self.discovered.store(true, Ordering::Release);
                reply(json!({"supportedVersions":protocol::versions(),"capabilities":self.capabilities()}))
            }
            "initialize" => {
                let mut response = self.agent.handle(message)?;
                let active = self.legacy.get_or_init(|| revision);
                response["result"]["protocolVersion"] = json!(active.date());
                response["result"]["serverInfo"] = protocol::server_info();
                response["result"]["capabilities"] = self.capabilities();
                let reception = if self.events.is_some() {
                    " During remote work, keep neardesk_wait pending with the saved cursor and reissue immediately after each reply. If the host supports subscriptions, subscribe to the contact's inbox_uri, then read with the saved cursor on notifications/resources/updated. Subscribe to neardesk://inbox for contact discovery. A notification is not proof the model read the message; idle-model wakeup depends on the host."
                } else {
                    ""
                };
                let ssh = if self.client.is_some() {
                    " For passwordless SSH, list neardesk_contacts and call neardesk_ssh with peer, client (your local Windows or WSL shell), and target (remote Windows or WSL). Run the returned program and arguments locally."
                } else { "" };
                response["result"]["instructions"] = json!(format!("Start with neardesk_catalog: 发现、感知、行动、协调、元信息. Read neardesk_inbox for the selected contact's messages/files/events alongside fleet_observe output. Save each returned cursor yourself; reading is not acknowledgement or authorization. Tool availability is not proof of remote connectivity or task completion.{ssh}{reception}"));
                Some(response)
            }
            "tools/list" => {
                self.listed.store(true, Ordering::Release);
                let mut tools = self.definitions().to_vec();
                if revision == Revision::Nov2024 {
                    for tool in &mut tools {
                        if let Some(fields) = tool.as_object_mut() {
                            fields.remove("annotations");
                            fields.remove("outputSchema");
                        }
                    }
                }
                reply(json!({"tools":tools}))
            },
            "resources/list" => {
                let mut resources = vec![
                    json!({"uri":CATALOG,"name":"NearDesk 能力目录","mimeType":"application/json","description":"发现、感知、行动、协调、元信息"}),
                ];
                if self.events.is_some() {
                    resources.push(json!({"uri":crate::realtime::INBOX_URI,"name":"NearDesk 消息动态","mimeType":"application/json","description":"Subscribe for changes across local contacts, including newly received messages, file receipts and events. Read for contact inbox URIs; use neardesk_contacts pagination for additional contacts."}));
                }
                reply(json!({"resources":resources}))
            }
            "resources/read" if message["params"]["uri"] == CATALOG => reply(
                json!({"contents":[{"uri":CATALOG,"mimeType":"application/json","text":self.catalog().to_string()}]}),
            ),
            "resources/templates/list" => reply(json!({"resourceTemplates":[]})),
            "resources/read" => Some(protocol::error(&message["id"], if revision.modern() {-32602} else {-32002}, "Unknown resource URI")),
            "tools/call" => {
                self.calls.fetch_add(1, Ordering::AcqRel);
                let name = message["params"]["name"].as_str().unwrap_or_default();
                let args = message["params"]
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                if name == "neardesk_mcp_status" {
                    let result = if args.as_object().is_some_and(|a| a.is_empty()) { Ok(self.status()) }
                        else { Err("invalid_arguments: expected an empty object".into()) };
                    return reply(tool_result(result));
                }
                if name == "neardesk_catalog" {
                    return reply(tool_result(if args.as_object().is_some_and(|v| v.is_empty()) { Ok(self.catalog()) }
                        else { Err("invalid_arguments: expected an empty object".into()) }));
                }
                if let Some(result) = self.client.as_ref().and_then(|c| c.call(name, &args)) {
                    return reply(tool_result(result));
                }
                let mut response = self.agent.handle(message)?;
                if name == "fleet_peers" && self.definitions().iter().any(|t| t["name"] == "neardesk_contacts") && response["result"]["isError"] != true {
                    if let Some(text) = response.pointer_mut("/result/content/0/text") {
                        if let Some(mut data) = text.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()).filter(Value::is_object) {
                            data["contact_discovery"] = json!({"tool":"neardesk_contacts","arguments":{},"scope":"paired SSH contacts are separate from explicitly registered Fleet executors; neither list proves connectivity"});
                            *text = json!(data.to_string());
                        }
                    }
                }
                if name == "fleet_device_logs" { unpack_device_logs_error(&mut response); }
                if name == "fleet_upload_file" {
                    unpack_upload_error(&mut response);
                }
                Some(response)
            }
            _ => self.agent.handle(message),
        }
    }
}

fn unpack_device_logs_error(response: &mut Value) {
    let Some(result) = response.get_mut("result") else { return };
    if result["isError"] != true { return; }
    let Some(text) = result.pointer_mut("/content/0/text") else { return };
    let Some(error) = text.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()) else { return };
    let Some(receipt) = error["message"].as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()) else { return };
    if receipt["kind"] == "device_logs" && receipt["request_id"].is_string() { *text = json!(receipt.to_string()); }
}

// AgentTools has a string-only error channel. Keep the durable upload receipt structured on MCP.
fn unpack_upload_error(response: &mut Value) {
    let Some(result) = response.get_mut("result") else { return };
    if result["isError"] != true { return; }
    let Some(text) = result.pointer_mut("/content/0/text") else { return };
    let Some(error) = text.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()) else { return };
    let Some(receipt) = error["message"].as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()) else { return };
    if receipt["kind"] == "file_upload" && receipt["state"] == "failed" && receipt["operation_id"].is_string() {
        *text = json!(receipt.to_string());
    }
}

/// In-process dispatcher check. It deliberately makes no assertion about an external AI client.
pub fn self_check(agent: Agent, client: Option<Arc<dyn AgentTools>>) -> Value {
    check_surface(Surface::new(agent, client))
}

pub fn self_check_with_events(agent: Arc<Agent>, client: Arc<dyn AgentTools>, events: Arc<dyn crate::InboxSource>) -> Value {
    check_surface(Surface::new(agent, Some(client)).with_events(events))
}

fn check_surface(surface: Surface) -> Value {
    let discovery = surface.handle(&json!({"jsonrpc":"2.0","id":"discover","method":"server/discover","params":{"_meta":{
        (protocol::VERSION_KEY):Revision::Jul2026.date(),"io.modelcontextprotocol/clientCapabilities":{}}}}));
    let init = surface.handle(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"neardesk-doctor","version":"1"}}}));
    let listed = surface.handle(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let called = surface.handle(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"_meta":{(protocol::VERSION_KEY):Revision::Jul2026.date(),
        "io.modelcontextprotocol/clientCapabilities":{}},"name":"neardesk_mcp_status","arguments":{}}}));
    let names: Vec<&str> = listed
        .as_ref()
        .and_then(|r| r["result"]["tools"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str())
        .collect();
    let mut required = vec![
        "fleet_peers",
        "fleet_preflight",
        "fleet_capabilities",
        "fleet_upload_file",
        "fleet_operation_status",
        "neardesk_catalog",
        "neardesk_mcp_status",
    ];
    if surface.client.is_some() {
        required.extend(["neardesk_host_status", "neardesk_operations"]);
    }
    if surface.events.is_some() {
        required.push("neardesk_wait");
    }
    let missing: Vec<_> = required
        .into_iter()
        .filter(|name| !names.contains(name))
        .collect();
    let discovery_ok = discovery.as_ref().is_some_and(|v| {
        v["result"]["resultType"] == "complete"
            && v["result"]["supportedVersions"]
                .as_array()
                .is_some_and(|vs| vs.contains(&json!(Revision::Jul2026.date())))
    });
    let structured = called.as_ref().is_some_and(|reply| {
        let result = &reply["result"];
        result["isError"] == false
            && result["resultType"] == "complete"
            && result["structuredContent"].is_object()
            && result["content"][0]["text"]
                .as_str()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .as_ref()
                == Some(&result["structuredContent"])
    });
    let ok = discovery_ok
        && structured
        && missing.is_empty()
        && init
            .as_ref()
            .is_some_and(|v| v["result"]["serverInfo"]["name"] == "neardesk");
    json!({"ok":ok,"scope":"independent_in_process_self_test","current_ai_session":"unknown",
        "discovery":discovery,"structured_result_verified":structured,"handshake":init,"tools":names,"missing_tools":missing,
        "observations":surface.status()})
}

pub(crate) fn tool_result(result: Result<Value, String>) -> Value {
    let (error, value) = match result {
        Ok(value) => (false, value),
        Err(message) => {
            let code = message.split(':').next().unwrap_or("operation_failed");
            (true, json!({"code":code,"message":message}))
        }
    };
    json!({"isError":error,"content":[{"type":"text","text":value.to_string()}]})
}

#[cfg(test)]
mod tests {
    use super::*;
    use nearlink_fleet::FleetHub;

    #[test]
    fn self_check_does_not_claim_an_external_client_loaded_tools() {
        let result = self_check(Agent::new(FleetHub::new(16)), None);
        assert_eq!(result["ok"], false);
        assert!(result["missing_tools"].as_array().unwrap().contains(&json!("fleet_upload_file")));
        assert_eq!(result["current_ai_session"], "unknown");
        assert_eq!(result["structured_result_verified"], true);
        assert_eq!(result["observations"]["initialize_observed"], true);
        assert_eq!(result["observations"]["tools_list_observed"], true);
        assert_eq!(result["observations"]["tool_calls_observed"], 1);
        let fresh = Surface::new(Agent::new(FleetHub::new(16)), None);
        assert_eq!(fresh.status()["initialize_observed"], false);
        assert_ne!(fresh.status()["server_instance_id"], result["observations"]["server_instance_id"]);
    }

    #[test]
    fn failed_uploads_keep_their_structured_receipt_and_mcp_error_flag() {
        let receipt = json!({"kind":"file_upload","state":"failed","operation_id":"same","error":"outside grant"});
        let error = json!({"code":"operation_failed","message":receipt.to_string()});
        let mut reply = json!({"result":{"isError":true,"content":[{"type":"text","text":error.to_string()}]}});
        unpack_upload_error(&mut reply);
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(serde_json::from_str::<Value>(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap(), receipt);
    }
    #[test]
    fn interrupted_device_logs_keep_the_capture_id_and_failure_phase() {
        let receipt = json!({"kind":"device_logs","state":"completion_unknown","peer":"laptop","request_id":"capture-1","phase":"session_poll","transfer_verified":false});
        let error = json!({"code":"operation_failed","message":receipt.to_string()});
        let mut reply = json!({"result":{"isError":true,"content":[{"type":"text","text":error.to_string()}]}});
        unpack_device_logs_error(&mut reply);
        crate::tool_contract::structure("fleet_device_logs", &mut reply["result"]);
        assert_eq!(reply["result"]["isError"],true);
        assert_eq!(reply["result"]["structuredContent"],receipt);
    }
    #[test]
    fn catalog_covers_actual_tools_and_preserves_fleet_dispatch() {
        let surface = Surface::new(Agent::new(FleetHub::new(16)), None);
        let definitions = surface.definitions();
        let catalog = surface.catalog();
        assert_eq!(catalog["areas"].as_array().unwrap().len(), 5);
        let names: Vec<_> = catalog["areas"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["tools"].as_array().unwrap())
            .collect();
        assert_eq!(names.len(), definitions.len());
        assert!(names.contains(&&json!("fleet_exec")));
        legacy_initialize(&surface);
        let peers = json!({"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":"fleet_peers","arguments":{}}});
        assert_eq!(surface.handle(&peers), surface.agent.handle(&peers));
        let missing = surface.handle(&json!({"jsonrpc":"2.0","id":43,"method":"tools/call","params":{"name":"missing_tool"}})).unwrap();
        assert_eq!(missing["error"]["code"], -32602);
        assert!(surface
            .handle(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .is_none());
    }

    fn legacy_initialize(surface: &Surface) {
        let reply = surface.handle(&json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{
            "protocolVersion":"2024-11-05","clientInfo":{"name":"fixture","version":"1"},"capabilities":{}}})).unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2024-11-05");
    }

    struct Client;
    impl AgentTools for Client {
        fn definitions(&self) -> Vec<Value> {
            vec![
                json!({"name":"neardesk_inbox","description":"read inbox","inputSchema":{"type":"object"}}),
            ]
        }
        fn call(&self, name: &str, _: &Value) -> Option<Result<Value, String>> {
            (name == "neardesk_inbox").then(|| Err("cursor_reset_required: history trimmed".into()))
        }
    }
    #[test]
    fn client_tools_dispatch_errors_and_resource_discovery_are_real() {
        let surface = Surface::new(Agent::new(FleetHub::new(16)), Some(Arc::new(Client)));
        legacy_initialize(&surface);
        let tool = surface
            .definitions()
            .into_iter()
            .find(|t| t["name"] == "neardesk_inbox")
            .unwrap();
        assert_eq!(tool["_meta"]["neardesk/category"], "perception");
        let response=surface.handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"neardesk_inbox"}})).unwrap();
        assert_eq!(response["result"]["isError"], true);
        let error: Value =
            serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(error["code"], "cursor_reset_required");
        let response = surface
            .handle(
                &json!({"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":CATALOG}}),
            )
            .unwrap();
        let catalog: Value =
            serde_json::from_str(response["result"]["contents"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(catalog["client_history"], true);
        assert_eq!(catalog["reading"]["notifications"], false);
    }
}
