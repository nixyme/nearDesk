use serde::{Deserialize, Serialize};

pub(super) const LOCAL: &str = "ssh-host-profiles";
pub(super) const PEER: &str = "ssh-published-profiles";

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Profiles {
    pub windows: Option<Login>,
    pub wsl: Option<Wsl>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Login {
    pub user: String,
    pub port: u16,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Wsl {
    Direct { distribution: String, user: String, port: u16 },
    Windows { distribution: String },
}

fn login_valid(user: &str, port: u16) -> bool {
    port != 0 && !user.is_empty() && user.trim() == user && !user.starts_with('-')
        && user.len() <= 256 && !user.chars().any(char::is_control)
}

impl Profiles {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.len() > 4096 { return Err("SSH 配置过长".into()); }
        let profiles: Self = serde_json::from_str(raw).map_err(|_| "SSH 配置格式无效")?;
        if profiles.windows.as_ref().is_some_and(|w| !login_valid(&w.user, w.port)) {
            return Err("请核对 Windows SSH 用户名和端口".into());
        }
        if let Some(wsl) = &profiles.wsl {
            let distribution = match wsl {
                Wsl::Direct { distribution, user, port } => {
                    if !login_valid(user, *port) { return Err("请核对 WSL SSH 用户名和端口".into()); }
                    distribution
                }
                Wsl::Windows { distribution } => {
                    if profiles.windows.is_none() { return Err("进入 WSL 需要先配置 Windows SSH".into()); }
                    distribution
                }
            };
            if !distribution.is_empty() && (distribution.len() > 64
                || !distribution.as_bytes()[0].is_ascii_alphanumeric()
                || !distribution.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))) {
                return Err("WSL 发行版名称无效".into());
            }
        }
        Ok(profiles)
    }

    pub fn wsl_target(&self) -> Result<&'static str, String> {
        match self.wsl {
            Some(Wsl::Direct { .. }) => Ok("wsl-sshd"),
            Some(Wsl::Windows { .. }) => Ok("wsl"),
            None => Err("对方尚未提供 WSL SSH 终端".into()),
        }
    }

    pub fn endpoint(&self, target: &str) -> Result<(&str, u16, &str), String> {
        match (target, &self.wsl) {
            ("wsl-sshd", Some(Wsl::Direct { user, port, distribution })) =>
                Ok((user, *port, distribution)),
            ("wsl", Some(Wsl::Windows { distribution })) =>
                self.windows.as_ref().map(|w| (w.user.as_str(), w.port, distribution.as_str()))
                    .ok_or_else(|| "对方尚未提供 Windows SSH 终端".into()),
            ("windows", _) => self.windows.as_ref().map(|w| (w.user.as_str(), w.port, ""))
                .ok_or_else(|| "对方尚未提供 Windows SSH 终端".into()),
            _ => Err("对方尚未提供这种 WSL 登录方式".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_selects_the_ssh_account_and_wsl_entry_method() {
        let direct = Profiles::parse(r#"{"windows":{"user":"desk","port":2022},"wsl":{"mode":"direct","distribution":"Ubuntu","user":"work","port":2207}}"#).unwrap();
        assert_eq!(direct.endpoint(direct.wsl_target().unwrap()).unwrap(), ("work", 2207, "Ubuntu"));
        assert_eq!(direct.endpoint("windows").unwrap(), ("desk", 2022, ""));
        let via = Profiles::parse(r#"{"windows":{"user":"desk","port":2022},"wsl":{"mode":"windows","distribution":"Debian"}}"#).unwrap();
        assert_eq!(via.endpoint(via.wsl_target().unwrap()).unwrap(), ("desk", 2022, "Debian"));
        assert!(Profiles::parse(r#"{"wsl":{"mode":"windows","distribution":"Ubuntu"}}"#).is_err());
        assert!(Profiles::parse(r#"{"wsl":{"mode":"direct","distribution":"bad&name","user":"work","port":22}}"#).is_err());
        assert!(Profiles::default().endpoint("windows").is_err());
    }
}
