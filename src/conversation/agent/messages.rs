use super::{fail, required, Tools};
use crate::conversation::{event_log, outbox};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::conversation) struct Progress {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
}

impl Progress {
    fn valid(&self) -> bool {
        matches!(self.kind.as_str(), "message" | "note" | "progress" | "done" | "blocked" | "need_approval" | "agent_instruction")
            && [&self.task_id, &self.step].into_iter().flatten().all(|v|
                !v.trim().is_empty() && v.len() <= 256 && !v.chars().any(char::is_control))
    }
}

// A custom (v8) UUID distinguishes authenticated agent envelopes from a human quoting
// one verbatim. The text remains legible to a client that predates structured events.
fn message_id(request_id: Option<&Value>) -> Result<Uuid, String> {
    let id = match request_id {
        None => Uuid::new_v4(),
        Some(value) => Uuid::parse_str(value.as_str().ok_or("bad_args: expected a UUID")?)
            .map_err(|_| "bad_args: expected a UUID")?,
    };
    if !matches!(id.get_version_num(), 4 | 8) || id.get_variant() != uuid::Variant::RFC4122 {
        return Err("bad_args: expected a v4 request UUID or a returned agent message ID".into());
    }
    let mut bytes = *id.as_bytes();
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    Ok(Uuid::from_bytes(bytes))
}

pub(in crate::conversation) fn decode<'a>(id: &str, text: &'a str) -> Option<(Progress, &'a str)> {
    let id = Uuid::parse_str(id.strip_prefix("lan2:").unwrap_or(id)).ok()?;
    if id.get_version_num() != 8 { return None; }
    let (header, message) = text.split_once('\n')?;
    let meta = header.strip_prefix("[NearDesk AI]")?.trim_start();
    if meta.len() > 4096 || message.trim().is_empty() { return None; }
    let progress = if meta.is_empty() { Progress { kind: "message".into(), task_id: None, step: None } }
        else { serde_json::from_str::<Progress>(meta).ok()? };
    progress.valid().then_some((progress, message))
}

impl Tools {
    pub(super) fn paired_target(&self, args: &Value, permission: Option<&str>) -> Result<(String, Vec<u8>), String> {
        let peer = self.peer(args)?;
        let key = super::super::contacts::verified_chat_key(&peer).map_err(|e| fail("source_unavailable", e))?
            .ok_or("contact_unverified: 请先在 NearDesk 验证联系人")?;
        if let Some(controller) = &self.controller {
            controller.verify_contact(required(args, "peer")?, &peer, &key)?;
        }
        crate::contact_access::allow_agent_contact(&peer, &key, permission)?;
        Ok((peer, key))
    }

    pub(super) fn send_message(&self, args: &Value, progress: bool) -> Result<Value, String> {
        let entries = args.as_object().ok_or("bad_args: expected an object")?;
        if entries.keys().any(|name| !matches!(name.as_str(), "peer" | "text" | "request_id") &&
            !(progress && matches!(name.as_str(), "kind" | "step" | "task_id"))) {
            return Err("bad_args: unknown message field".into());
        }
        let text = required(args, "text")?;
        if text.trim().is_empty() || text.len() > 131072 { return Err("bad_args: invalid text".into()); }
        let header = if progress {
            let meta = Progress {
                kind: required(args, "kind")?.into(),
                task_id: args.get("task_id").map(|_| required(args, "task_id").map(str::to_owned)).transpose()?,
                step: args.get("step").map(|_| required(args, "step").map(str::to_owned)).transpose()?,
            };
            if !meta.valid() || meta.kind == "message" { return Err("bad_args: invalid progress event".into()); }
            format!("[NearDesk AI] {}", serde_json::to_string(&meta).map_err(|e| e.to_string())?)
        } else { "[NearDesk AI]".into() };
        let id = message_id(args.get("request_id"))?;
        let (peer, key) = self.paired_target(args, None)?;
        let row = outbox::enqueue_message(&peer, format!("{header}\n{text}"), false, id, Some(hex::encode(key)))
            .map_err(|e| fail("queue_failed", e))?;
        let delivery = super::delivery_report(&row.dir, &row.kind, &row.status);
        let peer_confirmed = delivery
            .as_ref()
            .and_then(|value| value["peer_stored"].as_bool())
            .unwrap_or(false);
        Ok(json!({"peer":peer,"id":row.id,"role":event_log::ROLE_AGENT,"status":row.status,
            "delivery":delivery,"peer_confirmed":peer_confirmed,
            "content_ref":{"peer":peer,"source":"conversation","id":row.id}}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_progress_has_fixed_agent_role_and_human_quotes_remain_text() {
        let original = Uuid::new_v4();
        let id = message_id(Some(&json!(original))).unwrap();
        assert_eq!(message_id(Some(&json!(id))).unwrap(), id);
        let text = "[NearDesk AI] {\"kind\":\"progress\",\"task_id\":\"a\"}\nBuild complete";
        let (event, body) = decode(&format!("lan2:{id}"), text).unwrap();
        assert_eq!(event.task_id.as_deref(), Some("a"));
        assert_eq!(body, "Build complete");
        assert!(decode(&original.to_string(), text).is_none());
        assert!(decode(&id.to_string(), "[NearDesk AI] {\"kind\":\"done\",\"role\":\"human-remote\"}\ntext").is_none());
        assert!(decode(&id.to_string(), "[NearDesk AI] {\"kind\":\"request_screenshot\"}\ntext").is_none());
    }
}
