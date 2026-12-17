use super::*;

impl SettingsView {
    pub(crate) fn card_extension(
        &mut self,
        theme: ThemeTokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.current_card = "card-extension";
        self.refresh_registration_status_if_stale(cx);
        let (status_color, status_text) = match self.registration_probe.cached() {
            Some(reg_status) => (
                if reg_status.any_registered() {
                    theme.success
                } else {
                    theme.text_muted
                },
                format!(
                    "Native Host: Chrome {} · Edge {} · Brave {}",
                    if reg_status.chrome_registered {
                        "✓"
                    } else {
                        "–"
                    },
                    if reg_status.edge_registered {
                        "✓"
                    } else {
                        "–"
                    },
                    if reg_status.brave_registered {
                        "✓"
                    } else {
                        "–"
                    },
                ),
            ),
            None => (theme.text_muted, "Native Host: Checking…".to_string()),
        };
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
                        .text_color(status_color)
                        .child(status_text),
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
                                    "Set up in {}",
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
                        .child("Click your browser: LeanGet registers the bridge, copies the extensions address, shows the extension folder and opens a new browser window. Paste the address (Ctrl+V) and press Enter, turn on Developer mode, then drag the folder onto the page (or click Load unpacked)."),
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
                                // The lookup runs `current_exe()` plus up to three existence
                                // probes; resolve it on the background executor, not the UI thread.
                                this.bridge_feedback = None;
                                cx.notify();
                                cx.spawn(async move |weak, cx| {
                                    let found = cx
                                        .background_executor()
                                        .spawn(async move { SettingsView::extension_folder_path() })
                                        .await;
                                    let _ = weak.update(cx, |this, cx| {
                                        this.bridge_feedback = match found {
                                            Some(dir) => {
                                                shell::open_folder(dir);
                                                None
                                            }
                                            None => Some((
                                                false,
                                                "The `extension` folder was not found next to leanget.exe. Use the portable ZIP from the release page, which includes it."
                                                    .to_string(),
                                            )),
                                        };
                                        cx.notify();
                                    });
                                })
                                .detach();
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
