use std::{
    collections::HashMap,
    iter::FromIterator,
    sync::{Arc, Mutex},
};

use sciter::Value;

use hbb_common::{
    allow_err,
    config::{LocalConfig, PeerConfig},
    log,
};

#[cfg(not(feature = "flutter"))]
use crate::ui_session_interface::Session;
use crate::{common::get_app_name, ipc, ui_interface::*};

mod cm;
#[cfg(feature = "inline")]
pub mod inline;
pub mod remote;

#[allow(dead_code)]
type Status = (i32, bool, i64, String);

lazy_static::lazy_static! {
    // stupid workaround for https://sciter.com/forums/topic/crash-on-latest-tis-mac-sdk-sometimes/
    static ref STUPID_VALUES: Mutex<Vec<Arc<Vec<Value>>>> = Default::default();
}

#[cfg(not(feature = "flutter"))]
lazy_static::lazy_static! {
    pub static ref CUR_SESSION: Arc<Mutex<Option<Session<remote::SciterHandler>>>> = Default::default();
}

struct UIHostHandler;

pub fn start(args: &mut [String]) {
    #[cfg(target_os = "macos")]
    crate::platform::delegate::show_dock();
    #[cfg(all(target_os = "linux", feature = "inline"))]
    {
        let app_dir = std::env::var("APPDIR").unwrap_or("".to_string());
        let mut so_path = "/usr/share/rustdesk/libsciter-gtk.so".to_owned();
        for (prefix, dir) in [
            ("", "/usr"),
            ("", "/app"),
            (&app_dir, "/usr"),
            (&app_dir, "/app"),
        ]
        .iter()
        {
            let path = format!("{prefix}{dir}/share/rustdesk/libsciter-gtk.so");
            if std::path::Path::new(&path).exists() {
                so_path = path;
                break;
            }
        }
        sciter::set_library(&so_path).ok();
    }
    #[cfg(windows)]
    // Check if there is a sciter.dll nearby.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let sciter_dll_path = parent.join("sciter.dll");
            if sciter_dll_path.exists() {
                // Try to set the sciter dll.
                let p = sciter_dll_path.to_string_lossy().to_string();
                log::debug!("Found dll:{}, \n {:?}", p, sciter::set_library(&p));
            }
        }
    }
    // https://github.com/c-smile/sciter-sdk/blob/master/include/sciter-x-types.h
    // https://github.com/rustdesk/rustdesk/issues/132#issuecomment-886069737
    #[cfg(windows)]
    allow_err!(sciter::set_options(sciter::RuntimeOptions::GfxLayer(
        sciter::GFX_LAYER::WARP
    )));
    use sciter::SCRIPT_RUNTIME_FEATURES::*;
    allow_err!(sciter::set_options(sciter::RuntimeOptions::ScriptFeatures(
        ALLOW_FILE_IO as u8 | ALLOW_SOCKET_IO as u8 | ALLOW_EVAL as u8 | ALLOW_SYSINFO as u8
    )));
    let mut frame = sciter::WindowBuilder::main_window().create();
    #[cfg(windows)]
    allow_err!(sciter::set_options(sciter::RuntimeOptions::UxTheming(true)));
    frame.set_title(&crate::get_app_name());
    #[cfg(target_os = "macos")]
    crate::platform::delegate::make_menubar(frame.get_host(), args.is_empty());
    #[cfg(windows)]
    crate::platform::try_set_window_foreground(frame.get_hwnd() as _);
    let page;
    if args.len() > 1 && args[0] == "--play" {
        args[0] = "--connect".to_owned();
        let path: std::path::PathBuf = (&args[1]).into();
        let id = path
            .file_stem()
            .map(|p| p.to_str().unwrap_or(""))
            .unwrap_or("")
            .to_owned();
        args[1] = id;
    }
    if args.is_empty() {
        std::thread::spawn(move || check_zombie());
        crate::common::check_software_update();
        frame.event_handler(UI {});
        frame.sciter_handler(UIHostHandler {});
        page = "index.html";
        // Start pulse audio local server.
        #[cfg(target_os = "linux")]
        std::thread::spawn(crate::ipc::start_pa);
    } else if args[0] == "--install" {
        frame.event_handler(UI {});
        frame.sciter_handler(UIHostHandler {});
        page = "install.html";
    } else if args[0] == "--cm" {
        frame.register_behavior("connection-manager", move || {
            Box::new(cm::SciterConnectionManager::new())
        });
        page = "cm.html";
        *cm::HIDE_CM.lock().unwrap() = crate::ipc::get_config("hide_cm")
            .ok()
            .flatten()
            .unwrap_or_default()
            == "true";
    } else if (args[0] == "--connect"
        || args[0] == "--file-transfer"
        || args[0] == "--port-forward"
        || args[0] == "--rdp")
        && args.len() > 1
    {
        #[cfg(windows)]
        {
            let hw = frame.get_host().get_hwnd();
            crate::platform::windows::enable_lowlevel_keyboard(hw as _);
        }
        let mut iter = args.iter();
        let Some(cmd) = iter.next() else {
            log::error!("Failed to get cmd arg");
            return;
        };
        let cmd = cmd.to_owned();
        let Some(id) = iter.next() else {
            log::error!("Failed to get id arg");
            return;
        };
        let id = id.to_owned();
        let pass = iter.next().unwrap_or(&"".to_owned()).clone();
        let args: Vec<String> = iter.map(|x| x.clone()).collect();
        frame.set_title(&id);
        frame.register_behavior("native-remote", move || {
            let handler =
                remote::SciterSession::new(cmd.clone(), id.clone(), pass.clone(), args.clone());
            #[cfg(not(feature = "flutter"))]
            {
                *CUR_SESSION.lock().unwrap() = Some(handler.inner());
            }
            Box::new(handler)
        });
        page = "remote.html";
    } else {
        log::error!("Wrong command: {:?}", args);
        return;
    }
    #[cfg(feature = "inline")]
    {
        let html = if page == "index.html" {
            inline::get_index()
        } else if page == "cm.html" {
            inline::get_cm()
        } else if page == "install.html" {
            inline::get_install()
        } else {
            inline::get_remote()
        };
        frame.load_html(html.as_bytes(), Some(page));
    }
    #[cfg(not(feature = "inline"))]
    frame.load_file(&format!(
        "file://{}/src/ui/{}",
        std::env::current_dir()
            .map(|c| c.display().to_string())
            .unwrap_or("".to_owned()),
        page
    ));
    let hide_cm = *cm::HIDE_CM.lock().unwrap();
    if !args.is_empty() && args[0] == "--cm" && hide_cm {
        // run_app calls expand(show) + run_loop, we use collapse(hide) + run_loop instead to create a hidden window
        frame.collapse(true);
        frame.run_loop();
        return;
    }
    frame.run_app();
}

