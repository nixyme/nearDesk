//! Explicit remote terminal targets. Arguments stay separate from shell input.
use base::message_proto::OpenTerminal;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum LaunchProfile {
    Wsl {
        #[serde(default)]
        distribution: String,
        #[serde(default)]
        user: String,
    },
    WindowsSsh {
        user: String,
        #[serde(default = "default_ssh_port")]
        port: u16,
    },
}

fn default_ssh_port() -> u16 {
    22
}

fn name(value: &str, required: bool) -> Result<(), String> {
    if (required && value.is_empty())
        || value.len() > 256
        || (!value.is_empty() && value.trim().is_empty())
        || value.starts_with('-')
        || value.chars().any(char::is_control)
    {
        return Err("Invalid terminal user or WSL distribution name".into());
    }
    Ok(())
}

impl LaunchProfile {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.len() > 4096 {
            return Err("Terminal profile is too large".into());
        }
        let profile: Self = serde_json::from_str(raw).map_err(|_| "Invalid terminal profile")?;
        match &profile {
            Self::Wsl { distribution, user } => {
                name(distribution, false)?;
                name(user, false)?;
            }
            Self::WindowsSsh { user, port } => {
                name(user, true)?;
                if *port == 0 {
                    return Err("SSH port must be between 1 and 65535".into());
                }
            }
        }
        Ok(profile)
    }

    pub fn json(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|e| e.to_string())
    }

    // SSH is to the controlled Windows computer itself, through its existing authenticated
    // terminal transport. The SSH client keeps its normal host-key and login checks.
    #[cfg(any(windows, test))]
    fn command_parts(&self) -> (&'static str, Vec<String>) {
        match self {
            Self::Wsl { distribution, user } => {
                let mut args = vec!["--cd".into(), "~".into()];
                if !distribution.is_empty() {
                    args.extend(["--distribution".into(), distribution.clone()]);
                }
                if !user.is_empty() {
                    args.extend(["--user".into(), user.clone()]);
                }
                ("wsl.exe", args)
            }
            Self::WindowsSsh { user, port } => (
                "OpenSSH/ssh.exe",
                vec![
                    "-tt".into(),
                    "-o".into(),
                    "ConnectTimeout=10".into(),
                    "-o".into(),
                    "ServerAliveInterval=15".into(),
                    "-o".into(),
                    "ServerAliveCountMax=3".into(),
                    "-p".into(),
                    port.to_string(),
                    "-l".into(),
                    user.clone(),
                    "127.0.0.1".into(),
                ],
            ),
        }
    }
}

pub fn normalize(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Ok(String::new());
    }
    LaunchProfile::parse(raw)?.json()
}

