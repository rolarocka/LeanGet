use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, Entity, SharedString, Window, actions, div, prelude::*, px};

actions!(leanget_settings, [SettingsBack]);

/// Shared Back callback for the panel's button and the Escape action.
type BackHandler = std::rc::Rc<dyn Fn(&mut Window, &mut gpui::App)>;

use crate::config::{
    AccentColor, BrowserDownloadBehavior, CloseBehavior, ContrastMode, MiniBackdrop, SiteRule,
    ThemeMode, format_hex_rgb, is_portable_mode, parse_hex_rgb,
};
use crate::core::update::UpdateInfo;
use crate::io::native_host_reg::RegistrationStatus;
use crate::io::{native_host_reg, win32_shell};
use crate::ui::text_input::TextInput;
use crate::ui::theme::ThemeTokens;
use crate::ui::{SharedAppContext, TtlCache, hwnd_from_window};

/// Registration status touches the registry and filesystem; refresh it at most this often.
const REGISTRATION_STATUS_TTL: Duration = Duration::from_secs(2);

pub struct SettingsView {
    shared: Arc<SharedAppContext>,
    focus_handle: gpui::FocusHandle,
    back_handle: gpui::FocusHandle,
    ext_id_input: Entity<TextInput>,
    custom_accent_input: Entity<TextInput>,
    custom_bg_input: Entity<TextInput>,
    proxy_input: Entity<TextInput>,
    rule_domain_input: Entity<TextInput>,
    rule_subfolder_input: Entity<TextInput>,
    rule_conns_input: Entity<TextInput>,
    schedule_start_input: Entity<TextInput>,
    schedule_end_input: Entity<TextInput>,
    appearance_hex_error: Option<String>,
    proxy_error: Option<String>,
    rule_error: Option<String>,
    schedule_error: Option<String>,
    bridge_feedback: Option<(bool, String)>,
    update_checking: bool,
    update_result: Option<Result<UpdateInfo, String>>,
    registration_cache: TtlCache<RegistrationStatus>,
    autostart_error: Option<String>,
}

/// Applies the Windows login-autostart entry and reports failure as user-facing text.
/// Callers must persist the matching config flag only on `Ok`, so config and registry stay in sync.
fn try_set_autostart<E: Display>(
    exe: std::io::Result<PathBuf>,
    enabled: bool,
    start_minimized: bool,
    set: impl FnOnce(bool, &Path, bool) -> Result<(), E>,
) -> Result<(), String> {
    let exe = exe.map_err(|e| format!("Cannot locate the LeanGet executable: {e}"))?;
    set(enabled, &exe, start_minimized)
        .map_err(|e| format!("Could not update the Windows startup entry: {e}"))
}