struct UI {}

impl UI {
    fn recent_sessions_updated(&self) -> bool {
        recent_sessions_updated()
    }

    fn get_id(&self) -> String {
        ipc::get_id()
    }

    fn temporary_password(&mut self) -> String {
        temporary_password()
    }

    fn update_temporary_password(&self) {
        update_temporary_password()
    }

    fn set_permanent_password(&self, password: String) {
        let _ = set_permanent_password_with_result(password);
    }

    fn is_local_permanent_password_set(&self) -> bool {
        is_local_permanent_password_set()
    }

    fn is_permanent_password_set(&self) -> bool {
        is_permanent_password_set()
    }

    fn get_remote_id(&mut self) -> String {
        LocalConfig::get_remote_id()
    }

    fn set_remote_id(&mut self, id: String) {
        LocalConfig::set_remote_id(&id);
    }

    fn goto_install(&mut self) {
        goto_install();
    }

    fn install_me(&mut self, _options: String, _path: String) {
        install_me(_options, _path, false, false);
    }

    fn update_me(&self, _path: String) {
        update_me(_path);
    }

    fn run_without_install(&self) {
        run_without_install();
    }

    fn show_run_without_install(&self) -> bool {
        show_run_without_install()
    }

    fn get_license(&self) -> String {
        get_license()
    }

