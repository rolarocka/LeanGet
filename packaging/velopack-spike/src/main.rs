//! Velopack keep-or-kill spike (docs/INSTALLER-PLAN.md step 2). Never shipped.
//!
//! Proves that Velopack's fast hooks can do LeanGet's HKCU native-host registration and cleanup,
//! and that an update keeps `current\leanget-host.exe` and `current\extension` valid.
//! Run only inside Windows Sandbox: the hooks write real HKCU keys.
#![windows_subsystem = "windows"]

use std::fs::OpenOptions;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use leanget::io::native_host_reg::{
    self, DEFAULT_EXTENSION_ID, NATIVE_HOST_NAME, register_native_host, registration_status,
};
use velopack::sources::FileSource;
use velopack::{UpdateCheck, UpdateManager, VelopackApp};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const HOST_PARENTS: [&str; 3] = [
    r"HKCU\Software\Google\Chrome\NativeMessagingHosts",
    r"HKCU\Software\Microsoft\Edge\NativeMessagingHosts",
    r"HKCU\Software\BraveSoftware\Brave-Browser\NativeMessagingHosts",
];

fn log_path() -> PathBuf {
    std::env::temp_dir().join("velospike.log")
}

fn log(msg: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path()) {
        let _ = writeln!(f, "[pid {}] {msg}", std::process::id());
    }
}

fn host_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join("leanget-host.exe"))
}

fn register(stage: &str) {
    match host_exe() {
        Some(host) => {
            let result = register_native_host(DEFAULT_EXTENSION_ID, &host);
            log(&format!("{stage}: register {} -> {result:?}", host.display()));
        }
        None => log(&format!("{stage}: no host exe path")),
    }
}

fn unregister(stage: &str) {
    for parent in HOST_PARENTS {
        let key = format!(r"{parent}\{NATIVE_HOST_NAME}");
        let status = Command::new("reg.exe")
            .args(["delete", &key, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        log(&format!("{stage}: reg delete {key} -> {status:?}"));
    }
    let manifest = native_host_reg::host_manifest_path();
    log(&format!(
        "{stage}: remove {} -> {:?}",
        manifest.display(),
        std::fs::remove_file(&manifest)
    ));
}

fn report_and_maybe_update() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    log(&format!("normal start, args {args:?}"));
    if let Some(host) = host_exe() {
        log(&format!("status: {:?}", registration_status(&host)));
    }

    let feed = args
        .iter()
        .position(|a| a == "--update-from")
        .and_then(|i| args.get(i + 1));
    let source = FileSource::new(feed.map(String::as_str).unwrap_or("."));
    match UpdateManager::new(source, None, None) {
        Err(e) => log(&format!("not installed / no manager: {e:?}")),
        Ok(um) => {
            log(&format!("installed version {}", um.get_current_version_as_string()));
            if feed.is_some() {
                update(&um);
            }
        }
    }
    let _ = Command::new("notepad.exe").arg(log_path()).spawn();
}

fn update(um: &UpdateManager) {
    match um.check_for_updates() {
        Ok(UpdateCheck::UpdateAvailable(info)) => {
            log(&format!("update available: {}", info.TargetFullRelease.Version));
            if let Err(e) = um.download_updates(&info, None) {
                log(&format!("download failed: {e:?}"));
                return;
            }
            log("downloaded, applying and restarting");
            if let Err(e) = um.apply_updates_and_restart(&info.TargetFullRelease) {
                log(&format!("apply failed: {e:?}"));
            }
        }
        Ok(UpdateCheck::NoUpdateAvailable) => log("no update available"),
        Ok(UpdateCheck::RemoteIsEmpty) => log("feed is empty"),
        Err(e) => log(&format!("check failed: {e:?}")),
    }
}

fn main() {
    VelopackApp::build()
        .set_auto_apply_on_startup(false)
        .on_after_install_fast_callback(|v| register(&format!("after-install {v}")))
        .on_after_update_fast_callback(|v| register(&format!("after-update {v}")))
        .on_before_update_fast_callback(|v| log(&format!("before-update (obsolete) {v}")))
        .on_before_uninstall_fast_callback(|v| unregister(&format!("before-uninstall {v}")))
        .on_first_run(|v| log(&format!("first run {v}")))
        .on_restarted(|v| log(&format!("restarted after update {v}")))
        .run();
    report_and_maybe_update();
}
