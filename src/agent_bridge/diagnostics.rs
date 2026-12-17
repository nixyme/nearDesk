//! One bounded, read-only path for the CLI doctor and contact diagnostics.
use neardesk_agent::native::{Controller, Peer};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::{Path, PathBuf}, sync::Arc};

pub(crate) enum Target<'a> {
    Contact(&'a str),
    NameOrId(&'a str),
}

impl<'a> Target<'a> {
    fn name(&self) -> &'a str {
        match self { Self::Contact(s) | Self::NameOrId(s) => s }
    }

    pub(crate) fn from_args(args: &'a Value) -> Result<Self, String> {
        match (args.get("peer"), args.get("peer_id")) {
            (None, Some(Value::String(id))) if !id.is_empty() => Ok(Self::Contact(id)),
            (Some(Value::String(name)), None) if !name.is_empty() => Ok(Self::NameOrId(name)),
            _ => Err("supply exactly one nonempty peer or peer_id".into()),
        }
    }

    fn select<'p>(&self, peers: &'p BTreeMap<String, Peer>) -> Result<Option<(&'p String, &'p Peer)>, String> {
        let mut matches = peers.iter().filter(|(alias, p)| match self {
            Self::Contact(id) => p.id == *id,
            Self::NameOrId(name) => alias.as_str() == *name || p.id == *name,
        });
        let first = matches.next();
        if matches.next().is_some() { return Err("目标匹配多个配置，请核对设备 ID 和别名。".into()); }
        Ok(first)
    }
}

pub(crate) struct Runtime {
    path: PathBuf,
    revision: [u8; 32],
    peers: BTreeMap<String, Peer>,
    pub(crate) agent: Arc<neardesk_agent::Agent>,
}

impl Runtime {
    pub(crate) fn load(path: &Path) -> Result<Arc<Self>, String> {
        let (controller, revision) = Controller::load_snapshot(path)?;
        let peers = controller.peers.clone();
        let agent = controller.build(super::identity()?, Arc::new(crate::port_forward::agent_native::connect))?;
        Ok(Arc::new(Self { path: path.to_owned(), revision, peers, agent: Arc::new(agent) }))
    }

    pub(crate) fn client(self: &Arc<Self>) -> Arc<crate::conversation::agent::Tools> {
        let aliases = self.peers.iter().map(|(a, p)| (a.clone(), p.id.clone())).collect();
        Arc::new(crate::conversation::agent::Tools::new(aliases).with_controller(self.clone()))
    }

    pub(crate) fn verify_contact(&self, requested: &str, id: &str, key: &[u8]) -> Result<(), String> {
        if Controller::file_revision(&self.path)? != self.revision {
            return Err("reload_required: 控制器配置已改变，请重新加载 MCP".into());
        }
        if let Some((_, peer)) = Target::NameOrId(requested).select(&self.peers)? {
            if peer.id != id || !peer.public_key.eq_ignore_ascii_case(&hex::encode(key)) {
                return Err("identity_mismatch: 联系人与控制器配置的设备身份不一致".into());
            }
        }
        Ok(())
    }

    pub(crate) fn read_contact_system_info(&self, name: &str, id: &str) -> Result<Value, String> {
        if !crate::common::is_valid_untrusted_peer_id(id) { return Err("bad_args: invalid contact id".into()); }
        let key = crate::conversation::contacts::verified_chat_key(id).map_err(|e| e.to_string())?
            .ok_or("contact_unverified: 请先验证联系人")?;
        self.verify_contact(name, id, &key)?;
        crate::contact_access::allow_agent_contact(id, &key, Some("tunnel"))?;
        let port = Target::NameOrId(name).select(&self.peers)?
            .map_or(neardesk_agent::native::DEFAULT_PORT, |(_, peer)| peer.agent_port);
        let peer = Peer {id:id.to_owned(), public_key:hex::encode(&key), agent_port:port};
        let facts = neardesk_agent::native::contact_info::query(peer, super::identity()?,
            Arc::new(crate::port_forward::agent_native::connect))?;
        Ok(json!({"peer_id":id,"contact_pairing":"verified","network_probed":true,"system_info":facts}))
    }

