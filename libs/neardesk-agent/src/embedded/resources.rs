//! Read-only snapshots of granted resources and the same kernel locks used by execution.
use super::Grant;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_ENTRIES: usize = 512;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    project: Option<String>,
}

pub(super) fn read(directory: &Path, grant: &Grant, args: &Value) -> Result<Value, String> {
    let query: Query = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
    if query
        .project
        .as_ref()
        .is_some_and(|name| !grant.projects.contains_key(name))
    {
        return Err("project is not granted".into());
    }
    let projects: Vec<_> = grant
        .projects
        .iter()
        .filter(|(name, _)| {
            query
                .project
                .as_ref()
                .map_or(true, |selected| *name == selected)
        })
        .collect();
    let entries: usize = projects
        .iter()
        .map(|(_, p)| p.tools.len() + p.serial.len() + p.devices.len())
        .sum();
    if entries > MAX_ENTRIES {
        return Err("resource view exceeds 512 entries; select a single project".into());
    }
    let mut names = BTreeSet::new();
    for (_, project) in &projects {
        for tool in project.tools.values() {
            names.extend(tool.resources.iter().cloned());
        }
        for port in project.serial.values() {
            names.extend(port.resource_names());
        }
    }
    if names.len() > MAX_ENTRIES {
        return Err("resource view exceeds 512 locks; select a single project".into());
    }
    let directory_error = match fs::symlink_metadata(directory) {
        Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
            Some("task directory is redirected".to_owned())
        }
        Ok(_) => None,
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => Some(e.to_string()),
    };
    let states: BTreeMap<_, _> = names
        .into_iter()
        .map(|name| {
            let path = directory.join(format!(
                "resource-{}.lock",
                hex::encode(Sha256::digest(name.as_bytes()))
            ));
            let result = match &directory_error {
                Some(e) => Err(e.clone()),
                None => lock_state(&path),
            };
            let row = match result {
                Ok(busy) => json!({"name":name,"state":if busy {"busy"} else {"free"}}),
                Err(error) => json!({"name":name,"state":"unknown","error":error}),
            };
            (name, row)
        })
        .collect();
    let state = |names: &[String]| {
        if names
            .iter()
            .any(|n| states.get(n).is_some_and(|v| v["state"] == "busy"))
        {
            "busy"
        } else if names
            .iter()
            .any(|n| states.get(n).map_or(true, |v| v["state"] != "free"))
        {
            "unknown"
        } else {
            "free"
        }
    };
    let mut rows = Vec::new();
    for (name, project) in projects {
        let mut devices = Vec::new();
        for (name, device) in &project.devices {
            let port = project
                .serial
                .get(&device.serial)
                .ok_or("device serial port is not granted")?;
            let resources = port.resource_names();
            devices.push(json!({"name":name,"serial":device.serial,
                "operations":device.operations.iter().map(|o|o.name()).collect::<Vec<_>>(),
                "resources":resources,"lock_state":state(&resources),"presence":"not_checked"}));
        }
        rows.push(json!({"name":name,"files":project.files,"issues":project.issues,
            "tools":project.tools.iter().map(|(name,t)|json!({"name":name,"program_available":t.program.is_file(),
                "resources":t.resources,"lock_state":state(&t.resources)})).collect::<Vec<_>>(),
            "serial":project.serial.iter().map(|(name,p)|{ let resources=p.resource_names();
                json!({"name":name,"port":p.port,"write":p.write,"max_duration_ms":p.max_duration_ms,"resources":resources,
                    "lock_state":state(&resources),"presence":"not_checked"}) }).collect::<Vec<_>>(),
            "devices":devices}));
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_millis() as u64;
    Ok(
        json!({"observed_unix_ms":now,"runtime":{"os":std::env::consts::OS,"arch":std::env::consts::ARCH},
        "projects":rows,"resources":states.into_values().collect::<Vec<_>>(),
        "lock_scope":"neardesk_executor","snapshot_only":true,"hardware_probed":false}),
    )
}

fn lock_state(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() || meta.file_type().is_symlink() => {
            return Err("lock path is redirected or not a file".into())
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.to_string()),
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(7);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        #[cfg(windows)]
        Err(e) if e.raw_os_error() == Some(32) => return Ok(true), // Exclusive sharing is the executor's Windows lock.
        Err(e) => return Err(e.to_string()),
    };
    if crate::files::opened_path(&file).map_err(|e| e.to_string())? != path {
        return Err("lock path changed during inspection".into());
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::WouldBlock {
                return Ok(true);
            }
            return Err(error.to_string());
        }
    }
    // Dropping this handle immediately releases the probe. Execution must acquire its own lock.
    Ok(false)
}

#[cfg(test)]
#[path = "resources_tests.rs"]
mod tests;
