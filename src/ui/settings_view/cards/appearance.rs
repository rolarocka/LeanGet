use super::*;

/// Config normalization stores `#RRGGBB` uppercase; preset literals are mixed case.
fn same_hex_color(configured: Option<&str>, preset: Option<&str>) -> bool {
    match (configured, preset) {
        (Some(configured), Some(preset)) => configured.eq_ignore_ascii_case(preset),
        (None, None) => true,
        _ => false,
    }
}

impl SettingsView {
    pub(crate) fn card_appearance(
        &mut self,
        theme: ThemeTokens,
        cfg: &crate::config::Config,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.current_card = "card-appearance";
        section_card(theme, "Appearance", "card-appearance")
            .anchor_scroll(Some(self.card_anchor("card-appearance")))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(theme.text_muted)
                                    .child("Presets"),
                            )
                            .child(div().flex().flex_wrap().gap_2().children(
                                APPEARANCE_PRESETS.iter().map(|preset| {
                                    let active = cfg.theme == preset.theme
                                        && cfg.accent == preset.accent
                                        && cfg.contrast == preset.contrast
                                        && cfg.custom_accent_hex.is_none()
                                        && same_hex_color(
                                            cfg.custom_bg_hex.as_deref(),
                                            preset.custom_bg_hex,
                                        );
                                    let p_theme = preset.theme;
                                    let p_accent = preset.accent;
                                    let p_contrast = preset.contrast;
                                    let p_bg = preset.custom_bg_hex.map(str::to_string);
                                    let id = SharedString::from(format!("preset-{}", preset.label));
                                    self.focusable_chip(
                                        id.clone(),
                                        preset_tile(theme, id, preset, active),
                                        active,
                                        theme,
                                        window,
                                        cx,
                                        move |this, _, cx| {
                                            let bg_val = p_bg.clone();
                                            this.custom_accent_input.update(cx, |input, cx| {
                                                input.set_text(String::new(), cx)
                                            });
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
                                    )
                                }),
                            )),
                    )
                    .child(appearance_row(
                        theme,
                        "Theme",
                        segmented_group(theme).children(
                            [
                                ("System", ThemeMode::System),
                                ("Light", ThemeMode::Light),
                                ("Dark", ThemeMode::Dark),
                                ("OLED", ThemeMode::OledDark),
                                ("Off-White", ThemeMode::OffWhite),
                                ("Carbon", ThemeMode::Carbon),
                                ("Charcoal", ThemeMode::Charcoal),
                            ]
                            .into_iter()
                            .map(|(label, mode)| {
                                let active = cfg.theme == mode;
                                let id = SharedString::from(format!("theme-{label}"));
                                self.focusable_chip(
                                    id.clone(),
                                    segment(theme, id, label, active),
                                    active,
                                    theme,
                                    window,
                                    cx,
                                    move |this, _, cx| {
                                        this.custom_bg_input.update(cx, |input, cx| {
                                            input.set_text(String::new(), cx);
                                        });
                                        this.shared.update_config(|c| {
                                            c.theme = mode;
                                            c.custom_bg_hex = None;
                                        });
                                        this.apply_appearance(cx);
                                    },
                                )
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
                            .children(ACCENT_CHOICES.into_iter().map(|(label, accent)| {
                                let active =
                                    cfg.custom_accent_hex.is_none() && cfg.accent == accent;
                                let id = SharedString::from(format!("accent-{label}"));
                                self.focusable_chip(
                                    id,
                                    accent_swatch(theme, label, accent, cfg.contrast, active),
                                    false,
                                    theme,
                                    window,
                                    cx,
                                    move |this, _, cx| {
                                        this.custom_accent_input.update(cx, |input, cx| {
                                            input.set_text(String::new(), cx);
                                        });
                                        this.appearance_hex_error = None;
                                        this.shared.update_config(|c| {
                                            c.accent = accent;
                                            c.custom_accent_hex = None;
                                        });
                                        this.apply_appearance(cx);
                                    },
                                )
                            }))
                            .child(
                                div()
                                    .w(px(58.0))
                                    .pl_1()
                                    .text_size(px(13.0))
                                    .text_color(theme.text_muted)
                                    .child(
                                        cfg.custom_accent_hex.clone().unwrap_or_else(|| {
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
                            .child(self.focusable_chip(
                                "apply-hex-accent",
                                action_chip(theme, "apply-hex-accent", "Apply", false),
                                false,
                                theme,
                                window,
                                cx,
                                |this, _, cx| this.apply_custom_hex_inputs(cx),
                            ))
                            .when(cfg.custom_accent_hex.is_some(), |el| {
                                el.child(self.focusable_chip(
                                    "clear-hex-accent",
                                    action_chip(theme, "clear-hex-accent", "Reset", false),
                                    false,
                                    theme,
                                    window,
                                    cx,
                                    |this, _, cx| {
                                        this.custom_accent_input.update(cx, |input, cx| {
                                            input.set_text(String::new(), cx)
                                        });
                                        this.appearance_hex_error = None;
                                        this.shared.update_config(|c| {
                                            c.custom_accent_hex = None;
                                        });
                                        this.apply_appearance(cx);
                                    },
                                ))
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
                            .child(self.focusable_chip(
                                "apply-hex-bg",
                                action_chip(theme, "apply-hex-bg", "Apply", false),
                                false,
                                theme,
                                window,
                                cx,
                                |this, _, cx| this.apply_custom_hex_inputs(cx),
                            ))
                            .when(cfg.custom_bg_hex.is_some(), |el| {
                                el.child(self.focusable_chip(
                                    "clear-hex-bg",
                                    action_chip(theme, "clear-hex-bg", "Reset", false),
                                    false,
                                    theme,
                                    window,
                                    cx,
                                    |this, _, cx| {
                                        this.custom_bg_input.update(cx, |input, cx| {
                                            input.set_text(String::new(), cx);
                                        });
                                        this.appearance_hex_error = None;
                                        this.shared.update_config(|c| {
                                            c.custom_bg_hex = None;
                                        });
                                        this.apply_appearance(cx);
                                    },
                                ))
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
                        segmented_group(theme).children(
                            [
                                ("Default", ContrastMode::Default),
                                ("Strong", ContrastMode::Strong),
                            ]
                            .into_iter()
                            .map(|(label, mode)| {
                                let active = cfg.contrast == mode;
                                let id = SharedString::from(format!("contrast-{label}"));
                                self.focusable_chip(
                                    id.clone(),
                                    segment(theme, id, label, active),
                                    active,
                                    theme,
                                    window,
                                    cx,
                                    move |this, _, cx| {
                                        this.shared.update_config(|c| c.contrast = mode);
                                        this.apply_appearance(cx);
                                    },
                                )
                            }),
                        ),
                    ))
                    .child(appearance_row(
                        theme,
                        "Windows Accent",
                        segmented_group(theme).children(
                            [("Off", false), ("Follow Windows", true)].into_iter().map(
                                |(label, on)| {
                                    let active = cfg.use_windows_accent == on;
                                    let id = SharedString::from(format!("win-accent-{label}"));
                                    self.focusable_chip(
                                        id.clone(),
                                        segment(theme, id, label, active),
                                        active,
                                        theme,
                                        window,
                                        cx,
                                        move |this, _, cx| {
                                            this.shared
                                                .update_config(|c| c.use_windows_accent = on);
                                            this.apply_appearance(cx);
                                        },
                                    )
                                },
                            ),
                        ),
                    ))
                    .child(appearance_row(
                        theme,
                        "Window Material",
                        segmented_group(theme).children(
                            [
                                ("Solid", MiniBackdrop::None),
                                ("Mica", MiniBackdrop::Mica),
                                ("Acrylic", MiniBackdrop::Acrylic),
                            ]
                            .into_iter()
                            .map(|(label, mat)| {
                                let active = cfg.main_backdrop == mat;
                                let id = SharedString::from(format!("main-bd-{label}"));
                                self.focusable_chip(
                                    id.clone(),
                                    segment(theme, id, label, active),
                                    active,
                                    theme,
                                    window,
                                    cx,
                                    move |this, _, cx| {
                                        this.shared.update_config(|c| c.main_backdrop = mat);
                                        this.apply_appearance(cx);
                                    },
                                )
                            }),
                        ),
                    ))
                    .child(appearance_row(
                        theme,
                        "Density",
                        segmented_group(theme).children(
                            [
                                ("Comfortable", crate::config::Density::Comfortable),
                                ("Compact", crate::config::Density::Compact),
                            ]
                            .into_iter()
                            .map(|(label, density)| {
                                let active = cfg.density == density;
                                let id = SharedString::from(format!("density-{label}"));
                                self.focusable_chip(
                                    id.clone(),
                                    segment(theme, id, label, active),
                                    active,
                                    theme,
                                    window,
                                    cx,
                                    move |this, _, cx| {
                                        this.shared.update_config(|c| c.density = density);
                                        cx.notify();
                                    },
                                )
                            }),
                        ),
                    ))
                    .child(appearance_row(
                        theme,
                        "Mini Backdrop",
                        segmented_group(theme).children(
                            [
                                ("Standard", MiniBackdrop::None),
                                ("Acrylic", MiniBackdrop::Acrylic),
                                ("Mica", MiniBackdrop::Mica),
                            ]
                            .into_iter()
                            .map(|(label, mat)| {
                                let active = cfg.mini_backdrop == mat;
                                let id = SharedString::from(format!("mini-bd-{label}"));
                                self.focusable_chip(
                                    id.clone(),
                                    segment(theme, id, label, active),
                                    active,
                                    theme,
                                    window,
                                    cx,
                                    move |this, _, cx| {
                                        this.shared.update_config(|c| c.mini_backdrop = mat);
                                        cx.notify();
                                    },
                                )
                            }),
                        ),
                    ))
                    .child(appearance_row(
                        theme,
                        "Mini Auto-Collapse (Pill)",
                        div().flex().justify_end().child(self.focusable_chip(
                            "toggle-mini-pill",
                            action_chip(
                                theme,
                                "toggle-mini-pill",
                                if cfg.mini_auto_collapse { "On" } else { "Off" },
                                cfg.mini_auto_collapse,
                            ),
                            cfg.mini_auto_collapse,
                            theme,
                            window,
                            cx,
                            |this, _, cx| {
                                let next = !this.shared.config_arc().mini_auto_collapse;
                                this.shared.update_config(|c| c.mini_auto_collapse = next);
                                cx.notify();
                            },
                        )),
                    ))
                    .child(appearance_row(
                        theme,
                        "Segment progress",
                        div().flex().justify_end().child(self.focusable_chip(
                            "toggle-segment-progress",
                            action_chip(
                                theme,
                                "toggle-segment-progress",
                                if cfg.show_segment_progress {
                                    "On"
                                } else {
                                    "Off"
                                },
                                cfg.show_segment_progress,
                            ),
                            cfg.show_segment_progress,
                            theme,
                            window,
                            cx,
                            |this, _, cx| {
                                let next = !this.shared.config_arc().show_segment_progress;
                                this.shared
                                    .update_config(|c| c.show_segment_progress = next);
                                cx.notify();
                            },
                        )),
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
                            .child(self.focusable_chip(
                                "apply-proxy",
                                action_chip(theme, "apply-proxy", "Apply", false),
                                false,
                                theme,
                                window,
                                cx,
                                |this, _, cx| this.apply_proxy_input(cx),
                            ))
                            .when(cfg.proxy_url.is_some(), |el| {
                                el.child(self.focusable_chip(
                                    "clear-proxy",
                                    action_chip(theme, "clear-proxy", "Clear", false),
                                    false,
                                    theme,
                                    window,
                                    cx,
                                    |this, _, cx| {
                                        this.proxy_input.update(cx, |i, cx| {
                                            i.set_text(String::new(), cx);
                                        });
                                        this.apply_proxy_input(cx);
                                    },
                                ))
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
            )
    }
}

#[cfg(test)]
mod tests {
    use super::same_hex_color;

    #[test]
    fn preset_hex_comparison_ignores_case() {
        assert!(same_hex_color(Some("#F4F6F8"), Some("#f4f6f8")));
        assert!(same_hex_color(None, None));
        assert!(!same_hex_color(Some("#F4F6F8"), None));
        assert!(!same_hex_color(Some("#F4F6F8"), Some("#0B0B14")));
    }
}