    pub(crate) fn ssh_peer(&self, name: &str) -> Result<String, String> {
        if Controller::file_revision(&self.path).ok() != Some(self.revision) {
            return Err("控制器配置已改变，请重新加载 MCP。".into());
        }
        let registered = Target::NameOrId(name).select(&self.peers)?;
        #[cfg(windows)]
        {
            let paired = super::ssh_trust::contacts(false)?;
            if let Some((_, peer)) = registered {
                if let Some(contact) = paired.get(&peer.id) {
                    if contact.key.eq_ignore_ascii_case(&peer.public_key) { return Ok(peer.id.clone()); }
                    return Err("请核对 SSH 联系人与 MCP 配置中的设备身份。".into());
                }
            } else {
                // A paired device also works before a separate fleet executor is registered.
                let mut matches = paired.iter().filter(|(id,c)| id.as_str() == name || c.names.iter().any(|n| n.eq_ignore_ascii_case(name)));
                if let Some((id, contact)) = matches.next() {
                    let consistent = self.peers.values().filter(|p| &p.id == id)
                        .all(|p| p.public_key.eq_ignore_ascii_case(&contact.key));
                    if matches.next().is_none() && consistent { return Ok(id.clone()); }
                }
                return Err("请选择唯一的已配对 SSH 联系人。".into());
            }
        }
        let (_, peer) = registered.ok_or("请选择已注册的联系人")?;
        if pairing(contact_key(&peer.id).as_deref(), &peer.public_key) != "verified" {
            return Err("请核对 SSH 联系人与 MCP 配置中的设备身份。".into());
        }
        Ok(peer.id.clone())
    }

    fn workbench(&self, raw: &str) -> Result<Value, String> {
        if raw.len() > 8192 || Controller::file_revision(&self.path)? != self.revision {
            return Err("联系人配置已变化，请重新打开。".into());
        }
        let (id, op, mut args): (String,String,Value) = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        let (alias, configured) = Target::Contact(&id).select(&self.peers)?.ok_or("这台电脑尚未注册设备工具。")?;
        if contact_key(&id).is_some_and(|key| !key.eq_ignore_ascii_case(&configured.public_key)) {
            return Err("联系人身份已变化，请重新验证。".into());
        }
        if !matches!(op.as_str(), "fleet_resources" | "fleet_devices" | "fleet_capabilities" |
            "fleet_serial_open" | "fleet_session_poll" | "fleet_session_stop") || !args.is_object() {
            return Err("未知的设备操作。".into());
        }
        args["peer"] = json!(alias);
        let reply = self.agent.handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":op,"arguments":args}})).ok_or("联系人没有响应")?;
        let text = reply["result"]["content"][0]["text"].as_str().ok_or("设备结果无效")?;
        let data: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if reply["result"]["isError"] == true {
            return Err(data["message"].as_str().unwrap_or(text).chars().take(400).collect());
        }
        Ok(data)
    }

