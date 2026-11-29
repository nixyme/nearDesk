use crate::client::translate;
#[cfg(windows)]
use crate::ipc::Data;
#[cfg(windows)]
use hbb_common::tokio;
use hbb_common::{allow_err, log};
use base::config::keys;
use std::sync::{Arc, Mutex};
#[cfg(windows)]
use std::time::Duration;

pub fn start_tray() {
    #[cfg(windows)]
    if !crate::platform::windows::try_lock_tray_single_instance() {
        log::info!("Another tray process is already running in this session");
        return;
    }
    base::agent_face::spawn();
    let hide_tray = crate::ui_interface::get_builtin_option(keys::OPTION_HIDE_TRAY) == "Y";
    #[cfg(not(any(windows, target_os = "macos")))]
    if hide_tray {
        return;
    }

    #[cfg(target_os = "linux")]
    crate::server::check_zombie();

    allow_err!(make_tray(hide_tray));
}

/// Whether the Flutter main window (visible or hidden) is running.
#[cfg(windows)]
fn main_window() -> winapi::shared::windef::HWND {
    use winapi::um::winuser::FindWindowW;
    let identity = crate::get_app_name();
    let display = if identity == "NearDesk" {
        "NearDesk MCP".to_owned()
    } else {
        identity
    };
    let class: Vec<u16> = "FLUTTER_RUNNER_WIN32_WINDOW\0".encode_utf16().collect();
    let title: Vec<u16> = display.encode_utf16().chain(Some(0)).collect();
    unsafe { FindWindowW(class.as_ptr(), title.as_ptr()) }
}

// Pin the original process until it exits, including when the background launcher
// has not created its HWND yet. The HWND lookup is scoped to this Windows desktop.
#[cfg(windows)]
struct MainWindowExit {
    process: std::os::windows::io::OwnedHandle,
    pid: u32,
    posted: bool,
    started: std::time::Instant,
}

#[cfg(windows)]
impl MainWindowExit {
    fn new(launcher: Option<&mut std::process::Child>) -> std::io::Result<Option<Self>> {
        use std::{
            io,
            os::windows::io::{AsHandle, FromRawHandle},
        };
        use winapi::um::{
            processthreadsapi::OpenProcess, winnt::SYNCHRONIZE, winuser::GetWindowThreadProcessId,
        };

        let window = main_window();
        let (pid, process) = if !window.is_null() {
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(window, &mut pid) };
            let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            (pid, unsafe {
                std::os::windows::io::OwnedHandle::from_raw_handle(handle.cast())
            })
        } else if let Some(child) = launcher {
            if child.try_wait()?.is_some() {
                return Ok(None);
            }
            (child.id(), child.as_handle().try_clone_to_owned()?)
        } else {
            return Ok(None);
        };
        Ok(Some(Self {
            process,
            pid,
            posted: false,
            started: std::time::Instant::now(),
        }))
    }

    fn finished(
        &mut self,
        find_window: impl FnOnce() -> winapi::shared::windef::HWND,
    ) -> std::io::Result<bool> {
        use std::{io, os::windows::io::AsRawHandle};
        use winapi::{
            shared::winerror::WAIT_TIMEOUT,
            um::{
                synchapi::WaitForSingleObject,
                winbase::WAIT_OBJECT_0,
                winuser::{GetWindowThreadProcessId, PostMessageW, RegisterWindowMessageW},
            },
        };
        match unsafe { WaitForSingleObject(self.process.as_raw_handle().cast(), 0) } {
            WAIT_OBJECT_0 => return Ok(true),
            WAIT_TIMEOUT => {}
            _ => return Err(io::Error::last_os_error()),
        }
        if self.started.elapsed() > Duration::from_secs(30) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "main window did not exit",
            ));
        }
        if !self.posted {
            let window = find_window();
            let mut pid = 0;
            if !window.is_null() {
                unsafe { GetWindowThreadProcessId(window, &mut pid) };
            }
            if pid == self.pid {
                let name: Vec<_> = "NearDesk.Tray.Exit.v1\0".encode_utf16().collect();
                let message = unsafe { RegisterWindowMessageW(name.as_ptr()) };
                if message == 0 || unsafe { PostMessageW(window, message, pid as _, 0) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                self.posted = true;
            }
        }
        Ok(false)
    }
}

#[cfg(all(test, windows))]
mod exit_tests {
    use super::MainWindowExit;
    use std::{
        os::windows::io::{AsHandle, BorrowedHandle},
        process::{Command, Stdio},
        ptr::null_mut,
        time::Instant,
    };
    use winapi::um::{
        processthreadsapi::GetCurrentProcess,
        winuser::{
            CreateWindowExW, DestroyWindow, PeekMessageW, RegisterWindowMessageW, HWND_MESSAGE,
            PM_REMOVE,
        },
    };