impl SettingsView {
    pub fn new(
        shared: Arc<SharedAppContext>,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Self {
        let cfg = shared.config_snapshot();
        let initial_ext_id = cfg.extension_id.clone();
        let ext_id_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "32-char Chromium Extension ID (a-p)", theme);
            if !initial_ext_id.is_empty() {
                input.set_text(initial_ext_id, cx);
            }
            input
        });

        let weak_accent = cx.entity().downgrade();
        let initial_accent_hex = cfg.custom_accent_hex.clone().unwrap_or_default();
        let custom_accent_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "#RRGGBB", theme);
            if !initial_accent_hex.is_empty() {
                input.set_text(initial_accent_hex, cx);
            }
            input.on_submit(move |_, _, app| {
                let _ = weak_accent.update(app, |view, cx| view.apply_custom_hex_inputs(cx));
            });
            input
        });

        let weak_bg = cx.entity().downgrade();
        let initial_bg_hex = cfg.custom_bg_hex.clone().unwrap_or_default();
        let custom_bg_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "#RRGGBB", theme);
            if !initial_bg_hex.is_empty() {
                input.set_text(initial_bg_hex, cx);
            }
            input.on_submit(move |_, _, app| {
                let _ = weak_bg.update(app, |view, cx| view.apply_custom_hex_inputs(cx));
            });
            input
        });

        let weak_proxy = cx.entity().downgrade();
        let initial_proxy = cfg.proxy_url.clone().unwrap_or_default();
        let proxy_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "Proxy URL (optional)", theme);
            if !initial_proxy.is_empty() {
                input.set_text(initial_proxy, cx);
            }
            input.on_submit(move |_, _, app| {
                let _ = weak_proxy.update(app, |view, cx| view.apply_proxy_input(cx));
            });
            input
        });

        let rule_domain_input = cx.new(|cx| TextInput::new(cx, "Domain", theme));
        let rule_subfolder_input =
            cx.new(|cx| TextInput::new(cx, "Subfolder (optional)", theme));
        let rule_conns_input = cx.new(|cx| TextInput::new(cx, "Max 1-8", theme));

        let start_h = cfg.schedule.start_hour.to_string();
        let end_h = cfg.schedule.end_hour.to_string();
        let weak_sched_a = cx.entity().downgrade();
        let schedule_start_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "Start (0-23)", theme);
            input.set_text(start_h, cx);
            input.on_submit(move |_, _, app| {
                let _ = weak_sched_a.update(app, |view, cx| view.apply_schedule_hours(cx));
            });
            input
        });
        let weak_sched_b = cx.entity().downgrade();
        let schedule_end_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "End (0-23)", theme);
            input.set_text(end_h, cx);
            input.on_submit(move |_, _, app| {
                let _ = weak_sched_b.update(app, |view, cx| view.apply_schedule_hours(cx));
            });
            input
        });

        Self {
            shared,
            focus_handle: cx.focus_handle(),
            back_handle: cx.focus_handle().tab_stop(true),
            ext_id_input,
            custom_accent_input,
            custom_bg_input,
            proxy_input,
            rule_domain_input,
            rule_subfolder_input,
            rule_conns_input,
            schedule_start_input,
            schedule_end_input,
            appearance_hex_error: None,
            proxy_error: None,
            rule_error: None,
            schedule_error: None,
            bridge_feedback: None,
            update_checking: false,
            update_result: None,
            registration_cache: TtlCache::new(REGISTRATION_STATUS_TTL),
            autostart_error: None,
        }
    }

    /// Focus target for the panel root, used to open Settings from the main view.
    pub fn panel_focus(&self) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }

    pub fn sync_theme(&mut self, theme: ThemeTokens, cx: &mut Context<Self>) {        self.ext_id_input.update(cx, |input, cx| input.set_theme(theme, cx));
        self.custom_accent_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.custom_bg_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.proxy_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.rule_domain_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.rule_subfolder_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.rule_conns_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.schedule_start_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.schedule_end_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
    }

    fn apply_schedule_hours(&mut self, cx: &mut Context<Self>) {
        let Ok(start_h) = self.schedule_start_input.read(cx).text().trim().parse::<u8>() else {
            self.schedule_error = Some("Enter start/end hours as 0..23".to_string());
            cx.notify();
            return;
        };
        let Ok(end_h) = self.schedule_end_input.read(cx).text().trim().parse::<u8>() else {
            self.schedule_error = Some("Enter start/end hours as 0..23".to_string());
            cx.notify();
            return;
        };
        if start_h > 23 || end_h > 23 {
            self.schedule_error = Some("Hours must be between 0 and 23".to_string());
            cx.notify();
            return;
        }
        self.schedule_error = None;
        self.shared.update_config(|c| {
            c.schedule.start_hour = start_h;
            c.schedule.end_hour = end_h;
        });
        let sched = self.shared.config_snapshot().schedule;
        self.shared.engine.set_schedule(sched);
        cx.notify();
    }

    fn add_site_rule(&mut self, cx: &mut Context<Self>) {
        let domain = self
            .rule_domain_input
            .read(cx)
            .text()
            .trim()
            .trim_start_matches("www.")
            .to_ascii_lowercase();
        if domain.is_empty() || !domain.contains('.') {
            self.rule_error = Some("Enter a valid domain (e.g. github.com)".to_string());
            cx.notify();
            return;
        }
        let subfolder_raw = self.rule_subfolder_input.read(cx).text().trim().to_string();
        let subfolder = (!subfolder_raw.is_empty()).then_some(subfolder_raw);
        let conns_raw = self.rule_conns_input.read(cx).text().trim().to_string();
        let max_connections = if conns_raw.is_empty() {
            None
        } else {
            match conns_raw.parse::<u8>() {
                Ok(n) if (1..=8).contains(&n) => Some(n),
                _ => {
                    self.rule_error = Some("Max connections must be 1..8".to_string());
                    cx.notify();
                    return;
                }
            }
        };

        self.rule_error = None;
        self.shared.update_config(|c| {
            c.site_rules.retain(|r| !r.domain.eq_ignore_ascii_case(&domain));
            c.site_rules.push(SiteRule {
                domain,
                subfolder,
                max_connections,
                show_mini: false,
            });
        });
        let rules = self.shared.config_snapshot().site_rules;
        self.shared.engine.set_site_rules(rules);
        self.rule_domain_input.update(cx, |i, cx| i.clear(cx));
        self.rule_subfolder_input.update(cx, |i, cx| i.clear(cx));
        self.rule_conns_input.update(cx, |i, cx| i.clear(cx));
        cx.notify();
    }

    fn check_updates(&mut self, cx: &mut Context<Self>) {
        if self.update_checking {
            return;
        }
        self.update_checking = true;
        self.update_result = None;
        cx.notify();

        let engine = Arc::clone(&self.shared.engine);
        cx.spawn(async move |weak_self, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let rt = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
                    rt.block_on(engine.check_for_updates())
                })
                .await;
            let _ = weak_self.update(cx, |this, cx| {
                this.update_checking = false;
                this.update_result = Some(res);
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_proxy_input(&mut self, cx: &mut Context<Self>) {
        let raw = self.proxy_input.read(cx).text().trim().to_string();
        let next = if raw.is_empty() { None } else { Some(raw) };
        match self.shared.engine.set_proxy(next.as_deref()) {
            Ok(()) => {
                self.proxy_error = None;
                self.shared.update_config(|c| c.proxy_url = next);
            }
            Err(err) => {
                self.proxy_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Re-resolves the tokens from the saved config so the inputs follow an appearance change in
    /// the same frame; the main view re-renders through its observer.
    fn apply_appearance(&mut self, cx: &mut Context<Self>) {
        let cfg = self.shared.config_snapshot();
        self.sync_theme(ThemeTokens::from_config(&cfg), cx);
        cx.notify();
    }

    fn apply_custom_hex_inputs(&mut self, cx: &mut Context<Self>) {
        let raw_accent = self.custom_accent_input.read(cx).text().trim().to_string();
        let raw_bg = self.custom_bg_input.read(cx).text().trim().to_string();

        let next_accent = if raw_accent.is_empty() {
            None
        } else if let Some(hex) = parse_hex_rgb(&raw_accent) {
            Some(format_hex_rgb(hex))
        } else {
            self.appearance_hex_error =
                Some("Invalid accent hex — use #RRGGBB (e.g. #00E5FF)".to_string());
            cx.notify();
            return;
        };

        let next_bg = if raw_bg.is_empty() {
            None
        } else if let Some(hex) = parse_hex_rgb(&raw_bg) {
            Some(format_hex_rgb(hex))
        } else {
            self.appearance_hex_error =
                Some("Invalid background hex — use #RRGGBB (e.g. #0F172A)".to_string());
            cx.notify();
            return;
        };

        self.appearance_hex_error = None;
        if let Some(ref formatted) = next_accent {
            self.custom_accent_input
                .update(cx, |input, cx| input.set_text(formatted.clone(), cx));
        }
        if let Some(ref formatted) = next_bg {
            self.custom_bg_input
                .update(cx, |input, cx| input.set_text(formatted.clone(), cx));
        }
        self.shared.update_config(|c| {
            c.custom_accent_hex = next_accent;
            c.custom_bg_hex = next_bg;
        });
        self.apply_appearance(cx);
    }

    fn host_exe_path() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("leanget-host.exe")))
            .unwrap_or_else(|| PathBuf::from("leanget-host.exe"))
    }

    fn extension_folder_path() -> PathBuf {
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let next_to_exe = dir.join("extension");
            if next_to_exe.exists() {
                return next_to_exe;
            }
        }
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("extension")
    }

    fn pick_download_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hwnd = hwnd_from_window(window);
        if let Ok(Some(folder)) = win32_shell::pick_folder(hwnd) {
            self.shared.update_config(|cfg| {
                cfg.download_dir = folder.clone();
            });
            let cfg = self.shared.config_snapshot();
            self.shared.engine.update_settings(
                cfg.max_concurrent_downloads,
                cfg.segments_per_download,
                cfg.download_dir,
            );
            cx.notify();
        }
    }

    fn register_bridge(&mut self, cx: &mut Context<Self>) {
        let ext_id = self.ext_id_input.read(cx).text().trim().to_string();
        let host_exe = Self::host_exe_path();
        match native_host_reg::register_native_host(&ext_id, &host_exe) {
            Ok(manifest_path) => {
                self.shared.update_config(|cfg| cfg.extension_id = ext_id);
                self.bridge_feedback = Some((
                    true,
                    format!("Registered for Chrome/Brave/Edge ({})", manifest_path.display()),
                ));
            }
            Err(err) => {
                self.bridge_feedback = Some((false, err.to_string()));
            }
        }
        // The registry/manifest just changed: show the new status immediately.
        self.registration_cache.invalidate();
        cx.notify();
    }

    fn toggle_autostart(&mut self, cx: &mut Context<Self>) {
        let cfg = self.shared.config_snapshot();
        let next = !cfg.start_with_windows;
        match try_set_autostart(
            std::env::current_exe(),
            next,
            cfg.start_minimized_to_tray,
            native_host_reg::set_autostart,
        ) {
            Ok(()) => {
                self.autostart_error = None;
                self.shared.update_config(|c| c.start_with_windows = next);
            }
            // Registry write failed: leave the config untouched so the toggle keeps showing the truth.
            Err(err) => self.autostart_error = Some(err),
        }
        cx.notify();
    }

    fn toggle_start_minimized(&mut self, cx: &mut Context<Self>) {
        let cfg = self.shared.config_snapshot();
        let next = !cfg.start_minimized_to_tray;
        let applied = if cfg.start_with_windows {
            try_set_autostart(
                std::env::current_exe(),
                true,
                next,
                native_host_reg::set_autostart,
            )
        } else {
            Ok(())
        };
        match applied {
            Ok(()) => {
                self.autostart_error = None;
                self.shared
                    .update_config(|c| c.start_minimized_to_tray = next);
            }
            Err(err) => self.autostart_error = Some(err),
        }
        cx.notify();
    }

    pub fn render_panel(
        &mut self,
        theme: ThemeTokens,
        on_back: impl Fn(&mut Window, &mut gpui::App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let cfg = self.shared.config_snapshot();
        // Keep the extension-ID input in step with the resolved theme (e.g. a System dark/light
        // flip); `set_theme` is a no-op when nothing changed, so this cannot cause a redraw loop.
        self.sync_theme(theme, cx);
        let host_exe = Self::host_exe_path();
        let reg_status = self
            .registration_cache
            .get_or_refresh(Instant::now(), || native_host_reg::registration_status(&host_exe));
        let save_error = SharedAppContext::last_config_error();
        let on_back: BackHandler = std::rc::Rc::new(on_back);

        let speed_presets: [(&str, u64); 4] = [
            ("Unlimited", 0),
            ("2 MB/s", 2 * 1024 * 1024),
            ("5 MB/s", 5 * 1024 * 1024),
            ("10 MB/s", 10 * 1024 * 1024),
        ];

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.bg)
            .text_color(theme.text_primary)
            .key_context("LeanGetSettings")
            .track_focus(&self.focus_handle)
            .tab_stop(false)
            .on_action(cx.listener(
                |_, _: &crate::ui::main_view::FocusNext, window, _| window.focus_next(),
            ))
            .on_action(cx.listener(
                |_, _: &crate::ui::main_view::FocusPrev, window, _| window.focus_prev(),
            ))
            .on_action({
                let on_back = std::rc::Rc::clone(&on_back);
                move |_: &SettingsBack, window: &mut Window, cx: &mut gpui::App| {
                    on_back(window, cx);
                }
            })
            .p_4()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pb_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child("Settings"),
                            )
                            .when(is_portable_mode(), |el| {
                                el.child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(theme.surface)
                                        .border_1()
                                        .border_color(theme.accent)
                                        .text_size(px(13.0))
                                        .text_color(theme.accent_text)
                                        .child("Portable Mode"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("settings-back")
                            .px_3()
                            .py_1()
                            .rounded_sm()
                            .bg(theme.surface_alt)
                            .border_1()
                            .border_color(theme.control_border)
                            .text_size(px(13.0))
                            .cursor_pointer()
                            .track_focus(&self.back_handle)
                            .tab_stop(true)
                            .when(self.back_handle.is_focused(window), |el| {
                                el.border_color(theme.text_primary)
                            })
                            .hover(|s| s.bg(theme.surface_hover))
                            .active(|s| s.bg(theme.surface_hover).border_color(theme.accent))
                            .on_click({
                                let on_back = std::rc::Rc::clone(&on_back);
                                cx.listener(move |_, _, window, cx| on_back(window, cx))
                            })
                            .child("Back"),
                    ),
            )
            .child(
                div()
                    .id("settings-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap_3()
                    .when_some(save_error, |el, err| {
                        el.child(
                            div()
                                .text_size(px(13.0))
                                .text_color(theme.danger)
                                .child(format!("Could not save settings: {err}")),
                        )
                    })
                    .child(
                        section_card(theme, "Download Folder").child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(13.0))
                                        .text_color(theme.text_muted)
                                        .truncate()
                                        .child(cfg.download_dir.to_string_lossy().into_owned()),
                                )
                                .child(
                                    action_chip(theme, "pick-folder", "Browse", false)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.pick_download_folder(window, cx);
                                        })),
                                ),
                        ),
                    )
                    .child(
                        section_card(theme, "Default Speed Limit").child(
                            div().flex().flex_wrap().gap_2().children(
                                speed_presets.into_iter().map(|(label, bps)| {
                                    let active = cfg.global_speed_limit_bps == bps;
                                    action_chip(
                                        theme,
                                        SharedString::from(format!("spd-{bps}")),
                                        label,
                                        active,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.shared.set_manual_speed_limit(bps);
                                        cx.notify();
                                    }))
                                }),
                            ),
                        ),
                    )
                    .child(
                        section_card(theme, "Concurrency & Segments").child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(stepper_row(
                                    theme,
                                    "Max concurrent downloads (1–6)",
                                    cfg.max_concurrent_downloads.to_string(),
                                    "conc-dec",
                                    "conc-inc",
                                    cx.listener(|this, _, _, cx| {
                                        this.shared.update_config(|c| {
                                            c.max_concurrent_downloads =
                                                c.max_concurrent_downloads.saturating_sub(1).max(1);
                                        });
                                        let c = this.shared.config_snapshot();
                                        this.shared.engine.update_settings(
                                            c.max_concurrent_downloads,
                                            c.segments_per_download,
                                            c.download_dir,
                                        );
                                        cx.notify();
                                    }),
                                    cx.listener(|this, _, _, cx| {
                                        this.shared.update_config(|c| {
                                            c.max_concurrent_downloads =
                                                (c.max_concurrent_downloads + 1).min(6);
                                        });
                                        let c = this.shared.config_snapshot();
                                        this.shared.engine.update_settings(
                                            c.max_concurrent_downloads,
                                            c.segments_per_download,
                                            c.download_dir,
                                        );
                                        cx.notify();
                                    }),
                                ))
                                .child(stepper_row(
                                    theme,
                                    "Segments per file (1–8)",
                                    cfg.segments_per_download.to_string(),
                                    "seg-dec",
                                    "seg-inc",
                                    cx.listener(|this, _, _, cx| {
                                        this.shared.update_config(|c| {
                                            c.segments_per_download =
                                                c.segments_per_download.saturating_sub(1).max(1);
                                        });
                                        let c = this.shared.config_snapshot();
                                        this.shared.engine.update_settings(
                                            c.max_concurrent_downloads,
                                            c.segments_per_download,
                                            c.download_dir,
                                        );
                                        cx.notify();
                                    }),
                                    cx.listener(|this, _, _, cx| {
                                        this.shared.update_config(|c| {
                                            c.segments_per_download =
                                                (c.segments_per_download + 1).min(8);
                                        });
                                        let c = this.shared.config_snapshot();
                                        this.shared.engine.update_settings(
                                            c.max_concurrent_downloads,
                                            c.segments_per_download,
                                            c.download_dir,
                                        );
                                        cx.notify();
                                    }),
                                )),
                        ),
                    )
                    .child(
                        section_card(theme, "Appearance").child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2p5()
                                .child(appearance_row(
                                    theme,
                                    "Presets",
                                    div().flex().flex_wrap().justify_end().gap_1p5().children(
                                        APPEARANCE_PRESETS.iter().map(|preset| {
                                            let active = cfg.theme == preset.theme
                                                && cfg.accent == preset.accent
                                                && cfg.contrast == preset.contrast
                                                && cfg.custom_accent_hex.is_none()
                                                && cfg.custom_bg_hex.as_deref()
                                                    == preset.custom_bg_hex;
                                            let p_theme = preset.theme;
                                            let p_accent = preset.accent;
                                            let p_contrast = preset.contrast;
                                            let p_bg = preset.custom_bg_hex.map(str::to_string);
                                            action_chip(
                                                theme,
                                                SharedString::from(format!(
                                                    "preset-{}",
                                                    preset.label
                                                )),
                                                preset.label,
                                                active,
                                            )
                                            .on_click(cx.listener(
                                                move |this, _, _, cx| {
                                                    let bg_val = p_bg.clone();
                                                    this.custom_accent_input.update(
                                                        cx,
                                                        |input, cx| input.set_text(String::new(), cx),
                                                    );
                                                    this.custom_bg_input.update(cx, |input, cx| {
                                                        input.set_text(
                                                            bg_val.clone().unwrap_or_default(),
                                                            cx,
                                                        );
                                                    });
                                                    this.appearance_hex_error = None;
                                                    this.shared.update_config(|c| {
                                                        c.theme = p_theme;
                                                        c.accent = p_accent;
                                                        c.contrast = p_contrast;
                                                        c.custom_accent_hex = None;
                                                        c.custom_bg_hex = bg_val;
                                                    });
                                                    this.apply_appearance(cx);
                                                },
                                            ))
                                        }),
                                    ),
                                ))
                                .child(appearance_row(
                                    theme,
                                    "Theme",
                                    div().flex().flex_wrap().justify_end().gap_2().children(
                                        [
                                            ("System", ThemeMode::System),
                                            ("Light", ThemeMode::Light),
                                            ("OLED Dark", ThemeMode::OledDark),
                                        ]
                                        .into_iter()
                                        .map(|(label, mode)| {
                                            action_chip(
                                                theme,
                                                SharedString::from(format!("theme-{label}")),
                                                label,
                                                cfg.theme == mode,
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.custom_bg_input.update(cx, |input, cx| {
                                                    input.set_text(String::new(), cx);
                                                });
                                                this.shared.update_config(|c| {
                                                    c.theme = mode;
                                                    c.custom_bg_hex = None;
                                                });
                                                this.apply_appearance(cx);
                                            }))
                                        }),
                                    ),
                                ))
                                .child(appearance_row(
                                    theme,
                                    "Accent",
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .justify_end()
                                        .gap_1p5()
                                        .children(ACCENT_CHOICES.into_iter().map(
                                            |(label, accent)| {
                                                accent_swatch(
                                                    theme,
                                                    label,
                                                    accent,
                                                    cfg.contrast,
                                                    cfg.custom_accent_hex.is_none()
                                                        && cfg.accent == accent,
                                                )
                                                .on_click(cx.listener(
                                                    move |this, _, _, cx| {
                                                        this.custom_accent_input.update(
                                                            cx,
                                                            |input, cx| {
                                                                input.set_text(String::new(), cx);
                                                            },
                                                        );
                                                        this.appearance_hex_error = None;
                                                        this.shared.update_config(|c| {
                                                            c.accent = accent;
                                                            c.custom_accent_hex = None;
                                                        });
                                                        this.apply_appearance(cx);
                                                    },
                                                ))
                                            },
                                        ))
                                        .child(
                                            div()
                                                .w(px(58.0))
                                                .pl_1()
                                                .text_size(px(13.0))
                                                .text_color(theme.text_muted)
                                                .child(
                                                    cfg.custom_accent_hex
                                                        .clone()
                                                        .unwrap_or_else(|| {
                                                            accent_label(cfg.accent).to_string()
                                                        }),
                                                ),
                                        ),
                                ))
                                .child(appearance_row(
                                    theme,
                                    "Custom Accent #",
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_end()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .w(px(20.0))
                                                .h(px(20.0))
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(theme.border)
                                                .bg(theme.accent),
                                        )
                                        .child(div().w(px(150.0)).child(self.custom_accent_input.clone()))
                                        .child(
                                            action_chip(theme, "apply-hex-accent", "Apply", false)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.apply_custom_hex_inputs(cx);
                                                })),
                                        )
                                        .when(cfg.custom_accent_hex.is_some(), |el| {
                                            el.child(
                                                action_chip(
                                                    theme,
                                                    "clear-hex-accent",
                                                    "Reset",
                                                    false,
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.custom_accent_input.update(
                                                        cx,
                                                        |input, cx| input.set_text(String::new(), cx),
                                                    );
                                                    this.appearance_hex_error = None;
                                                    this.shared.update_config(|c| {
                                                        c.custom_accent_hex = None;
                                                    });
                                                    this.apply_appearance(cx);
                                                })),
                                            )
                                        })
                                        // Reserve the Reset slot so both hex rows align.
                                        .when(cfg.custom_accent_hex.is_none(), |el| {
                                            el.child(div().w(px(48.0)))
                                        }),
                                ))
                                .child(appearance_row(
                                    theme,
                                    "Custom BG #",
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_end()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .w(px(20.0))
                                                .h(px(20.0))
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(theme.border)
                                                .bg(theme.bg),
                                        )
                                        .child(div().w(px(150.0)).child(self.custom_bg_input.clone()))
                                        .child(
                                            action_chip(theme, "apply-hex-bg", "Apply", false)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.apply_custom_hex_inputs(cx);
                                                })),
                                        )
                                        .when(cfg.custom_bg_hex.is_some(), |el| {
                                            el.child(
                                                action_chip(theme, "clear-hex-bg", "Reset", false)
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.custom_bg_input.update(
                                                            cx,
                                                            |input, cx| {
                                                                input.set_text(String::new(), cx);
                                                            },
                                                        );
                                                        this.appearance_hex_error = None;
                                                        this.shared.update_config(|c| {
                                                            c.custom_bg_hex = None;
                                                        });
                                                        this.apply_appearance(cx);
                                                    })),
                                            )
                                        })
                                        .when(cfg.custom_bg_hex.is_none(), |el| {
                                            el.child(div().w(px(48.0)))
                                        }),
                                ))
                                .when_some(self.appearance_hex_error.clone(), |el, err| {
                                    el.child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(theme.danger)
                                            .child(err),
                                    )
                                })
                                .child(appearance_row(
                                    theme,
                                    "Contrast",
                                    div().flex().flex_wrap().justify_end().gap_2().children(
                                        [
                                            ("Default", ContrastMode::Default),
                                            ("Strong", ContrastMode::Strong),
                                        ]
                                        .into_iter()
                                        .map(|(label, mode)| {
                                            action_chip(
                                                theme,
                                                SharedString::from(format!("contrast-{label}")),
                                                label,
                                                cfg.contrast == mode,
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.shared.update_config(|c| c.contrast = mode);
                                                this.apply_appearance(cx);
                                            }))
                                        }),
                                    ),
                                ))
                                .child(appearance_row(
                                    theme,
                                    "Mini Backdrop",
                                    div().flex().flex_wrap().justify_end().gap_1p5().children(
                                        [
                                            ("Standard", MiniBackdrop::None),
                                            ("Acrylic", MiniBackdrop::Acrylic),
                                            ("Mica", MiniBackdrop::Mica),
                                        ]
                                        .into_iter()
                                        .map(|(label, mat)| {
                                            action_chip(
                                                theme,
                                                SharedString::from(format!("mini-bd-{label}")),
                                                label,
                                                cfg.mini_backdrop == mat,
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.shared
                                                    .update_config(|c| c.mini_backdrop = mat);
                                                cx.notify();
                                            }))
                                        }),
                                    ),
                                ))
                                .child(appearance_row(
                                    theme,
                                    "Mini Auto-Collapse (Pill)",
                                    div().flex().justify_end().child(
                                        action_chip(
                                            theme,
                                            "toggle-mini-pill",
                                            if cfg.mini_auto_collapse { "On" } else { "Off" },
                                            cfg.mini_auto_collapse,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let next =
                                                !this.shared.config_snapshot().mini_auto_collapse;
                                            this.shared
                                                .update_config(|c| c.mini_auto_collapse = next);
                                            cx.notify();
                                        })),
                                    ),
                                ))
                                .child(appearance_row(
                                    theme,
                                    "Segment progress",
                                    div().flex().justify_end().child(
                                        action_chip(
                                            theme,
                                            "toggle-segment-progress",
                                            if cfg.show_segment_progress { "On" } else { "Off" },
                                            cfg.show_segment_progress,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let next =
                                                !this.shared.config_snapshot().show_segment_progress;
                                            this.shared
                                                .update_config(|c| c.show_segment_progress = next);
                                            cx.notify();
                                        })),
                                    ),
                                ))
                                .child(appearance_row(
                                    theme,
                                    "HTTP Proxy",
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_end()
                                        .gap_1p5()
                                        .child(div().w(px(210.0)).child(self.proxy_input.clone()))
                                        .child(
                                            action_chip(theme, "apply-proxy", "Apply", false)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.apply_proxy_input(cx);
                                                })),
                                        )
                                        .when(cfg.proxy_url.is_some(), |el| {
                                            el.child(
                                                action_chip(theme, "clear-proxy", "Clear", false)
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.proxy_input.update(cx, |i, cx| {
                                                            i.set_text(String::new(), cx);
                                                        });
                                                        this.apply_proxy_input(cx);
                                                    })),
                                            )
                                        }),
                                ))
                                .when_some(self.proxy_error.clone(), |el, err| {
                                    el.child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(theme.danger)
                                            .child(err),
                                    )
                                }),
                        ),
                    )
                    .child(
                        section_card(theme, "Close Button").child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .children([
                                            ("Close → Tray", CloseBehavior::MinimizeToTray),
                                            ("Close → Quit", CloseBehavior::Quit),
                                        ]
                                        .into_iter()
                                        .map(|(label, behavior)| {
                                            action_chip(
                                                theme,
                                                SharedString::from(format!("close-{label}")),
                                                label,
                                                cfg.close_behavior == behavior,
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.shared
                                                    .update_config(|c| c.close_behavior = behavior);
                                                cx.notify();
                                            }))
                                        })),
                                ),
                        ),
                    )
                    .child(
                        section_card(theme, "Startup & Behavior").child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap_2()
                                        .child(
                                            action_chip(
                                                theme,
                                                "toggle-autostart",
                                                "Start with Windows",
                                                cfg.start_with_windows,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.toggle_autostart(cx);
                                            })),
                                        )
                                        .child(
                                            action_chip(
                                                theme,
                                                "toggle-start-tray",
                                                "Start minimized in Tray",
                                                cfg.start_minimized_to_tray,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.toggle_start_minimized(cx);
                                            })),
                                        )
                                        .child(
                                            action_chip(
                                                theme,
                                                "toggle-notify-done",
                                                "Notify on complete",
                                                cfg.notify_on_complete,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let next = !this.shared.config_snapshot().notify_on_complete;
                                                this.shared.update_config(|c| c.notify_on_complete = next);
                                                cx.notify();
                                            })),
                                        )
                                        .child(
                                            action_chip(
                                                theme,
                                                "toggle-autoclear",
                                                "Auto-clear completed on exit",
                                                cfg.auto_clear_completed_on_exit,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let next = !this.shared.config_snapshot().auto_clear_completed_on_exit;
                                                this.shared.update_config(|c| c.auto_clear_completed_on_exit = next);
                                                cx.notify();
                                            })),
                                        )
                                        .child(
                                            action_chip(
                                                theme,
                                                "toggle-auto-extract-zip",
                                                "Auto-extract archives",
                                                cfg.auto_extract_zip,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let next = !this.shared.config_snapshot().auto_extract_zip;
                                                this.shared.update_config(|c| c.auto_extract_zip = next);
                                                this.shared.engine.set_auto_extract_zip(next);
                                                cx.notify();
                                            })),
                                        )
                                        .child(
                                            action_chip(
                                                theme,
                                                "toggle-recycle-archive",
                                                "Recycle archive after extract",
                                                cfg.recycle_archive_after_extract,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let next = !this
                                                    .shared
                                                    .config_snapshot()
                                                    .recycle_archive_after_extract;
                                                this.shared.update_config(|c| {
                                                    c.recycle_archive_after_extract = next;
                                                });
                                                this.shared
                                                    .engine
                                                    .set_recycle_archive_after_extract(next);
                                                cx.notify();
                                            })),
                                        )
                                        .child(
                                            action_chip(
                                                theme,
                                                "toggle-zone-id",
                                                "Mark of the Web (Zone.Identifier)",
                                                cfg.write_zone_identifier,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let next = !this
                                                    .shared
                                                    .config_snapshot()
                                                    .write_zone_identifier;
                                                this.shared
                                                    .update_config(|c| c.write_zone_identifier = next);
                                                this.shared.engine.set_write_zone_identifier(next);
                                                cx.notify();
                                            })),
                                        )
                                        .child(
                                            action_chip(
                                                theme,
                                                "toggle-organize-type",
                                                "Organize by file type",
                                                cfg.organize_by_file_type,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let next = !this.shared.config_snapshot().organize_by_file_type;
                                                this.shared.update_config(|c| c.organize_by_file_type = next);
                                                this.shared.engine.set_organize_by_file_type(next);
                                                cx.notify();
                                            })),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .flex_wrap()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .text_color(theme.text_muted)
                                                .child("On browser download:"),
                                        )
                                        .children([
                                            ("Stay in Tray", BrowserDownloadBehavior::StayInTray),
                                            ("Mini View", BrowserDownloadBehavior::ShowMini),
                                            ("Full Window", BrowserDownloadBehavior::ShowFull),
                                        ]
                                        .into_iter()
                                        .map(|(label, mode)| {
                                            action_chip(
                                                theme,
                                                SharedString::from(format!("br-dl-{label}")),
                                                label,
                                                cfg.on_browser_download == mode,
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.shared
                                                    .update_config(|c| c.on_browser_download = mode);
                                                cx.notify();
                                            }))
                                        })),
                                )
                                .when_some(self.autostart_error.as_ref(), |el, err| {
                                    el.child(
                                        div().text_size(px(13.0)).text_color(theme.danger).child(err.clone()),
                                    )
                                }),
                        ),
                    )
                    .child(
                        section_card(theme, "Chrome / Brave / Edge Extension Bridge").child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(if reg_status.any_registered() {
                                            theme.success
                                        } else {
                                            theme.text_muted
                                        })
                                        .child(if reg_status.any_registered() {
                                            "Status: Registered in HKCU (Chrome / Brave / Edge)"
                                        } else {
                                            "Status: Not registered yet"
                                        }),
                                )
                                .child(self.ext_id_input.clone())
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(
                                            action_chip(
                                                theme,
                                                "reg-host",
                                                "Register Native Host",
                                                true,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.register_bridge(cx);
                                            })),
                                        )
                                        .child(
                                            action_chip(
                                                theme,
                                                "open-ext-dir",
                                                "Open Extension Folder",
                                                false,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let dir = Self::extension_folder_path();
                                                if let Err(err) =
                                                    win32_shell::open_folder_in_explorer(&dir)
                                                {
                                                    this.bridge_feedback =
                                                        Some((false, err.to_string()));
                                                    cx.notify();
                                                }
                                            })),
                                        ),
                                )
                                .when_some(self.bridge_feedback.as_ref(), |el, (ok, msg)| {
                                    el.child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(if *ok {
                                                theme.success
                                            } else {
                                                theme.danger
                                            })
                                            .child(msg.clone()),
                                    )
                                }),
                        ),
                    )
                    .child(
                        section_card(theme, "Night Mode / Download Schedule").child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .flex_wrap()
                                        .gap_2()
                                        .child(
                                            action_chip(
                                                theme,
                                                "toggle-sched-enabled",
                                                if cfg.schedule.enabled {
                                                    "Schedule: On"
                                                } else {
                                                    "Schedule: Off"
                                                },
                                                cfg.schedule.enabled,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let mut sched = this.shared.config_snapshot().schedule;
                                                sched.enabled = !sched.enabled;
                                                this.shared.update_config(|c| c.schedule = sched);
                                                this.shared.engine.set_schedule(sched);
                                                cx.notify();
                                            })),
                                        )
                                        .child(
                                            div().w(px(84.0)).child(self.schedule_start_input.clone()),
                                        )
                                        .child(div().text_size(px(13.0)).text_color(theme.text_muted).child("to"))
                                        .child(
                                            div().w(px(84.0)).child(self.schedule_end_input.clone()),
                                        )
                                        .child(
                                            action_chip(theme, "apply-sched", "Set Hours", false)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.apply_schedule_hours(cx);
                                                })),
                                        ),
                                )
                                .when_some(self.schedule_error.clone(), |el, err| {
                                    el.child(div().text_size(px(13.0)).text_color(theme.danger).child(err))
                                }),
                        ),
                    )
                    .child(
                        section_card(theme, "Per-Domain Site Rules").child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .flex_wrap()
                                        .gap_1p5()
                                        .child(div().w(px(170.0)).child(self.rule_domain_input.clone()))
                                        .child(
                                            div().w(px(160.0)).child(self.rule_subfolder_input.clone()),
                                        )
                                        .child(div().w(px(105.0)).child(self.rule_conns_input.clone()))
                                        .child(
                                            action_chip(theme, "add-site-rule", "Add Rule", true)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.add_site_rule(cx);
                                                })),
                                        ),
                                )
                                .when_some(self.rule_error.clone(), |el, err| {
                                    el.child(div().text_size(px(13.0)).text_color(theme.danger).child(err))
                                })
                                .children(cfg.site_rules.iter().enumerate().map(|(idx, rule)| {
                                    let dom = rule.domain.clone();
                                    let summary = format!(
                                        "{} → {} ({} segs){}",
                                        rule.domain,
                                        rule.subfolder.as_deref().unwrap_or("default"),
                                        rule.max_connections
                                            .map(|n| n.to_string())
                                            .unwrap_or_else(|| "auto".to_string()),
                                        if rule.show_mini { " · Mini" } else { "" }
                                    );
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .px_1()
                                        .py_1()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .text_size(px(13.0))
                                        .child(div().truncate().child(summary))
                                        .child(
                                            div().flex().items_center().gap_1().child(
                                                action_chip(
                                                    theme,
                                                    SharedString::from(format!("rule-mini-{idx}")),
                                                    "Mini",
                                                    rule.show_mini,
                                                )
                                                .on_click(cx.listener({
                                                    let d = dom.clone();
                                                    move |this, _, _, cx| {
                                                        this.shared.update_config(|c| {
                                                            if let Some(r) = c
                                                                .site_rules
                                                                .iter_mut()
                                                                .find(|r| r.domain == d)
                                                            {
                                                                r.show_mini = !r.show_mini;
                                                            }
                                                        });
                                                        let rules =
                                                            this.shared.config_snapshot().site_rules;
                                                        this.shared.engine.set_site_rules(rules);
                                                        cx.notify();
                                                    }
                                                })),
                                            )
                                            .child(
                                                action_chip(
                                                    theme,
                                                    SharedString::from(format!("rule-del-{idx}")),
                                                    "×",
                                                    false,
                                                )
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.shared.update_config(|c| {
                                                        c.site_rules.retain(|r| r.domain != dom);
                                                    });
                                                    let rules =
                                                        this.shared.config_snapshot().site_rules;
                                                    this.shared.engine.set_site_rules(rules);
                                                    cx.notify();
                                                })),
                                            ),
                                        )
                                })),
                        ),
                    )
                    .child(
                        section_card(theme, "Updates (Opt-In)").child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(theme.text_muted)
                                        .child(format!("Installed: v{}", env!("CARGO_PKG_VERSION"))),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .when_some(self.update_result.as_ref(), |el, res| match res {
                                            Ok(info) if info.is_newer => {
                                                let rel_url = info.html_url.clone();
                                                el.child(
                                                    action_chip(
                                                        theme,
                                                        "open-update-url",
                                                        &format!("New: {} (Open)", info.latest_tag),
                                                        true,
                                                    )
                                                    .on_click(move |_, _, _| {
                                                        let _ =
                                                            win32_shell::open_url_in_browser(&rel_url);
                                                    }),
                                                )
                                            }
                                            Ok(info) => el.child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .text_color(theme.success)
                                                    .child(format!("Up to date ({})", info.latest_tag)),
                                            ),
                                            Err(err) => el.child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .text_color(theme.danger)
                                                    .child(err.clone()),
                                            ),
                                        })
                                        .child(
                                            action_chip(
                                                theme,
                                                "check-updates",
                                                if self.update_checking {
                                                    "Checking…"
                                                } else {
                                                    "Check for updates"
                                                },
                                                false,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.check_updates(cx);
                                            })),
                                        ),
                                ),
                        ),
                    ),
            )
    }
}