pub fn validate_open(open: &OpenTerminal) -> Result<String, String> {
    if open.profile.is_empty() {
        return Ok(String::new());
    }
    if !cfg!(windows) {
        return Err("WSL and Windows SSH terminal profiles require a Windows peer".into());
    }
    if open.terminal_id < 0 || !(1..=2000).contains(&open.rows) || !(1..=2000).contains(&open.cols)
    {
        return Err("Invalid terminal ID or size".into());
    }
    normalize(&open.profile)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenRequest {
    pub terminal_id: i32,
    pub rows: u32,
    pub cols: u32,
    pub profile: LaunchProfile,
}

impl OpenRequest {
    pub fn parse(raw: &str) -> Result<OpenTerminal, String> {
        if raw.len() > 8192 {
            return Err("Terminal request is too large".into());
        }
        let request: Self = serde_json::from_str(raw).map_err(|_| "Invalid terminal request")?;
        if request.terminal_id < 0
            || !(1..=2000).contains(&request.rows)
            || !(1..=2000).contains(&request.cols)
        {
            return Err("Invalid terminal ID or size".into());
        }
        let profile = normalize(&request.profile.json()?)?;
        Ok(OpenTerminal {
            terminal_id: request.terminal_id,
            rows: request.rows,
            cols: request.cols,
            profile,
            ..Default::default()
        })
    }
}

#[cfg(windows)]
pub fn command(raw: &str) -> Result<Option<portable_pty::CommandBuilder>, String> {
    if raw.is_empty() {
        return Ok(None);
    }
    let profile = LaunchProfile::parse(raw)?;
    let (relative, args) = profile.command_parts();
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let executable = std::path::PathBuf::from(root)
        .join("System32")
        .join(relative);
    if !executable.is_file() {
        return Err(match profile {
            LaunchProfile::Wsl { .. } => "WSL is not installed on this Windows computer",
            LaunchProfile::WindowsSsh { .. } => {
                "The Windows OpenSSH client is not installed on this computer"
            }
        }
        .into());
    }
    let mut command = portable_pty::CommandBuilder::new(executable);
    command.args(args);
    Ok(Some(command))
}

#[cfg(windows)]
pub fn helper_profile(encoded: Option<&String>) -> Result<String, String> {
    let Some(encoded) = encoded else {
        return Ok(String::new());
    };
    if encoded.len() > 8192 {
        return Err("Terminal helper profile is too large".into());
    }
    let bytes = hex::decode(encoded).map_err(|_| "Invalid terminal helper profile")?;
    let text = String::from_utf8(bytes).map_err(|_| "Invalid terminal helper profile")?;
    normalize(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsl_uses_the_remote_default_or_named_distribution() {
        let default = LaunchProfile::parse(r#"{"kind":"wsl"}"#).unwrap();
        assert_eq!(
            default.command_parts(),
            ("wsl.exe", vec!["--cd".into(), "~".into()])
        );
        let named =
            LaunchProfile::parse(r#"{"kind":"wsl","distribution":"Ubuntu-24.04","user":"tao"}"#)
                .unwrap();
        assert_eq!(
            named.command_parts().1,
            [
                "--cd",
                "~",
                "--distribution",
                "Ubuntu-24.04",
                "--user",
                "tao"
            ]
        );
    }

    #[test]
    fn names_are_arguments_not_commands_and_ssh_stays_on_the_peer() {
        let profile = LaunchProfile::parse(
            r#"{"kind":"windows-ssh","user":"domain\\name with spaces;$(test)","port":2222}"#,
        )
        .unwrap();
        let (program, args) = profile.command_parts();
        assert_eq!(program, "OpenSSH/ssh.exe");
        assert_eq!(
            args[args.len() - 3..],
            ["-l", "domain\\name with spaces;$(test)", "127.0.0.1"]
        );
        assert!(args.iter().any(|v| v == "2222"));
        assert!(!args.iter().any(|v| v.contains("StrictHostKeyChecking=no")));
    }

    #[test]
    fn malformed_profiles_and_unknown_options_are_rejected() {
        for raw in [
            r#"{"kind":"powershell"}"#,
            r#"{"kind":"wsl","distribution":"-e"}"#,
            r#"{"kind":"wsl","user":"a\nb"}"#,
            r#"{"kind":"windows-ssh","user":"","port":22}"#,
            r#"{"kind":"windows-ssh","user":"admin","port":0}"#,
            r#"{"kind":"windows-ssh","user":"admin","host":"other-host"}"#,
        ] {
            assert!(LaunchProfile::parse(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn requests_are_bounded_and_have_canonical_profile_identity() {
        let open =
            OpenRequest::parse(r#"{"terminal_id":9,"rows":24,"cols":80,"profile":{"kind":"wsl"}}"#)
                .unwrap();
        assert_eq!(
            open.profile,
            normalize(r#"{ "distribution":"", "kind":"wsl", "user":"" }"#).unwrap()
        );
        assert!(OpenRequest::parse(
            r#"{"terminal_id":9,"rows":0,"cols":80,"profile":{"kind":"wsl"}}"#
        )
        .is_err());
        assert!(OpenRequest::parse(
            r#"{"terminal_id":-1,"rows":24,"cols":80,"profile":{"kind":"wsl"}}"#
        )
        .is_err());
        assert_eq!(normalize("").unwrap(), "");
    }

    #[cfg(windows)]
    #[test]
    fn helper_argument_round_trips_without_windows_quote_parsing() {
        let raw = r#"{"kind":"wsl","distribution":"Ubuntu test","user":"tao"}"#;
        let encoded = hex::encode(raw);
        assert_eq!(
            helper_profile(Some(&encoded)).unwrap(),
            normalize(raw).unwrap()
        );
        assert_eq!(helper_profile(None).unwrap(), "");
        assert!(helper_profile(Some(&"invalid".into())).is_err());
    }
}
