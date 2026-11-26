use std::path::PathBuf;
use std::sync::Arc;

use gpui::{Context, Entity, SharedString, Window, div, prelude::*, px};

use crate::config::{BrowserDownloadBehavior, CloseBehavior, ThemeMode};
use crate::io::{native_host_reg, win32_shell};
use crate::ui::text_input::TextInput;
use crate::ui::theme::ThemeTokens;
use crate::ui::{SharedAppContext, hwnd_from_window};

pub struct SettingsView {
    shared: Arc<SharedAppContext>,
    ext_id_input: Entity<TextInput>,
    bridge_feedback: Option<(bool, String)>,
}

impl SettingsView {
    pub fn new(
        shared: Arc<SharedAppContext>,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_ext_id = shared.config_snapshot().extension_id;
        let ext_id_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "32-char Chromium Extension ID (a-p)", theme);
            if !initial_ext_id.is_empty() {
                input.set_text(initial_ext_id, cx);
            }
            input
        });

        Self {
            shared,
            ext_id_input,
            bridge_feedback: None,
        }
    }

    pub fn sync_theme(&mut self, theme: ThemeTokens, cx: &mut Context<Self>) {
        self.ext_id_input.update(cx, |input, cx| input.set_theme(theme, cx));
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
        cx.notify();
    }

    pub fn render_panel(
        &mut self,
        theme: ThemeTokens,
        on_back: impl Fn(&mut Window, &mut gpui::App) + 'static,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let cfg = self.shared.config_snapshot();
        let host_exe = Self::host_exe_path();
        let reg_status = native_host_reg::registration_status(&host_exe);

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
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Settings"),
                    )
                    .child(
                        div()
                            .id("settings-back")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(theme.surface_alt)
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.surface_hover))
                            .on_click(cx.listener(move |_, _, window, cx| on_back(window, cx)))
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
                                        .text_xs()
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
                                        this.shared.update_config(|c| c.global_speed_limit_bps = bps);
                                        this.shared.engine.set_speed_limit(bps);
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
                        section_card(theme, "Appearance & Close Button").child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .children([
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
                                                this.shared.update_config(|c| c.theme = mode);
                                                let next = ThemeTokens::resolve(mode);
                                                this.sync_theme(next, cx);
                                                cx.notify();
                                            }))
                                        })),
                                )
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
                                                let next = !this.shared.config_snapshot().start_with_windows;
                                                let minimized = this.shared.config_snapshot().start_minimized_to_tray;
                                                if let Ok(exe) = std::env::current_exe() {
                                                    let _ = native_host_reg::set_autostart(next, &exe, minimized);
                                                }
                                                this.shared.update_config(|c| c.start_with_windows = next);
                                                cx.notify();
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
                                                let next = !this.shared.config_snapshot().start_minimized_to_tray;
                                                this.shared.update_config(|c| c.start_minimized_to_tray = next);
                                                if this.shared.config_snapshot().start_with_windows
                                                    && let Ok(exe) = std::env::current_exe()
                                                {
                                                    let _ = native_host_reg::set_autostart(true, &exe, next);
                                                }
                                                cx.notify();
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
                                                .text_xs()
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
                                ),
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
                                        .text_xs()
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
                                            .text_xs()
                                            .text_color(if *ok {
                                                theme.success
                                            } else {
                                                theme.danger
                                            })
                                            .child(msg.clone()),
                                    )
                                }),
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
                .text_xs()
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
        .rounded_md()
        .border_1()
        .border_color(if active { theme.accent } else { theme.border })
        .bg(if active {
            theme.accent
        } else {
            theme.surface
        })
        .text_xs()
        .text_color(if active {
            gpui::rgb(0x000000).into()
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
        .child(label.to_string())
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
        .child(div().text_xs().text_color(theme.text_muted).child(label.to_string()))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(action_chip(theme, dec_id, "−", false).on_click(on_dec))
                .child(
                    div()
                        .w(px(24.0))
                        .text_xs()
                        .text_center()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(value),
                )
                .child(action_chip(theme, inc_id, "+", false).on_click(on_inc)),
        )
}