    fn preflight(&self, target: &Target<'_>) -> Result<(Value, bool), String> {
        let Some((alias, peer)) = target.select(&self.peers)? else {
            let ssh = self.ssh_peer(target.name());
            let contact = ssh.as_ref().map(String::as_str).unwrap_or(target.name());
            let saved = contact_key(contact);
            let paired = saved.as_deref().is_some_and(|key| hex::decode(key).is_ok_and(|key| key.len() == 32));
            return Ok((json!({"peer":target.name(),"peer_id":contact,"status":"not_registered","configuration":"not_configured",
                "contact_pairing":if paired {"verified"} else {"not_observed"},"agent_api":"not_verified","authorization":{"state":"not_verified"},
                "ssh":{"available":ssh.is_ok(),"tool":"neardesk_ssh","arguments":{"peer":contact},"error":ssh.as_ref().err()},
                "diagnostic":{"code":"target_not_configured","phase":"fleet_registration",
                    "next_step":"Fleet 未注册不代表电脑离线。已配对 SSH 可通过 neardesk_ssh 使用；设备工具需要在目标主机明确配置控制器和设备只读授权。"}}), false));
        };
        let saved = contact_key(&peer.id);
        let pairing = pairing(saved.as_deref(), &peer.public_key);
        if pairing == "identity_mismatch" {
            return Ok((json!({"peer":alias,"peer_id":peer.id,"configuration":"configured","contact_pairing":pairing,
                "status":"identity_mismatch","agent_api":"not_verified","authorization":{"state":"not_verified"},
                "diagnostic":{"code":"identity_mismatch","next_step":"请核对联系人与 MCP 配置中的公钥。"}}), false));
        }
        let reply = self.agent.handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"fleet_preflight","arguments":{"peer":alias,"timeout_ms":3000}}})).ok_or("preflight returned no response")?;
        let text = reply["result"]["content"][0]["text"].as_str().ok_or("preflight returned no result")?;
        let mut report: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if reply["result"]["isError"] == true {
            return Err(report["message"].as_str().unwrap_or("preflight failed").to_owned());
        }
        if report["peer_id"].as_str() != Some(peer.id.as_str()) || report["peer"].as_str() != Some(alias.as_str()) {
            return Err("preflight returned a different target identity".into());
        }
        report["contact_pairing"] = json!(pairing);
        Ok((report, true))
    }

    pub(crate) fn report(self: &Arc<Self>, target: Option<Target<'_>>) -> Result<Value, String> {
        if Controller::file_revision(&self.path).ok() != Some(self.revision) {
            return Ok(json!({"ok":false,"configuration":"reload_required","config":self.path,"configured_peers":self.peers.len(),
                "network_probed":false,"current_ai_session":"unknown",
                "preflight":{"peer":target.as_ref().map(Target::name),"status":"reload_required","agent_api":"not_verified",
                    "diagnostic":{"code":"reload_required","next_step":"控制器配置已更改或无法读取，请重新加载 MCP 并重新核对目标。"}}}));
        }
        let (preflight, network_probed) = match target {
            Some(target) => { let (report, probed) = self.preflight(&target)?; (Some(report), probed) }
            None => (None, false),
        };
        let client = self.client();
        let check = neardesk_agent::mcp_self_check_with_events(self.agent.clone(), client.clone(), client);
        Ok(json!({"ok":check["ok"] == true && preflight.as_ref().map_or(true,|p|p["status"] == "ok"),
            "configuration":"valid","configured_peers":self.peers.len(),"config":self.path,"self_check":check,"preflight":preflight,
            "current_ai_session":"unknown","network_probed":network_probed,
            "next_step":"在当前 AI 中调用 neardesk_mcp_status 确认接入。"}))
    }
}

