//! Read-only failure classification. Reachability is never inferred from a timeout.
use crate::endpoints::Failure;
use serde_json::{json, Value};
use std::{sync::atomic::{AtomicU64, Ordering}, time::{SystemTime, UNIX_EPOCH}};

pub(crate) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|v| v.as_millis() as u64).unwrap_or(0)
}
pub(crate) fn instance() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|v| v.as_nanos()).unwrap_or(0);
    format!("{}-{nanos}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}
pub(crate) fn diagnosis(error: &Failure) -> Value {
    let message = error.to_string().to_ascii_lowercase();
    let (code, phase, next) = match error {
        Failure::NotRegistered => ("target_not_configured", "configuration", "Match the exact peer ID in the controller configuration; do not select another host."),
        Failure::Deadline => ("query_deadline", "dispatch", "Repeat only this read-only preflight with a larger budget; query existing tasks after reconnecting."),
        Failure::Refused { .. } if message.contains("unknown or not granted") =>
            ("api_or_grant_unknown", "agent", "This older response does not distinguish unsupported operations from missing grants. Check the host version and existing grants; do not broaden permissions."),
        Failure::Refused { code, .. } if matches!(code.as_str(), "forbidden" | "denied" | "unauthorized" | "unauthorized_peer") =>
            ("permission_denied", "authorization", "Inspect the selected host's existing caller grant; do not broaden policy or replay actions."),
        Failure::Refused { code, .. } if matches!(code.as_str(), "unsupported" | "not_supported" | "unsupported_op" | "unsupported_domain" | "unknown_operation" | "unknown_op" | "unknown_domain") =>
            ("api_incompatible", "protocol", "Check both client versions and update the selected host through the signed update workflow."),
        Failure::Transport(_) if message.contains("failed to access remote 127.0.0.1:") =>
            ("agent_endpoint_unavailable", "agent_endpoint", "The desktop login reached the peer, but its Agent endpoint could not be opened. Check that peer's user client, agent-host configuration and listener; this is not proof of a permission refusal."),
        Failure::Transport(_) if message.contains("login refused") =>
            ("desktop_login_refused", "desktop_login", "Inspect the reported desktop login reason on the selected peer; Agent grants have not yet been checked."),
        Failure::Transport(_) => ("tunnel_unavailable", "transport", "Check the selected peer's NearDesk connection. Task completion remains unknown; query original operation IDs after reconnecting."),
        Failure::MissingResult => ("invalid_agent_response", "protocol", "Check client versions; the peer replied without the required result."),
        Failure::Local(_) => ("local_executor_error", "local_executor", "Inspect this local configuration and the reported executor error."),
        Failure::Refused { .. } => ("agent_request_refused", "agent", "Inspect the exact remote error. Do not infer a policy denial or expand permissions."),
    };
    json!({"code":code,"phase":phase,"next_step":next,"automatic_action_retry":false})
}

#[cfg(test)]
mod tests {
    use super::*;
    use nearlink_fleet::CallError;
    #[test]
    fn endpoint_failure_is_not_a_permission_denial_or_offline_claim() {
        let error = Failure::Transport(CallError::Link("NearDesk login refused: Failed to access remote 127.0.0.1:41120. Please make sure it is reachable/open.".into()));
        assert_eq!(diagnosis(&error)["code"], "agent_endpoint_unavailable");
        assert_eq!(error.row()["connectivity"], "unknown");
        assert_eq!(diagnosis(&Failure::Refused {code:"forbidden".into(),message:"denied".into()})["code"], "permission_denied");
        assert_eq!(diagnosis(&Failure::Refused {code:"unknown_op".into(),message:"old client".into()})["code"], "api_incompatible");
        assert_eq!(diagnosis(&Failure::Transport(CallError::Link("timed out".into())))["code"], "tunnel_unavailable");
    }
    #[test]
    fn instances_do_not_collide_within_one_clock_tick() { assert_ne!(instance(), instance()); }
}
