use super::*;
use std::path::PathBuf;

struct Fixture {
    root: PathBuf,
    grant: Grant,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "neardesk-resource-view-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        #[cfg(windows)]
        let port = "COM999999".to_owned();
        #[cfg(unix)]
        let port = root.join("nonexistent-port").to_string_lossy().into_owned();
        let mut grant: Grant = serde_json::from_value(json!({"projects":{"lab":{"workspace":root,
            "tools":{"probe":{"program":std::env::current_exe().unwrap(),"resources":["board"]}},
            "serial":{"usb":{"port":port,"resource":"board"}},
            "devices":{"fc":{"serial":"usb","operations":["aifpv_info"]}}},
            "private-project":{"workspace":root,"tools":{"secret-tool":{"program":root.join("missing-tool"),"resources":["private-lock"]}}}}})).unwrap();
        grant.validate().unwrap();
        Self { root, grant }
    }
    fn directory(&self) -> PathBuf {
        self.root.join("agent-tasks")
    }
    fn snapshot(&self) -> Value {
        read(&self.directory(), &self.grant, &json!({"project":"lab"})).unwrap()
    }
    fn lock_path(&self, name: &str) -> PathBuf {
        self.directory().join(format!(
            "resource-{}.lock",
            hex::encode(Sha256::digest(name.as_bytes()))
        ))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn resource_queries_are_read_only_and_project_scoped() {
    let f = Fixture::new();
    let view = f.snapshot();
    assert!(!f.directory().exists());
    assert_eq!(view["hardware_probed"], false);
    assert_eq!(view["projects"][0]["tools"][0]["program_available"], true);
    assert_eq!(view["projects"][0]["devices"][0]["presence"], "not_checked");
    assert_eq!(view["projects"][0]["serial"][0]["lock_state"], "free");
    assert!(!view.to_string().contains("private-"));
    assert!(read(&f.directory(), &f.grant, &json!({"project":"ungranted"})).is_err());
    assert!(read(&f.directory(), &f.grant, &json!({"unexpected":true})).is_err());
    let empty = read(&f.directory(), &Grant::default(), &json!({})).unwrap();
    assert_eq!(empty["projects"], json!([]));
    assert_eq!(empty["resources"], json!([]));
}

#[test]
fn named_and_device_locks_are_visible_and_errors_are_not_reported_free() {
    let f = Fixture::new();
    fs::create_dir(f.directory()).unwrap();
    let lease = crate::lock::acquire(&f.lock_path("board")).unwrap();
    let view = f.snapshot();
    assert_eq!(view["projects"][0]["tools"][0]["lock_state"], "busy");
    assert_eq!(view["projects"][0]["devices"][0]["lock_state"], "busy");
    drop(lease);
    assert_eq!(
        f.snapshot()["projects"][0]["tools"][0]["lock_state"],
        "free"
    );

    let port = &f.grant.projects["lab"].serial["usb"];
    let device = port.resource_names()[1].clone();
    let lease = crate::lock::acquire(&f.lock_path(&device)).unwrap();
    assert_eq!(
        f.snapshot()["projects"][0]["serial"][0]["lock_state"],
        "busy"
    );
    assert_eq!(
        f.snapshot()["projects"][0]["tools"][0]["lock_state"],
        "free"
    );
    drop(lease);

    fs::remove_file(f.lock_path("board")).unwrap();
    fs::create_dir(f.lock_path("board")).unwrap();
    let view = f.snapshot();
    assert_eq!(view["projects"][0]["devices"][0]["lock_state"], "unknown");
    assert!(view["resources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["name"] == "board" && r["error"].is_string()));
}

#[test]
fn serial_lock_names_follow_the_operating_system_namespace() {
    let f = Fixture::new();
    let mut upper = f.grant.projects["lab"].serial["usb"].clone();
    #[cfg(windows)] { upper.port = "COM999999".into(); }
    #[cfg(unix)] { upper.port = f.root.join("NotADevice").to_string_lossy().into_owned(); }
    let mut lower = upper.clone();
    lower.port = upper.port.to_lowercase();
    #[cfg(windows)] assert_eq!(upper.resource_names(), lower.resource_names());
    #[cfg(unix)] assert_ne!(upper.resource_names()[1], lower.resource_names()[1]);
}
