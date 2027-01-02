use super::*;

impl SettingsView {
    pub(crate) fn card_download(
        &mut self,
        theme: ThemeTokens,
        cfg: &crate::config::Config,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.current_card = "card-download";
        section_card(theme, "Download Folder", "card-download")
            .anchor_scroll(Some(self.card_anchor("card-download")))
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
                            .text_size(px(13.0))
                            .text_color(theme.text_muted)
                            .line_clamp(1)
                            .text_ellipsis()
                            .id("download-dir-value")
                            .tooltip(text_tooltip(
                                theme,
                                cfg.download_dir.to_string_lossy().into_owned(),
                            ))
                            .child(cfg.download_dir.to_string_lossy().into_owned()),
                    )
                    .child(self.focusable_chip(
                        "pick-folder",
                        action_chip(theme, "pick-folder", "Browse", false),
                        false,
                        theme,
                        window,
                        cx,
                        |this, window, cx| this.pick_download_folder(window, cx),
                    )),
            )
            .when_some(self.folder_error.as_ref(), |el, err| {
                el.child(
                    div()
                        .text_size(px(13.0))
                        .text_color(theme.danger)
                        .child(err.clone()),
                )
            })
    }

    pub(crate) fn card_speed_limit(
        &mut self,
        theme: ThemeTokens,
        cfg: &crate::config::Config,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.current_card = "card-speed";
        let speed_presets: [(&str, u64); 4] = [
            ("Unlimited", 0),
            ("2 MB/s", 2 * 1024 * 1024),
            ("5 MB/s", 5 * 1024 * 1024),
            ("10 MB/s", 10 * 1024 * 1024),
        ];
        let focus_active = crate::ui::effective_focus_active(cfg);
        let restore_text = match cfg.pre_focus_limit_bps.unwrap_or(0) {
            0 => "Unlimited".to_string(),
            bps => crate::ui::format_speed(bps),
        };
        let status_line = if focus_active {
            Some(format!(
                "Focus mode on \u{2014} capped at 2 MB/s. Leaving restores {restore_text}."
            ))
        } else if cfg.global_speed_limit_bps == crate::ui::FOCUS_MODE_BPS {
            Some("Limit is 2 MB/s (manual) \u{2014} not Focus mode.".to_string())
        } else {
            None
        };
        let focus_label = if focus_active {
            format!("Focus off \u{2014} restore {restore_text}")
        } else {
            "Focus on (2 MB/s)".to_string()
        };
        section_card(theme, "Default Speed Limit", "card-speed")
            .anchor_scroll(Some(self.card_anchor("card-speed")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().flex().child(segmented_group(theme).children(
                        speed_presets.into_iter().map(|(label, bps)| {
                            let active = cfg.global_speed_limit_bps == bps;
                            let id = SharedString::from(format!("spd-{bps}"));
                            self.focusable_chip(
                                id.clone(),
                                segment(theme, id, label, active),
                                active,
                                theme,
                                window,
                                cx,
                                move |this, _, cx| {
                                    this.shared.set_manual_speed_limit(bps);
                                    cx.notify();
                                },
                            )
                        }),
                    )))
                    .child(self.focusable_chip(
                        "speed-focus-toggle",
                        action_chip(theme, "speed-focus-toggle", &focus_label, focus_active),
                        focus_active,
                        theme,
                        window,
                        cx,
                        |this, _, cx| {
                            this.shared.toggle_focus_mode();
                            cx.notify();
                        },
                    )),
            )
            .when_some(status_line, |el, line| {
                el.child(
                    div()
                        .text_size(px(13.0))
                        .text_color(theme.text_muted)
                        .child(line),
                )
            })
    }

    pub(crate) fn card_concurrency(
        &mut self,
        theme: ThemeTokens,
        cfg: &crate::config::Config,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.current_card = "card-concurrency";
        section_card(theme, "Concurrency & Segments", "card-concurrency")
            .anchor_scroll(Some(self.card_anchor("card-concurrency")))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.stepper_row(
                        theme,
                        "Max concurrent downloads (1–6)",
                        cfg.max_concurrent_downloads.to_string(),
                        "conc-dec",
                        "conc-inc",
                        window,
                        cx,
                        |this, _, cx| {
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
                        },
                        |this, _, cx| {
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
                        },
                    ))
                    .child(self.stepper_row(
                        theme,
                        "Segments per file (1–8)",
                        cfg.segments_per_download.to_string(),
                        "seg-dec",
                        "seg-inc",
                        window,
                        cx,
                        |this, _, cx| {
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
                        },
                        |this, _, cx| {
                            this.shared.update_config(|c| {
                                c.segments_per_download = (c.segments_per_download + 1).min(8);
                            });
                            let c = this.shared.config_snapshot();
                            this.shared.engine.update_settings(
                                c.max_concurrent_downloads,
                                c.segments_per_download,
                                c.download_dir,
                            );
                            cx.notify();
                        },
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .text_color(theme.text_primary)
                                    .child("Connection time budget"),
                            )
                            .child(div().flex().child(segmented_group(theme).children(
                                CONNECTION_BUDGET_PRESETS.into_iter().map(
                                    |(label, id, secs)| {
                                        let active =
                                            cfg.max_connection_secs.filter(|&s| s > 0) == secs;
                                        let id = SharedString::from(id);
                                        self.focusable_chip(
                                            id.clone(),
                                            segment(theme, id, label, active),
                                            active,
                                            theme,
                                            window,
                                            cx,
                                            move |this, _, cx| {
                                                this.shared
                                                    .update_config(|c| c.max_connection_secs = secs);
                                                this.shared
                                                    .engine
                                                    .set_connection_time_budget(secs);
                                                cx.notify();
                                            },
                                        )
                                    },
                                ),
                            ))),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(theme.text_muted)
                            .child(
                                "Aborts slow-drip connections after this time; independent of speed limits and Focus mode.",
                            ),
                    )
                    .when_some(
                        format_custom_connection_budget(cfg.max_connection_secs),
                        |el, line| {
                            el.child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(theme.text_muted)
                                    .child(line),
                            )
                        },
                    ),
            )
    }
}

const CONNECTION_BUDGET_PRESETS: [(&str, &str, Option<u64>); 4] = [
    ("Off", "conn-budget-off", None),
    ("15m", "conn-budget-900", Some(900)),
    ("1h", "conn-budget-3600", Some(3_600)),
    ("4h", "conn-budget-14400", Some(14_400)),
];

pub(in crate::ui::settings_view) fn format_custom_connection_budget(
    secs: Option<u64>,
) -> Option<String> {
    let s = secs.filter(|&v| v > 0)?;
    if CONNECTION_BUDGET_PRESETS
        .iter()
        .any(|(_, _, preset)| *preset == Some(s))
    {
        return None;
    }
    let formatted = if s.is_multiple_of(3_600) {
        format!("{}h ({s}s)", s / 3_600)
    } else if s.is_multiple_of(60) {
        format!("{}m ({s}s)", s / 60)
    } else {
        format!("{s}s")
    };
    Some(format!("Custom limit from config.toml: {formatted}"))
}
