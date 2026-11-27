use super::*;

impl SettingsView {
    pub(crate) fn card_extension(
        &mut self,
        theme: ThemeTokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.current_card = "card-extension";
        let host_exe = Self::host_exe_path();
        let reg_status = self
            .registration_cache
            .get_or_refresh(Instant::now(), || native_host_reg::registration_status(&host_exe));
        section_card(
            theme,
            "Chrome / Brave / Edge Extension Bridge",
            "card-extension",
        )
        .anchor_scroll(Some(self.card_anchor("card-extension")))
        .child(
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
                        .child(format!(
                            "Native Host: Chrome {} · Edge {} · Brave {}",
                            if reg_status.chrome_registered { "✓" } else { "–" },
                            if reg_status.edge_registered { "✓" } else { "–" },
                            if reg_status.brave_registered { "✓" } else { "–" },
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .children(native_host_reg::ChromiumBrowser::ALL.into_iter().map(
                            |browser| {
                                let id = SharedString::from(format!(
                                    "add-ext-{}",
                                    browser.display_name().to_ascii_lowercase()
                                ));
                                let label = format!(
                                    "Add to {}",
                                    browser.display_name()
                                );
                                self.focusable_chip(
                                    id.clone(),
                                    action_chip(theme, id, &label, false),
                                    false,
                                    theme,
                                    window,
                                    cx,
                                    move |this, _, cx| {
                                        this.add_extension_for_browser(browser, cx)
                                    },
                                )
                            },
                        )),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_muted)
                        .child("1. Click a browser above to copy its extensions URL & locate the extension folder. 2. Paste (Ctrl+V) in browser, turn on Developer mode. 3. Drag the folder in or click Load unpacked."),
                )
                .child(self.ext_id_input.clone())
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(self.focusable_chip(
                            "reg-host",
                            action_chip(
                                theme,
                                "reg-host",
                                "Register Native Host",
                                true,
                            ),
                            true,
                            theme,
                            window,
                            cx,
                            |this, _, cx| this.register_bridge(cx),
                        ))
                        .child(self.focusable_chip(
                            "open-ext-dir",
                            action_chip(
                                theme,
                                "open-ext-dir",
                                "Open Extension Folder",
                                false,
                            ),
                            false,
                            theme,
                            window,
                            cx,
                            |this, _, cx| {
                                let dir = Self::extension_folder_path();
                                if let Err(err) =
                                    win32_shell::open_folder_in_explorer(&dir)
                                {
                                    this.bridge_feedback =
                                        Some((false, err.to_string()));
                                    cx.notify();
                                }
                            },
                        )),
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
        )
    }
}
