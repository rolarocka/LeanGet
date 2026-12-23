use super::*;

impl SettingsView {
    pub(crate) fn card_close_behavior(
        &mut self,
        theme: ThemeTokens,
        cfg: &crate::config::Config,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.current_card = "card-close";
        section_card(theme, "Close Button", "card-close")
            .anchor_scroll(Some(self.card_anchor("card-close")))
            .child(
                div().flex().flex_col().gap_2().child(
                    div().flex().child(
                        segmented_group(theme).children(
                            [
                                ("Close → Tray", CloseBehavior::MinimizeToTray),
                                ("Close → Quit", CloseBehavior::Quit),
                            ]
                            .into_iter()
                            .map(|(label, behavior)| {
                                let active = cfg.close_behavior == behavior;
                                let id = SharedString::from(format!("close-{label}"));
                                self.focusable_chip(
                                    id.clone(),
                                    segment(theme, id, label, active),
                                    active,
                                    theme,
                                    window,
                                    cx,
                                    move |this, _, cx| {
                                        this.shared.update_config(|c| {
                                            c.close_behavior = behavior;
                                        });
                                        cx.notify();
                                    },
                                )
                            }),
                        ),
                    ),
                ),
            )
    }

    pub(crate) fn card_startup(
        &mut self,
        theme: ThemeTokens,
        cfg: &crate::config::Config,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.current_card = "card-startup";
        section_card(theme, "Startup & Behavior", "card-startup")
            .anchor_scroll(Some(self.card_anchor("card-startup")))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(self.focusable_chip(
                                "toggle-autostart",
                                action_chip(
                                    theme,
                                    "toggle-autostart",
                                    "Start with Windows",
                                    cfg.start_with_windows,
                                ),
                                cfg.start_with_windows,
                                theme,
                                window,
                                cx,
                                |this, _, cx| this.toggle_autostart(cx),
                            ))
                            .child(self.focusable_chip(
                                "toggle-start-tray",
                                action_chip(
                                    theme,
                                    "toggle-start-tray",
                                    "Start minimized in Tray",
                                    cfg.start_minimized_to_tray,
                                ),
                                cfg.start_minimized_to_tray,
                                theme,
                                window,
                                cx,
                                |this, _, cx| this.toggle_start_minimized(cx),
                            ))
                            .child(self.focusable_chip(
                                "toggle-notify-done",
                                action_chip(
                                    theme,
                                    "toggle-notify-done",
                                    "Notify on complete",
                                    cfg.notify_on_complete,
                                ),
                                cfg.notify_on_complete,
                                theme,
                                window,
                                cx,
                                |this, _, cx| {
                                    let next = !this.shared.config_snapshot().notify_on_complete;
                                    this.shared.update_config(|c| c.notify_on_complete = next);
                                    cx.notify();
                                },
                            ))
                            .child(self.focusable_chip(
                                "toggle-clipboard-monitor",
                                action_chip(
                                    theme,
                                    "toggle-clipboard-monitor",
                                    "Watch clipboard for links",
                                    cfg.clipboard_monitor,
                                ),
                                cfg.clipboard_monitor,
                                theme,
                                window,
                                cx,
                                |this, _, cx| {
                                    let next = !this.shared.config_snapshot().clipboard_monitor;
                                    this.shared.update_config(|c| c.clipboard_monitor = next);
                                    cx.notify();
                                },
                            ))
                            .child(self.focusable_chip(
                                "toggle-autoclear",
                                action_chip(
                                    theme,
                                    "toggle-autoclear",
                                    "Auto-clear completed on exit",
                                    cfg.auto_clear_completed_on_exit,
                                ),
                                cfg.auto_clear_completed_on_exit,
                                theme,
                                window,
                                cx,
                                |this, _, cx| {
                                    let next =
                                        !this.shared.config_snapshot().auto_clear_completed_on_exit;
                                    this.shared
                                        .update_config(|c| c.auto_clear_completed_on_exit = next);
                                    cx.notify();
                                },
                            ))
                            .child(self.focusable_chip(
                                "toggle-auto-extract-zip",
                                action_chip(
                                    theme,
                                    "toggle-auto-extract-zip",
                                    "Auto-extract archives",
                                    cfg.auto_extract_zip,
                                ),
                                cfg.auto_extract_zip,
                                theme,
                                window,
                                cx,
                                |this, _, cx| {
                                    let next = !this.shared.config_snapshot().auto_extract_zip;
                                    this.shared.update_config(|c| c.auto_extract_zip = next);
                                    this.shared.engine.set_auto_extract_zip(next);
                                    cx.notify();
                                },
                            ))
                            .child(self.focusable_chip(
                                "toggle-recycle-archive",
                                action_chip(
                                    theme,
                                    "toggle-recycle-archive",
                                    "Recycle archive after extract",
                                    cfg.recycle_archive_after_extract,
                                ),
                                cfg.recycle_archive_after_extract,
                                theme,
                                window,
                                cx,
                                |this, _, cx| {
                                    let next = !this
                                        .shared
                                        .config_snapshot()
                                        .recycle_archive_after_extract;
                                    this.shared.update_config(|c| {
                                        c.recycle_archive_after_extract = next;
                                    });
                                    this.shared.engine.set_recycle_archive_after_extract(next);
                                    cx.notify();
                                },
                            ))
                            .child(self.focusable_chip(
                                "toggle-zone-id",
                                action_chip(
                                    theme,
                                    "toggle-zone-id",
                                    "Mark of the Web (Zone.Identifier)",
                                    cfg.write_zone_identifier,
                                ),
                                cfg.write_zone_identifier,
                                theme,
                                window,
                                cx,
                                |this, _, cx| {
                                    let next = !this.shared.config_snapshot().write_zone_identifier;
                                    this.shared
                                        .update_config(|c| c.write_zone_identifier = next);
                                    this.shared.engine.set_write_zone_identifier(next);
                                    cx.notify();
                                },
                            ))
                            .child(self.focusable_chip(
                                "toggle-organize-type",
                                action_chip(
                                    theme,
                                    "toggle-organize-type",
                                    "Organize by file type",
                                    cfg.organize_by_file_type,
                                ),
                                cfg.organize_by_file_type,
                                theme,
                                window,
                                cx,
                                |this, _, cx| {
                                    let next = !this.shared.config_snapshot().organize_by_file_type;
                                    this.shared
                                        .update_config(|c| c.organize_by_file_type = next);
                                    this.shared.engine.set_organize_by_file_type(next);
                                    cx.notify();
                                },
                            )),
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
                            .children(
                                [
                                    ("Stay in Tray", BrowserDownloadBehavior::StayInTray),
                                    ("Mini View", BrowserDownloadBehavior::ShowMini),
                                    ("Full Window", BrowserDownloadBehavior::ShowFull),
                                ]
                                .into_iter()
                                .map(|(label, mode)| {
                                    let active = cfg.on_browser_download == mode;
                                    let id = SharedString::from(format!("br-dl-{label}"));
                                    self.focusable_chip(
                                        id.clone(),
                                        action_chip(theme, id, label, active),
                                        active,
                                        theme,
                                        window,
                                        cx,
                                        move |this, _, cx| {
                                            this.shared.update_config(|c| {
                                                c.on_browser_download = mode;
                                            });
                                            cx.notify();
                                        },
                                    )
                                }),
                            ),
                    )
                    .when_some(self.autostart_error.as_ref(), |el, err| {
                        el.child(
                            div()
                                .text_size(px(13.0))
                                .text_color(theme.danger)
                                .child(err.clone()),
                        )
                    }),
            )
    }
}
