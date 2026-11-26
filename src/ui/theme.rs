use gpui::{Hsla, rgb};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::w;

use crate::config::ThemeMode;

#[derive(Debug, Clone, Copy)]
pub struct ThemeTokens {
    pub is_dark: bool,
    pub bg: Hsla,
    pub surface: Hsla,
    pub surface_alt: Hsla,
    pub surface_hover: Hsla,
    pub border: Hsla,
    pub text_primary: Hsla,
    pub text_muted: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub danger: Hsla,
    pub progress_track: Hsla,
    pub selection_bg: Hsla,
}

impl ThemeTokens {
    pub fn resolve(mode: ThemeMode) -> Self {
        let is_dark = match mode {
            ThemeMode::System => detect_system_dark_mode(),
            ThemeMode::Light => false,
            ThemeMode::OledDark => true,
        };

        if is_dark {
            Self {
                is_dark: true,
                bg: rgb(0x000000).into(),
                surface: rgb(0x0d0d0f).into(),
                surface_alt: rgb(0x141418).into(),
                surface_hover: rgb(0x1c1c22).into(),
                border: rgb(0x26262c).into(),
                text_primary: rgb(0xf5f5f7).into(),
                text_muted: rgb(0x8e8e98).into(),
                accent: rgb(0x38bdf8).into(),
                accent_hover: rgb(0x7dd3fc).into(),
                success: rgb(0x34d399).into(),
                warning: rgb(0xfbbf24).into(),
                danger: rgb(0xf87171).into(),
                progress_track: rgb(0x1f242c).into(),
                selection_bg: gpui::rgba(0x38bdf840).into(),
            }
        } else {
            Self {
                is_dark: false,
                bg: rgb(0xffffff).into(),
                surface: rgb(0xf8fafc).into(),
                surface_alt: rgb(0xf1f5f9).into(),
                surface_hover: rgb(0xe2e8f0).into(),
                border: rgb(0xd4d4d8).into(),
                text_primary: rgb(0x0f172a).into(),
                text_muted: rgb(0x64748b).into(),
                accent: rgb(0x0284c7).into(),
                accent_hover: rgb(0x0369a1).into(),
                success: rgb(0x059669).into(),
                warning: rgb(0xd97706).into(),
                danger: rgb(0xdc2626).into(),
                progress_track: rgb(0xe2e8f0).into(),
                selection_bg: gpui::rgba(0x0284c733).into(),
            }
        }
    }
}

/// Reads Windows `AppsUseLightTheme` from `HKCU` and returns `true` when Dark Mode is active.
pub fn detect_system_dark_mode() -> bool {
    let mut value: u32 = 0;
    let mut size_bytes: u32 = std::mem::size_of::<u32>() as u32;

    // SAFETY: `value` and `size_bytes` are valid stack locals sized for `REG_DWORD`.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size_bytes),
        )
    };

    if status == ERROR_SUCCESS {
        value == 0
    } else {
        true
    }
}
