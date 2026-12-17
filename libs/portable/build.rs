fn main() {
    #[cfg(windows)]
    {
        use std::io::Write;
        let mut res = winres::WindowsResource::new();
        // A standalone Windows SDK can be active without a registry installation.
        for name in ["WindowsSdkDir", "WindowsSDKVersion", "VSCMD_ARG_HOST_ARCH"] {
            println!("cargo:rerun-if-env-changed={name}");
        }
        if let (Some(root), Some(version), Some(host)) = (
            std::env::var_os("WindowsSdkDir"),
            std::env::var_os("WindowsSDKVersion"),
            std::env::var_os("VSCMD_ARG_HOST_ARCH"),
        ) {
            let bin = std::path::PathBuf::from(root).join("bin").join(version).join(host);
            if let Some(path) = bin.to_str().filter(|_| bin.join("rc.exe").is_file()) {
                res.set_toolkit_path(path);
            }
        }
        res.set_icon("../../res/icon.ico")
            .set_language(winapi::um::winnt::MAKELANGID(
                winapi::um::winnt::LANG_ENGLISH,
                winapi::um::winnt::SUBLANG_ENGLISH_US,
            ))
            .set_manifest_file("../../res/manifest.xml");
        println!("cargo:rerun-if-env-changed=NEARDESK_RELEASE_VERSION");
        if let Ok(version) = std::env::var("NEARDESK_RELEASE_VERSION") {
            res.set("ProductVersion", &version).set("FileVersion", &version);
        }
        match res.compile() {
            Err(e) => {
                write!(std::io::stderr(), "{}", e).unwrap();
                std::process::exit(1);
            }
            Ok(_) => {}
        }
    }
}
