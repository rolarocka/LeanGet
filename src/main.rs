#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    App, Application, Bounds, TitlebarOptions, WindowBounds, WindowKind, WindowOptions, prelude::*,
    px, size,
};
use tokio::sync::watch;

use leanget::config::{
    BrowserDownloadBehavior, Config, LastVisibleMode, PersistedState, config_path, state_path,
};
use leanget::core::engine::{DownloadEngine, build_engine_runtime};
use leanget::core::filename::resolve_filename;
use leanget::core::model::{AddDownloadRequest, DownloadId, DownloadStatus};
use leanget::io::ipc::{DEFAULT_PIPE_NAME, IpcCommand, IpcResponse, IpcServer, send_ipc_command};
use leanget::io::win32_tray::{TrayController, TrayEvent};
use leanget::ui::main_view::{MainView, bind_main_keys};
use leanget::ui::mini_view::{MINI_HEIGHT_PX, MINI_WIDTH_PX, MiniView};
use leanget::ui::text_input::bind_text_input_keys;
use leanget::ui::{AppMode, SharedAppContext, format_tray_tooltip};

struct CliArgs {
    smoke_exit_ms: Option<u64>,
    initial_url: Option<String>,
    start_in_tray: bool,
}

fn parse_cli_args() -> CliArgs {
    let mut smoke_exit_ms = None;
    let mut initial_url = None;
    let mut start_in_tray = false;
    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        if arg == "--smoke-exit-ms" {
            if let Some(raw) = args.next()
                && let Ok(ms) = raw.parse::<u64>()
            {
                smoke_exit_ms = Some(ms);
            }
        } else if arg == "--tray" {
            start_in_tray = true;
        } else if (arg.starts_with("http://") || arg.starts_with("https://"))
            && initial_url.is_none()
        {
            initial_url = Some(arg);
        }
    }

    CliArgs {
        smoke_exit_ms,
        initial_url,
        start_in_tray,
    }
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        #[cfg(debug_assertions)]
        eprintln!("[leanget] panic: {info}");
        default_hook(info);
    }));
}

