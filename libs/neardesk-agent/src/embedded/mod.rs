//! Project-scoped embedded development. Sessions belong to the host, not a connection.
mod board;
mod inventory;
pub(crate) mod issues;
mod project_files;
mod resources;
mod capabilities;
mod session;
#[cfg(test)]
mod tests;
mod tools;
pub(crate) use tools::{accepts_operation, definitions, operation};

use crate::development::{safe_directory, valid_name};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Grant {
    pub inventory: bool,
    pub projects: BTreeMap<String, Project>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Project {
    pub workspace: PathBuf,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub files: bool,
    #[serde(default)]
    pub issues: bool,
    #[serde(default)]
    pub tools: BTreeMap<String, Tool>,
    #[serde(default)]
    pub serial: BTreeMap<String, Serial>,
    /// Explicit read-only protocol profiles; never grants arbitrary serial writes.
    #[serde(default)]
    pub devices: BTreeMap<String, Device>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Device {
    pub serial: String,
    pub operations: Vec<board::Operation>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tool {
    pub program: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    /// Arbitrary arguments to a shell/tool are an explicit execution grant.
    #[serde(default)]
    pub allow_args: bool,
    #[serde(default)]
    pub stdin: bool,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub resources: Vec<String>,
    #[serde(default = "duration")]
    pub max_duration_ms: u64,
}
fn duration() -> u64 {
    3_600_000
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Serial {
    pub port: String,
    pub resource: String,
    #[serde(default = "baud")]
    pub baud: usize,
    #[serde(default = "bits")]
    pub data_bits: u8,
    #[serde(default = "one")]
    pub stop_bits: u8,
    #[serde(default = "none")]
    pub parity: String,
    #[serde(default = "none")]
    pub flow_control: String,
    #[serde(default)]
    pub write: bool,
    #[serde(default = "duration")]
    pub max_duration_ms: u64,
}
impl Serial {
    fn at_current_port(&self) -> Result<Self, String> {
        let mut actual = self.clone();
        #[cfg(windows)]
        if self.port.starts_with("pnp:") {
            actual.port = inventory::resolve_serial(&self.port, &inventory::read()?)?;
        }
        Ok(actual)
    }
    pub(super) fn resource_names(&self) -> Vec<String> {
        let canonical = Path::new(&self.port).canonicalize().unwrap_or_else(|_| PathBuf::from(&self.port));
        let device = canonical.to_string_lossy().into_owned();
        // Windows names are case-insensitive; Unix device paths are not.
        #[cfg(windows)]
        let device = device.to_lowercase();
        vec![self.resource.clone(), format!("device:{device}")]
    }
}

fn baud() -> usize {
    115200
}
fn bits() -> u8 {
    8
}
fn one() -> u8 {
    1
}
fn none() -> String {
    "none".into()
}

impl Grant {
    pub fn validate(&mut self) -> Result<(), String> {
        if self.projects.len() > 64 {
            return Err("at most 64 projects per controller".into());
        }
        for (name, project) in &mut self.projects {
            valid_name(name)?;
            if !project.workspace.is_absolute() {
                return Err("project workspace must be absolute".into());
            }
            project.workspace = project
                .workspace
                .canonicalize()
                .map_err(|e| e.to_string())?;
            if !project.workspace.is_dir() {
                return Err("project workspace must be a directory".into());
            }
            for (name, tool) in &project.tools {
                valid_name(name)?;
                if !tool.program.is_absolute() {
                    return Err("tool program must be absolute".into());
                }
                check_duration(tool.max_duration_ms)?;
                check_args(&tool.args)?;
                if tool.resources.len() > 16 {
                    return Err("at most 16 resources per tool".into());
                }
                for resource in &tool.resources {
                    valid_name(resource)?;
                }
                if tool.env.len() > 64
                    || tool.env.iter().any(|(k, v)| {
                        k.is_empty()
                            || k.contains(['=', '\0'])
                            || v.contains('\0')
                            || v.len() > 8192
                    })
                {
                    return Err("invalid tool environment".into());
                }
            }
            for (name, device) in &project.devices {
                valid_name(name)?;
                let port = project.serial.get(&device.serial).ok_or("device profile references an ungranted serial port")?;
                if device.operations.is_empty() || device.operations.len() > 3 || port.data_bits != 8
                    || port.stop_bits != 1 || port.parity != "none" || port.flow_control != "none" {
                    return Err("device protocols require explicit operations and 8N1 without flow control".into());
                }
            }
            for (name, port) in &project.serial {
                valid_name(name)?;
                valid_name(&port.resource)?;
                check_duration(port.max_duration_ms)?;
                if port.port.is_empty()
                    || port.port.contains('\0')
                    || port.baud == 0
                    || port.baud > 4_000_000
                    || !(5..=8).contains(&port.data_bits)
                    || !(1..=2).contains(&port.stop_bits)
                    || !["none", "odd", "even"].contains(&port.parity.as_str())
                    || !["none", "hardware", "software"].contains(&port.flow_control.as_str())
                {
                    return Err("invalid serial settings".into());
                }
                #[cfg(windows)]
                if !port
                    .port
                    .to_ascii_uppercase()
                    .strip_prefix("COM")
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                {
                    return Err("Windows serial port must be COM followed by digits".into());
                }
                #[cfg(unix)]
                if !Path::new(&port.port).is_absolute() {
                    return Err("serial port must be absolute".into());
                }
            }
        }
        Ok(())
    }
}

fn check_duration(ms: u64) -> Result<(), String> {
    if !(100..=86_400_000).contains(&ms) {
        Err("duration_ms must be 100..86400000".into())
    } else {
        Ok(())
    }
}
fn check_args(args: &[String]) -> Result<(), String> {
    if args.len() > 256
        || args.iter().map(String::len).sum::<usize>() > 32 * 1024
        || args.iter().any(|a| a.contains('\0'))
    {
        Err("arguments exceed limit or contain NUL".into())
    } else {
        Ok(())
    }
}

pub(crate) struct Embedded {
    sessions: session::Sessions,
    directory: PathBuf,
}
impl Embedded {
    pub fn new(directory: &Path, activity: Option<crate::OperationGuardFactory>) -> Self {
        Self {
            sessions: session::Sessions::new(directory.join("embedded-sessions"), activity),
            directory: directory.to_owned(),
        }
    }
    pub fn respond(
        self: &Arc<Self>,
        peer: [u8; 32],
        grant: &Grant,
        op: &str,
        args: &Value,
    ) -> Result<Value, String> {
        match op {
            "capabilities" => {
                let mut data = capabilities::read(&self.directory, grant, args)?;
                data["runtime"] = self.sessions.snapshot(peer);
                Ok(data)
            },
            "resources" => resources::read(&self.directory, grant, args),
            "projects" => Ok(
                json!({"projects": grant.projects.iter().map(|(name,p)| json!({
                "name":name,"description":p.description,"workspace":p.workspace,"files":p.files,"issues":p.issues,
                "tools":p.tools.iter().map(|(name,t)|json!({"name":name,"program":t.program,"available":t.program.is_file(),
                    "allow_args":t.allow_args,"stdin":t.stdin,"resources":t.resources,"max_duration_ms":t.max_duration_ms})).collect::<Vec<_>>(),
                "devices":p.devices.iter().map(|(name,d)|json!({"name":name,"serial":d.serial,
                    "operations":d.operations.iter().map(|op|op.name()).collect::<Vec<_>>()})).collect::<Vec<_>>(),
                "serial":p.serial.iter().map(|(name,s)|json!({"name":name,"port":s.port,"resource":s.resource,
                    "baud":s.baud,"data_bits":s.data_bits,"stop_bits":s.stop_bits,"parity":s.parity,"flow_control":s.flow_control,"write":s.write})).collect::<Vec<_>>()
            })).collect::<Vec<_>>(),"inventory":grant.inventory}),
            ),
            "inventory" if grant.inventory => inventory::read(),
            "device_read" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct ReadDevice {
                    project: String, device: String, request_id: String, operation: board::Operation,
                    #[serde(default = "read_duration")]
                    duration_ms: u64,
                }
                fn read_duration() -> u64 { 30_000 }
                let args: ReadDevice = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
                let project = grant.projects.get(&args.project).ok_or("project is not granted")?;
                let device = project.devices.get(&args.device).ok_or("device profile is not granted")?;
                if !device.operations.contains(&args.operation) { return Err("device operation is not granted".into()); }
                let port = project.serial.get(&device.serial).ok_or("device serial port is not granted")?.clone();
                check_duration(args.duration_ms)?;
                if args.duration_ms > port.max_duration_ms || args.duration_ms > 120_000 {
                    return Err("device read duration exceeds grant or 120 second limit".into());
                }
                let port = port.at_current_port()?;
                let resources = port.resource_names();
                let request = session::Start { request_id:args.request_id, project:args.project, target:args.device,
                    args:vec![args.operation.name().into()], duration_ms:args.duration_ms };
                safe_directory(&self.directory)?;
                self.sessions.start(peer, request, session::Launch::Board(port, args.operation), &resources, false, &self.directory)
            }
            "command_start" | "serial_open" => {
                let request: session::Start =
                    serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
                let project = grant
                    .projects
                    .get(&request.project)
                    .ok_or("project is not granted")?;
                let (launch, resources, writable) = if op == "serial_open" {
                    if !request.args.is_empty() {
                        return Err("serial_open takes no command arguments".into());
                    }
                    let port = project
                        .serial
                        .get(&request.target)
                        .ok_or("serial port is not granted")?
                        .clone();
                    if request.duration_ms > port.max_duration_ms {
                        return Err("serial duration exceeds grant".into());
                    }
                    let port = port.at_current_port()?;
                    let resources = port.resource_names();
                    let writable = port.write;
                    (session::Launch::Serial(port), resources, writable)
                } else {
                    let tool = project
                        .tools
                        .get(&request.target)
                        .ok_or("tool is not granted")?
                        .clone();
                    if !tool.allow_args && !request.args.is_empty() {
                        return Err("tool does not allow extra arguments".into());
                    }
                    if request.duration_ms > tool.max_duration_ms {
                        return Err("command duration exceeds grant".into());
                    }
                    if !tool.program.is_file() {
                        return Err("tool executable is unavailable on this host".into());
                    }
                    let resources = tool.resources.clone();
                    let writable = tool.stdin;
                    (
                        session::Launch::Command {
                            tool,
                            workspace: project.workspace.clone(),
                        },
                        resources,
                        writable,
                    )
                };
                check_duration(request.duration_ms)?;
                check_args(&request.args)?;
                safe_directory(&self.directory)?;
                self.sessions
                    .start(peer, request, launch, &resources, writable, &self.directory)
            }
            "session_poll" => self.sessions.poll(peer, args),
            "session_input" => self.sessions.input(peer, args),
            "session_stop" => self.sessions.stop(peer, args),
            "issues" => {
                let project = args["project"]
                    .as_str()
                    .and_then(|n| grant.projects.get(n))
                    .ok_or("project is not granted")?;
                if !project.issues {
                    return Err("project issue inbox is not granted".into());
                }
                issues::respond(&project.workspace, args)
            }
            "project_file" => {
                let project = args["project"]
                    .as_str()
                    .and_then(|n| grant.projects.get(n))
                    .ok_or("project is not granted")?;
                if !project.files {
                    return Err("project file operations are not granted".into());
                }
                safe_directory(&self.directory)?;
                project_files::execute(&project.workspace, &self.directory, args)
            }
            _ => Err("embedded operation is unknown or not granted".into()),
        }
    }
}
