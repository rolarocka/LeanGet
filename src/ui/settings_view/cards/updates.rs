use super::*;
use crate::core::update::sanitized_tag_for_display;
use crate::ui::legal;
use crate::ui::theme::metrics;

/// Optional donation link. LeanGet only hands the URL to the default browser; the app itself
/// sends nothing (see `PRIVACY.md`).
const KOFI_URL: &str = "https://ko-fi.com/rraivibe";
/// Master switch for the About-card support note and Ko-fi chip. Disabled for the current
/// release; flip to `true` to restore the visible link.
const KOFI_ENABLED: bool = false;
/// Shown above the Ko-fi chip. Honest and optional: donating changes nothing about the app.
const SUPPORT_NOTE: &str = "LeanGet is free, has no ads and no telemetry. If it saves you time, you can support development on Ko-fi.";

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
        let active_downloads = self.shared.engine.snapshot().active_count;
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
                                            .child(concat!("v", env!("CARGO_PKG_VERSION"))),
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
                                    shell::open_url(legal::REPOSITORY_URL.to_string());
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
                                    legal::open_embedded_text_async(
                                        "LICENSE.txt",
                                        legal::LICENSE_TEXT,
                                    );
                                },
                            ))
                            .child(self.focusable_chip(
                                "about-third-party",
                                action_chip(
                                    theme,
                                    "about-third-party",
                                    "Third-party licenses",
                                    false,
                                ),
                                false,
                                theme,
                                window,
                                cx,
                                |_, _, _| {
                                    legal::open_embedded_text_async(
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
                                    legal::open_embedded_text_async(
                                        "PRIVACY.md",
                                        legal::PRIVACY_TEXT,
                                    );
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
                                    .child(update_hint(&self.update_ui, active_downloads)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap_2()
                                    .when_some(
                                        update_status(&self.update_ui, theme),
                                        |el, (text, color)| {
                                            el.child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .text_color(color)
                                                    .child(text),
                                            )
                                        },
                                    )
                                    .child(self.update_action_chip(theme, window, cx)),
                            ),
                    ),
            )
    }
}

/// The one action the update row offers in each state.
#[derive(Clone)]
enum UpdateAction {
    Check,
    Download,
    Restart,
    OpenRelease(String),
}

impl SettingsView {
    fn update_action_chip(
        &mut self,
        theme: ThemeTokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        // Read the state into the owned label/action first (the borrow ends
        // with this match), then take `&mut self` for the chip below - same
        // values without the per-render `UpdateUi` clone the old separate
        // `state` parameter forced on the caller (R20).
        let (label, primary, action) = match &self.update_ui {
            UpdateUi::Checking => ("Checking…".to_string(), false, UpdateAction::Check),
            UpdateUi::Available { version, .. } => {
                (format!("Download {version}"), true, UpdateAction::Download)
            }
            UpdateUi::Downloading { percent, .. } => (
                format!("Downloading… {percent}%"),
                false,
                UpdateAction::Download,
            ),
            UpdateUi::Ready { .. } => {
                ("Restart to update".to_string(), true, UpdateAction::Restart)
            }
            UpdateUi::Restarting => ("Restarting…".to_string(), false, UpdateAction::Restart),
            UpdateUi::Release(info) => (
                // Feed-supplied tag: render only the sanitized form
                // (bidi/control stripping + length cap, LG-R16-004).
                format!(
                    "New: {} (Open)",
                    sanitized_tag_for_display(&info.latest_tag)
                ),
                true,
                UpdateAction::OpenRelease(info.html_url.clone()),
            ),
            UpdateUi::Idle | UpdateUi::UpToDate(_) | UpdateUi::Failed(_) => {
                ("Check for updates".to_string(), false, UpdateAction::Check)
            }
        };
        self.focusable_chip(
            "update-action",
            action_chip(theme, "update-action", &label, primary),
            primary,
            theme,
            window,
            cx,
            move |this, _, cx| match &action {
                UpdateAction::Check => this.check_updates(cx),
                UpdateAction::Download => this.download_update(cx),
                UpdateAction::Restart => this.restart_to_update(cx),
                UpdateAction::OpenRelease(url) => shell::open_url(url.clone()),
            },
        )
    }
}

/// Muted line on the left of the update row.
fn update_hint(state: &UpdateUi, active_downloads: usize) -> String {
    match state {
        UpdateUi::Available { .. } => "A new version is ready to download.".to_string(),
        UpdateUi::Downloading { version, .. } => format!("Downloading {version}…"),
        UpdateUi::Ready { version, .. } if active_downloads > 0 => format!(
            "{version} is ready. Restarting pauses {active_downloads} download(s); they resume afterwards. Otherwise it installs when you quit LeanGet."
        ),
        UpdateUi::Ready { version, .. } => {
            format!("{version} is ready. It installs on restart, or when you quit LeanGet.")
        }
        UpdateUi::Release(_) => "A newer release is available on GitHub.".to_string(),
        _ => "Updates are checked only when you ask.".to_string(),
    }
}

/// Colored result next to the action chip, if the state has one.
fn update_status(state: &UpdateUi, theme: ThemeTokens) -> Option<(String, gpui::Hsla)> {
    match state {
        UpdateUi::UpToDate(version) => Some((format!("Up to date ({version})"), theme.success)),
        UpdateUi::Failed(err) => Some((err.clone(), theme.danger)),
        _ => None,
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