    fn get_option(&self, key: String) -> String {
        get_option(key)
    }

    fn get_local_option(&self, key: String) -> String {
        get_local_option(key)
    }

    fn set_local_option(&self, key: String, value: String) {
        set_local_option(key, value);
    }

    fn peer_has_password(&self, id: String) -> bool {
        peer_has_password(id)
    }

    fn forget_password(&self, id: String) {
        forget_password(id)
    }

    fn get_peer_option(&self, id: String, name: String) -> String {
        get_peer_option(id, name)
    }

    fn set_peer_option(&self, id: String, name: String, value: String) {
        set_peer_option(id, name, value)
    }

    fn using_public_server(&self) -> bool {
        crate::using_public_server()
    }

    fn is_incoming_only(&self) -> bool {
        hbb_common::config::is_incoming_only()
    }

    pub fn is_outgoing_only(&self) -> bool {
        hbb_common::config::is_outgoing_only()
    }

    pub fn is_custom_client(&self) -> bool {
        crate::common::is_custom_client()
    }

    pub fn is_disable_settings(&self) -> bool {
        hbb_common::config::is_disable_settings()
    }

    pub fn is_disable_account(&self) -> bool {
        hbb_common::config::is_disable_account()
    }

    pub fn is_disable_installation(&self) -> bool {
        hbb_common::config::is_disable_installation()
    }

    pub fn is_disable_ab(&self) -> bool {
        hbb_common::config::is_disable_ab()
    }

    fn get_options(&self) -> Value {
        let hashmap: HashMap<String, String> =
            serde_json::from_str(&get_options()).unwrap_or_default();
        let mut m = Value::map();
        for (k, v) in hashmap {
            m.set_item(k, v);
        }
        m
    }

    fn test_if_valid_server(&self, host: String, test_with_proxy: bool) -> String {
        test_if_valid_server(host, test_with_proxy)
    }

    fn get_sound_inputs(&self) -> Value {
        Value::from_iter(get_sound_inputs())
    }

    fn set_options(&self, v: Value) {
        let mut m = HashMap::new();
        for (k, v) in v.items() {
            if let Some(k) = k.as_string() {
                if let Some(v) = v.as_string() {
                    if !v.is_empty() {
                        m.insert(k, v);
                    }
                }
            }
        }
        set_options(m);
    }

    fn set_option(&self, key: String, value: String) {
        set_option(key, value);
    }

    fn install_path(&mut self) -> String {
        install_path()
    }

    fn install_options(&self) -> String {
        install_options()
    }

    fn get_socks(&self) -> Value {
        Value::from_iter(get_socks())
    }

    fn set_socks(&self, proxy: String, username: String, password: String) {
        set_socks(proxy, username, password)
    }

    fn is_installed(&self) -> bool {
        is_installed()
    }

    fn get_supported_privacy_mode_impls(&self) -> String {
        serde_json::to_string(&crate::privacy_mode::get_supported_privacy_mode_impl())
            .unwrap_or_default()
    }

    fn is_root(&self) -> bool {
        is_root()
    }

    fn is_release(&self) -> bool {
        #[cfg(not(debug_assertions))]
        return true;
        #[cfg(debug_assertions)]
        return false;
    }

    fn is_share_rdp(&self) -> bool {
        is_share_rdp()
    }

    fn set_share_rdp(&self, _enable: bool) {
        set_share_rdp(_enable);
    }

    fn is_installed_lower_version(&self) -> bool {
        is_installed_lower_version()
    }

    fn closing(&mut self, x: i32, y: i32, w: i32, h: i32) {
        crate::server::input_service::fix_key_down_timeout_at_exit();
        LocalConfig::set_size(x, y, w, h);
    }

    fn get_size(&mut self) -> Value {
        let s = LocalConfig::get_size();
        let mut v = Vec::new();
        v.push(s.0);
        v.push(s.1);
        v.push(s.2);
        v.push(s.3);
        Value::from_iter(v)
    }

    fn get_mouse_time(&self) -> f64 {
        get_mouse_time()
    }

    fn check_mouse_time(&self) {
        check_mouse_time()
    }