    #[test]
    fn exit_targets_only_the_pinned_process_and_waits_for_its_termination() {
        // Message-only fixture window and a private child held open by stdin.
        let class: Vec<_> = "STATIC\0".encode_utf16().collect();
        let window = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                null_mut(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        assert!(!window.is_null());
        let mut child = Command::new("cmd.exe")
            .args(["/d", "/q"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut other = MainWindowExit {
            process: child.as_handle().try_clone_to_owned().unwrap(),
            pid: child.id(),
            posted: false,
            started: Instant::now(),
        };
        assert!(!other.finished(|| window).unwrap());
        assert!(!other.posted);
        drop(child.stdin.take());
        child.wait().unwrap();
        assert!(other
            .finished(|| panic!("an exited target must never be replaced"))
            .unwrap());

        let current = unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess().cast()) };
        let mut target = MainWindowExit {
            process: current.try_clone_to_owned().unwrap(),
            pid: std::process::id(),
            posted: false,
            started: Instant::now(),
        };
        assert!(!target.finished(|| window).unwrap());
        assert!(target.posted);
        assert!(!target.finished(|| panic!("already posted")).unwrap());
        let name: Vec<_> = "NearDesk.Tray.Exit.v1\0".encode_utf16().collect();
        unsafe {
            let id = RegisterWindowMessageW(name.as_ptr());
            let mut msg = std::mem::zeroed();
            assert_ne!(PeekMessageW(&mut msg, window, id, id, PM_REMOVE), 0);
            assert_eq!(msg.wParam, target.pid as usize);
            assert_eq!(PeekMessageW(&mut msg, window, id, id, PM_REMOVE), 0);
            DestroyWindow(window);
        }
    }
}

fn make_tray(hide_tray: bool) -> hbb_common::ResultType<()> {
    // https://github.com/tauri-apps/tray-icon/blob/dev/examples/tao.rs
    use hbb_common::anyhow::Context;
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tray_icon::{
        menu::{Menu, MenuEvent, MenuItem},
        TrayIcon, TrayIconBuilder, TrayIconEvent as TrayEvent,
    };

    let icon = if hide_tray {
        None
    } else {
        #[cfg(target_os = "macos")]
        let fallback = include_bytes!("../res/mac-tray-dark-x2.png"); // template icon
        #[cfg(not(target_os = "macos"))]
        let fallback = include_bytes!("../res/tray-icon.ico");
        let image = match load_icon_from_asset() {
            Some(image) => image,
            None => image::load_from_memory(fallback).context("Failed to decode tray icon")?,
        }.into_rgba8();
        let (width, height) = image.dimensions();
        Some(tray_icon::Icon::from_rgba(image.into_raw(), width, height)
            .context("Failed to open icon")?)
    };

    let mut event_loop = EventLoopBuilder::new().build();

    let tray_menu = Menu::new();
    let hide_stop_service = crate::ui_interface::get_builtin_option(
        keys::OPTION_HIDE_STOP_SERVICE,
    ) == "Y";
    // The tray icon is only shown when the service is running, so we don't need to check
    // the `stop-service` option here.
    let quit_i = if !hide_stop_service {
        Some(MenuItem::new(translate("Stop service".to_owned()), true, None))
    } else {
        None
    };
    let open_i = MenuItem::new(translate("Open".to_owned()), true, None);
    // Managed NearDesk builds hide "Stop service" (the service must stay available),
    // which used to leave the tray with no way to close the foreground application.
    // Closing the event loop ends the tray process; the service and its host
    // mediator are unaffected.
    let exit_i = MenuItem::new(translate("Exit".to_owned()), true, None);
    if let Some(quit_i) = &quit_i {
        tray_menu.append_items(&[&open_i, quit_i, &exit_i]).ok();
    } else {
        tray_menu.append_items(&[&open_i, &exit_i]).ok();
    }
    let tooltip = |count: usize| {
        let identity = crate::get_app_name();
        let display_name = if identity == "NearDesk" { "NearDesk MCP" } else { &identity };
        if count == 0 {
            if cfg!(windows) && crate::get_app_name() == "NearDesk" {
                return display_name.to_owned();
            }
            format!(
                "{} {}",
                display_name,
                translate("Service is running".to_owned()),
            )
        } else {
            format!(
                "{} - {}\n{}",
                display_name,
                translate("Ready".to_owned()),
                translate("{".to_string() + &format!("{count}") + "} sessions"),
            )
        }
    };
    let mut _tray_icon: Arc<Mutex<Option<TrayIcon>>> = Default::default();

    let menu_channel = MenuEvent::receiver();
    let tray_channel = TrayEvent::receiver();
    #[cfg(windows)]
    let (ipc_sender, ipc_receiver) = std::sync::mpsc::channel::<Data>();

    let open_func = move || {
        if cfg!(not(feature = "flutter")) {
            crate::run_me::<&str>(vec![]).ok();
            return;
        }
        #[cfg(target_os = "macos")]
        crate::platform::macos::handle_application_should_open_untitled_file();
        #[cfg(target_os = "windows")]
        {
            // Do not use "start uni link" way, it may not work on some Windows, and pop out error
            // dialog, I found on one user's desktop, but no idea why, Windows is shit.
            // Use `run_me` instead.
            // `allow_multiple_instances` in `flutter/windows/runner/main.cpp` allows only one instance without args.
            crate::run_me::<&str>(vec![]).ok();
        }
        #[cfg(target_os = "linux")]
        {
            // Do not use "xdg-open", it won't read the config.
            if crate::dbus::invoke_new_connection(crate::get_uri_prefix()).is_err() {
                if let Ok(task) = crate::run_me::<&str>(vec![]) {
                    crate::server::CHILD_PROCESS.lock().unwrap().push(task);
                }
            }
        }
    };

    #[cfg(windows)]
    if !hide_tray {
        std::thread::spawn(move || start_query_session_count(ipc_sender));
    }
    #[cfg(windows)]
    let mut last_click = std::time::Instant::now();
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::EventLoopExtMacOS;
        event_loop.set_activation_policy(tao::platform::macos::ActivationPolicy::Accessory);
    }
    // The hidden scheduler is a separate process; restart it if it dies while the tray
    // and the service are still running. The cooldown lets a starting process create
    // its window before another launch is attempted.
    #[cfg(windows)]
    let mut last_watchdog = std::time::Instant::now();
    #[cfg(windows)]
    let mut last_launch = std::time::Instant::now() - std::time::Duration::from_secs(3600);
    #[cfg(windows)]
    let mut launcher = None;
    #[cfg(windows)]
    let mut pending_exit: Option<(MainWindowExit, bool)> = None;
    event_loop.run(move |event, _, control_flow| {
        let interval = if hide_tray {
            std::time::Duration::from_secs(30)
        } else {
            std::time::Duration::from_millis(100)
        };
        *control_flow = ControlFlow::WaitUntil(std::time::Instant::now() + interval);

        if let tao::event::Event::NewEvents(tao::event::StartCause::Init) = event {
            #[cfg(windows)]
            {
                // The main window process hosts the connection manager and the folder
                // sync scheduler. Start it hidden at login: incoming sessions are
                // listed in the main window instead of popping up a separate window.
                // It runs even when the tray icon is hidden, because every incoming
                // session requires that process.
                launcher = crate::run_me::<&str>(vec!["--background"]).ok();
                last_launch = std::time::Instant::now();
            }
            // for fixing https://github.com/rustdesk/rustdesk/discussions/10210#discussioncomment-14600745
            // so we start tray, but not to show it
            let Some(icon) = &icon else { return };
            // We create the icon once the event loop is actually running
            // to prevent issues like https://github.com/tauri-apps/tray-icon/issues/90
            let mut builder = TrayIconBuilder::new()
                .with_id(crate::get_app_name().to_lowercase())
                .with_menu(Box::new(tray_menu.clone()))
                .with_tooltip(tooltip(0))
                .with_icon(icon.clone());
            #[cfg(target_os = "macos")]
            {
                builder = builder.with_icon_as_template(true);
            }
            #[cfg(target_os = "windows")]
            {
                // Required since tray-icon 0.17
                // Fixes #15215, #15222, #15410
                builder = builder.with_menu_on_left_click(false);
            }
            let tray = builder.build();
            match tray {
                Ok(tray) => _tray_icon = Arc::new(Mutex::new(Some(tray))),
                Err(err) => {
                    log::error!("Failed to create tray icon: {}", err);
                }
            };

            // We have to request a redraw here to have the icon actually show up.
            // Tao only exposes a redraw method on the Window so we use core-foundation directly.
            #[cfg(target_os = "macos")]
            unsafe {
                use core_foundation::runloop::{CFRunLoopGetMain, CFRunLoopWakeUp};

                let rl = CFRunLoopGetMain();
                CFRunLoopWakeUp(rl);
            }
        }

        // Some(true) stops the service after the UI exits. Some(false) exits only the UI.
        let mut exit_action = None;
        if let Ok(event) = menu_channel.try_recv() {
            if event.id == exit_i.id() {
                exit_action = Some(false);
            } else if quit_i.as_ref().is_some_and(|item| event.id == item.id()) {
                exit_action = Some(true);
            } else if event.id == open_i.id() {
                open_func();
            }
        }
        #[cfg(windows)]
        {
            if pending_exit.is_none() {
                if let Some(stop_service) = exit_action {
                    match MainWindowExit::new(launcher.as_mut()) {
                        Ok(Some(target)) => pending_exit = Some((target, stop_service)),
                        Ok(None) => {}
                        Err(err) => {
                            log::warn!("Cannot request main window exit: {err}");
                            return;
                        }
                    }
                }
            }
            if let Some((target, stop_service)) = &mut pending_exit {
                match target.finished(main_window) {
                    Ok(false) => return, // Keep the tray alive and suspend the watchdog.
                    Ok(true) => exit_action = Some(*stop_service),
                    Err(err) => {
                        log::warn!("Main window exit was not confirmed: {err}");
                        if let Some(tray) = _tray_icon.lock().unwrap().as_mut() {
                            let _ = tray.set_tooltip(Some(format!("{}: {err}", translate("Exit".into()))));
                        }
                        exit_action = None;
                    }
                }
                pending_exit = None;
            }
        }
        if let Some(stop_service) = exit_action {
            if !stop_service {
                *control_flow = ControlFlow::Exit;
                return;
            }
            // On success uninstall_service can terminate this process before tray destruction.
            #[cfg(windows)]
            if let Some(tray) = _tray_icon.lock().unwrap().as_mut() {
                let _ = tray.set_visible(false);
            }
            if !crate::platform::uninstall_service(false, false) {
                *control_flow = ControlFlow::Exit;
                return;
            }
            #[cfg(windows)]
            {
                if let Some(tray) = _tray_icon.lock().unwrap().as_mut() {
                    let _ = tray.set_visible(true);
                }
                // UAC cancellation leaves the service running and needing its UI host.
                launcher = crate::run_me::<&str>(vec!["--background"]).ok();
                last_launch = std::time::Instant::now();
            }
        }

        if let Ok(_event) = tray_channel.try_recv() {
            #[cfg(target_os = "windows")]
            match _event {
                TrayEvent::Click {
                    button,
                    button_state,
                    ..
                } => {
                    if button == tray_icon::MouseButton::Left
                        && button_state == tray_icon::MouseButtonState::Up
                    {
                        if last_click.elapsed() < std::time::Duration::from_secs(1) {
                            return;
                        }
                        open_func();
                        last_click = std::time::Instant::now();
                    }
                }
                _ => {}
            }
        }

        #[cfg(windows)]
        if last_watchdog.elapsed() >= std::time::Duration::from_secs(30) {
            last_watchdog = std::time::Instant::now();
            if main_window().is_null()
                && last_launch.elapsed() >= std::time::Duration::from_secs(120)
            {
                last_launch = std::time::Instant::now();
                launcher = crate::run_me::<&str>(vec!["--background"]).ok();
            }
        }

        #[cfg(windows)]
        if let Ok(data) = ipc_receiver.try_recv() {
            match data {
                Data::ControlledSessionCount(count) => {
                    _tray_icon
                        .lock()
                        .unwrap()
                        .as_mut()
                        .map(|t| t.set_tooltip(Some(tooltip(count))));
                }
                _ => {}
            }
        }
    });
}