fn section_card(theme: ThemeTokens, title: &str) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_lg()
        .bg(theme.surface_alt)
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.text_primary)
                .child(title.to_string()),
        )
}

fn action_chip(
    theme: ThemeTokens,
    id: impl Into<gpui::ElementId>,
    label: &str,
    active: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_2p5()
        .py_1()
        .rounded_sm()
        .border_1()
        .border_color(if active { theme.accent } else { theme.control_border })
        .bg(if active {
            theme.accent
        } else {
            theme.surface
        })
        .text_size(px(13.0))
        .text_color(if active {
            theme.on_accent
        } else {
            theme.text_primary
        })
        .cursor_pointer()
        .hover(|s| {
            s.bg(if active {
                theme.accent_hover
            } else {
                theme.surface_hover
            })
        })
        .active(|s| s.bg(theme.accent_hover).border_color(theme.accent))
        .child(label.to_string())
}

const ACCENT_CHOICES: [(&str, AccentColor); 10] = [
    ("Sky", AccentColor::Sky),
    ("Cyan", AccentColor::Cyan),
    ("Indigo", AccentColor::Indigo),
    ("Emerald", AccentColor::Emerald),
    ("Violet", AccentColor::Violet),
    ("Rose", AccentColor::Rose),
    ("Crimson", AccentColor::Crimson),
    ("Amber", AccentColor::Amber),
    ("Orange", AccentColor::Orange),
    ("Mono", AccentColor::Mono),
];