    fn get_connect_status(&mut self) -> Value {
        let mut v = Value::array(0);
        let x = get_connect_status();
        v.push(x.status_num);
        v.push(x.key_confirmed);
        v.push(x.id);
        v
    }

    #[inline]
    fn get_peer_value(id: String, p: PeerConfig) -> Value {
        let values = vec![
            id,
            p.info.username.clone(),
            p.info.hostname.clone(),
            p.info.platform.clone(),
            p.options.get("alias").unwrap_or(&"".to_owned()).to_owned(),
        ];
        Value::from_iter(values)
    }

    fn get_peer(&self, id: String) -> Value {
        let c = get_peer(id.clone());
        Self::get_peer_value(id, c)
    }

    fn get_fav(&self) -> Value {
        Value::from_iter(get_fav())
    }

    fn store_fav(&self, fav: Value) {
        let mut tmp = vec![];
        fav.values().for_each(|v| {
            if let Some(v) = v.as_string() {
                if !v.is_empty() {
                    tmp.push(v);
                }
            }
        });
        store_fav(tmp);
    }

    fn get_recent_sessions(&mut self) -> Value {
        // to-do: limit number of recent sessions, and remove old peer file
        let peers: Vec<Value> = PeerConfig::peers(None)
            .drain(..)
            .map(|p| Self::get_peer_value(p.0, p.2))
            .collect();
        Value::from_iter(peers)
    }

    fn get_icon(&mut self) -> String {
        get_icon()
    }

    fn remove_peer(&mut self, id: String) {
        PeerConfig::remove(&id);
    }

    fn remove_discovered(&mut self, id: String) {
        remove_discovered(id);
    }

    fn send_wol(&mut self, id: String) {
        crate::lan::send_wol(id)
    }

    fn new_remote(&mut self, id: String, remote_type: String, force_relay: bool) {
        new_remote(id, remote_type, force_relay)
    }

    fn is_process_trusted(&mut self, _prompt: bool) -> bool {
        is_process_trusted(_prompt)
    }

    fn is_can_screen_recording(&mut self, _prompt: bool) -> bool {
        is_can_screen_recording(_prompt)
    }

    fn is_installed_daemon(&mut self, _prompt: bool) -> bool {
        is_installed_daemon(_prompt)
    }

    fn get_error(&mut self) -> String {
        get_error()
    }

    fn is_login_wayland(&mut self) -> bool {
        is_login_wayland()
    }

    fn current_is_wayland(&mut self) -> bool {
        current_is_wayland()
    }

    fn get_software_update_url(&self) -> String {
        crate::SOFTWARE_UPDATE_URL.lock().unwrap().clone()
    }

    fn get_new_version(&self) -> String {
        get_new_version()
    }

    fn get_version(&self) -> String {
        get_version()
    }

    fn get_fingerprint(&self) -> String {
        get_fingerprint()
    }

    fn get_app_name(&self) -> String {
        get_app_name()
    }

    fn get_software_ext(&self) -> String {
        #[cfg(windows)]
        let p = "exe";
        #[cfg(target_os = "macos")]
        let p = "dmg";
        #[cfg(target_os = "linux")]
        let p = "deb";
        p.to_owned()
    }

    fn get_software_store_path(&self) -> String {
        let mut p = std::env::temp_dir();
        let name = crate::SOFTWARE_UPDATE_URL
            .lock()
            .unwrap()
            .split("/")
            .last()
            .map(|x| x.to_owned())
            .unwrap_or(crate::get_app_name());
        p.push(name);
        format!("{}.{}", p.to_string_lossy(), self.get_software_ext())
    }

    fn create_shortcut(&self, _id: String) {
        #[cfg(windows)]
        create_shortcut(_id)
    }

    fn discover(&self) {
        std::thread::spawn(move || {
            allow_err!(crate::lan::discover());
        });
    }