fn main() {
    install_panic_hook();
    let cli = parse_cli_args();

    // Single-instance check: forward URL or ShowMain to an existing LeanGet instance.
    if cli.smoke_exit_ms.is_none() {
        let forward_cmd = match cli.initial_url {
            Some(ref url) => IpcCommand::AddDownload(AddDownloadRequest {
                url: url.clone(),
                ..Default::default()
            }),
            None => IpcCommand::ShowMain,
        };
        if send_ipc_command(DEFAULT_PIPE_NAME, &forward_cmd).is_ok() {
            return;
        }
    }

    let cfg_path = config_path();
    let st_path = state_path();
    let config = Config::load_from(&cfg_path);
    let persisted = PersistedState::load_from(&st_path);

    let Ok(runtime) = build_engine_runtime() else {
        #[cfg(debug_assertions)]
        eprintln!("[leanget] failed to create Tokio runtime");
        return;
    };

    let Ok(engine) = DownloadEngine::new(runtime.handle().clone(), &config, persisted, st_path)
    else {
        #[cfg(debug_assertions)]
        eprintln!("[leanget] failed to initialize DownloadEngine");
        return;
    };

    if let Some(url) = cli.initial_url {
        let _ = engine.add_download(AddDownloadRequest {
            url,
            ..Default::default()
        });
    }

    let initial_mode = if cli.smoke_exit_ms.is_none()
        && (cli.start_in_tray || config.start_minimized_to_tray)
    {
        AppMode::Tray
    } else {
        AppMode::Full
    };

    let (mode_tx, _) = watch::channel(initial_mode);
    let shared = Arc::new(SharedAppContext {
        engine: Arc::clone(&engine),
        config: Mutex::new(config),
        config_path: cfg_path,
        mode_tx,
        intake_notice: Mutex::new(None),
    });

    // Dedicated Win32 Tray thread (stays alive across Zero-VRAM Tray transitions).
    let shared_tray = Arc::clone(&shared);
    let tray = TrayController::start("LeanGet · Idle", move |event| match event {
        TrayEvent::LeftClick => {
            let mode = match shared_tray.config_snapshot().last_visible_mode {
                LastVisibleMode::Mini => AppMode::Mini,
                LastVisibleMode::Full => AppMode::Full,
            };
            shared_tray.request_mode(mode);
        }
        TrayEvent::OpenMain => shared_tray.request_mode(AppMode::Full),
        TrayEvent::OpenMini => shared_tray.request_mode(AppMode::Mini),
        TrayEvent::TogglePauseAll => {
            if shared_tray.engine.snapshot().all_paused {
                shared_tray.engine.resume_all();
            } else {
                shared_tray.engine.pause_all();
            }
        }
        TrayEvent::ToggleFocusMode => {
            const FOCUS_BPS: u64 = 2 * 1024 * 1024;
            let next = if shared_tray.engine.snapshot().speed_limit_bps == FOCUS_BPS {
                0
            } else {
                FOCUS_BPS
            };
            shared_tray.update_config(|c| c.global_speed_limit_bps = next);
            shared_tray.engine.set_speed_limit(next);
        }
        TrayEvent::Quit => shared_tray.request_mode(AppMode::Quit),
    })
    .ok()
    .map(Arc::new);

    // Named Pipe IPC server (handles Chrome extension native host + secondary instances).
    let _ipc_server = if cli.smoke_exit_ms.is_none() {
        let shared_ipc = Arc::clone(&shared);
        let tray_ipc = tray.clone();
        IpcServer::start(DEFAULT_PIPE_NAME, move |cmd| match cmd {
            IpcCommand::Ping => IpcResponse::ok(),
            IpcCommand::ShowMain => {
                shared_ipc.request_mode(AppMode::Full);
                IpcResponse::ok()
            }
            IpcCommand::ShowMini => {
                shared_ipc.request_mode(AppMode::Mini);
                IpcResponse::ok()
            }
            IpcCommand::AddDownload(req) => {
                let display_name = resolve_filename(None, &req.url, req.filename.as_deref());
                match shared_ipc.engine.add_download(req) {
                    Ok(_) => {
                        shared_ipc.notify_browser_intake(display_name.clone());
                        let behavior = shared_ipc.config_snapshot().on_browser_download;
                        match behavior {
                            BrowserDownloadBehavior::StayInTray => {
                                if shared_ipc.current_mode() == AppMode::Tray
                                    && let Some(ref t) = tray_ipc
                                {
                                    t.show_balloon("LeanGet · Download started", &display_name);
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
                        IpcResponse::ok()
                    }
                    Err(err) => IpcResponse::err(err.to_string()),
                }
            }
        })
        .ok()
    } else {
        None
    };

    // Background monitor for ~1 Hz tray tooltip updates, completion balloons, and pinned-thread SleepInhibitor.
    {
        let mut rx = engine.subscribe();
        let tray_monitor = tray.clone();
        let shared_monitor = Arc::clone(&shared);
        runtime.spawn(async move {
            let mut last_tip_update = std::time::Instant::now() - Duration::from_secs(2);
            let mut prev_inhibit = false;
            let mut prev_focus = false;
            let mut seen_completed: HashSet<DownloadId> = rx
                .borrow()
                .items
                .iter()
                .filter(|i| matches!(i.status, DownloadStatus::Completed))
                .map(|i| i.id)
                .collect();

            loop {
                let snap = rx.borrow().clone();
                let inhibit = snap.active_count > 0;
                let focus_mode = snap.speed_limit_bps == 2 * 1024 * 1024;
                if let Some(ref t) = tray_monitor {
                    if inhibit != prev_inhibit
                        || focus_mode != prev_focus
                        || snap.active_count == 0
                        || last_tip_update.elapsed() >= Duration::from_secs(1)
                    {
                        t.update_status(
                            &format_tray_tooltip(&snap),
                            snap.all_paused,
                            inhibit,
                            focus_mode,
                        );
                        prev_inhibit = inhibit;
                        prev_focus = focus_mode;
                        last_tip_update = std::time::Instant::now();
                    }
                    let notify_enabled = shared_monitor.config_snapshot().notify_on_complete;
                    for item in &snap.items {
                        if matches!(item.status, DownloadStatus::Completed)
                            && seen_completed.insert(item.id)
                            && notify_enabled
                        {
                            t.show_balloon("Download completed", &item.filename);
                        }
                    }
                }
                if rx.changed().await.is_err() {
                    break;
                }
            }
        });
    }

    // Main-thread UI mode loop: closing GPUI windows drops DirectXDevices -> 0 VRAM in Tray mode.
    loop {
        match shared.current_mode() {
            AppMode::Full => {
                let shared_ui = Arc::clone(&shared);
                let smoke_ms = cli.smoke_exit_ms;

                Application::new().run(move |cx: &mut App| {
                    bind_text_input_keys(cx);
                    bind_main_keys(cx);

                    let bounds = Bounds::centered(None, size(px(760.0), px(520.0)), cx);
                    let options = WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        titlebar: Some(TitlebarOptions {
                            title: Some("LeanGet".into()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    };

                    let shared_view = Arc::clone(&shared_ui);
                    if cx
                        .open_window(options, |window, cx| {
                            cx.new(|cx| MainView::new(shared_view, window, cx))
                        })
                        .is_err()
                    {
                        shared_ui.request_mode(AppMode::Quit);
                        cx.quit();
                        return;
                    }

                    cx.activate(true);

                    if let Some(ms) = smoke_ms {
                        let shared_smoke = Arc::clone(&shared_ui);
                        cx.spawn(async move |cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(ms))
                                .await;
                            shared_smoke.request_mode(AppMode::Quit);
                            let _ = cx.update(|cx| cx.quit());
                        })
                        .detach();
                    }
                });

                if smoke_ms.is_some() {
                    break;
                }
                // Fallback if GPUI exited without `on_window_should_close` changing mode.
                if shared.current_mode() == AppMode::Full {
                    shared.request_mode(AppMode::Tray);
                }
            }
            AppMode::Mini => {
                let shared_ui = Arc::clone(&shared);

                Application::new().run(move |cx: &mut App| {
                    let bounds = Bounds::centered(
                        None,
                        size(px(MINI_WIDTH_PX), px(MINI_HEIGHT_PX)),
                        cx,
                    );
                    let options = WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        titlebar: None,
                        kind: WindowKind::PopUp,
                        is_movable: true,
                        ..Default::default()
                    };

                    let shared_view = Arc::clone(&shared_ui);
                    if cx
                        .open_window(options, |window, cx| {
                            cx.new(|cx| MiniView::new(shared_view, window, cx))
                        })
                        .is_err()
                    {
                        shared_ui.request_mode(AppMode::Quit);
                        cx.quit();
                        return;
                    }

                    cx.activate(true);
                });

                if shared.current_mode() == AppMode::Mini {
                    shared.request_mode(AppMode::Tray);
                }
            }
            AppMode::Tray => {
                let mut mode_rx = shared.subscribe_mode();
                let next = runtime.block_on(async move {
                    let _ = mode_rx.wait_for(|&m| m != AppMode::Tray).await;
                    *mode_rx.borrow()
                });
                if next == AppMode::Quit {
                    break;
                }
            }
            AppMode::Quit => break,
        }
    }

    if shared.config_snapshot().auto_clear_completed_on_exit {
        engine.clear_completed();
    }
}
