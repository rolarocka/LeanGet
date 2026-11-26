use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle, Focusable, KeyBinding,
    SharedString, Window, actions, div, prelude::*, px,
};

use crate::config::CloseBehavior;
use crate::core::hash::{compute_sha256_hex, extract_sha256_from_text};
use crate::core::model::{
    AddDownloadRequest, DownloadId, DownloadItem, DownloadStatus, EngineSnapshot,
};
use crate::io::win32_shell;
use crate::io::win32_window::{
    TaskbarProgress, TaskbarProgressState, flash_taskbar_icon, is_window_minimized,
};
use crate::ui::settings_view::SettingsView;
use crate::ui::text_input::TextInput;
use crate::ui::theme::ThemeTokens;
use crate::ui::{
    AppMode, SharedAppContext, detect_direct_download_url, extract_http_urls, format_bytes,
    format_eta, format_speed, hwnd_from_window,
};

actions!(leanget_main, [MainPaste]);

const SPARKLINE_SAMPLES: usize = 24;
const FOCUS_MODE_BPS: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone)]
enum HashVerifyState {
    Computing,
    Verified,
    Mismatch,
    Computed(String),
    Error,
}

pub fn bind_main_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("ctrl-v", MainPaste, Some("LeanGetMain"))]);
}

pub struct MainView {
    shared: Arc<SharedAppContext>,
    focus_handle: FocusHandle,
    url_input: Entity<TextInput>,
    custom_speed_input: Entity<TextInput>,
    settings_view: Entity<SettingsView>,
    snapshot: EngineSnapshot,
    show_settings: bool,
    show_speed_menu: bool,
    status_error: Option<String>,
    taskbar: Option<TaskbarProgress>,
    last_dark: bool,
    seen_ids: HashSet<DownloadId>,
    hash_states: HashMap<DownloadId, HashVerifyState>,
    speed_history: VecDeque<u64>,
    dismissed_clipboard_url: Option<String>,
}