    fn get_lan_peers(&self) -> String {
        // let peers = get_lan_peers()
        //     .into_iter()
        //     .map(|mut peer| {
        //         (
        //             peer.remove("id").unwrap_or_default(),
        //             peer.remove("username").unwrap_or_default(),
        //             peer.remove("hostname").unwrap_or_default(),
        //             peer.remove("platform").unwrap_or_default(),
        //         )
        //     })
        //     .collect::<Vec<(String, String, String, String)>>();
        serde_json::to_string(&get_lan_peers()).unwrap_or_default()
    }

    fn get_uuid(&self) -> String {
        get_uuid()
    }

    fn open_url(&self, url: String) {
        #[cfg(windows)]
        let p = "explorer";
        #[cfg(target_os = "macos")]
        let p = "open";
        #[cfg(target_os = "linux")]
        let p = if std::path::Path::new("/usr/bin/firefox").exists() {
            "firefox"
        } else {
            "xdg-open"
        };
        allow_err!(std::process::Command::new(p).arg(url).spawn());
    }

    fn change_id(&self, id: String) {
        reset_async_job_status();
        let old_id = self.get_id();
        change_id_shared(id, old_id);
    }

    fn http_request(&self, url: String, method: String, body: Option<String>, header: String) {
        http_request(url, method, body, header)
    }

    fn post_request(&self, url: String, body: String, header: String) {
        post_request(url, body, header)
    }

    fn is_ok_change_id(&self) -> bool {
        hbb_common::machine_uid::get().is_ok()
    }

    fn get_async_job_status(&self) -> String {
        get_async_job_status()
    }

    fn get_http_status(&self, url: String) -> Option<String> {
        get_async_http_status(url)
    }

    fn t(&self, name: String) -> String {
        crate::client::translate(name)
    }

    fn is_xfce(&self) -> bool {
        crate::platform::is_xfce()
    }

    fn get_api_server(&self) -> String {
        get_api_server()
    }

    fn has_hwcodec(&self) -> bool {
        has_hwcodec()
    }

    fn has_vram(&self) -> bool {
        has_vram()
    }

    fn get_langs(&self) -> String {
        get_langs()
    }

    fn video_save_directory(&self, root: bool) -> String {
        video_save_directory(root)
    }

    fn handle_relay_id(&self, id: String) -> String {
        handle_relay_id(&id).to_owned()
    }

    fn get_login_device_info(&self) -> String {
        get_login_device_info_json()
    }

    fn support_remove_wallpaper(&self) -> bool {
        support_remove_wallpaper()
    }

    fn has_valid_2fa(&self) -> bool {
        has_valid_2fa()
    }

    fn generate2fa(&self) -> String {
        generate2fa()
    }

    pub fn verify2fa(&self, code: String) -> bool {
        verify2fa(code)
    }

    fn verify_login(&self, raw: String, id: String) -> bool {
        crate::verify_login(&raw, &id)
    }

    fn generate_2fa_img_src(&self, data: String) -> String {
        let v = qrcode_generator::to_png_to_vec(data, qrcode_generator::QrCodeEcc::Low, 128)
            .unwrap_or_default();
        let s = hbb_common::sodiumoxide::base64::encode(
            v,
            hbb_common::sodiumoxide::base64::Variant::Original,
        );
        format!("data:image/png;base64,{s}")
    }

    pub fn check_hwcodec(&self) {
        check_hwcodec()
    }

    fn is_option_fixed(&self, key: String) -> bool {
        crate::ui_interface::is_option_fixed(&key)
    }

    fn get_builtin_option(&self, key: String) -> String {
        crate::ui_interface::get_builtin_option(&key)
    }

    fn is_remote_modify_enabled_by_control_permissions(&self) -> String {
        match crate::ui_interface::is_remote_modify_enabled_by_control_permissions() {
            Some(true) => "true",
            Some(false) => "false",
            None => "",
        }
        .to_string()
    }
}