#[cfg(windows)]
#[tokio::main(flavor = "current_thread")]
async fn start_query_session_count(sender: std::sync::mpsc::Sender<Data>) {
    let mut last_count = 0;
    loop {
        if let Ok(mut c) = crate::ipc::connect(1000, "").await {
            let mut timer = crate::rustdesk_interval(tokio::time::interval(Duration::from_secs(1)));
            loop {
                tokio::select! {
                    res = c.next() => {
                        match res {
                            Err(err) => {
                                log::error!("ipc connection closed: {}", err);
                                break;
                            }

                            Ok(Some(Data::ControlledSessionCount(count))) => {
                                if count != last_count {
                                    last_count = count;
                                    sender.send(Data::ControlledSessionCount(count)).ok();
                                }
                            }
                            _ => {}
                        }
                    }

                    _ = timer.tick() => {
                        c.send(&Data::ControlledSessionCount(0)).await.ok();
                    }
                }
            }
        }
        hbb_common::sleep(1.).await;
    }
}

fn load_icon_from_asset() -> Option<image::DynamicImage> {
    let Some(path) = std::env::current_exe().map_or(None, |x| x.parent().map(|x| x.to_path_buf()))
    else {
        return None;
    };
    #[cfg(target_os = "macos")]
    let path = path.join("../Frameworks/App.framework/Resources/flutter_assets/assets/icon.png");
    #[cfg(windows)]
    let path = path.join(r"data\flutter_assets\assets\icon.png");
    #[cfg(target_os = "linux")]
    let path = path.join(r"data/flutter_assets/assets/icon.png");
    if path.exists() {
        if let Ok(image) = image::open(path) {
            return Some(image);
        }
    }
    None
}
