//! Reusable settings-panel building blocks shared by the section cards.

use super::*;
use crate::ui::theme::metrics;

pub(crate) fn section_card(theme: ThemeTokens, title: &str, id: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        // Cards live in a scrolling flex column; without this they shrink to
        // fit the viewport and clip their rows (Appearance, Startup).
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded(metrics::RADIUS_XL)
        .bg(theme.surface_alt)
        .border_1()
        .border_color(theme.hairline)
        .child(
            div()
                .text_size(metrics::TEXT_TITLE)
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.text_primary)
                .child(title.to_string()),
        )
}

/// Track that holds [`segment`]s as one connected control (Fluent-style segmented button).
pub(crate) fn segmented_group(theme: ThemeTokens) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .gap(px(2.0))
        .p(px(3.0))
        .rounded(metrics::RADIUS_LG)
        .bg(if theme.is_dark { theme.bg } else { theme.surface_hover })
}

/// One option inside a [`segmented_group`]. The transparent border is where the keyboard focus
/// ring is drawn, so it must stay.
pub(crate) fn segment(
    theme: ThemeTokens,
    id: impl Into<gpui::ElementId>,
    label: &str,
    active: bool,
) -> gpui::Stateful<gpui::Div> {
    let active_bg = if theme.is_dark { theme.surface_hover } else { theme.bg };
    div()
        .id(id)
        .h(px(28.0))
        .px_3()
        .flex()
        .items_center()
        .rounded(metrics::RADIUS_MD)
        .border_1()
        .border_color(gpui::transparent_black())
        .bg(if active { active_bg } else { gpui::transparent_black() })
        .text_size(metrics::TEXT_BODY)
        .text_color(if active { theme.text_primary } else { theme.text_muted })
        .when(active, |el| el.font_weight(gpui::FontWeight::SEMIBOLD))
        .cursor_pointer()
        .hover(move |s| s.bg(active_bg).text_color(theme.text_primary))
        .child(label.to_string())
}

/// Preset card with a miniature of the window in that preset's own colours.
pub(crate) fn preset_tile(
    theme: ThemeTokens,
    id: impl Into<gpui::ElementId>,
    preset: &AppearancePreset,
    active: bool,
) -> gpui::Stateful<gpui::Div> {
    let p = ThemeTokens::resolve_with_custom(
        preset.theme,
        preset.accent,
        preset.contrast,
        None,
        preset.custom_bg_hex,
    );
    let bar = |width: f32, color: gpui::Hsla| {
        div().h(px(3.0)).w(gpui::relative(width)).rounded(px(2.0)).bg(color)
    };
    div()
        .id(id)
        .w(px(124.0))
        .flex()
        .flex_col()
        .gap_1p5()
        .p(px(5.0))
        .rounded(metrics::RADIUS_XL)
        .bg(theme.surface)
        .border_2()
        .border_color(if active { theme.accent } else { theme.hairline })
        .cursor_pointer()
        .hover(move |s| s.border_color(if active { theme.accent } else { theme.control_border }))
        .child(
            div()
                .h(px(56.0))
                .flex()
                .flex_col()
                .gap_1()
                .p(px(5.0))
                .rounded(metrics::RADIUS_LG)
                .bg(p.bg)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(div().size(px(8.0)).rounded(px(2.0)).bg(p.accent))
                        .child(div().flex_1().h(px(6.0)).rounded(px(3.0)).bg(p.surface_alt)),
                )
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p(px(5.0))
                        .rounded(metrics::RADIUS_MD)
                        .bg(p.surface_alt)
                        .child(bar(0.7, p.accent))
                        .child(bar(0.45, p.surface_hover))
                        .child(bar(0.58, p.surface_hover)),
                ),
        )
        .child(
            div()
                .px_0p5()
                .text_size(metrics::TEXT_CAPTION)
                .text_color(if active { theme.text_primary } else { theme.text_muted })
                .when(active, |el| el.font_weight(gpui::FontWeight::SEMIBOLD))
                .child(preset.label),
        )
}

pub(crate) fn action_chip(
    theme: ThemeTokens,
    id: impl Into<gpui::ElementId>,
    label: &str,
    active: bool,
) -> gpui::Stateful<gpui::Div> {
    let active_hover = theme
        .accent
        .opacity(if theme.is_dark { 0.34 } else { 0.28 });
    div()
        .id(id)
        .px_2p5()
        .py_1()
        .rounded_sm()
        .border_1()
        .border_color(if active { theme.accent } else { theme.control_border })
        .bg(if active {
            theme.selection_bg
        } else {
            theme.surface
        })
        .text_size(px(13.0))
        .when(active, |el| el.font_weight(gpui::FontWeight::SEMIBOLD))
        .text_color(if active {
            theme.accent_text
        } else {
            theme.text_primary
        })
        .cursor_pointer()
        .hover(move |s| {
            s.bg(if active {
                active_hover
            } else {
                theme.surface_hover
            })
        })
        .active(|s| s.bg(active_hover).border_color(theme.accent))
        .child(label.to_string())
}

