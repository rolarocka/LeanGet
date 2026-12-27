use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gpui::{Hsla, rgb};

use crate::config::{AccentColor, Config, ContrastMode, MiniBackdrop, ThemeMode, parse_hex_rgb};
use crate::ui::TtlCache;

/// Neutral surface family. `Graphite` uses tonal dark steps; `Oled` keeps a pure black base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Palette {
    Light,
    Graphite,
    Oled,
}

/// Shared size scale so views stop hard-coding ad-hoc radii and text sizes.
pub mod metrics {
    use gpui::{Pixels, px};

    pub const RADIUS_SM: Pixels = px(4.0);
    pub const RADIUS_MD: Pixels = px(6.0);
    pub const RADIUS_LG: Pixels = px(8.0);
    pub const RADIUS_XL: Pixels = px(10.0);

    pub const TEXT_CAPTION: Pixels = px(12.0);
    pub const TEXT_BODY: Pixels = px(13.0);
    pub const TEXT_TITLE: Pixels = px(14.0);
    pub const TEXT_HEADING: Pixels = px(20.0);
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeTokens {
    pub is_dark: bool,
    pub bg: Hsla,
    /// Root fill of the main window; `bg` with reduced alpha when a backdrop material is active.
    pub window_bg: Hsla,
    pub surface: Hsla,
    pub surface_alt: Hsla,
    pub surface_hover: Hsla,
    pub border: Hsla,
    /// Low-contrast separator for same-tone areas (cards, rows); depth comes from surface steps.
    pub hairline: Hsla,
    pub text_primary: Hsla,
    pub text_muted: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    /// Accent step that stays readable as small text on `bg`/`surface` (WCAG AA).
    pub accent_text: Hsla,
    /// Border for interactive controls (inputs/chips); stronger than the decorative hairline.
    pub control_border: Hsla,
    /// Text/icon colour that stays readable on a solid `accent` or `accent_hover` fill.
    pub on_accent: Hsla,
    /// Dedicated fill/hover/text for solid primary CTA buttons (always high-contrast, never harsh neon).
    pub primary_bg: Hsla,
    pub primary_hover: Hsla,
    pub primary_fg: Hsla,
    /// Status colours, also used as text on `bg`/`surface`/`surface_alt`; lifted to >= 4.5:1
    /// against all three during resolution (preset hues unchanged where they already pass).
    pub success: Hsla,
    pub warning: Hsla,
    pub danger: Hsla,
    pub progress_track: Hsla,
    pub selection_bg: Hsla,
}

/// Base `(accent, accent_hover)` colours per accent family. Light values are the darker 600/700
/// steps so accent text and borders stay legible on white; dark values are the lighter 400/500
/// steps. Emerald, Rose and Amber are shifted away from the fixed success, danger and warning
/// colours so a "downloading" accent is never the same hue as "completed", "failed" or "paused".
fn accent_hexes(accent: AccentColor, is_dark: bool) -> (u32, u32) {
    match (accent, is_dark) {
        (AccentColor::Sky, true) => (0x38bdf8, 0x7dd3fc),
        (AccentColor::Sky, false) => (0x006cbe, 0x0078d4),
        (AccentColor::Cyan, true) => (0x22d3ee, 0x67e8f9),
        (AccentColor::Cyan, false) => (0x155e75, 0x0e7490),
        (AccentColor::Indigo, true) => (0x818cf8, 0xa5b4fc),
        (AccentColor::Indigo, false) => (0x4338ca, 0x4f46e5),
        (AccentColor::Emerald, true) => (0x10b981, 0x34d399),
        (AccentColor::Emerald, false) => (0x065f46, 0x047857),
        (AccentColor::Violet, true) => (0xa78bfa, 0xc4b5fd),
        (AccentColor::Violet, false) => (0x6d28d9, 0x7c3aed),
        (AccentColor::Rose, true) => (0xf472b6, 0xf9a8d4),
        (AccentColor::Rose, false) => (0xbe185d, 0xdb2777),
        (AccentColor::Crimson, true) => (0xfb7185, 0xfda4af),
        (AccentColor::Crimson, false) => (0xbe123c, 0xe11d48),
        (AccentColor::Amber, true) => (0xf59e0b, 0xfbbf24),
        (AccentColor::Amber, false) => (0xa14207, 0xb45309),
        (AccentColor::Orange, true) => (0xfb923c, 0xfdba74),
        (AccentColor::Orange, false) => (0x9a3412, 0xc2410c),
        (AccentColor::Mono, true) => (0xe4e4e7, 0xffffff),
        (AccentColor::Mono, false) => (0x27272a, 0x3f3f46),
    }
}

/// Rich, non-glaring `(bg, hover)` fill colours for solid primary CTA buttons (`white` text ≥ 4.5:1).
fn primary_button_hexes(accent: AccentColor, is_dark: bool) -> (u32, u32) {
    match accent {
        AccentColor::Mono => {
            if is_dark {
                (0x3f3f46, 0x52525b)
            } else {
                (0x27272a, 0x3f3f46)
            }
        }
        other => accent_hexes(other, false),
    }
}

/// Adjusts `hex` brightness towards white (if `target_white`) or black by `amount` (`0..=1`).
fn shift_hex(hex: u32, target_white: bool, amount: f64) -> u32 {
    let mix = |c: u32| -> u32 {
        let cf = f64::from(c);
        let dst = if target_white { 255.0 } else { 0.0 };
        (cf + (dst - cf) * amount).round().clamp(0.0, 255.0) as u32
    };
    let r = mix((hex >> 16) & 0xff);
    let g = mix((hex >> 8) & 0xff);
    let b = mix(hex & 0xff);
    (r << 16) | (g << 8) | b
}

/// WCAG relative luminance of an `0xRRGGBB` colour.
fn hex_luminance(hex: u32) -> f64 {
    let channel = |shift: u32| {
        let c = f64::from((hex >> shift) & 0xff) / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

/// WCAG contrast ratio between two `0xRRGGBB` colours (1.0 ..= 21.0).
fn hex_contrast(a: u32, b: u32) -> f64 {
    let (la, lb) = (hex_luminance(a), hex_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Black or white, whichever reads better on `fill`.
fn on_accent_hex(fill: u32) -> u32 {
    if hex_contrast(fill, 0x000000) >= hex_contrast(fill, 0xffffff) {
        0x000000
    } else {
        0xffffff
    }
}

/// Neutral colours that depend on theme brightness and the contrast setting.
struct Neutrals {
    border: u32,
    text_primary: u32,
    text_muted: u32,
    progress_track: u32,
}

fn neutrals(is_dark: bool, contrast: ContrastMode) -> Neutrals {
    match (is_dark, contrast) {
        (true, ContrastMode::Default) => Neutrals {
            border: 0x26262c,
            text_primary: 0xf5f5f7,
            text_muted: 0x9aa3b2,
            progress_track: 0x1f242c,
        },
        (true, ContrastMode::Strong) => Neutrals {
            border: 0x5c5c68,
            text_primary: 0xffffff,
            text_muted: 0xc4c4ce,
            progress_track: 0x38404c,
        },
        (false, ContrastMode::Default) => Neutrals {
            border: 0xd4d4d8,
            text_primary: 0x0f172a,
            text_muted: 0x5b6574,
            progress_track: 0xe2e8f0,
        },
        (false, ContrastMode::Strong) => Neutrals {
            border: 0x85858f,
            text_primary: 0x020617,
            text_muted: 0x334155,
            progress_track: 0xc3cdda,
        },
    }
}

/// Nudges `fg` towards white (dark themes) or black (light themes) until it reaches `min` contrast
/// against every colour in `bgs`. Custom backgrounds can otherwise make fixed text tokens fail AA.
fn ensure_contrast_hex(mut fg: u32, bgs: &[u32], min: f64, toward_white: bool) -> u32 {
    let worst = |color: u32| {
        bgs.iter()
            .map(|&bg| hex_contrast(color, bg))
            .fold(f64::INFINITY, f64::min)
    };
    for _ in 0..60 {
        if worst(fg) >= min {
            break;
        }
        let next = shift_hex(fg, toward_white, 0.06);
        if next == fg {
            break;
        }
        fg = next;
    }
    fg
}

impl ThemeTokens {
    /// Resolves all theme tokens from `Config`, including optional custom `#RRGGBB` overrides.
    pub fn from_config(cfg: &Config) -> Self {
        let windows_hex = cfg
            .use_windows_accent
            .then(windows_accent)
            .flatten()
            .map(|rgb| format!("#{rgb:06x}"));
        let accent_hex = windows_hex.as_deref().or(cfg.custom_accent_hex.as_deref());
        let mut t = Self::resolve_with_custom(
            cfg.theme,
            cfg.accent,
            cfg.contrast,
            accent_hex,
            cfg.custom_bg_hex.as_deref(),
        );
        t.window_bg = t.bg.opacity(backdrop_alpha(cfg.main_backdrop));
        t
    }

    /// Resolves the tokens for the configured mode. `System` follows Windows (cached registry read).
    pub fn resolve(mode: ThemeMode, accent: AccentColor, contrast: ContrastMode) -> Self {
        Self::resolve_with_custom(mode, accent, contrast, None, None)
    }

    pub fn resolve_with_custom(
        mode: ThemeMode,
        accent: AccentColor,
        contrast: ContrastMode,
        custom_accent_hex: Option<&str>,
        custom_bg_hex: Option<&str>,
    ) -> Self {
        // A user-entered background wins over a preset's own base colour.
        let custom_bg = custom_bg_hex
            .and_then(parse_hex_rgb)
            .or_else(|| mode.preset_bg());
        let palette = if let Some(bg_hex) = custom_bg {
            if hex_luminance(bg_hex) < 0.18 {
                Palette::Graphite
            } else {
                Palette::Light
            }
        } else {
            match mode {
                ThemeMode::System if detect_system_dark_mode() => Palette::Graphite,
                // Presets always carry a base colour (handled above); these arms only keep the
                // match exhaustive.
                ThemeMode::System | ThemeMode::Light | ThemeMode::OffWhite => Palette::Light,
                ThemeMode::Dark | ThemeMode::Carbon | ThemeMode::Charcoal => Palette::Graphite,
                ThemeMode::OledDark => Palette::Oled,
            }
        };
        Self::resolve_palette_with_custom(
            palette,
            accent,
            contrast,
            custom_accent_hex.and_then(parse_hex_rgb),
            custom_bg,
        )
    }

    /// Pure token table for an already-decided brightness.
    /// `true` maps to the OLED palette, matching [`ThemeMode::OledDark`].
    pub fn resolve_for(is_dark: bool, accent: AccentColor, contrast: ContrastMode) -> Self {
        let palette = if is_dark {
            Palette::Oled
        } else {
            Palette::Light
        };
        Self::resolve_palette(palette, accent, contrast)
    }

    /// Pure token table for an explicit surface palette.
    pub fn resolve_palette(palette: Palette, accent: AccentColor, contrast: ContrastMode) -> Self {
        Self::resolve_palette_with_custom(palette, accent, contrast, None, None)
    }

    fn resolve_palette_with_custom(
        palette: Palette,
        accent: AccentColor,
        contrast: ContrastMode,
        custom_accent: Option<u32>,
        custom_bg: Option<u32>,
    ) -> Self {
        let is_dark = palette != Palette::Light;
        let (accent_hex, hover_hex) = match custom_accent {
            Some(hex) => (hex, shift_hex(hex, true, 0.18)),
            None => accent_hexes(accent, is_dark),
        };
        let n = neutrals(is_dark, contrast);

        let (bg_hex, surface_hex, surface_alt_hex, surface_hover_hex) = match custom_bg {
            Some(bg) => (
                bg,
                shift_hex(bg, is_dark, 0.05),
                shift_hex(bg, is_dark, 0.09),
                shift_hex(bg, is_dark, 0.14),
            ),
            None => match palette {
                Palette::Oled => (0x000000, 0x0d0d0f, 0x141418, 0x1c1c22),
                Palette::Graphite => (0x0e1014, 0x161920, 0x1e222b, 0x262b36),
                Palette::Light => (0xffffff, 0xf8fafc, 0xf1f5f9, 0xe2e8f0),
            },
        };
        let hairline: Hsla = if is_dark {
            gpui::white().opacity(0.07)
        } else {
            gpui::black().opacity(0.08)
        };

        // Custom backgrounds bypass the fixed neutral table, so re-derive the tokens whose
        // contrast would otherwise silently drop below the baseline (e.g. #151515).
        // Custom and Windows accents are arbitrary; lift them to the 3:1 UI-contrast floor the
        // built-in families already meet (e.g. a dark Windows blue on a graphite base).
        let (accent_hex, hover_hex) = if custom_accent.is_some() {
            let lifted = ensure_contrast_hex(accent_hex, &[bg_hex], 3.0, is_dark);
            (lifted, shift_hex(lifted, true, 0.18))
        } else {
            (accent_hex, hover_hex)
        };
        let selection: Hsla = rgb(accent_hex).into();
        let selection_bg = selection.opacity(if is_dark { 0.25 } else { 0.20 });

        let canvas = [bg_hex, surface_hex, surface_alt_hex];
        let text_primary_hex = ensure_contrast_hex(n.text_primary, &canvas, 4.5, is_dark);
        let text_muted_hex = ensure_contrast_hex(n.text_muted, &canvas, 4.5, is_dark);
        let progress_track_hex =
            ensure_contrast_hex(n.progress_track, &[surface_hex], 1.2, is_dark);
        let control_border_hex =
            ensure_contrast_hex(n.border, &[surface_hex, surface_alt_hex], 2.0, is_dark);
        let accent_text_hex = ensure_contrast_hex(accent_hex, &canvas, 4.5, is_dark);
        // Status colours double as small text (badges, hash chip, error labels), so they get
        // the same AA lift as the text tokens; on the preset bases they already pass and the
        // lift is a no-op.
        let success_hex = ensure_contrast_hex(
            if is_dark { 0x34d399 } else { 0x1a7f37 },
            &canvas,
            4.5,
            is_dark,
        );
        let warning_hex = ensure_contrast_hex(
            if is_dark { 0xfbbf24 } else { 0x8a5a00 },
            &canvas,
            4.5,
            is_dark,
        );
        let danger_hex = ensure_contrast_hex(
            if is_dark { 0xf87171 } else { 0xcf222e },
            &canvas,
            4.5,
            is_dark,
        );
        let (primary_bg_hex, primary_hover_hex) = match custom_accent {
            Some(hex) => (hex, shift_hex(hex, true, 0.18)),
            None => primary_button_hexes(accent, is_dark),
        };
        let primary_fg_hex = on_accent_hex(primary_bg_hex);

        Self {
            is_dark,
            bg: rgb(bg_hex).into(),
            window_bg: rgb(bg_hex).into(),
            surface: rgb(surface_hex).into(),
            surface_alt: rgb(surface_alt_hex).into(),
            surface_hover: rgb(surface_hover_hex).into(),
            border: rgb(n.border).into(),
            hairline,
            text_primary: rgb(text_primary_hex).into(),
            text_muted: rgb(text_muted_hex).into(),
            accent: rgb(accent_hex).into(),
            accent_hover: rgb(hover_hex).into(),
            accent_text: rgb(accent_text_hex).into(),
            control_border: rgb(control_border_hex).into(),
            on_accent: rgb(on_accent_hex(accent_hex)).into(),
            primary_bg: rgb(primary_bg_hex).into(),
            primary_hover: rgb(primary_hover_hex).into(),
            primary_fg: rgb(primary_fg_hex).into(),
            success: rgb(success_hex).into(),
            warning: rgb(warning_hex).into(),
            danger: rgb(danger_hex).into(),
            progress_track: rgb(progress_track_hex).into(),
            selection_bg,
        }
    }
}

/// Per-window cache for the resolved theme (P-10): `ThemeTokens::from_config` runs six
/// contrast loops with `powf` per call and every render used to recompute them. The cache holds
/// the config `Arc` it was built from, so pointer equality cannot match a recycled allocation
/// (the held `Arc` keeps that allocation alive) and matches the cache invalidation done by
/// `SharedAppContext::update_config`, paired with the Windows dark-mode and accent revisions.
#[derive(Debug, Default)]
pub(crate) struct ThemeCache {
    config: Option<Arc<Config>>,
    dark_revision: u64,
    accent_revision: u64,
    tokens: Option<ThemeTokens>,
}

impl ThemeCache {
    pub(crate) fn get(&mut self, cfg: &Arc<Config>) -> ThemeTokens {
        let dark = crate::io::win32_window::system_dark_mode_revision();
        let accent = crate::io::win32_window::windows_accent_revision();
        if self.dark_revision == dark
            && self.accent_revision == accent
            && let (Some(cached), Some(tokens)) = (self.config.as_ref(), self.tokens)
            && Arc::ptr_eq(cached, cfg)
        {
            return tokens;
        }
        let tokens = ThemeTokens::from_config(cfg);
        self.config = Some(Arc::clone(cfg));
        self.dark_revision = dark;
        self.accent_revision = accent;
        self.tokens = Some(tokens);
        tokens
    }
}

/// Fallback freshness bound for the theme registry caches. The normal refresh is driven by the
/// registry change watchers in [`crate::io::win32_window`], so this only matters if a watcher
/// thread could not start (for example under a restricted token).
const THEME_REGISTRY_FALLBACK_TTL: Duration = Duration::from_secs(30);

/// A [`TtlCache`] that also refreshes when the underlying registry key reports a change. Renders
/// run at up to ~20 Hz; without this every second spent in the theme cache still performed a
/// synchronous `RegGetValueW` on the UI thread.
struct RevisionedTtlCache<T> {
    cache: TtlCache<T>,
    revision: u64,
}

impl<T: Clone> RevisionedTtlCache<T> {
    const fn new(ttl: Duration) -> Self {
        Self {
            cache: TtlCache::new(ttl),
            revision: 0,
        }
    }

    fn get_or_refresh(&mut self, now: Instant, revision: u64, read: impl FnOnce() -> T) -> T {
        if self.revision != revision {
            self.cache.invalidate();
            self.revision = revision;
        }
        self.cache.get_or_refresh(now, read)
    }
}

static SYSTEM_DARK_MODE_CACHE: Mutex<RevisionedTtlCache<bool>> =
    Mutex::new(RevisionedTtlCache::new(THEME_REGISTRY_FALLBACK_TTL));

static WINDOWS_ACCENT_CACHE: Mutex<RevisionedTtlCache<Option<u32>>> =
    Mutex::new(RevisionedTtlCache::new(THEME_REGISTRY_FALLBACK_TTL));

/// Windows accent colour as `0xRRGGBB` (cached until the registry watcher reports a change).
fn windows_accent() -> Option<u32> {
    let revision = crate::io::win32_window::windows_accent_revision();
    let mut cache = WINDOWS_ACCENT_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    cache.get_or_refresh(
        Instant::now(),
        revision,
        crate::io::win32_window::read_windows_accent_rgb,
    )
}

/// Background alpha for the main window: lets a DWM Mica/Acrylic backdrop show through.
pub fn backdrop_alpha(backdrop: MiniBackdrop) -> f32 {
    match backdrop {
        MiniBackdrop::None => 1.0,
        MiniBackdrop::Mica => 0.80,
        MiniBackdrop::Acrylic => 0.65,
    }
}

/// Returns `true` when Windows Dark Mode is active (cached until the registry watcher reports a
/// change, with a slow fallback refresh).
pub fn detect_system_dark_mode() -> bool {
    let revision = crate::io::win32_window::system_dark_mode_revision();
    let mut cache = SYSTEM_DARK_MODE_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    cache.get_or_refresh(
        Instant::now(),
        revision,
        crate::io::win32_window::read_system_dark_mode,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCENTS: [AccentColor; 10] = [
        AccentColor::Sky,
        AccentColor::Cyan,
        AccentColor::Indigo,
        AccentColor::Emerald,
        AccentColor::Violet,
        AccentColor::Rose,
        AccentColor::Crimson,
        AccentColor::Amber,
        AccentColor::Orange,
        AccentColor::Mono,
    ];
    const CONTRASTS: [ContrastMode; 2] = [ContrastMode::Default, ContrastMode::Strong];

    #[test]
    fn theme_cache_reuses_tokens_for_the_same_config_and_refreshes_a_new_one() {
        let dark = Arc::new(Config {
            theme: ThemeMode::Dark,
            ..Config::default()
        });
        let mut cache = ThemeCache::default();
        let first = cache.get(&dark);
        let second = cache.get(&dark);
        assert_eq!(first, second, "same Arc must reuse the cached tokens");

        let light = Arc::new(Config {
            theme: ThemeMode::Light,
            ..Config::default()
        });
        let refreshed = cache.get(&light);
        assert!(
            !refreshed.is_dark,
            "a new config Arc must recompute the theme"
        );
        assert_ne!(first, refreshed);
    }

    /// Independent WCAG luminance computed from the resolved `Hsla` (not from the hex tables).
    fn luminance(color: Hsla) -> f64 {
        let rgba = color.to_rgb();
        let lin = |c: f32| {
            let c = f64::from(c);
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(rgba.r) + 0.7152 * lin(rgba.g) + 0.0722 * lin(rgba.b)
    }

    fn ratio(a: Hsla, b: Hsla) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn registry_cache_refreshes_when_the_watcher_revision_changes() {
        let mut cache = RevisionedTtlCache::new(Duration::from_secs(30));
        let start = Instant::now();
        let mut reads = 0;
        let first = cache.get_or_refresh(start, 0, || {
            reads += 1;
            10
        });
        let cached = cache.get_or_refresh(start + Duration::from_secs(1), 0, || {
            reads += 1;
            20
        });
        assert_eq!((first, cached, reads), (10, 10, 1));

        let changed = cache.get_or_refresh(start + Duration::from_secs(2), 1, || {
            reads += 1;
            30
        });
        assert_eq!((changed, reads), (30, 2));
    }

    #[test]
    fn luminance_helper_matches_known_values() {
        let black: Hsla = rgb(0x000000).into();
        let white: Hsla = rgb(0xffffff).into();
        assert!((ratio(black, white) - 21.0).abs() < 0.05);
        assert!((ratio(white, white) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn every_accent_and_contrast_resolves_in_both_brightnesses() {
        for is_dark in [false, true] {
            for contrast in CONTRASTS {
                let tokens: Vec<_> = ACCENTS
                    .iter()
                    .map(|&a| ThemeTokens::resolve_for(is_dark, a, contrast))
                    .collect();
                for (i, t) in tokens.iter().enumerate() {
                    assert_eq!(t.is_dark, is_dark);
                    assert!(t.selection_bg.a > 0.0 && t.selection_bg.a < 0.5);
                    for other in &tokens[i + 1..] {
                        assert_ne!(t.accent, other.accent, "accents must differ");
                        assert_ne!(t.accent_hover, other.accent_hover);
                        assert_ne!(t.selection_bg, other.selection_bg);
                    }
                }
            }
        }
    }

    #[test]
    fn mode_resolution_matches_pure_table_for_fixed_modes() {
        for accent in ACCENTS {
            for contrast in CONTRASTS {
                assert_eq!(
                    ThemeTokens::resolve(ThemeMode::Light, accent, contrast),
                    ThemeTokens::resolve_for(false, accent, contrast)
                );
                assert_eq!(
                    ThemeTokens::resolve(ThemeMode::OledDark, accent, contrast),
                    ThemeTokens::resolve_for(true, accent, contrast)
                );
            }
        }
    }

    #[test]
    fn accent_keeps_its_role_colours_readable() {
        for is_dark in [false, true] {
            for contrast in CONTRASTS {
                for accent in ACCENTS {
                    let t = ThemeTokens::resolve_for(is_dark, accent, contrast);
                    let label = format!("{accent:?} dark={is_dark} {contrast:?}");
                    assert!(ratio(t.accent, t.bg) >= 3.0, "accent vs bg: {label}");
                    assert!(
                        ratio(t.on_accent, t.accent) >= 4.5,
                        "label on accent: {label}"
                    );
                    assert!(
                        ratio(t.on_accent, t.accent_hover) >= 3.0,
                        "label on hover: {label}"
                    );
                    assert!(
                        ratio(t.primary_fg, t.primary_bg) >= 4.5,
                        "primary fg on bg: {label}"
                    );
                    assert!(
                        ratio(t.primary_fg, t.primary_hover) >= 4.5,
                        "primary fg on hover: {label}"
                    );
                    assert!(
                        ratio(t.progress_track, t.surface) >= 1.15,
                        "track visible: {label}"
                    );
                    assert!(
                        ratio(t.accent, t.progress_track) >= 2.0,
                        "fill vs track: {label}"
                    );
                }
            }
        }
    }

    #[test]
    fn strong_contrast_beats_default_for_text_and_borders() {
        for is_dark in [false, true] {
            for accent in ACCENTS {
                let d = ThemeTokens::resolve_for(is_dark, accent, ContrastMode::Default);
                let s = ThemeTokens::resolve_for(is_dark, accent, ContrastMode::Strong);
                let label = format!("{accent:?} dark={is_dark}");

                assert!(
                    ratio(s.border, s.bg) > ratio(d.border, d.bg) + 1.0,
                    "border: {label}"
                );
                assert!(
                    ratio(s.border, s.bg) >= 3.0,
                    "strong border >= 3:1: {label}"
                );
                assert!(
                    ratio(s.border, s.surface_alt) > ratio(d.border, d.surface_alt),
                    "border on card: {label}"
                );
                assert!(
                    ratio(s.text_muted, s.surface_alt) > ratio(d.text_muted, d.surface_alt),
                    "muted text on card: {label}"
                );
                assert!(
                    ratio(s.text_muted, s.surface_alt) >= 7.0,
                    "strong muted AAA: {label}"
                );
                assert!(
                    ratio(s.text_muted, s.bg) >= 7.0,
                    "strong muted on bg: {label}"
                );
                assert!(
                    ratio(s.text_primary, s.bg) >= ratio(d.text_primary, d.bg),
                    "primary text: {label}"
                );
                // Neutral surfaces are shared; only borders/text/track change.
                assert_eq!(s.bg, d.bg);
                assert_eq!(s.surface, d.surface);
                assert_eq!(s.accent, d.accent);
            }
        }
    }

    #[test]
    fn default_contrast_keeps_original_sky_palette() {
        let dark = ThemeTokens::resolve_for(true, AccentColor::Sky, ContrastMode::Default);
        assert_eq!(dark.accent, Hsla::from(rgb(0x38bdf8)));
        assert_eq!(dark.border, Hsla::from(rgb(0x26262c)));
        assert_eq!(dark.text_muted, Hsla::from(rgb(0x9aa3b2)));
        let light = ThemeTokens::resolve_for(false, AccentColor::Sky, ContrastMode::Default);
        assert_eq!(light.accent, Hsla::from(rgb(0x006cbe)));
        assert_eq!(light.on_accent, Hsla::from(rgb(0xffffff)));
    }

    #[test]
    fn text_tokens_meet_aa_on_every_surface() {
        for is_dark in [false, true] {
            for contrast in CONTRASTS {
                for accent in ACCENTS {
                    let t = ThemeTokens::resolve_for(is_dark, accent, contrast);
                    let label = format!("{accent:?} dark={is_dark} {contrast:?}");
                    for (name, fg) in [
                        ("primary", t.text_primary),
                        ("muted", t.text_muted),
                        ("accent_text", t.accent_text),
                    ] {
                        for (surface, bg) in [
                            ("bg", t.bg),
                            ("surface", t.surface),
                            ("surface_alt", t.surface_alt),
                        ] {
                            assert!(
                                ratio(fg, bg) >= 4.5,
                                "{name} on {surface}: {:.2} ({label})",
                                ratio(fg, bg)
                            );
                        }
                    }
                    assert!(
                        ratio(t.control_border, t.surface) >= 2.0,
                        "control border on surface: {:.2} ({label})",
                        ratio(t.control_border, t.surface)
                    );
                }
            }
        }
    }

    #[test]
    fn custom_backgrounds_keep_text_and_progress_visible() {
        // `#475569`/`#8A94A6` are mid-luminance: the fixed status hues fail AA on them
        // unlifted (danger vs `#475569` surface_alt is ~2.2:1), so the lift in
        // `resolve_palette_with_custom` is what makes the status asserts below pass.
        for bg in [
            "#151515", "#0B0B14", "#0F172A", "#1B1B1F", "#F6F7F9", "#FFFFFF", "#475569", "#8A94A6",
        ] {
            for is_dark_mode in [true, false] {
                let t = ThemeTokens::resolve_with_custom(
                    if is_dark_mode {
                        ThemeMode::OledDark
                    } else {
                        ThemeMode::Light
                    },
                    AccentColor::Sky,
                    ContrastMode::Default,
                    None,
                    Some(bg),
                );
                assert!(
                    ratio(t.text_muted, t.surface_alt) >= 4.5,
                    "muted on alt for {bg}: {:.2}",
                    ratio(t.text_muted, t.surface_alt)
                );
                assert!(
                    ratio(t.progress_track, t.surface) >= 1.18,
                    "track on surface for {bg}: {:.2}",
                    ratio(t.progress_track, t.surface)
                );
                assert!(
                    ratio(t.control_border, t.surface_alt) >= 2.0,
                    "control border on alt for {bg}: {:.2}",
                    ratio(t.control_border, t.surface_alt)
                );
                for (name, fg) in [
                    ("success", t.success),
                    ("warning", t.warning),
                    ("danger", t.danger),
                ] {
                    for (surface, bg_color) in [
                        ("bg", t.bg),
                        ("surface", t.surface),
                        ("surface_alt", t.surface_alt),
                    ] {
                        assert!(
                            ratio(fg, bg_color) >= 4.5,
                            "{name} on {surface} for {bg}: {:.2}",
                            ratio(fg, bg_color)
                        );
                    }
                }
            }
        }
        // The SHA chip renders `accent_text` as small text; a dark custom accent on a
        // mid-luminance custom background must still land at AA through that token.
        let t = ThemeTokens::resolve_with_custom(
            ThemeMode::OledDark,
            AccentColor::Sky,
            ContrastMode::Default,
            Some("#003E92"),
            Some("#475569"),
        );
        for (surface, bg_color) in [
            ("bg", t.bg),
            ("surface", t.surface),
            ("surface_alt", t.surface_alt),
        ] {
            assert!(
                ratio(t.accent_text, bg_color) >= 4.5,
                "custom accent_text on {surface}: {:.2}",
                ratio(t.accent_text, bg_color)
            );
            assert!(
                ratio(t.danger, bg_color) >= 4.5,
                "danger on {surface} with custom accent: {:.2}",
                ratio(t.danger, bg_color)
            );
        }
    }

    #[test]
    fn preset_themes_use_their_base_color_and_stay_readable() {
        let cases = [
            (ThemeMode::OffWhite, 0xF2F0EF_u32, false),
            (ThemeMode::Carbon, 0x151515, true),
            (ThemeMode::Charcoal, 0x202020, true),
        ];
        for (mode, base, dark) in cases {
            for contrast in [ContrastMode::Default, ContrastMode::Strong] {
                let t = ThemeTokens::resolve(mode, AccentColor::Sky, contrast);
                assert_eq!(t.is_dark, dark, "{mode:?} brightness");
                assert_eq!(t.bg, rgb(base).into(), "{mode:?} background");
                assert!(
                    ratio(t.text_primary, t.surface_alt) >= 4.5,
                    "{mode:?} primary text"
                );
                assert!(
                    ratio(t.text_muted, t.surface_alt) >= 4.5,
                    "{mode:?} muted text"
                );
                assert!(ratio(t.progress_track, t.surface) >= 1.18, "{mode:?} track");
                assert!(
                    ratio(t.control_border, t.surface_alt) >= 2.0,
                    "{mode:?} border"
                );
            }
        }
    }

    #[test]
    fn explicit_custom_background_overrides_a_preset_theme() {
        let t = ThemeTokens::resolve_with_custom(
            ThemeMode::OffWhite,
            AccentColor::Sky,
            ContrastMode::Default,
            None,
            Some("#101820"),
        );
        assert!(t.is_dark);
        assert_eq!(t.bg, rgb(0x101820).into());
    }

    #[test]
    fn dwm_accent_dword_is_read_as_abgr() {
        // Windows default blue 0x0078D4 is stored as 0xFFD47800.
        assert_eq!(
            crate::io::win32_window::dwm_accent_abgr_to_rgb(0xFFD4_7800),
            0x0078d4
        );
        assert_eq!(
            crate::io::win32_window::dwm_accent_abgr_to_rgb(0x0000_00FF),
            0xff0000
        );
    }

    #[test]
    fn dark_custom_accent_is_lifted_to_ui_contrast_on_dark_bases() {
        for mode in [ThemeMode::Dark, ThemeMode::OledDark] {
            let t = ThemeTokens::resolve_with_custom(
                mode,
                AccentColor::Sky,
                ContrastMode::Default,
                Some("#003E92"),
                None,
            );
            assert!(
                ratio(t.accent, t.bg) >= 3.0,
                "{mode:?}: {:.2}",
                ratio(t.accent, t.bg)
            );
            assert!(ratio(t.on_accent, t.accent) >= 4.5, "{mode:?} on_accent");
        }
    }

    #[test]
    fn dark_mode_uses_graphite_and_oled_keeps_pure_black() {
        let dark = ThemeTokens::resolve(ThemeMode::Dark, AccentColor::Sky, ContrastMode::Default);
        let oled =
            ThemeTokens::resolve(ThemeMode::OledDark, AccentColor::Sky, ContrastMode::Default);
        assert_eq!(
            dark,
            ThemeTokens::resolve_palette(
                Palette::Graphite,
                AccentColor::Sky,
                ContrastMode::Default
            )
        );
        assert!(dark.is_dark && oled.is_dark);
        assert!(luminance(oled.bg) < 1e-9, "OLED base must stay pure black");
        assert!(
            luminance(dark.bg) > luminance(oled.bg),
            "graphite base is lifted off black"
        );
    }

    #[test]
    fn graphite_surfaces_step_up_and_stay_readable() {
        for accent in ACCENTS {
            for contrast in CONTRASTS {
                let t = ThemeTokens::resolve_palette(Palette::Graphite, accent, contrast);
                let label = format!("{accent:?} {contrast:?}");
                let steps = [t.bg, t.surface, t.surface_alt, t.surface_hover];
                for pair in steps.windows(2) {
                    assert!(
                        luminance(pair[1]) > luminance(pair[0]),
                        "tonal order: {label}"
                    );
                }
                for surface in [t.bg, t.surface, t.surface_alt] {
                    assert!(ratio(t.text_primary, surface) >= 4.5, "primary: {label}");
                    assert!(ratio(t.text_muted, surface) >= 4.5, "muted: {label}");
                    assert!(ratio(t.accent_text, surface) >= 4.5, "accent text: {label}");
                }
                assert!(ratio(t.accent, t.bg) >= 3.0, "accent vs bg: {label}");
                assert!(ratio(t.progress_track, t.surface) >= 1.15, "track: {label}");
                assert!(
                    ratio(t.control_border, t.surface) >= 2.0,
                    "control border: {label}"
                );
            }
        }
    }
}