struct AppearancePreset {
    label: &'static str,
    theme: ThemeMode,
    accent: AccentColor,
    contrast: ContrastMode,
    custom_bg_hex: Option<&'static str>,
}

const APPEARANCE_PRESETS: [AppearancePreset; 5] = [
    AppearancePreset {
        label: "OLED Cyan",
        theme: ThemeMode::OledDark,
        accent: AccentColor::Cyan,
        contrast: ContrastMode::Default,
        custom_bg_hex: None,
    },
    AppearancePreset {
        label: "Midnight Violet",
        theme: ThemeMode::OledDark,
        accent: AccentColor::Violet,
        contrast: ContrastMode::Default,
        custom_bg_hex: Some("#0B0B14"),
    },
    AppearancePreset {
        label: "Nordic Slate",
        theme: ThemeMode::OledDark,
        accent: AccentColor::Sky,
        contrast: ContrastMode::Default,
        custom_bg_hex: Some("#0F172A"),
    },
    AppearancePreset {
        label: "Daylight Sky",
        theme: ThemeMode::Light,
        accent: AccentColor::Sky,
        contrast: ContrastMode::Default,
        custom_bg_hex: None,
    },
    AppearancePreset {
        label: "High-Contrast Amber",
        theme: ThemeMode::OledDark,
        accent: AccentColor::Amber,
        contrast: ContrastMode::Strong,
        custom_bg_hex: None,
    },
];

