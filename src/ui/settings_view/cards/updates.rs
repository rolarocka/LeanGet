use super::*;
use crate::ui::legal;
use crate::ui::theme::metrics;

/// Optional donation link. LeanGet only hands the URL to the default browser; the app itself
/// sends nothing (see `PRIVACY.md`).
const KOFI_URL: &str = "https://ko-fi.com/rraivibe";
/// Master switch for the About-card support note and Ko-fi chip. Disabled for the current
/// release; flip to `true` to restore the visible link.
const KOFI_ENABLED: bool = false;
/// Shown above the Ko-fi chip. Honest and optional: donating changes nothing about the app.
const SUPPORT_NOTE: &str =
    "LeanGet is free, has no ads and no telemetry. If it saves you time, you can support development on Ko-fi.";

impl SettingsView {
    /// About card: identity, the GPL-3.0 section 5(d) notices, links to the embedded legal
    /// texts, and the opt-in update check.
    pub(crate) fn card_updates(
        &mut self,
        theme: ThemeTokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.current_card = "card-updates";
        let update_result = self.update_result.clone();
        section_card(theme, "About LeanGet", "card-updates")
            .anchor_scroll(Some(self.card_anchor("card-updates")))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_baseline()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(metrics::TEXT_TITLE)
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(theme.text_primary)
                                            .child("LeanGet"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(theme.text_muted)
                                            .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(theme.text_muted)
                                    .child("A lean, native download manager for Windows 11."),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .text_size(metrics::TEXT_CAPTION)
                            .text_color(theme.text_muted)
                            .child(legal::COPYRIGHT_LINE)
                            .child(legal::WARRANTY_NOTICE),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(self.focusable_chip(
                                "about-source",
                                action_chip(theme, "about-source", "Source code", false),
                                false,
                                theme,
                                window,
                                cx,
                                |_, _, _| {
                                    shell::open_url(
                                        legal::REPOSITORY_URL.to_string(),
                                    );
                                },
                            ))
                            .child(self.focusable_chip(
                                "about-license",
                                action_chip(theme, "about-license", "License (GPL-3.0)", false),
                                false,
                                theme,
                                window,
                                cx,
                                |_, _, _| {
                                    let _ = legal::open_embedded_text("LICENSE.txt", legal::LICENSE_TEXT);
                                },
                            ))
                            .child(self.focusable_chip(
                                "about-third-party",
                                action_chip(theme, "about-third-party", "Third-party licenses", false),
                                false,
                                theme,
                                window,
                                cx,
                                |_, _, _| {
                                    let _ = legal::open_embedded_text(
                                        "THIRD_PARTY_LICENSES.txt",
                                        legal::THIRD_PARTY_TEXT,
                                    );
                                },
                            ))
                            .child(self.focusable_chip(
                                "about-privacy",
                                action_chip(theme, "about-privacy", "Privacy policy", false),
                                false,
                                theme,
                                window,
                                cx,
                                |_, _, _| {
                                    let _ = legal::open_embedded_text("PRIVACY.md", legal::PRIVACY_TEXT);
                                },
                            )),
                    )
                    .when(KOFI_ENABLED, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(metrics::TEXT_CAPTION)
                                        .text_color(theme.text_muted)
                                        .child(SUPPORT_NOTE),
                                )
                                .child(self.focusable_chip(
                                    "about-kofi",
                                    action_chip(theme, "about-kofi", "Support on Ko-fi", false),
                                    false,
                                    theme,
                                    window,
                                    cx,
                                    |_, _, _| shell::open_url(KOFI_URL.to_string()),
                                )),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .gap_2()
                            .pt_2()
                            .border_t_1()
                            .border_color(theme.hairline)
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(theme.text_muted)
                                    .child("Updates are checked only when you ask."),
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
                                                    shell::open_url(
                                                        rel_url.clone(),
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
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `shell::open_url` silently rejects anything but http(s), so a mistyped link would do
    /// nothing at all. Keep the constant a direct, scheme-qualified Ko-fi URL with a handle.
    #[test]
    fn support_link_is_an_https_ko_fi_url_with_a_handle() {
        assert!(KOFI_URL.starts_with("https://ko-fi.com/"), "{KOFI_URL}");
        assert!(
            KOFI_URL.len() > "https://ko-fi.com/".len(),
            "handle missing: {KOFI_URL}"
        );
        assert!(!SUPPORT_NOTE.is_empty());
    }
}