impl MainView {
    pub fn new(
        shared: Arc<SharedAppContext>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cfg = shared.config_snapshot();
        let theme = ThemeTokens::resolve(cfg.theme);
        let snapshot = shared.engine.snapshot();

        let weak_for_url = cx.entity().downgrade();
        let url_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "Paste or enter HTTP/HTTPS URL…", theme);
            let weak_submit = weak_for_url.clone();
            input.on_submit(move |_val, _window, app| {
                let _ = weak_submit.update(app, |main, cx| {
                    main.submit_url_bar(cx);
                });
            });
            input
        });

        let weak_for_speed = cx.entity().downgrade();
        let custom_speed_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "MB/s (0 = ∞)", theme);
            let weak_submit = weak_for_speed.clone();
            input.on_submit(move |val, _window, app| {
                if let Ok(mb_s) = val.trim().replace(',', ".").parse::<f64>()
                    && mb_s.is_finite()
                    && mb_s >= 0.0
                {
                    let bps = (mb_s * 1024.0 * 1024.0).round() as u64;
                    let _ = weak_submit.update(app, |main, cx| {
                        main.apply_speed_limit(bps, cx);
                    });
                }
            });
            input
        });

        let settings_view = cx.new(|cx| SettingsView::new(Arc::clone(&shared), theme, cx));
        // P2 #4: Re-render MainView whenever SettingsView calls `cx.notify()` (even while idle).
        cx.observe(&settings_view, |_, _, cx| cx.notify()).detach();

        let shared_close = Arc::clone(&shared);
        window.on_window_should_close(cx, move |_window, _cx| {
            if shared_close.current_mode() == AppMode::Full {
                let behavior = shared_close.config_snapshot().close_behavior;
                let next = match behavior {
                    CloseBehavior::MinimizeToTray => AppMode::Tray,
                    CloseBehavior::Quit => AppMode::Quit,
                };
                shared_close.request_mode(next);
            }
            true
        });

        // Subscribe to 20 Hz engine snapshots.
        let mut rx = shared.engine.subscribe();
        let weak_self = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            while rx.changed().await.is_ok() {
                let next_snap = rx.borrow().clone();
                let updated = weak_self.update(cx, |this, cx| {
                    this.push_speed_sample(next_snap.total_speed_bps);
                    this.snapshot = next_snap;
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Watch atomic AppMode transitions from Tray / IPC.
        let mut mode_rx = shared.subscribe_mode();
        cx.spawn_in(window, async move |_, window_cx| {
            loop {
                if *mode_rx.borrow() != AppMode::Full {
                    let _ = window_cx.update(|window, _| {
                        window.remove_window();
                    });
                    break;
                }
                if mode_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Watch for native titlebar Minimize (`_`) -> Zero-VRAM Tray.
        let shared_min = Arc::clone(&shared);
        cx.spawn_in(window, async move |_, window_cx| {
            loop {
                window_cx
                    .background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let minimized = window_cx
                    .update(|window, _| hwnd_from_window(window).is_some_and(is_window_minimized));
                match minimized {
                    Ok(true) => {
                        shared_min.request_mode(AppMode::Tray);
                        break;
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        })
        .detach();

        let taskbar = TaskbarProgress::new().ok();
        let seen_ids = snapshot.items.iter().map(|i| i.id).collect();

        Self {
            shared,
            focus_handle: cx.focus_handle(),
            url_input,
            custom_speed_input,
            settings_view,
            snapshot,
            show_settings: false,
            show_speed_menu: false,
            status_error: None,
            taskbar,
            last_dark: theme.is_dark,
            seen_ids,
            hash_states: HashMap::new(),
            speed_history: VecDeque::from(vec![0; SPARKLINE_SAMPLES]),
            dismissed_clipboard_url: None,
        }
    }

    fn push_speed_sample(&mut self, bps: u64) {
        if self.speed_history.len() >= SPARKLINE_SAMPLES {
            self.speed_history.pop_front();
        }
        self.speed_history.push_back(bps);
    }

    fn verify_sha256(&mut self, id: DownloadId, path: PathBuf, cx: &mut Context<Self>) {
        self.hash_states.insert(id, HashVerifyState::Computing);
        cx.notify();

        let clip_hash = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .and_then(|t| extract_sha256_from_text(&t));

        cx.spawn(async move |weak_self, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { compute_sha256_hex(&path) })
                .await;

            let _ = weak_self.update(cx, |this, cx| {
                let state = match result {
                    Ok(hex) => {
                        if let Some(expected) = clip_hash {
                            if hex == expected {
                                HashVerifyState::Verified
                            } else {
                                HashVerifyState::Mismatch
                            }
                        } else {
                            cx.write_to_clipboard(ClipboardItem::new_string(hex.clone()));
                            HashVerifyState::Computed(hex)
                        }
                    }
                    Err(_) => HashVerifyState::Error,
                };
                this.hash_states.insert(id, state);
                cx.notify();
            });
        })
        .detach();
    }

    fn sync_taskbar_progress(&mut self, window: &Window) {
        let Some(hwnd) = hwnd_from_window(window) else {
            return;
        };

        let mut added_new = false;
        for item in &self.snapshot.items {
            if self.seen_ids.insert(item.id) {
                added_new = true;
            }
        }
        if added_new {
            flash_taskbar_icon(hwnd);
        }

        let Some(ref taskbar) = self.taskbar else {
            return;
        };

        if self.snapshot.active_count > 0 {
            if let Some(frac) = self.snapshot.aggregate_progress {
                taskbar.set_state(hwnd, TaskbarProgressState::Normal);
                taskbar.set_value(hwnd, (frac * 1000.0).round() as u64, 1000);
            } else {
                taskbar.set_state(hwnd, TaskbarProgressState::Normal);
            }
        } else if self.snapshot.all_paused {
            taskbar.set_state(hwnd, TaskbarProgressState::Paused);
        } else if self.snapshot.has_error {
            taskbar.set_state(hwnd, TaskbarProgressState::Error);
        } else {
            taskbar.set_state(hwnd, TaskbarProgressState::NoProgress);
        }
    }

    fn add_urls_from_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let urls = extract_http_urls(text);
        if urls.is_empty() {
            if !text.trim().is_empty() {
                self.status_error = Some("Enter a valid http:// or https:// URL.".to_string());
                cx.notify();
            }
            return;
        }
        self.status_error = None;
        for url in urls {
            if let Err(err) = self.shared.engine.add_download(AddDownloadRequest {
                url,
                ..Default::default()
            }) {
                self.status_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    fn submit_url_bar(&mut self, cx: &mut Context<Self>) {
        let text = self.url_input.read(cx).text().to_string();
        if text.trim().is_empty() {
            return;
        }
        self.add_urls_from_text(&text, cx);
        if self.status_error.is_none() {
            self.url_input.update(cx, |input, cx| input.clear(cx));
        }
    }

    fn on_main_paste(&mut self, _: &MainPaste, _: &mut Window, cx: &mut Context<Self>) {
        if self.show_settings {
            return;
        }
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.add_urls_from_text(&text, cx);
        }
    }

    fn on_drop_paths(&mut self, paths: &ExternalPaths, _: &mut Window, cx: &mut Context<Self>) {
        for path in paths.paths() {
            if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("url"))
                && let Some(url) = parse_internet_shortcut(path)
            {
                self.add_urls_from_text(&url, cx);
            }
        }
    }

    fn apply_speed_limit(&mut self, bps: u64, cx: &mut Context<Self>) {
        self.shared.update_config(|c| c.global_speed_limit_bps = bps);
        self.shared.engine.set_speed_limit(bps);
        self.show_speed_menu = false;
        cx.notify();
    }

    fn render_download_row(
        shared: &Arc<SharedAppContext>,
        item: &DownloadItem,
        hash_state: Option<&HashVerifyState>,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let id = item.id;
        let progress = item.progress_fraction().unwrap_or(0.0);
        let pct_width = (progress * 100.0).clamp(0.0, 100.0);

        let (status_text, accent_color) = match &item.status {
            DownloadStatus::Queued => ("Queued".to_string(), theme.text_muted),
            DownloadStatus::Probing => ("Connecting…".to_string(), theme.accent),
            DownloadStatus::Downloading => (
                format!(
                    "{} · {} of {} · ETA {}",
                    format_speed(item.speed_bps),
                    format_bytes(item.downloaded_bytes),
                    item.total_bytes
                        .map(format_bytes)
                        .unwrap_or_else(|| "?".to_string()),
                    format_eta(item.eta_secs)
                ),
                theme.accent,
            ),
            DownloadStatus::Paused => (
                format!(
                    "Paused · {} of {}",
                    format_bytes(item.downloaded_bytes),
                    item.total_bytes
                        .map(format_bytes)
                        .unwrap_or_else(|| "?".to_string())
                ),
                theme.warning,
            ),
            DownloadStatus::Completed => (
                format!(
                    "Completed · {}",
                    format_bytes(item.total_bytes.unwrap_or(item.downloaded_bytes))
                ),
                theme.success,
            ),
            DownloadStatus::Failed { error } => (format!("Failed · {error}"), theme.danger),
        };

        let is_completed = item.status.is_terminal();
        let is_running = item.status.is_active();
        let is_queued = matches!(item.status, DownloadStatus::Queued);
        let target_path = item.target_path.clone();

        let (sha_label, sha_color) = match hash_state {
            Some(HashVerifyState::Computing) => ("Hashing…".to_string(), theme.text_muted),
            Some(HashVerifyState::Verified) => ("✓ Verified".to_string(), theme.success),
            Some(HashVerifyState::Mismatch) => ("✗ Mismatch".to_string(), theme.danger),
            Some(HashVerifyState::Computed(h)) => {
                let short: String = h.chars().take(8).collect();
                (format!("SHA: {short}…"), theme.accent)
            }
            Some(HashVerifyState::Error) => ("Hash Err".to_string(), theme.danger),
            None => ("SHA256".to_string(), theme.text_primary),
        };

        let progress_bar = if !is_completed && item.segment_progress.len() > 1 {
            div()
                .flex()
                .w_full()
                .h(px(4.0))
                .gap(px(2.0))
                .children(item.segment_progress.iter().map(|frac| {
                    let seg_pct = (frac * 100.0).clamp(0.0, 100.0);
                    div()
                        .flex_1()
                        .h_full()
                        .rounded_sm()
                        .bg(theme.progress_track)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(gpui::relative(seg_pct / 100.0))
                                .bg(accent_color),
                        )
                }))
                .into_any_element()
        } else {
            div()
                .w_full()
                .h(px(4.0))
                .rounded_sm()
                .bg(theme.progress_track)
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(gpui::relative(pct_width / 100.0))
                        .bg(accent_color),
                )
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .p_3()
            .rounded_lg()
            .bg(theme.surface)
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.text_primary)
                            .truncate()
                            .child(item.filename.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .when(is_completed, |el| {
                                let reveal_path = target_path.clone();
                                let hash_path = target_path.clone();
                                el.child(
                                    row_button(
                                        theme,
                                        SharedString::from(format!("sha-{}", id.0)),
                                        SharedString::from(sha_label),
                                    )
                                    .text_color(sha_color)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.verify_sha256(id, hash_path.clone(), cx);
                                    })),
                                )
                                .child(
                                    row_button(
                                        theme,
                                        SharedString::from(format!("rev-{}", id.0)),
                                        "Reveal",
                                    )
                                    .on_click(move |_, _, _| {
                                        let _ = win32_shell::reveal_in_explorer(&reveal_path);
                                    }),
                                )
                            })
                            .when(!is_completed, |el| {
                                let shared_start = Arc::clone(shared);
                                let shared_pause = Arc::clone(shared);
                                el.when(is_queued, |el| {
                                    let shared_now = Arc::clone(&shared_start);
                                    el.child(
                                        row_button(
                                            theme,
                                            SharedString::from(format!("now-{}", id.0)),
                                            "Start now",
                                        )
                                        .text_color(theme.accent)
                                        .on_click(move |_, _, _| {
                                            shared_now.engine.start_now(id);
                                        }),
                                    )
                                })
                                .child({
                                    let label = if is_running || is_queued {
                                        "Pause"
                                    } else {
                                        "Resume"
                                    };
                                    row_button(
                                        theme,
                                        SharedString::from(format!("tog-{}", id.0)),
                                        label,
                                    )
                                    .on_click(move |_, _, _| {
                                        if is_running || is_queued {
                                            shared_pause.engine.pause(id);
                                        } else {
                                            shared_pause.engine.start_now(id);
                                        }
                                    })
                                })
                            })
                            .child({
                                let shared_del = Arc::clone(shared);
                                row_button(theme, SharedString::from(format!("del-{}", id.0)), "×")
                                    .on_click(move |event: &gpui::ClickEvent, _, _| {
                                        let delete_disk = is_completed && event.modifiers().shift;
                                        shared_del.engine.cancel_remove(id, delete_disk);
                                    })
                            }),
                    ),
            )
            .child(progress_bar)
            .child(
                div()
                    .text_xs()
                    .text_color(if matches!(item.status, DownloadStatus::Failed { .. }) {
                        theme.danger
                    } else {
                        theme.text_muted
                    })
                    .truncate()
                    .child(status_text),
            )
    }
}

