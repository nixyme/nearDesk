//! The local diagnosis and MCP surface, started with the client (task 23 ①).
//!
//! It lives in `base` and is started from the tray path rather than from `core_main` because
//! it must start exactly when the user-facing client starts. The service process must not open a
//! second listener in its own session, and a user who hides the tray still deserves the surface.
//!
//! Loopback only, port 9876 with backoff, one listener per user session. A failure to bind is
//! logged and the client carries on: a diagnosis surface that could prevent the product from
//! starting would be worse than not having one.

use log::{info, warn};

/// Starts the surface on a background thread. Called once at client startup.
pub fn spawn() {
    align_data_dir_with_app_name();
    std::thread::spawn(|| match nearlink_mcp::http::bind_local(nearlink_mcp::MCP_PORT, 10) {
        Ok((listener, port)) => {
            info!("agent face listening on http://127.0.0.1:{port}");
            if let Err(error) = nearlink_mcp::http::serve_on(listener) {
                warn!("agent face stopped: {error}");
            }
        }
        Err(error) => warn!("agent face could not bind a loopback port: {error}"),
    });
}

/// One product directory for the user.
///
/// The strategy layers and the authorization file belong beside this application's own
/// configuration, not in a second directory named after a component the user never installed.
fn align_data_dir_with_app_name() {
    if std::env::var_os("NEARLINK_APP_NAME").is_some() {
        return;
    }
    let name = hbb_common::config::APP_NAME
        .read()
        .map(|name| name.clone())
        .unwrap_or_else(|_| "NearDesk".to_owned());
    std::env::set_var("NEARLINK_APP_NAME", name);
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_face_answers_the_manifest_on_a_loopback_port() {
        super::spawn();
        // Binding happens on the spawned thread, so a probe may run before it is ready.
        let mut answered = None;
        for _ in 0..40 {
            for port in nearlink_mcp::MCP_PORT..nearlink_mcp::MCP_PORT + 10 {
                if manifest_from(port).unwrap_or(false) {
                    answered = Some(port);
                    break;
                }
            }
            if answered.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            answered.is_some(),
            "the agent face must answer /agent-manifest.txt on a loopback port"
        );
    }

    fn manifest_from(port: u16) -> std::io::Result<bool> {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))?;
        let request = format!(
            "GET /agent-manifest.txt HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes())?;
        let mut response = String::new();
        stream.read_to_string(&mut response)?;
        Ok(response.contains("200") && response.contains("I am NearLink"))
    }

    #[test]
    fn the_app_name_comes_from_the_host_identity() {
        // The environment is process-wide, so assert the derivation rather than set it.
        let name = hbb_common::config::APP_NAME
            .read()
            .map(|name| name.clone())
            .unwrap_or_default();
        assert!(!name.is_empty());
    }
}