pub(crate) fn query(key: &str) -> Option<String> {
    #[cfg(windows)]
    if key == "neardesk-standby" { return Some(json!(super::standby::ready_contacts()).to_string()); }
    if let Some(raw) = key.strip_prefix("neardesk-workbench:") {
        static CLIENT: std::sync::Mutex<Option<Arc<Runtime>>> = std::sync::Mutex::new(None);
        let path = hbb_common::config::Config::path("agent-controller.json");
        let result = (|| {
            let revision = Controller::file_revision(&path)?;
            let runtime = {
                let mut slot = CLIENT.lock().unwrap();
                if slot.as_ref().is_none_or(|r| r.revision != revision || r.path != path) {
                    *slot = Some(Runtime::load(&path)?);
                }
                slot.as_ref().cloned().ok_or("设备控制器未就绪")?
            };
            runtime.workbench(raw)
        })();
        return Some(result.unwrap_or_else(|e| json!({"error":e})).to_string());
    }
    let target = if key == "neardesk-mcp-diagnostics" { None }
        else if let Some(id) = key.strip_prefix("neardesk-agent-diagnostics:") { Some(Target::Contact(id)) }
        else { return None; };
    let config = hbb_common::config::Config::path("agent-controller.json");
    Some(match Runtime::load(&config) {
        Ok(runtime) => runtime.report(target).unwrap_or_else(|error|
            json!({"ok":false,"configuration":"valid","error":error,"current_ai_session":"unknown"})),
        Err(error) => json!({"ok":false,"configuration":"invalid_or_missing","error":error,
            "current_ai_session":"unknown","next_step":"请检查本机 agent-controller.json。"}),
    }.to_string())
}

pub(crate) fn run(config: &Path, target: Option<Target<'_>>) -> Result<Value, String> {
    Runtime::load(config)?.report(target)
}
fn contact_key(peer: &str) -> Option<String> {
    if !crate::common::is_valid_untrusted_peer_id(peer) || peer.contains(['/', '\\']) { return None; }
    hbb_common::config::PeerConfig::load(peer).options.get(crate::contact_access::IDENTITY).cloned()
}
fn pairing(saved: Option<&str>, configured: &str) -> &'static str {
    match saved {
        Some(saved) if !saved.is_empty() && saved.eq_ignore_ascii_case(configured) => "verified",
        Some(saved) if !saved.is_empty() => "identity_mismatch",
        _ => "not_observed",
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_contact_id_cannot_select_another_devices_alias() {
        let mut peers = BTreeMap::new();
        peers.insert("111".to_owned(), Peer { id:"222".into(), public_key:"bb".into(), agent_port:1 });
        assert!(Target::Contact("111").select(&peers).unwrap().is_none());
        assert_eq!(Target::NameOrId("111").select(&peers).unwrap().unwrap().1.id, "222");
        peers.insert("bench".to_owned(), Peer { id:"111".into(), public_key:"aa".into(), agent_port:1 });
        assert!(Target::NameOrId("111").select(&peers).is_err());
        assert_eq!(Target::Contact("111").select(&peers).unwrap().unwrap().0, "bench");
        assert!(Target::from_args(&json!({"peer":"bench","peer_id":"111"})).is_err());
    }
    #[test]
    fn a_rebound_alias_requires_reload_before_any_probe() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&root).unwrap();
        let path = root.join("controller.json");
        let identity = neardesk_agent::native::Identity::generate();
        let settings = |id: &str| json!({"transport":"native","download_root":".",
            "peers":{"bench":{"id":id,"public_key":hex::encode(identity.public_key())}}});
        std::fs::write(&path, settings("111").to_string()).unwrap();
        let (config, revision) = Controller::load_snapshot(&path).unwrap();
        let peers = config.peers.clone();
        let agent = config.build(neardesk_agent::native::Identity::generate(), Arc::new(|_, _| panic!("unexpected probe"))).unwrap();
        let runtime = Arc::new(Runtime {path:path.clone(), revision, peers, agent:Arc::new(agent)});
        assert_eq!(runtime.report(None).unwrap()["self_check"]["ok"], true);
        std::fs::write(&path, settings("222").to_string()).unwrap();
        let report = runtime.report(Some(Target::NameOrId("bench"))).unwrap();
        assert_eq!(report["preflight"]["status"], "reload_required");
        assert_eq!(report["network_probed"], false);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn contact_pairing_is_not_inferred_from_configuration() {
        assert_eq!(pairing(None, "abcd"), "not_observed");
        assert_eq!(pairing(Some("ABCD"), "abcd"), "verified");
        assert_eq!(pairing(Some("1234"), "abcd"), "identity_mismatch");
    }
}