impl Focusable for MainView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_taskbar_progress(window);

        let cfg = self.shared.config_snapshot();
        let theme = ThemeTokens::resolve(cfg.theme);
        if self.last_dark != theme.is_dark {
            self.last_dark = theme.is_dark;
            self.url_input.update(cx, |i, cx| i.set_theme(theme, cx));
            self.custom_speed_input
                .update(cx, |i, cx| i.set_theme(theme, cx));
        }

        if self.show_settings {
            let weak_main = cx.entity().downgrade();
            return self
                .settings_view
                .update(cx, |settings, cx| {
                    settings.render_panel(
                        theme,
                        move |_, app| {
                            let _ = weak_main.update(app, |main, cx| {
                                main.show_settings = false;
                                cx.notify();
                            });
                        },
                        window,
                        cx,
                    )
                    .into_any_element()
                })
                .into_any_element();
        }

        let items = self.snapshot.items.clone();
        let rows: Vec<_> = items
            .iter()
            .map(|item| {
                let hash_state = self.hash_states.get(&item.id).cloned();
                Self::render_download_row(&self.shared, item, hash_state.as_ref(), theme, cx)
            })
            .collect();

        let clipboard_suggestion = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .and_then(|t| detect_direct_download_url(&t))
            .filter(|(url, _)| {
                self.dismissed_clipboard_url.as_deref() != Some(url.as_str())
                    && !self.snapshot.items.iter().any(|i| i.url == *url)
            });

        let max_speed = self
            .speed_history
            .iter()
            .copied()
            .max()
            .unwrap_or(1)
            .max(1024);
        let sparkline_bars: Vec<_> = self
            .speed_history
            .iter()
            .map(|&bps| {
                let h_px = if bps == 0 {
                    2.0
                } else {
                    ((bps as f32 / max_speed as f32) * 14.0).clamp(2.0, 14.0)
                };
                div()
                    .w(px(2.0))
                    .h(px(h_px))
                    .rounded_sm()
                    .bg(if bps > 0 {
                        theme.accent
                    } else {
                        theme.border
                    })
            })
            .collect();

        let focus_active = self.snapshot.speed_limit_bps == FOCUS_MODE_BPS;
        let has_completed = self.snapshot.items.iter().any(|i| i.status.is_terminal());
        let speed_label = if self.snapshot.speed_limit_bps == 0 {
            "Limit: ∞".to_string()
        } else {
            format!("Limit: {}", format_speed(self.snapshot.speed_limit_bps))
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.bg)
            .text_color(theme.text_primary)
            .key_context("LeanGetMain")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_main_paste))
            .on_drop::<ExternalPaths>(cx.listener(Self::on_drop_paths))
            .child(
                // Top intake bar
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .p_3()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.surface_alt)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(self.url_input.clone()))
                            .child(
                                div()
                                    .id("add-url-btn")
                                    .px_3()
                                    .h(px(32.0))
                                    .flex()
                                    .items_center()
                                    .rounded_md()
                                    .bg(theme.accent)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(gpui::rgb(0x000000))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.accent_hover))
                                    .on_click(cx.listener(|this, _, _, cx| this.submit_url_bar(cx)))
                                    .child("Download"),
                            )
                            .when(has_completed, |el| {
                                el.child(
                                    row_button(theme, "clear-completed", "Clear completed").on_click(
                                        cx.listener(|this, _, _, _| {
                                            this.shared.engine.clear_completed();
                                        }),
                                    ),
                                )
                            }),
                    )
                    .when_some(self.status_error.as_ref(), |el, err| {
                        el.child(div().text_xs().text_color(theme.danger).child(err.clone()))
                    })
                    .when_some(self.shared.active_browser_intake(), |el, name| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2p5()
                                .py_1()
                                .rounded_md()
                                .bg(theme.surface)
                                .border_1()
                                .border_color(theme.accent)
                                .text_xs()
                                .text_color(theme.accent)
                                .child(format!("↓ Caught from browser · {name}")),
                        )
                    })
                    .when_some(clipboard_suggestion, |el, (clip_url, clip_name)| {
                        let url_add = clip_url.clone();
                        let url_dismiss = clip_url;
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .px_2p5()
                                .py_1()
                                .rounded_md()
                                .bg(theme.surface)
                                .border_1()
                                .border_color(theme.border)
                                .text_xs()
                                .child(
                                    div()
                                        .id("clip-sniffer-add")
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(theme.accent)
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.add_urls_from_text(&url_add, cx);
                                            this.dismissed_clipboard_url = Some(url_add.clone());
                                        }))
                                        .child(format!("↓ Download {clip_name}")),
                                )
                                .child(
                                    div()
                                        .id("clip-sniffer-dismiss")
                                        .px_1()
                                        .text_color(theme.text_muted)
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.dismissed_clipboard_url =
                                                Some(url_dismiss.clone());
                                            cx.notify();
                                        }))
                                        .child("×"),
                                ),
                        )
                    }),
            )
            .child(
                // Scrollable download list
                div()
                    .id("download-list")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .gap_2()
                    .when(self.snapshot.items.is_empty(), |el| {
                        el.justify_center().items_center().child(
                            div()
                                .text_sm()
                                .text_color(theme.text_muted)
                                .child("Paste a URL (Ctrl+V), drop a link, or start a download in Chrome."),
                        )
                    })
                    .children(rows),
            )
            .when(self.show_speed_menu, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .bg(theme.surface_alt)
                        .border_t_1()
                        .border_color(theme.border)
                        .children([
                            ("Unlimited", 0u64),
                            ("2 MB/s", 2 * 1024 * 1024),
                            ("5 MB/s", 5 * 1024 * 1024),
                            ("10 MB/s", 10 * 1024 * 1024),
                        ]
                        .into_iter()
                        .map(|(label, bps)| {
                            row_button(theme, SharedString::from(format!("pill-{bps}")), label)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.apply_speed_limit(bps, cx);
                                }))
                        }))
                        .child(div().w(px(120.0)).child(self.custom_speed_input.clone())),
                )
            })
            .child(
                // Bottom status bar
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.surface_alt)
                    .text_xs()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .text_color(theme.text_muted)
                            .child(format!("{} active", self.snapshot.active_count))
                            .child(format_speed(self.snapshot.total_speed_bps))
                            .child(
                                div()
                                    .flex()
                                    .items_end()
                                    .h(px(14.0))
                                    .gap(px(1.0))
                                    .children(sparkline_bars),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                row_button(theme, "focus-mode-btn", "Focus 2M")
                                    .when(focus_active, |el| {
                                        el.bg(theme.accent)
                                            .border_color(theme.accent)
                                            .text_color(gpui::rgb(0x000000))
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let next = if focus_active { 0 } else { FOCUS_MODE_BPS };
                                        this.apply_speed_limit(next, cx);
                                    })),
                            )
                            .child(
                                row_button(theme, "speed-pill", SharedString::from(speed_label))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_speed_menu = !this.show_speed_menu;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                row_button(theme, "mini-btn", "Mini View").on_click(cx.listener(
                                    |this, _, _, _| {
                                        this.shared.request_mode(AppMode::Mini);
                                    },
                                )),
                            )
                            .child(
                                row_button(theme, "settings-btn", "Settings").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.show_settings = true;
                                        cx.notify();
                                    },
                                )),
                            ),
                    ),
            )
            .into_any_element()
    }
}

fn row_button(
    theme: ThemeTokens,
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_md()
        .bg(theme.surface_alt)
        .border_1()
        .border_color(theme.border)
        .text_xs()
        .text_color(theme.text_primary)
        .cursor_pointer()
        .hover(|s| s.bg(theme.surface_hover))
        .child(label.into())
}

fn parse_internet_shortcut(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    for line in raw.lines() {
        if let Some(val) = line.strip_prefix("URL=") {
            let trimmed = val.trim();
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}
