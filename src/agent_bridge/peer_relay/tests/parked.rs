//! Three independent Windows profiles, two loopback tickets and no reachable
//! rendezvous server. Walk both production activation paths through to login.
use super::*;
use ::windows::{
    core::{PCWSTR, PWSTR},
    Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::Threading::{
            CreateProcessW, GetExitCodeProcess, WaitForSingleObject, CREATE_NO_WINDOW,
            CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
        },
    },
};
use base::message_proto::LoginRequest;
use hbb_common::{
    config::LocalConfig,
    serde_json::{self, json, Value},
    tokio::net::TcpListener,
};
use standby::relay_fixture;
use std::{fs, os::windows::ffi::OsStrExt, path::PathBuf};

const ROLE: &str = "NEARDESK_TEST_PARKED_ROLE";
const ROOM: &str = "NEARDESK_TEST_PARKED_ROOM";
const TEST: &str = "agent_bridge::peer_relay::tests::parked::uses_both_tickets";

#[test]
fn uses_both_tickets() {
    if let Ok(id) = std::env::var(ROLE) {
        let room = PathBuf::from(std::env::var_os(ROOM).unwrap());
        assert_eq!(Config::path(""), room.join(&id));
        std::panic::set_hook(Box::new(|info| {
            let _ = fs::write(Config::path("failure"), info.to_string());
        }));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let device = device(&id, room);
            assert!(
                std::mem::size_of_val(&device) < 128 * 1024,
                "large device future: {}",
                std::mem::size_of_val(&device)
            );
            timeout(Duration::from_secs(12), device).await.unwrap();
        });
        fs::write(Config::path("passed"), b"ok").unwrap();
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let mut children = Vec::new();
    for id in ["A", "B", "C"] {
        let profile = root.path().join(id);
        fs::create_dir(&profile).unwrap();
        // std::process::Command inherits active Winsock handles from parallel
        // tests. That keeps unrelated sockets alive until all three nodes exit.
        let exe = std::env::current_exe().unwrap();
        let exe: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
        let mut args: Vec<u16> = format!("node --exact {TEST}\0").encode_utf16().collect();
        let mut env: Vec<u16> = format!("{ROLE}={id}\0{ROOM}={}\0NEARDESK_TEST_CONFIG_DIR={}\0NEARDESK_TRANSPORT=off\0SystemRoot={}\0TEMP={}\0TMP={}\0\0",
            root.path().display(),profile.display(),std::env::var("SystemRoot").unwrap(),profile.display(),profile.display())
            .encode_utf16().collect();
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as _,
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        // SAFETY: NUL-terminated UTF-16 buffers remain live through CreateProcessW.
        // No handles are inherited. The parent owns both returned handles.
        unsafe {
            CreateProcessW(
                PCWSTR(exe.as_ptr()),
                Some(PWSTR(args.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                Some(env.as_mut_ptr().cast()),
                PCWSTR::null(),
                &startup,
                &mut process,
            )
            .unwrap();
            CloseHandle(process.hThread).unwrap();
        }
        children.push((profile, process.hProcess));
    }
    let mut failures = String::new();
    for (profile, child) in children {
        let mut exit = 1;
        // SAFETY: each process handle belongs to this parent and is closed once.
        let done = unsafe {
            let done = WaitForSingleObject(child, 20000);
            GetExitCodeProcess(child, &mut exit).unwrap();
            CloseHandle(child).unwrap();
            done == WAIT_OBJECT_0
        };
        if !done || exit != 0 || !profile.join("passed").exists() {
            let error = fs::read_to_string(profile.join("failure")).unwrap_or_default();
            failures.push_str(&format!("{profile:?} exit {exit} {error}\n"));
        }
    }
    assert!(failures.is_empty(), "{failures}");
}

fn access(peer: &Member, allow: bool) {
    let key = hex::encode(&peer.key);
    let request = |op: Value| -> Value {
        serde_json::from_str(
            &crate::contact_access::service_request(&format!("contact-access:{op}")).unwrap(),
        )
        .unwrap()
    };
    let current = request(json!({"op":"load","peer":peer.id,"verified_key":key}));
    let permissions: serde_json::Map<String, Value> = crate::contact_access::CAPABILITIES
        .iter()
        .map(|&name| (name.into(), json!(name == "tunnel")))
        .collect();
    let result = request(
        json!({"op":"save","revision":current["revision"],"peer":peer.id,"verified_key":key,
        "rule":{"key":key,"allowed":true,"device_relay":allow,"permissions":permissions}}),
    );
    assert!(result.get("error").is_none(), "{}", result["error"]);
    assert_eq!(peer.permitted(), allow);
}

async fn device(id: &str, room: PathBuf) {
    Config::set_id(id);
    Config::set_option("custom-rendezvous-server".into(), "127.0.0.1:1".into());
    LocalConfig::set_option(keys::OPTION_ENABLE_IPV6_PUNCH.into(), "N".into());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let announce = json!([Config::get_key_pair().1, port]);
    let write =
        |name: &str, value: &[u8]| neardesk_update::atomic_write(&room.join(name), value).unwrap();
    write(
        &format!("node-{id}"),
        &serde_json::to_vec(&announce).unwrap(),
    );
    let lookup = |peer: &'static str| {
        let path = room.join(format!("node-{peer}"));
        async move {
            loop {
                if let Ok(bytes) = fs::read(&path) {
                    let (key, port): (Vec<u8>, u16) = serde_json::from_slice(&bytes).unwrap();
                    let req = json!({"op":"pair","peer":peer,"key":hex::encode(&key),"platform":"Windows"});
                    ssh_trust::service_request(&format!("ssh-trust:{req}")).unwrap();
                    assert!(ssh_trust::service_trusts(peer, &key));
                    return (
                        Member {
                            id: peer.into(),
                            key,
                        },
                        port,
                    );
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    };
    let hash = Hash {
        salt: "salt".into(),
        challenge: "session".into(),
        ..Default::default()
    };
    match id {
        "A" => {
            let (b, _) = lookup("B").await;
            let (c, port) = lookup("C").await;
            access(&b, true);
            access(&c, true);
            relay_fixture::reserve("C", &c.key, port, false);
            write("ready", b"ok");
            let (stream, role) = relay_fixture::activate(listener, "B", &b.key).await;
            assert_eq!(role, REQUEST);
            let Route::Forward(route) = setup(stream, b, role).await.unwrap() else {
                panic!()
            };
            let revoke = async {
                while !room.join("received").exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                access(&c, false);
            };
            let (result, ()) = tokio::join!(route.run(), revoke);
            assert!(result.unwrap_err().to_string().contains("withdrawn"));
        }
        "B" => {
            let (a, port) = lookup("A").await;
            let (c, _) = lookup("C").await;
            while !room.join("ready").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            relay_fixture::reserve("A", &a.key, port, true);
            assert!(standby::has_helper("C"));
            let mut session = dial::via(a, c, true).await.unwrap().stream;
            let mut login = LoginRequest {
                my_id: id.into(),
                username: "C".into(),
                ..Default::default()
            };
            crate::contact_access::sign_login(&mut login, &hash);
            let mut msg = Message::new();
            msg.set_login_request(login);
            session.send(&msg).await.unwrap();
            assert_eq!(read(&mut session, 16).await.unwrap(), b"verified");
            write("received", b"ok");
            assert!(read(&mut session, 16).await.is_err());
        }
        "C" => {
            let (a, _) = lookup("A").await;
            let _ = lookup("B").await;
            let (stream, role) = relay_fixture::activate(listener, "A", &a.key).await;
            assert_eq!(role, DELIVER);
            let Route::Incoming(mut path, b) = setup(stream, a, role).await.unwrap() else {
                panic!()
            };
            assert_eq!(b.id, "B");
            let mut msg =
                Message::parse_from_bytes(&read(&mut path.stream, 4096).await.unwrap()).unwrap();
            ORIGIN
                .scope(b, async {
                    assert!(allows_message(&msg, &hash));
                    msg.mut_login_request().my_id = "A".into();
                    assert!(!allows_message(&msg, &hash));
                })
                .await;
            path.stream.send_raw(b"verified".to_vec()).await.unwrap();
            assert!(read(&mut path.stream, 16).await.is_err());
        }
        _ => unreachable!(),
    }
}