pub(crate) const ACCENT_CHOICES: [(&str, AccentColor); 10] = [
    ("Sky", AccentColor::Sky),
    ("Cyan", AccentColor::Cyan),
    ("Indigo", AccentColor::Indigo),
    ("Emerald", AccentColor::Emerald),
    ("Violet", AccentColor::Violet),
    ("Rose", AccentColor::Rose),
    ("Crimson", AccentColor::Crimson),
    ("Amber", AccentColor::Amber),
    ("Orange", AccentColor::Orange),
    ("Mono", AccentColor::Mono),
];

pub(crate) struct AppearancePreset {
    pub(crate) label: &'static str,
    pub(crate) theme: ThemeMode,
    pub(crate) accent: AccentColor,
    pub(crate) contrast: ContrastMode,
    pub(crate) custom_bg_hex: Option<&'static str>,
}

pub(crate) const APPEARANCE_PRESETS: [AppearancePreset; 7] = [
    AppearancePreset {
        label: "Graphite",
        theme: ThemeMode::Dark,
        accent: AccentColor::Sky,
        contrast: ContrastMode::Default,
        custom_bg_hex: None,
    },
    AppearancePreset {
        label: "Soft Paper",
        theme: ThemeMode::Light,
        accent: AccentColor::Sky,
        contrast: ContrastMode::Default,
        custom_bg_hex: Some("#f4f6f8"),
    },
    AppearancePreset {
        label: "OLED Cyan",
        theme: ThemeMode::OledDark,
        accent: AccentColor::Cyan,
        contrast: ContrastMode::Default,
        custom_bg_hex: None,
    },
    AppearancePreset {
        label: "Midnight Violet",
        theme: ThemeMode::OledDark,
        accent: AccentColor::Violet,
        contrast: ContrastMode::Default,
        custom_bg_hex: Some("#0B0B14"),
    },
    AppearancePreset {
        label: "Nordic Slate",
        theme: ThemeMode::OledDark,
        accent: AccentColor::Sky,
        contrast: ContrastMode::Default,
        custom_bg_hex: Some("#0F172A"),
    },
    AppearancePreset {
        label: "Daylight Sky",
        theme: ThemeMode::Light,
        accent: AccentColor::Sky,
        contrast: ContrastMode::Default,
        custom_bg_hex: None,
    },
    AppearancePreset {
        label: "High-Contrast Amber",
        theme: ThemeMode::OledDark,
        accent: AccentColor::Amber,
        contrast: ContrastMode::Strong,
        custom_bg_hex: None,
    },
];

pub(crate) fn accent_label(accent: AccentColor) -> &'static str {
    ACCENT_CHOICES
        .iter()
        .find(|(_, a)| *a == accent)
        .map_or("", |(label, _)| label)
}

/// One settings row: muted label on the left, control on the right (wraps below the label when
/// the window is narrow).
pub(crate) fn appearance_row(
    theme: ThemeTokens,
    label: &str,
    control: impl IntoElement,
) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x_3()
        .gap_y_1()
        .child(
            div()
                .w(px(132.0))
                .flex_none()
                .text_size(px(13.0))
                .text_color(theme.text_muted)
                .child(label.to_string()),
        )
        .child(div().flex_1().min_w_0().flex().justify_end().child(control))
}

/// Round colour swatch. The swatch shows the accent as it looks in the current brightness; the
/// selected one gets a ring in the text colour and a check mark, so selection is not colour-only.
pub(crate) fn accent_swatch(
    theme: ThemeTokens,
    label: &'static str,
    accent: AccentColor,
    contrast: ContrastMode,
    selected: bool,
) -> gpui::Stateful<gpui::Div> {
    let preview = ThemeTokens::resolve_for(theme.is_dark, accent, contrast);
    div()
        .id(SharedString::from(format!("accent-{label}")))
        .w(px(28.0))
        .h(px(28.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_2()
        .border_color(if selected {
            theme.text_primary
        } else {
            gpui::transparent_black()
        })
        .cursor_pointer()
        .hover(|s| s.border_color(if selected { theme.text_primary } else { theme.border }))
        .child(
            div()
                .w(px(20.0))
                .h(px(20.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(preview.accent)
                .text_color(preview.on_accent)
                .text_size(px(13.0))
                .font_weight(gpui::FontWeight::BOLD)
                .when(selected, |el| el.child("✓")),
        )
}
