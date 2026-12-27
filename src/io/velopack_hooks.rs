//! Velopack startup hooks (docs/RUNBOOK.md section 10 — the original INSTALLER-PLAN.md
//! steps 3-4 were removed in the Dec 2026 cleanup and are preserved in git history).
//!
//! Velopack starts the main executable with `--veloapp-install`, `--veloapp-updated`,
//! `--veloapp-obsolete` or `--veloapp-uninstall` to run a hook and then exits the process. Those
//! runs must never claim the IPC pipe, load the config or open a window, so
//! [`run_startup_hooks`] is the first statement in `main`.

use std::path::{Path, PathBuf};

use velopack::VelopackApp;

use crate::config::{config_path, peek_extension_id};
use crate::io::diag;
use crate::io::native_host_reg::{self, DEFAULT_EXTENSION_ID};

/// Pack id used by `vpk pack -u`; installs into `%LocalAppData%\LeanGet.App\`.
///
/// Must not be `LeanGet`: that folder already holds the IPC discovery file (`ipc-pipe`), and the
/// Velopack uninstaller removes its pack folder.
pub const PACK_ID: &str = "LeanGet.App";

/// Handles Velopack's `--veloapp-*` startup events. Must run before the single-instance IPC claim.
pub fn run_startup_hooks() {
    VelopackApp::build()
        // LeanGet may be mid-download in the tray; never apply an update without the user.
        .set_auto_apply_on_startup(false)
        .on_after_install_fast_callback(|version| {
            diag::note(&format!("velopack: after-install {version}"));
            register_bridge();
        })
        .on_after_update_fast_callback(|version| {
            diag::note(&format!("velopack: after-update {version}"));
            register_bridge();
        })
        .on_before_uninstall_fast_callback(|version| {
            diag::note(&format!("velopack: before-uninstall {version}"));
            unregister_bridge();
        })
        .run();
}

/// Points the browser bridge at `<install>\current\leanget-host.exe`. Runs after install and after
/// every update, so the manifest never references a replaced folder. The manifest keeps the
/// extension ID the user configured in Settings (read-only peek, falling back to the pinned ID), so
/// an update never cuts off a custom or store-installed extension.
fn register_bridge() {
    let Some(host_exe) = std::env::current_exe()
        .ok()
        .and_then(|exe| host_exe_beside(&exe))
    else {
        diag::note("velopack: bridge skipped, leanget-host.exe not resolvable");
        return;
    };
    let extension_id = configured_extension_id(peek_extension_id(&config_path()));
    match native_host_reg::register_native_host(&extension_id, &host_exe) {
        Ok(_) => diag::note(&format!("velopack: bridge -> {}", host_exe.display())),
        Err(err) => diag::note(&format!("velopack: bridge registration failed: {err}")),
    }
}

/// Removes the bridge keys, the manifest and the `Run` autostart value before the pack folder is
/// deleted. User data (`%APPDATA%\LeanGet\`) is kept.
fn unregister_bridge() {
    match native_host_reg::unregister_native_host() {
        Ok(()) => diag::note("velopack: bridge removed"),
        Err(err) => diag::note(&format!("velopack: bridge removal failed: {err}")),
    }
}

/// The configured extension ID when it is valid, otherwise the pinned default. A bad value in the
/// config must not make the hook fail: the bridge would then point at a replaced folder.
fn configured_extension_id(configured: Option<String>) -> String {
    configured
        .filter(|id| native_host_reg::validate_extension_id(id))
        .unwrap_or_else(|| DEFAULT_EXTENSION_ID.to_string())
}

/// The native-messaging host that ships next to the main executable.
fn host_exe_beside(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    (!dir.as_os_str().is_empty()).then(|| dir.join("leanget-host.exe"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_keeps_a_valid_configured_id_and_falls_back_otherwise() {
        let custom = "abcdefghijklmnopabcdefghijklmnop".to_string();
        assert_eq!(configured_extension_id(Some(custom.clone())), custom);
        assert_eq!(
            configured_extension_id(Some("bogus".into())),
            DEFAULT_EXTENSION_ID
        );
        assert_eq!(configured_extension_id(None), DEFAULT_EXTENSION_ID);
    }

    #[test]
    fn pack_id_does_not_collide_with_the_user_data_folder() {
        assert_eq!(PACK_ID, "LeanGet.App");
        assert_ne!(PACK_ID, "LeanGet");
    }

    #[test]
    fn native_host_is_resolved_beside_the_running_exe() {
        let exe = Path::new(r"C:\Users\Test\AppData\Local\LeanGet.App\current\leanget.exe");
        assert_eq!(
            host_exe_beside(exe),
            Some(PathBuf::from(
                r"C:\Users\Test\AppData\Local\LeanGet.App\current\leanget-host.exe"
            ))
        );
        assert_eq!(host_exe_beside(Path::new("leanget.exe")), None);
    }
}
