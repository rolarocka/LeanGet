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
        section_card(theme, "Default Speed Limit", "card-speed")
            .anchor_scroll(Some(self.card_anchor("card-speed")))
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
                    )),
            )
    }
}