impl sciter::EventHandler for UI {
    sciter::dispatch_script_call! {
        fn t(String);
        fn get_api_server();
        fn is_xfce();
        fn using_public_server();
        fn is_custom_client();
        fn is_outgoing_only();
        fn is_incoming_only();
        fn is_disable_settings();
        fn is_disable_account();
        fn is_disable_installation();
        fn is_disable_ab();
        fn get_id();
        fn temporary_password();
        fn update_temporary_password();
        fn set_permanent_password(String);
        fn is_local_permanent_password_set();
        fn is_permanent_password_set();
        fn get_remote_id();
        fn set_remote_id(String);
        fn closing(i32, i32, i32, i32);
        fn get_size();
        fn new_remote(String, String, bool);
        fn send_wol(String);
        fn remove_peer(String);
        fn remove_discovered(String);
        fn get_connect_status();
        fn get_mouse_time();
        fn check_mouse_time();
        fn get_recent_sessions();
        fn get_peer(String);
        fn get_fav();
        fn store_fav(Value);
        fn recent_sessions_updated();
        fn get_icon();
        fn install_me(String, String);
        fn is_installed();
        fn get_supported_privacy_mode_impls();
        fn is_root();
        fn is_release();
        fn set_socks(String, String, String);
        fn get_socks();
        fn is_share_rdp();
        fn set_share_rdp(bool);
        fn is_installed_lower_version();
        fn install_path();
        fn install_options();
        fn goto_install();
        fn is_process_trusted(bool);
        fn is_can_screen_recording(bool);
        fn is_installed_daemon(bool);
        fn get_error();
        fn is_login_wayland();
        fn current_is_wayland();
        fn get_options();
        fn get_option(String);
        fn get_local_option(String);
        fn set_local_option(String, String);
        fn get_peer_option(String, String);
        fn peer_has_password(String);
        fn forget_password(String);
        fn set_peer_option(String, String, String);
        fn get_license();
        fn test_if_valid_server(String, bool);
        fn get_sound_inputs();
        fn set_options(Value);
        fn set_option(String, String);
        fn get_software_update_url();
        fn get_new_version();
        fn get_version();
        fn get_fingerprint();
        fn update_me(String);
        fn show_run_without_install();
        fn run_without_install();
        fn get_app_name();
        fn get_software_store_path();
        fn get_software_ext();
        fn open_url(String);
        fn change_id(String);
        fn get_async_job_status();
        fn post_request(String, String, String);
        fn is_ok_change_id();
        fn create_shortcut(String);
        fn discover();
        fn get_lan_peers();
        fn get_uuid();
        fn has_hwcodec();
        fn has_vram();
        fn get_langs();
        fn video_save_directory(bool);
        fn handle_relay_id(String);
        fn get_login_device_info();
        fn support_remove_wallpaper();
        fn has_valid_2fa();
        fn generate2fa();
        fn generate_2fa_img_src(String);
        fn verify2fa(String);
        fn check_hwcodec();
        fn verify_login(String, String);
        fn is_option_fixed(String);
        fn get_builtin_option(String);
        fn is_remote_modify_enabled_by_control_permissions();
    }
}

impl sciter::host::HostHandler for UIHostHandler {
    fn on_graphics_critical_failure(&mut self) {
        log::error!("Critical rendering error: e.g. DirectX gfx driver error. Most probably bad gfx drivers.");
    }
}

#[cfg(not(target_os = "linux"))]
fn get_sound_inputs() -> Vec<String> {
    let mut out = Vec::new();
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    if let Ok(devices) = host.devices() {
        for device in devices {
            if device.default_input_config().is_err() {
                continue;
            }
            if let Ok(name) = device.name() {
                out.push(name);
            }
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn get_sound_inputs() -> Vec<String> {
    crate::platform::linux::get_pa_sources()
        .drain(..)
        .map(|x| x.1)
        .collect()
}

// sacrifice some memory
pub fn value_crash_workaround(values: &[Value]) -> Arc<Vec<Value>> {
    let persist = Arc::new(values.to_vec());
    STUPID_VALUES.lock().unwrap().push(persist.clone());
    persist
}

pub fn get_icon() -> String {
    // 128x128
    #[cfg(target_os = "macos")]
    // 128x128 on 160x160 canvas, then shrink to 128, mac looks better with padding
    {
        "data:image/png;base64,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".into()
    }
    #[cfg(not(target_os = "macos"))] // 128x128 no padding
    {
        "data:image/png;base64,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".into()
    }
}
