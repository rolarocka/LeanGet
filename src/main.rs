#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui::{
    AnyWindowHandle, App, Application, AsyncApp, Bounds, Context, TitlebarOptions, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, div, prelude::*, px, size,
};
use tokio::sync::watch;

use leanget::config::{
    AfterCompletionAction, BrowserDownloadBehavior, Config, LastVisibleMode, MainWindowSize,
    PersistedState, config_path, state_path,
};
use leanget::core::engine::{DownloadEngine, build_engine_runtime};
use leanget::core::filename::resolve_filename;
use leanget::core::log_redact::redact_log_text;
use leanget::core::model::{AddDownloadRequest, AddOutcome, DownloadId, DownloadStatus};
use leanget::io::diag;
use leanget::io::ipc::{
    HandlerSlot, IpcCommand, IpcError, IpcResponse, IpcServer, discard_stale_discovery_file,
    generate_pipe_name, is_pre_dispatch_rejection, pipe_name_is_live, published_pipe_name,
    remove_stale_valid_claim, send_ipc_command_with_timeout, try_claim_pipe_name,
    unpublish_pipe_name, valid_claim_is_stale,
};
use leanget::io::persist::ConfigPersister;
use leanget::io::win32_shell;
use leanget::io::win32_tray::{TrayController, TrayEvent};
use leanget::io::win32_window::{
    clamp_to_nearest_monitor, disable_direct_composition, get_window_rect, set_window_bounds,
    shutdown_system, sleep_system,
};
use leanget::ui::main_view::{MainView, bind_main_keys};
use leanget::ui::mini_view::{MINI_HEIGHT_PX, MINI_WIDTH_PX, MiniView, bind_mini_keys};
use leanget::ui::text_input::bind_text_input_keys;
use leanget::ui::{
    AppMode, CorruptBackupNotice, CorruptFileKind, SharedAppContext, batch_counts_label,
    completed_issue, format_tray_tooltip, hwnd_from_window,
};

/// How long a quit waits for running post-processing, and then for blocking work.
const QUIT_GRACE: Duration = Duration::from_secs(2);
/// Upper bound across all sequential teardown waits so worst-case stalls cannot stack to >100 s.
const QUIT_TOTAL_BUDGET: Duration = Duration::from_secs(30);

fn shutdown_stage_budget(deadline: Instant, stage_cap: Duration) -> Duration {
    deadline
        .saturating_duration_since(Instant::now())
        .min(stage_cap)
}

struct CliArgs {
    smoke_exit_ms: Option<u64>,
    /// Every http(s) URL on the command line, in order. All of them are
    /// forwarded to a running primary or queued by this one; none is
    /// silently dropped.
    initial_urls: Vec<String>,
    /// Arguments that were not understood (unknown flags, non-URL values,
    /// a malformed `--smoke-exit-ms`), kept so startup can log them instead
    /// of swallowing them.
    ignored_args: Vec<String>,
    start_in_tray: bool,
    /// Opt-in: (re)write the HKCU native-messaging registration for this executable.
    register_native_host: bool,
    /// Installer uninstall hook (Inno fallback): remove the HKCU registration and exit.
    unregister_native_host: bool,
}

fn parse_cli_args() -> CliArgs {
    parse_cli_args_from(std::env::args().skip(1))
}

fn parse_cli_args_from(mut args: impl Iterator<Item = String>) -> CliArgs {
    let mut smoke_exit_ms = None;
    let mut initial_urls = Vec::new();
    let mut ignored_args = Vec::new();
    let mut start_in_tray = false;
    let mut register_native_host = false;
    let mut unregister_native_host = false;

    while let Some(arg) = args.next() {
        if arg == "--smoke-exit-ms" {
            match args.next() {
                Some(raw) => match raw.parse::<u64>() {
                    Ok(ms) => smoke_exit_ms = Some(ms),
                    Err(_) => ignored_args.push(format!("--smoke-exit-ms {raw}")),
                },
                None => ignored_args.push(arg),
            }
        } else if arg == "--tray" {
            start_in_tray = true;
        } else if arg == "--register-native-host" {
            register_native_host = true;
        } else if arg == "--unregister-native-host" {
            unregister_native_host = true;
        } else if (arg.len() >= 7 && arg.as_bytes()[..7].eq_ignore_ascii_case(b"http://"))
            || (arg.len() >= 8 && arg.as_bytes()[..8].eq_ignore_ascii_case(b"https://"))
        {
            initial_urls.push(arg);
        } else {
            ignored_args.push(arg);
        }
    }

    CliArgs {
        smoke_exit_ms,
        initial_urls,
        ignored_args,
        start_in_tray,
        register_native_host,
        unregister_native_host,
    }
}

/// LG-R18-003: a smoke run (`--smoke-exit-ms`, including 0) skips the
/// single-instance claim, so it can run parallel to a live primary on the
/// same config/state files. It must therefore never intake downloads or
/// persist anything: a write here is last-writer-wins against the primary.
/// Pure predicate over the parsed smoke flag so every gate agrees.
fn smoke_suppresses_intake_and_flush(smoke_exit_ms: Option<u64>) -> bool {
    smoke_exit_ms.is_some()
}

/// Outcome of the single-instance gate.
enum InstanceRole {
    /// This process owns the IPC pipe and must run the application.
    Primary(IpcServer, HandlerSlot),
    /// Another instance owns the pipe and accepted our forwarded command.
    AlreadyRunning,
    /// Another instance owns the pipe, but forwarding failed or was rejected.
    ForwardFailed(String),
    /// The pipe could not be claimed/bound. Fail closed: without the
    /// single-instance claim this process cannot prove no other primary
    /// owns the same state, so it must not run the engine/UI at all.
    NoIpc(String),
}

/// Result of forwarding a command to an already-running primary instance.
enum ForwardOutcome {
    Delivered,
    Rejected(String),
    Stale,
    /// LG-R18-001: the loop exhausted on provably never-dispatched attempts
    /// while the discovery file now names a different pipe (the previous
    /// primary went away and a successor published its name). Nothing was
    /// delivered; the caller re-loops and re-reads discovery instead of
    /// failing the forward.
    Moved,
}

/// Forwards a command to the owner published in the per-user discovery file. `Stale` means the
/// name exists but no pipe is listening behind it (for example after a crash).
fn forward_to_running(pipe_name: &str, cmd: &IpcCommand, deadline: Instant) -> ForwardOutcome {
    // The owner publishes the discovery file immediately before binding its pipe. 400 ms is the
    // fast path for that window; a still-young claim is waited out up to the deadline instead
    // of being unpublished (see the stale check below), so a crash leftover older than ~2 s
    // still clears quickly.
    forward_to_running_with_discovery(
        pipe_name,
        cmd,
        deadline,
        Duration::from_millis(400),
        valid_claim_is_stale,
        published_pipe_name,
    )
}

/// Same as [`forward_to_running`] with injectable stale-claim policy/timing so the
/// second-instance forwarding loop is unit-testable without the real discovery file (RB-32).
/// Discovery stays pinned to `pipe_name`: the target never moves mid-loop.
#[cfg(test)]
fn forward_to_running_with<S: Fn(&str) -> bool>(
    pipe_name: &str,
    cmd: &IpcCommand,
    deadline: Instant,
    stale_wait: Duration,
    claim_is_stale: S,
) -> ForwardOutcome {
    forward_to_running_with_discovery(pipe_name, cmd, deadline, stale_wait, claim_is_stale, || {
        Some(pipe_name.to_string())
    })
}

/// LG-R18-001/002 retry loop with an injectable discovery reader. Each
/// iteration re-reads the published pipe name; the target switches only
/// when the previous attempt provably never dispatched
/// (`IpcError::send_never_dispatched` or a pre-dispatch rejection via
/// [`is_pre_dispatch_rejection`]). Post-write errors are terminal — the
/// command may already have been dispatched, so it is never resent to
/// either the same or a successor primary. Exhausting the deadline on
/// never-dispatched attempts while discovery names a different pipe
/// returns [`ForwardOutcome::Moved`].
fn forward_to_running_with_discovery<S: Fn(&str) -> bool, D: Fn() -> Option<String>>(
    pipe_name: &str,
    cmd: &IpcCommand,
    deadline: Instant,
    stale_wait: Duration,
    claim_is_stale: S,
    discover: D,
) -> ForwardOutcome {
    let mut target = pipe_name.to_string();
    let mut stale_after = Instant::now() + stale_wait;
    let mut last_pre_dispatch: Option<String> = None;
    // True once an attempt provably never dispatched, so the next iteration
    // may adopt a successor name from discovery. Never set after a
    // post-write error (those return terminally below).
    let mut may_switch = false;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            if may_switch
                && let Some(current) = discover()
                && current != target
            {
                return ForwardOutcome::Moved;
            }
            return ForwardOutcome::Rejected(last_pre_dispatch.unwrap_or_else(|| {
                "the running instance is still starting (its pipe is not bound yet)".to_string()
            }));
        }
        if may_switch
            && let Some(current) = discover()
            && current != target
        {
            // The previous owner went away before dispatch and a successor
            // published a new name (mirrors the native host's discovery
            // loop); restart the stale window for the new target.
            target = current;
            stale_after = Instant::now() + stale_wait;
        }
        match send_ipc_command_with_timeout(&target, cmd, remaining) {
            Ok(resp) if resp.ok => return ForwardOutcome::Delivered,
            Ok(resp) => {
                let msg = resp
                    .error
                    .unwrap_or_else(|| "running instance rejected command".to_string());
                if is_pre_dispatch_rejection(&msg) {
                    // Still starting / shutting down: refused before
                    // dispatch, so retrying here or on a successor is safe.
                    last_pre_dispatch = Some(msg);
                    may_switch = true;
                    std::thread::sleep(
                        Duration::from_millis(100)
                            .min(deadline.saturating_duration_since(Instant::now())),
                    );
                    continue;
                }
                return ForwardOutcome::Rejected(msg);
            }
            Err(err) if err.send_never_dispatched() => {
                may_switch = true;
                // Not-found is the only never-dispatched shape with a stale
                // judgment attached (pipe never bound); busy and pre-send
                // timeouts just retry until the deadline. `Io` raw codes
                // 2/3 are the not-found pair the stale path has always used.
                let not_found = matches!(&err, IpcError::Io(io_err)
                    if matches!(io_err.raw_os_error(), Some(2) | Some(3)));
                if not_found && Instant::now() >= stale_after && claim_is_stale(&target) {
                    return ForwardOutcome::Stale;
                }
                // The discovery file can exist a moment before the pipe is bound. 400 ms is
                // only the fast path: a winner still starting (slow claim-to-bind under load)
                // must not be unpublished, or two primaries result. Declare the claim stale
                // only once it is clearly old and unchanged; until the deadline, keep waiting
                // for the pipe to appear and then fail closed instead of taking over.
                std::thread::sleep(
                    Duration::from_millis(100)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
                continue;
            }
            Err(err) => {
                // Post-write failure (timeout waiting for the reply, read or
                // framing error after the write): the primary may already
                // have dispatched this command. Terminal — never resend,
                // never switch targets (LG-R18-002).
                return ForwardOutcome::Rejected(err.to_string());
            }
        }
    }
}

