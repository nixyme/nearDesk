//! Thin user-process hooks. The executor is absent unless its explicit config exists.
use std::{
    path::PathBuf,
    sync::{atomic::AtomicBool, Once},
};

pub(crate) fn cli() -> Option<i32> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) != Some("--agent") {
        return None;
    }
    Some(match neardesk_agent::cli::run(&args[1..]) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("NearDesk Agent: {error}");
            1
        }
    })
}

pub(crate) fn start_user_host(default_config: PathBuf) {
    static START: Once = Once::new();
    START.call_once(|| {
        let path = std::env::var_os("NEARDESK_AGENT_HOST_CONFIG")
            .map(PathBuf::from)
            .unwrap_or(default_config);
        if !path.is_file() {
            return;
        }
        // This hook is called only by the ordinary user UI/tray, never --server/--service.
        // A second UI/tray shares an OS file lock so it cannot register the same identity twice.
        let result = std::thread::Builder::new()
            .name("neardesk-agent-host".into())
            .spawn(move || {
                let mut delay = 2;
                let mut previous_error = String::new();
                loop {
                    match neardesk_agent::run_configured_host(&path, &AtomicBool::new(false)) {
                        Ok(()) => return,
                        Err(error) => {
                            if error != previous_error {
                                hbb_common::log::warn!("NearDesk Agent host (will retry): {error}");
                                previous_error = error;
                            }
                        }
                    }
                    // A tray that initially lost the identity lock takes over when its UI exits;
                    // an offline signalling service can also recover without restarting NearDesk.
                    std::thread::sleep(std::time::Duration::from_secs(delay));
                    delay = (delay * 2).min(30);
                }
            });
        if let Err(error) = result {
            hbb_common::log::error!("NearDesk Agent thread: {error}");
        }
    });
}
