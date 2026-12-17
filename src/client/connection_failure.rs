pub(crate) fn connection_failure_kind(kind: &str, title: &str, raw: &str) -> &'static str {
    if kind == "re-input-password" { return "credentials"; }
    if !matches!(kind, "error" | "relay-hint" | "relay-hint2") || title != "Connection Error" {
        return "";
    }
    let text = raw.to_ascii_lowercase();
    if text.contains("offline") || text == "id does not exist" {
        "peer_unavailable"
    } else if text.contains("permission denied") || text.contains("not allowed") || text.contains("wrong password")
        || text.contains("rejected by the peer") || text.contains("denied by the peer") {
        "credentials"
    } else if text.contains("network is unreachable") || text.contains("network is down")
        || text.contains("os error 10050") || text.contains("os error 10051") {
        "local_network"
    } else if text.contains("no direct") || text.contains("udp candidate search timed out")
        || text.contains("nearlink path") || text.contains("webrtc wait_connected timeout") {
        "direct_path"
    } else if text.contains("rendezvous") || text.contains("relay") || text.contains("signaling") {
        "contact_service"
    } else if text == "timeout" || text.contains("reset by the peer") {
        "interrupted"
    } else { "" }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn connection_failure_kind_preserves_authentication_and_unknown_errors() {
        for (text, category) in [("Remote desktop is offline", "peer_unavailable"),
            ("No direct connection: the network is unreachable", "local_network"),
            ("Permission denied", "credentials"), ("No direct transport available", "direct_path"),
            ("Failed to connect via rendezvous server", "contact_service"), ("Unknown codec", "")] {
            assert_eq!(connection_failure_kind("error", "Connection Error", text), category);
        }
        assert_eq!(connection_failure_kind("input-password", "Password", ""), "");
    }
}