/// Claims this user's `LeanGet.IPC.<random>` pipe BEFORE any heavy initialization, so two
/// processes started together (or a native host spawning a second `leanget.exe`) cannot both
/// become primary. A losing process forwards its URL / "show" request to the owner and exits.
fn claim_single_instance(cli: &CliArgs) -> InstanceRole {
    let forward_cmd = match cli.initial_urls.as_slice() {
        [] if cli.start_in_tray => IpcCommand::Ping,
        [] => IpcCommand::ShowMain,
        [url] => IpcCommand::AddDownload(AddDownloadRequest {
            url: url.clone(),
            ..Default::default()
        }),
        urls => IpcCommand::AddBatch {
            items: urls
                .iter()
                .map(|url| AddDownloadRequest {
                    url: url.clone(),
                    ..Default::default()
                })
                .collect(),
        },
    };

    // Every process first tries the per-user discovery file. The file is then claimed with
    // `create_new`, so two simultaneous starts cannot both become primary (the loser reads the
    // winner's name and forwards instead). Random names prevent another local user from
    // squatting the fixed global name that earlier builds used.
    // One global deadline across attempts. It must exceed the primary's
    // handler-ready hold (10 s in ipc.rs): a winner still starting holds
    // the forwarded command that long, and a shorter client deadline
    // would report failure for a command that then dispatches anyway.
    // A hanging owner (alive, pipe bound or not, handler never ready)
    // therefore fails closed after this bound instead of being stolen
    // from or waited on forever.
    let global_deadline = Instant::now() + Duration::from_secs(12);
    // Set only on the stale-claim path after that claim was actually removed, so the
    // post-claim re-check below knows which previous owner to probe again before binding.
    let mut stale_old_name: Option<String> = None;
    // Winner-wait: losing the claim race (or seeing the winner's claim
    // file still empty mid-write) retries until the global deadline, not
    // for a fixed handful of 50 ms attempts a loaded winner can outlast.
    let mut attempt = 0usize;
    loop {
        attempt += 1;
        if attempt > 1 && Instant::now() >= global_deadline {
            break;
        }
        let deadline = global_deadline;
        if let Some(existing) = published_pipe_name() {
            match forward_to_running(&existing, &forward_cmd, deadline) {
                ForwardOutcome::Delivered => return InstanceRole::AlreadyRunning,
                ForwardOutcome::Rejected(reason) => return InstanceRole::ForwardFailed(reason),
                // LG-R18-001: nothing was dispatched and discovery now names
                // a successor; re-loop to re-read it and forward there.
                ForwardOutcome::Moved => continue,
                ForwardOutcome::Stale => {
                    // Crashed owner: drop only that exact claim, then race for a fresh name.
                    // P2-1: `remove_stale_valid_claim` re-checks pipe liveness immediately
                    // before removing; if the owner resumed and bound its pipe in the
                    // meantime, leave the claim alone and fall through to the normal
                    // forward/retry path on the next attempt instead of stealing it.
                    if !remove_stale_valid_claim(&existing) {
                        continue;
                    }
                    stale_old_name = Some(existing);
                }
            }
        } else if discard_stale_discovery_file() {
            // A crash between `create_new` and the first write leaves an empty discovery file;
            // retry the claim (deadline-bounded above).
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }

        let Some(pipe_name) = generate_pipe_name() else {
            // LG-021: no predictable fallback name — fail closed rather than
            // risk a same-user squatter receiving forwarded commands or a
            // second primary sharing the state file.
            return InstanceRole::NoIpc("could not generate a random IPC pipe name".to_string());
        };
        match try_claim_pipe_name(&pipe_name) {
            Ok(true) => {
                // P2-1 post-claim re-check (stale path only): the previous owner may have
                // bound its pipe between our removal and our claim. If it is live now,
                // release our fresh claim and forward to it instead of binding a second
                // primary. The residual window after this probe is bounded by the
                // published-name re-verification in `main` after binding.
                if let Some(old_name) = stale_old_name.as_deref()
                    && pipe_name_is_live(old_name)
                {
                    unpublish_pipe_name(&pipe_name);
                    match forward_to_running(old_name, &forward_cmd, deadline) {
                        ForwardOutcome::Delivered => return InstanceRole::AlreadyRunning,
                        ForwardOutcome::Rejected(reason) => {
                            return InstanceRole::ForwardFailed(reason);
                        }
                        ForwardOutcome::Stale => {
                            return InstanceRole::ForwardFailed(
                                "the previous instance appeared and vanished again before the command could be delivered"
                                    .to_string(),
                            );
                        }
                        // LG-R18-001: never dispatched; re-loop to re-read
                        // the successor discovery now publishes.
                        ForwardOutcome::Moved => continue,
                    }
                }
                return match IpcServer::start_early(&pipe_name) {
                    Ok((server, slot)) => {
                        let _ = OWNED_PIPE.set(pipe_name.clone());
                        InstanceRole::Primary(server, slot)
                    }
                    Err(err) => {
                        // Release the claim so the next start can bind instead of waiting.
                        unpublish_pipe_name(&pipe_name);
                        InstanceRole::NoIpc(err.to_string())
                    }
                };
            }
            Ok(false) => {
                // Lost the claim race; re-read the winner's name on the next attempt.
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                return InstanceRole::NoIpc(format!("cannot claim the IPC pipe name: {err}"));
            }
        }
    }

    InstanceRole::ForwardFailed(
        "the IPC pipe name is claimed but the owner is unreachable".to_string(),
    )
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // A crashed primary must not leave a discovery file that makes the next start wait for
        // a pipe that no longer exists.
        if let Some(pipe_name) = OWNED_PIPE.get() {
            unpublish_pipe_name(pipe_name);
        }
        // A release build has no console, so this log line is the only trace a panic leaves.
        diag::note_panic(info);
        default_hook(info);
    }));
}

/// Discovery-file name claimed by this process, removed on panic as well as on normal shutdown.
static OWNED_PIPE: OnceLock<String> = OnceLock::new();

/// Registers the browser native-messaging host and exits, so the installer can opt in without
/// opening the UI or leaving a running process behind.
fn unregister_native_host_and_exit() -> ExitCode {
    // Idempotent: uninstalling a copy that never registered (or already cleaned up) is Ok.
    match leanget::io::native_host_reg::unregister_native_host() {
        Ok(()) => {
            println!("Removed browser native messaging host registration");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!(
                "[leanget] native host unregistration failed: {}",
                redact_log_text(&err.to_string())
            );
            ExitCode::from(1)
        }
    }
}

fn register_native_host_and_exit() -> ExitCode {
    let (mut config, corruption) = Config::load_from_with_notice(&config_path());
    if let Some(backup) = &corruption {
        // LG-R13-010: surface a corrupt-config recovery at startup (the
        // load already logged it; this is the main-visible surface).
        let msg = format!(
            "ERROR: config.toml was corrupt and was backed up to {}; loaded defaults for native-host registration",
            backup.display()
        );
        diag::note(&msg);
        eprintln!("[leanget] {msg}");
        // LG-R15-008: this CLI path exits without any UI, so stage the
        // notice in the (fresh defaults) config for the next GUI start to
        // surface via balloon + Settings. Best-effort: a failed save must
        // not fail the registration itself.
        config.queue_corrupt_notice(CorruptFileKind::Config.as_persisted(), backup);
        if let Err(err) = config.save_to(&config_path()) {
            diag::note(&format!(
                "could not stage corrupt-config notice for the next GUI start: {err}"
            ));
        }
    }
    let host_exe = match std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("leanget-host.exe")))
    {
        Some(path) => path,
        None => {
            eprintln!("[leanget] native host registration failed: cannot locate executable folder");
            return ExitCode::from(1);
        }
    };
    match leanget::io::native_host_reg::register_native_host(&config.extension_id, &host_exe) {
        Ok(path) => {
            println!(
                "Registered browser native messaging host manifest at {}",
                path.display()
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!(
                "[leanget] native host registration failed: {}",
                redact_log_text(&err.to_string())
            );
            ExitCode::from(1)
        }
    }
}

