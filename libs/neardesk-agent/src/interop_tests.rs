use super::{protocol, surface::Surface};
use nearlink_fleet::{agent::Agent, FleetHub};
use serde_json::{json, Value};

pub(crate) fn examples() -> Value {
    let mut cases: Value =
        serde_json::from_str(include_str!("../tests/fixtures/mcp-2026-07-28.json")).unwrap();
    for message in cases.as_object_mut().unwrap().values_mut() {
        if let Some(info) = message
            .get_mut("result")
            .and_then(|r| r.get_mut("_meta"))
            .and_then(|meta| meta.get_mut("io.modelcontextprotocol/serverInfo"))
        {
            info["version"] = json!(env!("CARGO_PKG_VERSION"));
        }
    }
    cases
}

fn server() -> Surface {
    Surface::new(Agent::new(FleetHub::new(16)), None)
}

fn legacy(version: &str) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":version,"capabilities":{},"clientInfo":{"name":"client","version":"1"}}})
}

fn listed<'a>(result: &'a Value, name: &str) -> &'a Value {
    result["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == name)
        .unwrap()
}

#[test]
fn current_clients_can_discover_or_call_first() {
    let cases = examples();
    let standalone = server().handle(&cases["peers"]).unwrap();
    let result = &standalone["result"];
    assert_eq!(standalone["id"], 12);
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["isError"], false);
    assert_eq!(
        result["structuredContent"],
        json!({"peers":[],"connectivity":"not_probed"})
    );
    let text: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text, result["structuredContent"]);
    let mut expected = cases["peers_result"].clone();
    expected["result"]["content"][0]["text"] = result["content"][0]["text"].clone();
    assert_eq!(standalone, expected);

    let surface = server();
    assert_eq!(
        surface.handle(&cases["discover"]).unwrap(),
        cases["discovered"]
    );
    let mut request = cases["discover"].clone();
    request["method"] = json!("tools/list");
    let tools = surface.handle(&request).unwrap();
    let peers = listed(&tools, "fleet_peers");
    assert_eq!(peers["annotations"]["readOnlyHint"], true);
    assert_eq!(peers["annotations"]["openWorldHint"], false);
    assert_eq!(
        peers["outputSchema"]["properties"]["peers"]["items"]["type"],
        "string"
    );
    assert_ne!(
        listed(&tools, "fleet_exec")["annotations"]["readOnlyHint"],
        true
    );
    let sorted: Vec<_> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(sorted.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn invalid_metadata_and_ids_do_not_dispatch_even_after_legacy_negotiation() {
    let surface = server();
    let cases = examples();
    let call = &cases["peers"];
    let status = json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"neardesk_mcp_status"}});
    assert_eq!(surface.handle(&status).unwrap()["error"]["code"], -32602);
    assert_eq!(
        surface.handle(&legacy("2025-11-25")).unwrap()["result"]["protocolVersion"],
        "2025-11-25"
    );
    let mut future = call.clone();
    future["params"]["_meta"][protocol::VERSION_KEY] = json!("2099-01-01");
    let error = surface.handle(&future).unwrap();
    assert_eq!(error["error"]["code"], -32022);
    assert_eq!(
        error["error"]["data"]["supported"],
        cases["discovered"]["result"]["supportedVersions"]
    );
    assert_eq!(error["error"]["data"]["requested"], "2099-01-01");
    for meta in [
        json!({(protocol::VERSION_KEY):"2026-07-28"}),
        json!({"io.modelcontextprotocol/clientCapabilities":{}}),
        json!({(protocol::VERSION_KEY):"2026-07-28","io.modelcontextprotocol/clientCapabilities":[]}),
        json!({(protocol::VERSION_KEY):"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"incomplete"}}),
    ] {
        let mut bad = call.clone();
        bad["params"]["_meta"] = meta;
        assert_eq!(surface.handle(&bad).unwrap()["error"]["code"], -32602);
    }
    for id in [Value::Null, json!(false), json!(1.5), json!({"nested":1})] {
        let mut bad = call.clone();
        bad["id"] = id;
        let error = surface.handle(&bad).unwrap();
        assert_eq!(error, cases["malformed"]);
    }
    for (field, value) in [
        ("name", json!("unknown")),
        ("arguments", json!([])),
        ("requestState", json!("unnegotiated")),
    ] {
        let mut bad = call.clone();
        bad["params"][field] = value;
        assert_eq!(surface.handle(&bad).unwrap()["error"]["code"], -32602);
    }
    assert_eq!(
        surface.handle(&status).unwrap()["result"]["structuredContent"]["tool_calls_observed"],
        1
    );
}

#[test]
fn cache_metadata_is_private_and_reads_are_immediately_stale() {
    let cases = examples();
    let surface = server();
    for (method, fixture) in [
        ("tools/list", "tools"),
        ("resources/list", "resources"),
        ("resources/templates/list", "templates"),
        ("resources/read", "read"),
    ] {
        let mut request = cases["discover"].clone();
        request["id"] = json!("list");
        request["method"] = json!(method);
        if method == "resources/read" {
            request["params"]["uri"] = json!("neardesk://catalog");
        }
        let mut actual = surface.handle(&request).unwrap();
        if fixture == "tools" {
            let peers = listed(&actual, "fleet_peers");
            let entry =
                json!({"name":peers["name"],"inputSchema":{"type":peers["inputSchema"]["type"]}});
            actual["result"]["tools"] = json!([entry]);
        } else if fixture == "read" {
            let contents = &mut actual["result"]["contents"][0];
            let catalog: Value = serde_json::from_str(contents["text"].as_str().unwrap()).unwrap();
            assert_eq!(catalog["schema_version"], 1);
            contents["text"] = json!("{}");
        }
        assert_eq!(actual, cases[fixture], "{method}");
    }
    let mut ping = cases["discover"].clone();
    ping["method"] = json!("ping");
    assert_eq!(surface.handle(&ping).unwrap()["error"]["code"], -32601);
}

#[test]
fn each_legacy_client_keeps_its_negotiated_wire_format() {
    let cases = examples();
    let mut peers = cases["peers"].clone();
    peers["params"].as_object_mut().unwrap().remove("_meta");
    for (requested, active, structured) in [
        ("2024-11-05", "2024-11-05", false),
        ("2025-03-26", "2024-11-05", false),
        ("2025-06-18", "2025-06-18", true),
        ("2025-11-25", "2025-11-25", true),
    ] {
        let surface = server();
        let init = surface.handle(&legacy(requested)).unwrap();
        assert_eq!(init["result"]["protocolVersion"], active);
        assert!(init["result"].get("resultType").is_none());
        assert_eq!(
            surface.handle(&cases["discover"]).unwrap(),
            cases["discovered"]
        );
        let tools = surface
            .handle(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
            .unwrap();
        assert_eq!(
            listed(&tools, "fleet_peers").get("outputSchema").is_some(),
            structured
        );
        assert!(tools["result"].get("cacheScope").is_none());
        let reply = surface.handle(&peers).unwrap();
        assert!(reply["result"].get("resultType").is_none());
        assert_eq!(
            reply["result"].get("structuredContent").is_some(),
            structured
        );
        assert!(reply["result"]["content"][0]["text"].is_string());
    }
}

#[test]
fn failed_receipts_preserve_evidence_and_bad_provider_output_is_an_error() {
    let receipt = json!({"operation_id":"same","state":"completion_unknown","verified":false});
    let content = json!([{"type":"text","text":receipt.to_string()}]);
    let mut failure = json!({"isError":true,"content":content});
    crate::tool_contract::structure("fleet_upload_file", &mut failure);
    assert_eq!(failure["isError"], true);
    assert_eq!(failure["content"], content);
    assert_eq!(failure["structuredContent"], receipt);

    let mut native = json!({"structuredContent":receipt,"content":[{"type":"text","text":"Operation interrupted"}]});
    crate::tool_contract::structure("fleet_upload_file", &mut native);
    assert_eq!(native["structuredContent"], receipt);
    assert!(native.get("isError").is_none());

    let mut malformed = json!({"content":[{"type":"text","text":"partial original receipt"}]});
    crate::tool_contract::structure("fleet_upload_file", &mut malformed);
    assert_eq!(malformed["isError"], true);
    assert!(malformed.get("structuredContent").is_none());
    assert_eq!(malformed["content"][0]["text"], "partial original receipt");
}