fn accent_label(accent: AccentColor) -> &'static str {
    ACCENT_CHOICES
        .iter()
        .find(|(_, a)| *a == accent)
        .map_or("", |(label, _)| label)
}

/// One settings row: muted label on the left, control on the right (wraps below the label when
/// the window is narrow).
fn appearance_row(
    theme: ThemeTokens,
    label: &str,
    control: impl IntoElement,
) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x_3()
        .gap_y_1()
        .child(
            div()
                .w(px(132.0))
                .flex_none()
                .text_size(px(13.0))
                .text_color(theme.text_muted)
                .child(label.to_string()),
        )
        .child(div().flex_1().min_w_0().flex().justify_end().child(control))
}

/// Round colour swatch. The swatch shows the accent as it looks in the current brightness; the
/// selected one gets a ring in the text colour and a check mark, so selection is not colour-only.
fn accent_swatch(
    theme: ThemeTokens,
    label: &'static str,
    accent: AccentColor,
    contrast: ContrastMode,
    selected: bool,
) -> gpui::Stateful<gpui::Div> {
    let preview = ThemeTokens::resolve_for(theme.is_dark, accent, contrast);
    div()
        .id(SharedString::from(format!("accent-{label}")))
        .w(px(28.0))
        .h(px(28.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_2()
        .border_color(if selected {
            theme.text_primary
        } else {
            gpui::transparent_black()
        })
        .cursor_pointer()
        .hover(|s| s.border_color(if selected { theme.text_primary } else { theme.border }))
        .child(
            div()
                .w(px(20.0))
                .h(px(20.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(preview.accent)
                .text_color(preview.on_accent)
                .text_size(px(13.0))
                .font_weight(gpui::FontWeight::BOLD)
                .when(selected, |el| el.child("✓")),
        )
}

fn stepper_row(
    theme: ThemeTokens,
    label: &str,
    value: String,
    dec_id: &'static str,
    inc_id: &'static str,
    on_dec: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    on_inc: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .child(div().text_size(px(13.0)).text_color(theme.text_muted).child(label.to_string()))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(action_chip(theme, dec_id, "−", false).on_click(on_dec))
                .child(
                    div()
                        .w(px(24.0))
                        .text_size(px(13.0))
                        .text_center()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(value),
                )
                .child(action_chip(theme, inc_id, "+", false).on_click(on_inc)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn autostart_success_passes_arguments_through() {
        let calls = RefCell::new(Vec::new());
        let result = try_set_autostart(Ok(PathBuf::from(r"C:\app\leanget.exe")), true, false, |e, p, m| {
            calls.borrow_mut().push((e, p.to_path_buf(), m));
            Ok::<(), String>(())
        });
        assert_eq!(result, Ok(()));
        assert_eq!(
            calls.into_inner(),
            vec![(true, PathBuf::from(r"C:\app\leanget.exe"), false)]
        );
    }

    #[test]
    fn autostart_registry_failure_is_reported_not_swallowed() {
        let result = try_set_autostart(Ok(PathBuf::from("x.exe")), true, true, |_, _, _| {
            Err("registry error (Win32 code 5)")
        });
        let msg = result.expect_err("failure must surface");
        assert!(msg.contains("registry error (Win32 code 5)"), "{msg}");
    }

    #[test]
    fn autostart_without_exe_path_never_touches_registry() {
        let mut touched = false;
        let result = try_set_autostart(
            Err(std::io::Error::other("no exe")),
            true,
            false,
            |_, _, _| {
                touched = true;
                Ok::<(), String>(())
            },
        );
        assert!(result.is_err());
        assert!(!touched);
    }
}