fn main() -> ExitCode {
    // Velopack must see `--veloapp-install` / `--veloapp-updated` / `--veloapp-uninstall` before
    // anything else: those hook runs call back into this process and exit, and must never claim
    // the IPC pipe, load the config or open the UI.
    leanget::io::velopack_hooks::run_startup_hooks();

    install_panic_hook();
    // First line of every run: which binary, from where, in which mode. Without a console this
    // is the only way to tell a crash from an early exit.
    diag::note(&format!(
        "start v{} pid={} exe={}",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        std::env::current_exe().map_or_else(
            |err| format!("unavailable ({err})"),
            |exe| exe.display().to_string()
        )
    ));
    let cli = parse_cli_args();
    for ignored in &cli.ignored_args {
        diag::note(&format!(
            "ignoring unrecognized command-line argument: {}",
            redact_log_text(ignored)
        ));
    }
    if !cli.initial_urls.is_empty() {
        diag::note(&format!(
            "command line carries {} download URL(s)",
            cli.initial_urls.len()
        ));
    }

    // Native-messaging registration is opt-in. A normal start must never overwrite the user's
    // HKCU registration or repoint it at a moved/test copy; only the installer (or an explicit
    // `--register-native-host`) activates it, and that mode registers and exits without the UI.
    if cli.register_native_host || cli.unregister_native_host {
        if !cli.initial_urls.is_empty() {
            diag::note(
                "download URL(s) on the command line are not queued in native-host registration mode",
            );
        }
        if cli.register_native_host {
            return register_native_host_and_exit();
        }
        return unregister_native_host_and_exit();
    }

    // Single-instance gate (skipped for smoke runs, which never touch the real pipe).
    let mut ipc_server = None;
    let mut ipc_slot = None;
    // Set when no window could be created: the dialog is outside GPUI, and a smoke run must not
    // exit 0 over a missing window (release-local.ps1 and CI check the exit code).
    let mut window_failure = false;
    if cli.smoke_exit_ms.is_none() {
        match claim_single_instance(&cli) {
            InstanceRole::Primary(server, slot) => {
                diag::note("single-instance: primary");
                ipc_server = Some(server);
                ipc_slot = Some(slot);
            }
            InstanceRole::AlreadyRunning => {
                diag::note("single-instance: forwarded to the running instance, exiting");
                return ExitCode::SUCCESS;
            }
            InstanceRole::ForwardFailed(reason) => {
                diag::note(&format!("single-instance: forwarding failed: {reason}"));
                eprintln!(
                    "[leanget] failed to forward command to running instance: {}",
                    redact_log_text(&reason)
                );
                return ExitCode::from(1);
            }
            InstanceRole::NoIpc(reason) => {
                // Fail closed (smoke runs skip this gate entirely): a
                // no-IPC instance cannot prove another primary is not
                // already writing the same state.toml / target paths.
                return startup_failed(
                    "could not claim the single-instance IPC pipe; refusing to start a possible second instance",
                    &reason,
                    true,
                );
            }
        }
    }

    // Re-verify the discovery claim still names us after binding: a rival
    // start that declared our claim stale during a >2 s stall between
    // claim and bind must not leave two primaries writing the same files.
    if let Some(own_name) = OWNED_PIPE.get()
        && published_pipe_name().as_deref() != Some(own_name.as_str())
    {
        diag::note("single-instance: discovery claim lost to a concurrent start; exiting");
        return ExitCode::from(1);
    }

    let cfg_path = config_path();
    let st_path = state_path();
    let (mut config, config_corruption) = Config::load_from_with_notice(&cfg_path);
    let (persisted, state_corruption, seal_seed) =
        PersistedState::load_from_with_notice_and_seal_seed(&st_path);
    // LG-R13-010: a corrupt config/state file was backed up as `.corrupt`
    // and defaults/empty state loaded; the next save overwrites the
    // original path. Surface it loudly here (diag log + stderr) — there
    // is no generic UI banner mechanism to raise this through, so the
    // log/diag is the user-visible surface (see config.rs).
    // LG-R15-008 additions: the same notices are queued into the app
    // context below for ONE tray balloon (after tray start) plus a
    // persistent, dismissable Settings line — the GUI-subsystem-visible
    // surface this comment lacked. Log lines above stay untouched.
    let mut startup_corrupt_notices: Vec<CorruptBackupNotice> = Vec::new();
    for (kind, backup) in [
        (CorruptFileKind::Config, config_corruption),
        (CorruptFileKind::State, state_corruption),
    ] {
        if let Some(backup) = &backup {
            let label = kind.file_label();
            let msg = format!(
                "ERROR: {label} was corrupt and was backed up to {}; defaults loaded \u{2014} the next save will write a fresh {label}",
                backup.display()
            );
            diag::note(&msg);
            eprintln!("[leanget] {msg}");
            startup_corrupt_notices.push(CorruptBackupNotice {
                kind,
                backup_path: backup.clone(),
            });
        }
    }
    // Notices staged by a no-UI process (`--register-native-host`, LG-R15-008)
    // ride the config file; drain them into the same queue. Unknown kinds are
    // dropped with a diag line rather than guessed at.
    let staged_notices = config.take_pending_corrupt_notices();
    let had_staged_notices = !staged_notices.is_empty();
    for staged in staged_notices {
        match CorruptFileKind::from_persisted(&staged.kind) {
            Some(kind) => startup_corrupt_notices.push(CorruptBackupNotice {
                kind,
                backup_path: PathBuf::from(staged.backup_path),
            }),
            None => diag::note(&format!(
                "dropping staged corrupt-backup notice with unknown kind {:?}",
                staged.kind
            )),
        }
    }

    // LG-R13-013: once per startup, warn when the system-wide long-path
    // policy is off so >260-unit target paths may fail later (paths are not
    // shortened in this slice).
    if !leanget::io::long_path::long_paths_enabled() {
        diag::note(
            "WARNING: Windows long paths are disabled (LongPathsEnabled missing/0); \
             target paths from 246 UTF-16 units may fail once the longest \
             .leanget.claim sidecar suffix reaches the 260-unit MAX_PATH budget",
        );
    }

    let show_dialog = cli.smoke_exit_ms.is_none();
    // LG-R18-003: in smoke mode every intake/persist site below checks this
    // flag instead of re-deriving it (see `smoke_suppresses_intake_and_flush`).
    let smoke_suppress_writes = smoke_suppresses_intake_and_flush(cli.smoke_exit_ms);
    let runtime = match build_engine_runtime() {
        Ok(runtime) => runtime,
        Err(err) => {
            return startup_failed("failed to create the network runtime", &err, show_dialog);
        }
    };

    let engine = match DownloadEngine::new_with_seal_seed(
        runtime.handle().clone(),
        &config,
        persisted,
        st_path,
        seal_seed,
    ) {
        Ok(engine) => engine,
        Err(err) => {
            return startup_failed("failed to start the download engine", &err, show_dialog);
        }
    };

    // Only the single-instance owner picks up interrupted post-processing: smoke runs and
    // smoke runs share the same state file.
    let mut resume_handle: Option<std::thread::JoinHandle<()>> = None;
    if ipc_server.is_some() {
        // Resume probes the filesystem per pending entry: run it on a side
        // thread so a slow/network download folder cannot delay the first
        // window. The sweep below already runs on the blocking pool. The
        // handle is kept so quit can wait (bounded) before the final flush.
        let resume_engine = Arc::clone(&engine);
        resume_handle = match std::thread::Builder::new()
            .name("leanget-resume".to_string())
            .spawn(move || {
                let given_up = resume_engine.resume_interrupted_post_processing();
                if given_up > 0 {
                    diag::note(&format!(
                        "post-processing given up for {given_up} download(s) after repeated interruptions"
                    ));
                }
            }) {
            Ok(handle) => Some(handle),
            Err(err) => {
                // Without this thread interrupted post-processing silently
                // never resumes; the entries stay persisted for next start.
                diag::note(&format!(
                    "could not spawn post-processing resume thread: {err}; interrupted post-processing stays pending for the next start"
                ));
                None
            }
        };
        // Crashed finalization/Remote-ZIP leftovers look like malware droppings; sweep them
        // only from the owning instance (a smoke run must not touch the real folder).
        engine.sweep_stale_download_artifacts();
    }

    // LG-R18-003: a smoke run never intakes a CLI URL. It holds no
    // single-instance claim, so the queued row (and the state flush at quit)
    // would clobber a live primary's state.toml last-writer-wins.
    if !cli.initial_urls.is_empty() {
        if smoke_suppress_writes {
            diag::note(&format!(
                "smoke: ignoring {} CLI download URL(s) (smoke runs never intake downloads)",
                cli.initial_urls.len()
            ));
        } else {
            let requests: Vec<AddDownloadRequest> = cli
                .initial_urls
                .iter()
                .map(|url| AddDownloadRequest {
                    url: url.clone(),
                    ..Default::default()
                })
                .collect();
            let (mut created, mut already, mut failed) = (0usize, 0usize, 0usize);
            for (url, result) in engine.add_downloads_batch_detailed(requests) {
                match result {
                    Ok(outcome) if outcome.is_already_queued() => already += 1,
                    Ok(_) => created += 1,
                    Err(err) => {
                        failed += 1;
                        diag::note(&format!(
                            "cli download URL rejected ({}): {}",
                            redact_log_text(&url),
                            redact_log_text(&err.to_string())
                        ));
                    }
                }
            }
            if let Some(counts) = batch_counts_label(created, already, failed) {
                diag::note(&format!("cli download URLs: {counts}"));
            }
        }
    }

    // `--tray` also applies to smoke runs (LG-009 tray smoke): a smoke run must be able to
    // prove the headless tray lifecycle, not just the full window.
    let initial_mode =
        if cli.start_in_tray || (cli.smoke_exit_ms.is_none() && config.start_minimized_to_tray) {
            AppMode::Tray
        } else {
            AppMode::Full
        };

    let (mode_tx, _) = watch::channel(initial_mode);
    let config = Arc::new(Mutex::new(config));
    let config_persister = match ConfigPersister::new(Arc::clone(&config), cfg_path) {
        Ok(persister) => persister,
        Err(err) => return startup_failed("failed to start the config writer", &err, show_dialog),
    };
    let shared = Arc::new(SharedAppContext {
        engine: Arc::clone(&engine),
        config,
        config_cache: Mutex::new(None),
        config_persister,
        mode_tx,
        intake_notice: Mutex::new(None),
        corrupt_notices: Mutex::new(Vec::new()),
        after_completion: Mutex::new(AfterCompletionAction::None),
        power_countdown: Mutex::new(None),
    });

    // LG-R15-008: hand the startup corruption notices to the app context
    // queue (dedup handles the direct + staged double-delivery). Persist the
    // drained pending list so a staged notice is not re-delivered next start;
    // the queue itself is in-memory and re-derived from the load each start.
    for notice in startup_corrupt_notices {
        shared.notify_corrupt_backup(notice.kind, notice.backup_path);
    }
    // LG-R18-003: never mark config dirty from a smoke run; the drained
    // pending list stays in config.toml and the next primary re-delivers it.
    if had_staged_notices && !smoke_suppress_writes {
        shared.config_persister.mark_dirty();
    }

    let tray_cell: Arc<OnceLock<Arc<TrayController>>> = Arc::new(OnceLock::new());

    let notify_intake_mode = |shared_ipc: &SharedAppContext,
                              tray_ipc: &OnceLock<Arc<TrayController>>,
                              url: &str,
                              display_name: &str| {
        shared_ipc.notify_browser_intake(display_name.to_string());
        if leanget::io::win32_window::is_user_do_not_disturb() {
            return;
        }
        if shared_ipc.engine.matching_rule_shows_mini(url)
            && shared_ipc.current_mode() == AppMode::Tray
        {
            shared_ipc.request_mode(AppMode::Mini);
            return;
        }
        match shared_ipc.config_snapshot().on_browser_download {
            BrowserDownloadBehavior::StayInTray => {
                if shared_ipc.current_mode() == AppMode::Tray
                    && let Some(t) = tray_ipc.get()
                {
                    t.show_balloon("LeanGet · Download started", display_name);
                }
            }
            BrowserDownloadBehavior::ShowMini => {
                if shared_ipc.current_mode() == AppMode::Tray {
                    shared_ipc.request_mode(AppMode::Mini);
                }
            }
            BrowserDownloadBehavior::ShowFull => {
                shared_ipc.request_mode(AppMode::Full);
            }
        }
    };

    // LG-R15-006: a deduped add started nothing new — balloon only, honest
    // text, and no intake chip / mode popup as if a fresh download arrived.
    let notify_already_queued =
        |shared_ipc: &SharedAppContext, tray_ipc: &OnceLock<Arc<TrayController>>, text: &str| {
            if leanget::io::win32_window::is_user_do_not_disturb() {
                return;
            }
            if shared_ipc.current_mode() == AppMode::Tray
                && let Some(t) = tray_ipc.get()
            {
                t.show_balloon("LeanGet · Already queued", text);
            }
        };

    // Named Pipe IPC handler (Chrome extension native host + secondary instances). Installed before
    // `TrayController::start` so early-held requests are dispatched as soon as the engine is ready.
    if let Some(slot) = ipc_slot.as_ref() {
        let shared_ipc = Arc::clone(&shared);
        let tray_ipc = Arc::clone(&tray_cell);
        slot.install(move |cmd| match cmd {
            IpcCommand::Ping => IpcResponse::ok(),
            IpcCommand::ShowMain => {
                // A straggler past the IPC gate timeout must not flip the
                // mode during quit teardown.
                if !shared_ipc.engine.is_shutting_down() {
                    shared_ipc.request_mode(AppMode::Full);
                }
                IpcResponse::ok()
            }
            IpcCommand::ShowMini => {
                if !shared_ipc.engine.is_shutting_down() {
                    shared_ipc.request_mode(AppMode::Mini);
                }
                IpcResponse::ok()
            }
            IpcCommand::AddDownload(req) => {
                let url = req.url.clone();
                let display_name = resolve_filename(
                    None,
                    url::Url::parse(&url).ok().as_ref(),
                    req.filename.as_deref(),
                );
                match shared_ipc.engine.add_download_detailed(req) {
                    Ok(AddOutcome::Created(_)) => {
                        notify_intake_mode(&shared_ipc, &tray_ipc, &url, &display_name);
                        IpcResponse::ok()
                    }
                    Ok(AddOutcome::AlreadyQueued(_)) => {
                        notify_already_queued(
                            &shared_ipc,
                            &tray_ipc,
                            &format!("Already queued: {display_name}"),
                        );
                        IpcResponse::already_queued()
                    }
                    Err(err) => IpcResponse::err(err.to_string()),
                }
            }
            IpcCommand::AddBatch { items } => {
                let results = shared_ipc.engine.add_downloads_batch_detailed(items);
                let total = results.len();
                let mut added = 0usize;
                let mut already_queued_count = 0usize;
                let mut queued_urls: Vec<String> = Vec::new();
                let mut first_url: Option<String> = None;
                let mut first_err: Option<String> = None;
                for (url, result) in results {
                    match result {
                        Ok(outcome) => {
                            if first_url.is_none() {
                                first_url = Some(url.clone());
                            }
                            queued_urls.push(url);
                            if outcome.is_already_queued() {
                                already_queued_count += 1;
                            } else {
                                added += 1;
                            }
                        }
                        Err(err) => {
                            if first_err.is_none() {
                                first_err = Some(err.to_string());
                            }
                        }
                    }
                }
                let first_url = first_url.unwrap_or_default();
                let landed = added + already_queued_count;
                let failed = total.saturating_sub(landed);
                // Exact counts in every mixed outcome (created / already
                // queued / failed); no part is hidden behind another.
                if added > 0 {
                    let label =
                        batch_counts_label(added, already_queued_count, failed).unwrap_or_default();
                    notify_intake_mode(&shared_ipc, &tray_ipc, &first_url, &label);
                } else if already_queued_count > 0 {
                    let label =
                        batch_counts_label(0, already_queued_count, failed).unwrap_or_default();
                    notify_already_queued(&shared_ipc, &tray_ipc, &label);
                }
                if landed > 0 && failed == 0 {
                    IpcResponse::batch_result_with_dedup(
                        added,
                        already_queued_count,
                        0,
                        None,
                        queued_urls,
                    )
                } else if landed > 0 {
                    let reason = first_err.map(|e| format!(": {e}")).unwrap_or_default();
                    IpcResponse::batch_result_with_dedup(
                        added,
                        already_queued_count,
                        failed,
                        Some(format!(
                            "queued {landed} of {total} downloads ({failed} failed{reason})"
                        )),
                        queued_urls,
                    )
                } else {
                    IpcResponse::err(
                        first_err.unwrap_or_else(|| "no valid URLs in batch".to_string()),
                    )
                }
            }
        });
    }

    // Dedicated Win32 Tray thread (stays alive across Full / Mini / Tray mode transitions).
    let shared_tray = Arc::clone(&shared);
    let tray_result = TrayController::start("LeanGet · Idle", move |event| match event {
        TrayEvent::LeftClick => {
            let mode = match shared_tray.config_snapshot().last_visible_mode {
                LastVisibleMode::Mini => AppMode::Mini,
                LastVisibleMode::Full => AppMode::Full,
            };
            shared_tray.request_mode(mode);
        }
        TrayEvent::OpenMain => {
            shared_tray.request_mode(AppMode::Full);
        }
        TrayEvent::OpenMini => {
            shared_tray.request_mode(AppMode::Mini);
        }
        TrayEvent::TogglePauseAll => {
            if shared_tray.engine.snapshot().all_paused {
                shared_tray.engine.resume_all();
            } else {
                shared_tray.engine.pause_all();
            }
        }
        TrayEvent::ToggleFocusMode => {
            shared_tray.toggle_focus_mode();
        }
        TrayEvent::Quit => {
            shared_tray.request_mode(AppMode::Quit);
        }
    });
    let tray = match tray_result {
        Ok(tray) => Some(Arc::new(tray)),
        Err(err) => {
            diag::note(&format!("tray unavailable: {err}"));
            eprintln!(
                "[leanget] tray unavailable: {}",
                redact_log_text(&err.to_string())
            );
            None
        }
    };

    if let Some(ref t) = tray {
        let _ = tray_cell.set(Arc::clone(t));
        // LG-R15-008: exactly ONE balloon for all visible corrupt-backup
        // notices (queued via pending_balloons; flushed once the tray icon
        // is accepted). The persistent Settings line carries the details.
        let visible = shared.visible_corrupt_notices();
        if let Some(first) = visible.first() {
            let mut body = format!(
                "{} was corrupt and backed up to {}. Defaults loaded \u{2014} open Settings for details.",
                first.kind.file_label(),
                first.backup_path.display()
            );
            if visible.len() > 1 {
                body.push_str(&format!(" (+{} more in Settings)", visible.len() - 1));
            }
            t.show_balloon("LeanGet \u{00B7} Recovered settings", &body);
        }
    }
    if tray.is_none() && shared.current_mode() == AppMode::Tray {
        // Never enter the invisible Tray wait loop without a tray icon. Fall back to a visible
        // window so the user has a normal quit path.
        shared.request_mode(AppMode::Full);
    }

    // Background monitor for ~1 Hz tray tooltip updates, completion balloons, and pinned-thread SleepInhibitor.
    {
        let mut rx = engine.subscribe();
        let tray_monitor = tray.clone();
        let shared_monitor = Arc::clone(&shared);
        // LG-021: wake this monitor promptly at quit (see begin_shutdown).
        let mut shutdown_rx = shared_monitor.engine.shutdown_watch();
        runtime.spawn(async move {
            let mut last_tip_update = std::time::Instant::now() - Duration::from_secs(2);
            let mut last_body = std::time::Instant::now() - Duration::from_secs(2);
            let mut last_schedule_tick = std::time::Instant::now();
            let mut prev_inhibit = false;
            let mut prev_focus = false;
            let mut seen_completed: HashSet<DownloadId> = rx
                .borrow()
                .items
                .iter()
                .filter(|i| matches!(i.status, DownloadStatus::Completed))
                .map(|i| i.id)
                .collect();
            let mut pruned_ids_revision = rx.borrow().ids_revision;
            let mut last_completed_count = rx.borrow().stats.total_completed_count;

            loop {
                // Drop the tray Arc promptly at teardown: holding it here
                // would defer TrayController::drop (and its stop posts)
                // until runtime shutdown, after the pipe drop.
                if shared_monitor.engine.is_shutting_down() {
                    break;
                }
                // Throttle the body while idle: snapshots publish at 20 Hz
                // while active, but tooltip/balloon/power decisions only
                // need ~1 Hz unless a power countdown is running. P-20: check
                // the throttle before borrowing/cloning the snapshot so a
                // throttled 20 Hz wake only waits on `rx.changed()` and never
                // clones `EngineSnapshot` (including its `active_speeds` Vec).
                if shared_monitor.power_countdown().is_none()
                    && last_body.elapsed() < Duration::from_secs(1)
                {
                    let remaining = Duration::from_secs(1) - last_body.elapsed();
                    tokio::select! {
                        _ = shutdown_rx.changed() => break,
                        _ = tokio::time::timeout(remaining, rx.changed()) => {}
                    }
                    continue;
                }
                let snap = rx.borrow().clone();
                last_body = std::time::Instant::now();
                // Downloads are never re-added under the same id, so forgetting ids that left
                // the list keeps this set bounded across a long session. The id set only changes
                // when rows are inserted or removed, not on the 20 Hz progress updates.
                let membership_changed = snap.ids_revision != pruned_ids_revision;
                if membership_changed {
                    let live_ids: HashSet<DownloadId> = snap.items.iter().map(|i| i.id).collect();
                    seen_completed.retain(|id| live_ids.contains(id));
                    pruned_ids_revision = snap.ids_revision;
                }
                let inhibit = snap.running_tasks > 0;
                let focus_mode = shared_monitor.focus_active();
                let focus_restore_bps = shared_monitor.focus_restore_limit_bps();
                if let Some(ref t) = tray_monitor
                    && (inhibit != prev_inhibit
                        || focus_mode != prev_focus
                        || snap.active_count == 0
                        || last_tip_update.elapsed() >= Duration::from_secs(1))
                {
                    t.update_status(
                        &format_tray_tooltip(&snap),
                        snap.all_paused,
                        inhibit,
                        focus_mode,
                        focus_restore_bps,
                    );
                    prev_inhibit = inhibit;
                    prev_focus = focus_mode;
                    last_tip_update = std::time::Instant::now();
                }
                let notify_enabled = shared_monitor.config_arc().notify_on_complete;
                let mut completed_now = 0usize;
                // Scan only when completions or membership may have changed;
                // progress-only snapshots (the 20 Hz common case) skip the O(n) pass.
                if membership_changed || snap.stats.total_completed_count != last_completed_count {
                    last_completed_count = snap.stats.total_completed_count;
                    // One aggregated balloon per scan: a batch finishing
                    // together must not stack one balloon per file, and a
                    // completion with a hash/extract problem must not read
                    // as a clean success.
                    let mut newly: Vec<(String, Option<String>)> = Vec::new();
                    for item in snap.items.iter() {
                        if matches!(item.status, DownloadStatus::Completed)
                            && seen_completed.insert(item.id)
                        {
                            completed_now += 1;
                            newly.push((item.filename.clone(), completed_issue(item)));
                        }
                    }
                    if notify_enabled
                        && let Some(ref t) = tray_monitor
                        && !newly.is_empty()
                    {
                        let warned = newly.iter().filter(|(_, issue)| issue.is_some()).count();
                        match newly.as_slice() {
                            [(filename, None)] => {
                                t.show_balloon("Download completed", filename);
                            }
                            [(filename, Some(issue))] => {
                                t.show_balloon(
                                    "Download completed with warnings",
                                    &format!("{filename} \u{00B7} {issue}"),
                                );
                            }
                            many => {
                                let mut body = format!("{} downloads completed", many.len());
                                if warned > 0 {
                                    body.push_str(&format!(" ({warned} with warnings)"));
                                }
                                if let Some((filename, _)) = many.first() {
                                    body.push_str(&format!(" \u{00B7} {filename}"));
                                }
                                t.show_balloon(
                                    if warned > 0 {
                                        "Downloads completed with warnings"
                                    } else {
                                        "Downloads completed"
                                    },
                                    &body,
                                );
                            }
                        }
                    }
                }
                let has_queued = snap.has_queued;
                if completed_now > 0 && snap.running_tasks == 0 && !has_queued {
                    match shared_monitor.after_completion_action() {
                        AfterCompletionAction::OpenFolder => {
                            shared_monitor.set_after_completion_action(AfterCompletionAction::None);
                            let dir = shared_monitor.config_snapshot().download_dir;
                            win32_shell::open_folder_in_explorer_async(dir);
                        }
                        action @ (AfterCompletionAction::Sleep
                        | AfterCompletionAction::Shutdown) => {
                            // Keep the action set until it fires: the countdown must survive
                            // closing the main window and can still be canceled from the UI.
                            shared_monitor.arm_power_countdown(action);
                        }
                        AfterCompletionAction::None => {}
                    }
                }
                if let Some(action) = shared_monitor.take_due_power_action() {
                    shared_monitor.set_after_completion_action(AfterCompletionAction::None);
                    // Re-validate against live state (not the possibly-stale
                    // published snapshot): work queued during the countdown
                    // must not be interrupted by sleep/shutdown.
                    let busy = shared_monitor.engine.has_unfinished_work();
                    if !busy && shared_monitor.engine.try_begin_power_action() {
                        // Sleep/shutdown block while the OS handles the request: keep them off
                        // the two-worker network runtime. The intake gate claimed above
                        // refuses new downloads from here on, and each blocking job
                        // re-checks liveness right before the OS call.
                        let outcome = match action {
                            AfterCompletionAction::Sleep => {
                                let engine = Arc::clone(&shared_monitor.engine);
                                tokio::task::spawn_blocking(move || {
                                    if engine.has_unfinished_work() {
                                        Ok(())
                                    } else {
                                        sleep_system()
                                    }
                                })
                                .await
                            }
                            AfterCompletionAction::Shutdown => {
                                let engine = Arc::clone(&shared_monitor.engine);
                                tokio::task::spawn_blocking(move || {
                                    if engine.has_unfinished_work() {
                                        Ok(())
                                    } else {
                                        shutdown_system()
                                    }
                                })
                                .await
                            }
                            _ => Ok(Ok(())),
                        };
                        shared_monitor.engine.end_power_action();
                        match outcome {
                            Ok(Ok(())) => {}
                            Ok(Err(err)) => {
                                let message = format!(
                                    "power action failed: {}",
                                    redact_log_text(&err.to_string())
                                );
                                diag::note(&message);
                                if let Some(ref t) = tray_monitor {
                                    t.show_balloon("LeanGet · Power action failed", &message);
                                }
                            }
                            Err(err) => {
                                let message = format!(
                                    "power action task failed: {}",
                                    redact_log_text(&err.to_string())
                                );
                                diag::note(&message);
                                if let Some(ref t) = tray_monitor {
                                    t.show_balloon("LeanGet · Power action failed", &message);
                                }
                            }
                        }
                    }
                }
                // LG-R18-003: the schedule tick can start queued downloads
                // (and persist their progress); a smoke run must stay inert
                // even past the first 30 s tick, like resume/sweep above.
                if !smoke_suppress_writes && last_schedule_tick.elapsed() >= Duration::from_secs(30)
                {
                    last_schedule_tick = std::time::Instant::now();
                    shared_monitor.engine.tick_schedule();
                }
                // Wake promptly while a power countdown is running, otherwise idle cheaply.
                let wait = if shared_monitor.power_countdown().is_some() {
                    Duration::from_millis(500)
                } else {
                    Duration::from_secs(30)
                };
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    _ = tokio::time::timeout(wait, rx.changed()) => {}
                }
            }
        });
    }

    // One long-lived GPUI Application for the whole process (RUNBOOK section 59):
    // a fresh Application per window session leaked platform state on every
    // tray<->window cycle (about 32 MB private bytes, 24 threads and 137 handles
    // per reopen under GPUI 0.2.2, upstream zed#68164), because the platform/app
    // pair is never dropped. Windows now open and close inside the single run;
    // a never-shown sentinel popup keeps GPUI alive while no visible window is
    // open (it posts WM_QUIT when the last HWND disappears), so Tray mode is a
    // windowless app instead of a dropped one. Cost: the platform/DirectX
    // devices stay resident in Tray mode (no zero-VRAM tray anymore).
    let initial_mode = shared.current_mode();
    let smoke_ms = cli.smoke_exit_ms;
    let tray_present = tray.is_some();
    let fatal_slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let fatal_for_session = Arc::clone(&fatal_slot);
    let failure = open_window_with_fallback(
        || prepare_composition_retry(&shared, initial_mode),
        || {
            let outcome = run_app(&shared, smoke_ms, tray_present);
            if let Some(detail) = outcome.fatal_error {
                *fatal_for_session
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(detail);
            }
            outcome.startup_error
        },
    );
    let failure = failure.or_else(|| {
        fatal_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    });
    if let Some(detail) = failure {
        window_failure = true;
        // A smoke run must fail without a modal box: nothing would click it.
        // Deliberately outside the GPUI run: a modal dialog inside it would
        // re-enter GPUI's message loop and abort the process.
        if smoke_ms.is_none() {
            diag::show_fatal(&detail);
        }
    }

    // Orderly quit: ask transfers to pause and give them a moment to flush their resume metadata
    // (including `.leanget.meta`), then record the final state. Post-processing that is already
    // past the transfer stage is allowed to finish within the same deadline.
    // Refuse new IPC commands first: begin_shutdown waits out any in-flight
    // dispatch, so nothing can start new work during the pause grace below
    // or mutate state after the final flushes. The engine gate goes with it:
    // tray callbacks, the resume thread and the schedule tick check it in
    // schedule_queue/add_download and stay inert from here on.
    // Refuse new IPC commands first (and wait out any in-flight dispatch) before
    // auto-clearing completed rows, so nothing new arrives over IPC between the
    // clear and the engine shutdown gate. `clear_completed` still runs before
    // `engine.begin_shutdown()` because `src/core/engine/queue.rs` refuses
    // mutations once `shutting_down` is set.
    if let Some(server) = &ipc_server {
        server.begin_shutdown();
    }
    // LG-R18-003: clear_completed and pause_all both mark state dirty
    // (request_persist_state); in smoke mode they are pure clobber risk
    // against a parallel primary, and there is no transfer to pause.
    if !smoke_suppress_writes && shared.config_snapshot().auto_clear_completed_on_exit {
        engine.clear_completed();
    }
    engine.begin_shutdown();
    let shutdown_deadline = Instant::now() + QUIT_TOTAL_BUDGET;
    if !smoke_suppress_writes {
        engine.pause_all();
    }
    engine.wait_for_active_tasks(QUIT_GRACE);
    if engine.snapshot().running_tasks > 0 {
        diag::note("quit: work still running after the grace period; it resumes at the next start");
    }
    engine.forgive_interrupted_post_processing();
    if let Some(handle) = &resume_handle {
        let deadline =
            Instant::now() + shutdown_stage_budget(shutdown_deadline, Duration::from_secs(10));
        while !handle.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if !handle.is_finished() {
            diag::note(
                "quit: post-processing resume still running after the bounded wait; detaching it",
            );
        }
    }
    // LG-R18-003: a smoke run holds no single-instance claim; persisting
    // config or state here would be last-writer-wins against a live
    // primary. The persister threads still shut down cleanly below (and
    // on drop) and write nothing while no dirty mark reached them.
    if smoke_suppress_writes {
        diag::note("smoke: skipping final config/state flush (parallel-instance clobber guard)");
    }
    if !smoke_suppress_writes && let Err(err) = shared.flush_config() {
        diag::note(&format!(
            "final config save failed: {}",
            redact_log_text(&err)
        ));
    }
    // Same bounded wait as the state writer below, while this process still
    // owns the IPC pipe: a detached config writer must not rename a stale
    // snapshot over a successor instance's newer config.toml.
    if !shared.wait_for_config_writer(shutdown_stage_budget(
        shutdown_deadline,
        Duration::from_secs(15),
    )) {
        diag::note("quit: config writer still running after the bounded wait; detaching it");
    }
    // A relink caught mid-rewrite must finish before the final flush, or
    // the snapshot could persist a row/meta URL mismatch.
    if !engine.wait_for_relink_idle(shutdown_stage_budget(
        shutdown_deadline,
        Duration::from_secs(5),
    )) {
        diag::note("quit: relink still running after the bounded wait; flushing anyway");
    }
    if !smoke_suppress_writes && let Err(err) = engine.flush_state() {
        diag::note(&format!(
            "final state save failed: {}",
            redact_log_text(&err)
        ));
    }
    // LG-025: bounded-wait for a wedged state writer *before* the IPC pipe is released
    // below. A detached worker renaming an older snapshot after a successor instance
    // started would silently resurrect stale queue state.
    if !engine.wait_for_state_writer(shutdown_stage_budget(
        shutdown_deadline,
        Duration::from_secs(15),
    )) {
        diag::note("quit: state writer still running after the bounded wait; detaching it");
    }
    // Off-runtime persist jobs (spawn_blocking snapshots) are not the debounced
    // writer: wait them out too, or the pipe could be released while one still
    // renames a state snapshot over a successor instance's file.
    if !engine.wait_for_persist_jobs(shutdown_stage_budget(
        shutdown_deadline,
        Duration::from_secs(10),
    )) {
        diag::note(
            "quit: off-runtime persist jobs still running after the bounded wait; detaching them",
        );
    }
    // Tracked deletion jobs (cancel-remove cleanup, sweep) must not outlive
    // the pipe release either: a late delete could hit a successor's file
    // when the same target path is re-added there.
    if !engine.wait_for_deletion_jobs(shutdown_stage_budget(
        shutdown_deadline,
        Duration::from_secs(5),
    )) {
        diag::note("quit: deletion jobs still running after the bounded wait; detaching them");
    }
    if !engine.wait_for_zip_jobs(shutdown_stage_budget(
        shutdown_deadline,
        Duration::from_secs(5),
    )) {
        diag::note("quit: Remote-ZIP jobs still running after the bounded wait; detaching them");
    }

    // Bounded wait for a detached update download BEFORE the runtime is shut
    // down: its block_on runs on this runtime, so waiting afterwards could
    // never succeed and the apply claim would fail against a still-running
    // download. Killing it mid-write would leave a partial staged package
    // (the .download sibling temp makes that obvious, but finishing is cleaner).
    {
        let deadline =
            Instant::now() + shutdown_stage_budget(shutdown_deadline, Duration::from_secs(10));
        while leanget::core::app_update::download_in_flight() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        if leanget::core::app_update::download_in_flight() {
            diag::note("quit: update download still running after the bounded wait; detaching it");
        }
    }
    // Same for a user-requested restart-apply thread: while it runs, the
    // intent suppresses the on-exit apply, so killing it mid-verify would
    // silently defer the update to the next start.
    {
        // LG-037: match the 30 s claim budget in restart_to_apply.
        let deadline =
            Instant::now() + shutdown_stage_budget(shutdown_deadline, Duration::from_secs(30));
        while leanget::core::app_update::restart_intent_pending() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        if leanget::core::app_update::restart_intent_pending() {
            diag::note(
                "quit: restart-to-update still running after the bounded wait; detaching it",
            );
        }
    }

    // Tear down tray, UI context, engine, and Tokio runtime BEFORE releasing the IPC pipe so a
    // newly spawned instance cannot load state.toml while this process is still writing it.
    drop(tray);
    drop(tray_cell);
    drop(shared);
    drop(engine);
    runtime.shutdown_timeout(QUIT_GRACE);
    drop(ipc_server);

    // A downloaded update that was not applied through "Restart to update" installs once this
    // process has exited (installed copies only; offline, never blocks or fails the exit).
    // Smoke runs must not touch the real install's pending update.
    if cli.smoke_exit_ms.is_none()
        && let Some(note) = leanget::core::app_update::apply_pending_on_exit()
    {
        diag::note(&format!("velopack: {note}"));
    }

    diag::note("exit");
    if window_failure {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

/// Runs one window session and, when it could not create its window, a second one without
/// DirectComposition. `session` returns the error text of a failed attempt. `Some` is the text
/// for the fatal dialog.
///
/// Some sessions reject the composition swap chain with E_OUTOFMEMORY: Windows Sandbox, RDP and
/// VDI run on a virtual display where `CreateSwapChainForComposition` fails while a plain HWND
/// swap chain works. GPUI can build the window without DirectComposition, but it reads that
/// switch when the platform is created, so the retry has to start a fresh one.
fn open_window_with_fallback(
    prepare_retry: impl FnOnce(),
    mut session: impl FnMut() -> Option<String>,
) -> Option<String> {
    let mut failures: Vec<String> = Vec::new();
    let mut prepare_retry = Some(prepare_retry);
    let mut window_opened = false;
    for path in ["first attempt", "without DirectComposition"] {
        if !failures.is_empty()
            && let Some(prepare) = prepare_retry.take()
        {
            prepare();
        }
        match session() {
            // Label the attempts so a log from a user machine says which path failed.
            Some(detail) => failures.push(format!("{path}: {detail}")),
            None => {
                window_opened = true;
                break;
            }
        }
    }
    fatal_window_message(window_opened, &failures)
}

fn prepare_composition_retry(shared: &SharedAppContext, mode: AppMode) {
    diag::note("window failed, retrying with DirectComposition disabled");
    disable_direct_composition();
    // A failed session may have left Quit absorbing (legacy paths); undo only
    // that, never a newer Tray/Mini request that arrived during the attempt.
    if shared.current_mode() == AppMode::Quit {
        shared.request_mode(mode);
    }
}

/// Outcome of the single GPUI run: a startup failure (the sentinel window could
/// not be created, so the caller may retry the whole start without
/// DirectComposition) versus a fatal failure after the app was up (reported
/// after GPUI has unwound, with no second attempt).
struct AppRunOutcome {
    startup_error: Option<String>,
    fatal_error: Option<String>,
}

/// Never-shown root view of the sentinel popup that keeps GPUI alive while no
/// visible window is open (Tray mode).
struct SentinelView;

impl Render for SentinelView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Whether the mode watcher must (re)open the visible window for `desired`: nothing
/// is tracked yet, a different mode's window is tracked, or the tracked window
/// is already gone (its own self-removal watcher beat a coalesced mode flap).
/// A live tracked window for the same mode is kept as-is.
fn needs_open(tracked: Option<AppMode>, desired: AppMode, tracked_alive: bool) -> bool {
    tracked != Some(desired) || !tracked_alive
}

/// The one GPUI session for the whole process; see the call site for why it is
/// not split per window anymore. Binds the keymaps once, opens the sentinel,
/// then watches the AppMode channel: Full/Mini open the matching window, Tray
/// opens nothing (visible windows remove themselves through their own
/// watchers), Quit ends the run. Window creation goes through the async app
/// handle, so no window-scoped context is needed here.
fn run_app(
    shared: &Arc<SharedAppContext>,
    smoke_ms: Option<u64>,
    tray_present: bool,
) -> AppRunOutcome {
    let outcome: Arc<Mutex<AppRunOutcome>> = Arc::new(Mutex::new(AppRunOutcome {
        startup_error: None,
        fatal_error: None,
    }));
    let outcome_run = Arc::clone(&outcome);
    let shared_ui = Arc::clone(shared);

    Application::new()
        .with_assets(leanget::ui::assets::EmbeddedAssets)
        .run(move |cx: &mut App| {
            bind_text_input_keys(cx);
            bind_main_keys(cx);
            bind_mini_keys(cx);

            // Sentinel first: GPUI posts WM_QUIT when its last HWND disappears,
            // so zero visible windows (Tray mode) would end the run. The popup
            // is never shown; its renderer is also the early warning for the
            // DirectComposition failures the caller retries without composition.
            let sentinel_options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1.0), px(1.0)),
                    cx,
                ))),
                titlebar: None,
                focus: false,
                show: false,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                ..Default::default()
            };
            if let Err(err) = cx.open_window(sentinel_options, |_, cx| cx.new(|_| SentinelView)) {
                diag::note(&format!("sentinel window failed: {err:#}"));
                {
                    let mut slot = outcome_run
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    slot.startup_error =
                        Some(format!("The window could not be opened.\n\n{err:#}"));
                }
                cx.quit();
                return;
            }

            let mut mode_rx = shared_ui.subscribe_mode();
            let shared_watch = Arc::clone(&shared_ui);
            let outcome_watch = Arc::clone(&outcome_run);
            cx.spawn(async move |cx| {
                // The watcher owns the visible window: it removes the tracked
                // handle itself before opening another one, so a mode flap that
                // the coalescing watch channel collapses (Full->Tray->Full
                // between two polls) cannot strand a second window or none at
                // all (the per-view watchers remain as back-up removers).
                let mut tracked: Option<(AppMode, AnyWindowHandle)> = None;
                loop {
                    let mode = *mode_rx.borrow();
                    match mode {
                        AppMode::Quit => {
                            let _ = cx.update(|app| app.quit());
                            break;
                        }
                        AppMode::Tray => {
                            if let Some((_, handle)) = tracked.take() {
                                let _ = handle.update(cx, |_, window, _| window.remove_window());
                            }
                            if !tray_present {
                                // Closing to tray without a tray controller would leave a
                                // headless sentinel-only process; exit instead.
                                diag::note("tray mode without a tray icon, exiting");
                                let _ = cx.update(|app| app.quit());
                                break;
                            }
                            diag::note("tray mode: waiting for a mode change");
                        }
                        AppMode::Full | AppMode::Mini => {
                            let tracked_mode = tracked.map(|(m, _)| m);
                            let tracked_alive = match tracked {
                                Some((m, handle)) if m == mode => {
                                    handle.update(cx, |_, _, _| ()).is_ok()
                                }
                                _ => false,
                            };
                            if needs_open(tracked_mode, mode, tracked_alive) {
                                if let Some((_, handle)) = tracked.take() {
                                    let _ =
                                        handle.update(cx, |_, window, _| window.remove_window());
                                }
                                match open_visible_window(cx, &shared_watch, mode) {
                                    Ok(handle) => {
                                        tracked = Some((mode, handle));
                                        diag::mark_ui_ready();
                                        let _ = cx.update(|app| app.activate(true));
                                    }
                                    Err(detail) => {
                                        let mut slot = outcome_watch
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                        slot.fatal_error = Some(detail);
                                        drop(slot);
                                        shared_watch.request_mode(AppMode::Quit);
                                        let _ = cx.update(|app| app.quit());
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    if mode_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .detach();

            if let Some(ms) = smoke_ms {
                let shared_smoke = Arc::clone(&shared_ui);
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(ms))
                        .await;
                    shared_smoke.request_mode(AppMode::Quit);
                    let _ = cx.update(|app| app.quit());
                })
                .detach();
            }
        });

    diag::note(&format!(
        "gpui loop returned, mode={:?}",
        shared.current_mode()
    ));
    let mut slot = outcome
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    AppRunOutcome {
        startup_error: slot.startup_error.take(),
        fatal_error: slot.fatal_error.take(),
    }
}

/// Opens the visible window for a mode (Full or Mini) on the running app.
/// Tray/Quit never reach this helper. Failures come back as dialog text; the
/// caller records them and quits, so the dialog runs after GPUI has unwound.
fn open_visible_window(
    cx: &AsyncApp,
    shared: &Arc<SharedAppContext>,
    mode: AppMode,
) -> Result<AnyWindowHandle, String> {
    match mode {
        AppMode::Full => {
            let saved = shared.config_snapshot().main_window_size;
            let (win_w, win_h) = saved.map_or(
                (
                    MainWindowSize::DEFAULT_WIDTH,
                    MainWindowSize::DEFAULT_HEIGHT,
                ),
                |s| (s.width, s.height),
            );
            let bounds = cx
                .update(|app| Bounds::centered(None, size(px(win_w as f32), px(win_h as f32)), app))
                .map_err(|err| format!("window bounds: {err:#}"))?;
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                // Below this width the toolbar and status bar clip their controls.
                window_min_size: Some(size(px(640.0), px(400.0))),
                titlebar: Some(TitlebarOptions {
                    title: Some("LeanGet".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let shared_view = Arc::clone(shared);
            let opened = cx
                .open_window(options, |window, cx| {
                    let view = cx.new(|cx| MainView::new(shared_view, window, cx));
                    // A 760x520 window at 200% DPI is taller than a 1080p work area;
                    // clamp before the first paint so the footer stays reachable.
                    if let Some(hwnd) = hwnd_from_window(window)
                        && let Some(rect) = get_window_rect(hwnd)
                    {
                        let clamped = clamp_to_nearest_monitor(rect);
                        if clamped != rect {
                            set_window_bounds(hwnd, clamped);
                        }
                    }
                    view
                })
                .map_err(|err| {
                    diag::note(&format!("open_window failed: {err:#}"));
                    format!("The main window could not be opened.\n\n{err:#}")
                })?;
            diag::note("full view open");
            Ok(*opened)
        }
        AppMode::Mini => {
            let bounds = cx
                .update(|app| {
                    Bounds::centered(None, size(px(MINI_WIDTH_PX), px(MINI_HEIGHT_PX)), app)
                })
                .map_err(|err| format!("window bounds: {err:#}"))?;
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                kind: WindowKind::PopUp,
                window_background: WindowBackgroundAppearance::Transparent,
                is_movable: true,
                // The native thick frame resizes without the Mini-View's own clamps: a window
                // frame drag could shrink the compact bar below 280x88 and clip the header.
                // The in-app grip (and the Dynamic Pill's 168x34 resize) are programmatic, so
                // they keep working without the native frame.
                is_resizable: false,
                ..Default::default()
            };
            let shared_view = Arc::clone(shared);
            let opened = cx
                .open_window(options, |window, cx| {
                    cx.new(|cx| MiniView::new(shared_view, window, cx))
                })
                .map_err(|err| {
                    diag::note(&format!("open_window failed (mini): {err:#}"));
                    format!("The mini window could not be opened.\n\n{err:#}")
                })?;
            diag::note("mini view open");
            Ok(*opened)
        }
        AppMode::Tray | AppMode::Quit => {
            Err(format!("no visible window to open for mode {mode:?}"))
        }
    }
}

/// A windowless release build has no console: a failed start has to reach the log and the user.
fn startup_failed(step: &str, error: &dyn std::fmt::Display, show_dialog: bool) -> ExitCode {
    let detail = redact_log_text(&format!("{step}: {error}"));
    diag::note(&detail);
    eprintln!("[leanget] {detail}");
    if show_dialog {
        diag::show_fatal(&detail);
    }
    ExitCode::from(1)
}

/// Text for the fatal dialog after the main-window attempts, or `None` when one of them opened a
/// window. A successful retry keeps the earlier attempt's error in `failures`; that error must
/// never turn into a "LeanGet stopped" dialog once the window is up.
fn fatal_window_message(window_opened: bool, failures: &[String]) -> Option<String> {
    if window_opened || failures.is_empty() {
        return None;
    }
    Some(failures.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> CliArgs {
        parse_cli_args_from(args.iter().map(|s| s.to_string()))
    }

    // The composition retry succeeds in Sandbox/VDI; showing the first attempt's error afterwards
    // would pop "LeanGet stopped" on exit even though the window is up.
    #[test]
    fn a_failed_window_is_retried_once_and_only_two_failures_are_fatal() {
        let mut retries = 0;
        let mut attempts = vec![None, Some("0x8007000E".to_string())];
        let message = open_window_with_fallback(|| retries += 1, || attempts.pop().flatten());
        assert_eq!((message, retries), (None, 1));

        let mut retries = 0;
        let message = open_window_with_fallback(|| retries += 1, || Some("boom".to_string()));
        assert_eq!(retries, 1);
        let message = message.expect("both attempts failed");
        assert!(message.contains("first attempt: boom"), "{message}");
        assert!(
            message.contains("without DirectComposition: boom"),
            "{message}"
        );

        let mut retries = 0;
        assert_eq!(open_window_with_fallback(|| retries += 1, || None), None);
        assert_eq!(retries, 0);
    }

    #[test]
    fn a_successful_window_retry_is_not_reported_as_fatal() {
        let failures = vec!["with DirectComposition: 0x8007000E".to_string()];

        assert_eq!(fatal_window_message(true, &failures), None);
        assert_eq!(
            fatal_window_message(false, &failures).as_deref(),
            Some("with DirectComposition: 0x8007000E")
        );
        assert_eq!(fatal_window_message(false, &[]), None);
    }

    // S-04: native-host registration is opt-in; a normal start must not touch HKCU.
    #[test]
    fn native_host_registration_is_off_by_default_and_on_with_the_flag() {
        assert!(!parse(&[]).register_native_host);
        assert!(!parse(&["--tray"]).register_native_host);
        assert!(parse(&["--register-native-host"]).register_native_host);
    }

    // Watcher reopen decision (mode-flap race): a tracked window removed behind
    // the watcher's back must be reopened even though the mode never changed.
    #[test]
    fn watcher_reopens_only_when_untracked_or_dead() {
        assert!(needs_open(None, AppMode::Full, false));
        assert!(needs_open(Some(AppMode::Mini), AppMode::Full, true));
        assert!(!needs_open(Some(AppMode::Full), AppMode::Full, true));
        assert!(needs_open(Some(AppMode::Full), AppMode::Full, false));
    }

    fn forward_test_pipe(tag: &str) -> String {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        // 32-hex GUID-format suffix (pid + tag hash + sequence) so the name
        // passes the LG-042 valid_pipe_name precheck in
        // send_ipc_command_with_timeout, mirroring ipc/tests.rs test_pipe_name.
        let pid = u64::from(std::process::id());
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in tag.bytes().chain(pid.to_le_bytes()) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        let seq = SEQ.fetch_add(1, Ordering::Relaxed) as u64;
        let mix =
            seq.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ hash.rotate_left(23) ^ pid.rotate_left(41);
        format!(r"\\.\pipe\LeanGet.IPC.{hash:016x}{mix:016x}")
    }

    // RB-32: the second-instance forwarding path had no tests; it talks to the real IPC
    // server here instead of relying on a manual two-process check.
    #[test]
    fn forwarding_to_the_running_primary_delivers_the_command() {
        let pipe = forward_test_pipe("deliver");
        let received = Arc::new(Mutex::new(Vec::new()));
        let rec = Arc::clone(&received);
        let _server = IpcServer::start(pipe.clone(), move |cmd| {
            rec.lock().expect("lock").push(cmd);
            IpcResponse::ok()
        })
        .expect("start primary IPC server");

        let outcome = forward_to_running(
            &pipe,
            &IpcCommand::Ping,
            Instant::now() + Duration::from_secs(5),
        );
        assert!(matches!(outcome, ForwardOutcome::Delivered));
        let log = received.lock().expect("lock");
        assert_eq!(log.len(), 1);
        assert!(matches!(log[0], IpcCommand::Ping));
    }

    #[test]
    fn forwarding_reports_a_rejected_command_verbatim() {
        let pipe = forward_test_pipe("reject");
        let _server = IpcServer::start(pipe.clone(), |_| IpcResponse::err("queue is full"))
            .expect("start primary IPC server");

        let outcome = forward_to_running(
            &pipe,
            &IpcCommand::Ping,
            Instant::now() + Duration::from_secs(5),
        );
        match outcome {
            ForwardOutcome::Rejected(message) => assert_eq!(message, "queue is full"),
            _ => panic!("a rejected command must surface the server error"),
        }
    }

    #[test]
    fn forwarding_retries_while_the_primary_is_still_starting() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let pipe = forward_test_pipe("starting");
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        let _server = IpcServer::start(pipe.clone(), move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            IpcResponse::err("still starting: handler not installed")
        })
        .expect("start primary IPC server");

        // LG-R18-001: pin discovery to this fake pipe so a real published
        // name on the dev machine can never become the switch target.
        let discover_pipe = pipe.clone();
        let outcome = forward_to_running_with_discovery(
            &pipe,
            &IpcCommand::Ping,
            Instant::now() + Duration::from_millis(150),
            Duration::from_millis(400),
            |_| false,
            move || Some(discover_pipe.clone()),
        );
        match outcome {
            ForwardOutcome::Rejected(message) => {
                assert!(message.contains("still starting"), "{message}");
            }
            _ => panic!("a still-starting primary must end in Rejected at the deadline"),
        }
        assert!(
            hits.load(Ordering::SeqCst) >= 2,
            "the forwarder must retry while the primary is still starting"
        );
    }

    #[test]
    fn forwarding_treats_an_old_dead_claim_as_stale() {
        let pipe = forward_test_pipe("stale");
        let outcome = forward_to_running_with(
            &pipe,
            &IpcCommand::Ping,
            Instant::now() + Duration::from_secs(5),
            Duration::ZERO,
            |_| true,
        );
        assert!(matches!(outcome, ForwardOutcome::Stale));
    }

    #[test]
    fn forwarding_waits_for_a_young_claim_until_the_deadline() {
        let pipe = forward_test_pipe("young");
        let started = Instant::now();
        let outcome = forward_to_running_with(
            &pipe,
            &IpcCommand::Ping,
            started + Duration::from_millis(60),
            Duration::ZERO,
            |_| false,
        );
        match outcome {
            ForwardOutcome::Rejected(message) => {
                assert!(message.contains("still starting"), "{message}");
            }
            _ => panic!("a young claim must not be declared stale before the deadline"),
        }
        assert!(started.elapsed() >= Duration::from_millis(50));
    }

    // LG-R18-001: primary A refuses before dispatch ('shutting down') and
    // a successor B publishes its name mid-loop; the forwarder must move
    // to B and deliver exactly once there.
    #[test]
    fn forwarding_moves_to_a_successor_after_a_shutting_down_primary() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let pipe_a = forward_test_pipe("moved-a");
        let pipe_b = forward_test_pipe("moved-b");
        let successor_named = Arc::new(AtomicBool::new(false));
        let hits_a = Arc::new(AtomicUsize::new(0));
        let hits_b = Arc::new(AtomicUsize::new(0));

        let named = Arc::clone(&successor_named);
        let counter_a = Arc::clone(&hits_a);
        let _server_a = IpcServer::start(pipe_a.clone(), move |_| {
            counter_a.fetch_add(1, Ordering::SeqCst);
            named.store(true, Ordering::SeqCst);
            IpcResponse::err("LeanGet is shutting down")
        })
        .expect("start primary A IPC server");

        let counter_b = Arc::clone(&hits_b);
        let _server_b = IpcServer::start(pipe_b.clone(), move |_| {
            counter_b.fetch_add(1, Ordering::SeqCst);
            IpcResponse::ok()
        })
        .expect("start successor B IPC server");

        let discover_a = pipe_a.clone();
        let discover_b = pipe_b.clone();
        let outcome = forward_to_running_with_discovery(
            &pipe_a,
            &IpcCommand::Ping,
            Instant::now() + Duration::from_secs(5),
            Duration::from_millis(400),
            |_| false,
            move || {
                if successor_named.load(Ordering::SeqCst) {
                    Some(discover_b.clone())
                } else {
                    Some(discover_a.clone())
                }
            },
        );

        assert!(
            matches!(outcome, ForwardOutcome::Delivered),
            "a pre-dispatch refusal by A must move the forward to successor B"
        );
        assert_eq!(
            hits_a.load(Ordering::SeqCst),
            1,
            "A must see exactly one (refused) attempt"
        );
        assert_eq!(
            hits_b.load(Ordering::SeqCst),
            1,
            "B must receive the command exactly once"
        );
    }

    // LG-R18-002: the primary dispatches (fake handler is entered) but the
    // response never arrives within the budget — a post-write timeout.
    // The forwarder must fail terminally instead of resending, so the
    // command is still observed exactly once.
    #[test]
    fn forwarding_never_resends_after_a_post_dispatch_timeout() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let pipe = forward_test_pipe("postdispatch");
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        let _server = IpcServer::start(pipe.clone(), move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(800));
            IpcResponse::ok()
        })
        .expect("start primary IPC server");

        let started = Instant::now();
        let outcome = forward_to_running_with(
            &pipe,
            &IpcCommand::Ping,
            Instant::now() + Duration::from_millis(200),
            Duration::from_millis(400),
            |_| false,
        );
        match outcome {
            ForwardOutcome::Rejected(message) => {
                assert!(message.contains("timed out"), "{message}");
            }
            _ => panic!("a post-dispatch timeout must end in a terminal Rejected"),
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "a post-write timeout must never resend the command"
        );
        assert!(
            started.elapsed() < Duration::from_millis(800),
            "the forwarder must stop at the timeout, not retry until the handler answers"
        );
    }

    #[test]
    fn cli_parsing_keeps_existing_flags() {
        let cli = parse(&[
            "--smoke-exit-ms",
            "1200",
            "--tray",
            "https://example.com/a.zip",
        ]);
        assert_eq!(cli.smoke_exit_ms, Some(1200));
        assert!(cli.start_in_tray);
        assert_eq!(cli.initial_urls, ["https://example.com/a.zip"]);
        assert!(cli.ignored_args.is_empty());
        assert!(!cli.register_native_host);
    }

    #[test]
    fn cli_parsing_keeps_every_url_and_records_ignored_args() {
        let cli = parse(&[
            "https://example.com/a.zip",
            "--bogus",
            "HTTPS://example.com/b.zip",
            "ftp://example.com/c.zip",
            "--smoke-exit-ms",
            "soon",
            "http://example.com/d.zip",
        ]);
        assert_eq!(
            cli.initial_urls,
            [
                "https://example.com/a.zip",
                "HTTPS://example.com/b.zip",
                "http://example.com/d.zip"
            ]
        );
        assert_eq!(
            cli.ignored_args,
            ["--bogus", "ftp://example.com/c.zip", "--smoke-exit-ms soon"]
        );
        assert_eq!(cli.smoke_exit_ms, None);
    }

    // LG-R18-003: every smoke duration (including an immediate 0) suppresses
    // intake and persistence; only a non-smoke run may write.
    #[test]
    fn smoke_suppresses_intake_and_flush_only_for_smoke_runs() {
        assert!(smoke_suppresses_intake_and_flush(Some(0)));
        assert!(smoke_suppresses_intake_and_flush(Some(1200)));
        assert!(!smoke_suppresses_intake_and_flush(None));
    }
}
