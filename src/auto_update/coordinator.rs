use neardesk_update::Result;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Command {
    Status,
    Check,
    Import { request: neardesk_update::IpcPush },
    Apply { digest: String, #[serde(default)] disconnect: bool },
    Cancel { digest: String },
    Rollback { digest: String },
    Reject { sequence: u64, reason: String },
}

pub fn is_follower() -> Result<bool> {
    Ok(super::activity::managed_directory()
        .map_err(|error| error.to_string())?
        .is_some()
        && !crate::is_server())
}

/// This is invoked only after the main Windows IPC channel has authenticated the calling
/// executable and interactive user. Import and the install receipt run off the IPC listener.
pub fn accept(command: Command) -> std::result::Result<String, String> {
    if !super::owns_product()
        || !crate::is_server()
        || super::activity::managed_directory()
            .map_err(|error| error.to_string())?
            .is_none()
    {
        return Err("managed update service is unavailable".into());
    }
    let message = match command {
        Command::Status => return Ok(super::status_json()),
        Command::Cancel { digest } => {
            super::host::cancel_waiting(&validate_digest(digest)?).map_err(|e| e.to_string())?;
            return Ok("cancelled".into());
        }
        Command::Check => super::Message::Check,
        Command::Import { request } => return super::forwarded::accept(request),
        Command::Apply { digest, disconnect } => return super::apply_now(validate_digest(digest)?, disconnect)
            .map_err(|error| error.to_string()),
        Command::Rollback { digest } => super::Message::Rollback(validate_digest(digest)?),
        Command::Reject { sequence, reason } => {
            if reason.len() > 512 {
                return Err("update rejection detail is too long".into());
            }
            super::Message::Rejected(sequence, reason)
        }
    };
    if !matches!(message, super::Message::Check) {
        super::interrupt_download();
    }
    let control = super::CONTROL.lock().unwrap();
    control
        .as_ref()
        .ok_or("update worker is unavailable")?
        .send(message)
        .map_err(|error| error.to_string())?;
    Ok("{}".into())
}

fn validate_digest(digest: String) -> std::result::Result<String, String> {
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("invalid requested version identity".into());
    }
    Ok(digest)
}

pub async fn request(command: Command) -> Result<String> {
    let mut stream = crate::ipc::connect(1000, "")
        .await
        .map_err(|error| error.to_string())?;
    exchange(&mut stream, &crate::ipc::Data::UpdateCommand(command)).await
}

pub(super) async fn exchange(
    stream: &mut crate::ipc::ConnectionTmpl<parity_tokio_ipc::ConnectionClient>,
    message: &crate::ipc::Data,
) -> Result<String> {
    use crate::ipc::Data::UpdateCommand;
    let response_timeout = match message {
        UpdateCommand(Command::Apply { .. }) => super::APPLY_ACK_TIMEOUT.as_millis() as u64,
        UpdateCommand(Command::Import { request: neardesk_update::IpcPush::Finish { .. } }) => 15_000,
        _ => 2000,
    };
    stream
        .send(message)
        .await
        .map_err(|error| error.to_string())?;
    match stream
        .next_timeout(response_timeout)
        .await
        .map_err(|error| error.to_string())?
    {
        Some(crate::ipc::Data::UpdateResponse(result)) => result.map_err(Into::into),
        _ => Err("update service did not acknowledge the request".into()),
    }
}

#[cfg(test)]
#[test]
fn old_manual_requests_never_authorize_disconnect() {
    let command = serde_json::from_str::<Command>(r#"{"action":"apply","digest":"selected"}"#).unwrap();
    assert!(matches!(command, Command::Apply { disconnect: false, .. }));
    assert!(serde_json::from_str::<Command>(r#"{"action":"rollback","digest":"selected","disconnect":true}"#).is_err());
}
