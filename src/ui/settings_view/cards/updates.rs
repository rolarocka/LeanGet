use super::*;

impl SettingsView {
    pub(crate) fn card_updates(
        &mut self,
        theme: ThemeTokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.current_card = "card-updates";
        let update_result = self.update_result.clone();
        section_card(theme, "Updates (Opt-In)", "card-updates")
            .anchor_scroll(Some(self.card_anchor("card-updates")))
            .child(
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
                        .when_some(update_result.as_ref(), |el, res| match res {
                            Ok(info) if info.is_newer => {
                                let rel_url = info.html_url.clone();
                                el.child(self.focusable_chip(
                                    "open-update-url",
                                    action_chip(
                                        theme,
                                        "open-update-url",
                                        &format!("New: {} (Open)", info.latest_tag),
                                        true,
                                    ),
                                    true,
                                    theme,
                                    window,
                                    cx,
                                    move |_, _, _| {
                                        let _ = win32_shell::open_url_in_browser(
                                            &rel_url,
                                        );
                                    },
                                ))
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
                        .child(self.focusable_chip(
                            "check-updates",
                            action_chip(
                                theme,
                                "check-updates",
                                if self.update_checking {
                                    "Checking…"
                                } else {
                                    "Check for updates"
                                },
                                false,
                            ),
                            false,
                            theme,
                            window,
                            cx,
                            |this, _, cx| this.check_updates(cx),
                        )),
                ),
            )
    }
}
