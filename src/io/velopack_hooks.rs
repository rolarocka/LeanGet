//! Velopack startup hooks (docs/INSTALLER-PLAN.md steps 3-4).
//!
//! Velopack starts the main executable with `--veloapp-install`, `--veloapp-updated`,
//! `--veloapp-obsolete` or `--veloapp-uninstall` to run a hook and then exits the process. Those
//! runs must never claim the IPC pipe, load the config or open a window, so
//! [`run_startup_hooks`] is the first statement in `main`.

use std::path::{Path, PathBuf};

use velopack::VelopackApp;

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
/// every update, so the manifest never references a replaced folder.
fn register_bridge() {
    let Some(host_exe) = std::env::current_exe()
        .ok()
        .and_then(|exe| host_exe_beside(&exe))
    else {
        diag::note("velopack: bridge skipped, leanget-host.exe not resolvable");
        return;
    };
    match native_host_reg::register_native_host(DEFAULT_EXTENSION_ID, &host_exe) {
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

/// The native-messaging host that ships next to the main executable.
fn host_exe_beside(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    (!dir.as_os_str().is_empty()).then(|| dir.join("leanget-host.exe"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
