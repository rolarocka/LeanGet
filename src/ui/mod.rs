pub mod main_view;
pub mod mini_view;
pub mod settings_view;
pub mod text_input;
pub mod theme;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tokio::sync::watch;
use url::Url;

use crate::config::{Config, LastVisibleMode};
use crate::core::engine::DownloadEngine;
use crate::core::model::EngineSnapshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppMode {
    Full,
    Mini,
    Tray,
    Quit,
}

#[derive(Debug, Clone)]
pub struct BrowserIntakeNotice {
    pub filename: String,
    pub at: Instant,
}

pub struct SharedAppContext {
    pub engine: Arc<DownloadEngine>,
    pub config: Mutex<Config>,
    pub config_path: PathBuf,
    pub mode_tx: watch::Sender<AppMode>,
    pub intake_notice: Mutex<Option<BrowserIntakeNotice>>,
}

impl SharedAppContext {
    pub fn notify_browser_intake(&self, filename: String) {
        if let Ok(mut guard) = self.intake_notice.lock() {
            *guard = Some(BrowserIntakeNotice {
                filename,
                at: Instant::now(),
            });
        }
    }

    pub fn active_browser_intake(&self) -> Option<String> {
        let mut guard = self.intake_notice.lock().ok()?;
        let notice = guard.as_ref()?;
        if notice.at.elapsed() < Duration::from_secs(3) {
            Some(notice.filename.clone())
        } else {
            *guard = None;
            None
        }
    }
    pub fn request_mode(&self, mode: AppMode) {
        if matches!(mode, AppMode::Full | AppMode::Mini) {
            let last = match mode {
                AppMode::Mini => LastVisibleMode::Mini,
                _ => LastVisibleMode::Full,
            };
            self.update_config(|cfg| cfg.last_visible_mode = last);
        }
        self.mode_tx.send_replace(mode);
    }

    pub fn current_mode(&self) -> AppMode {
        *self.mode_tx.borrow()
    }

    pub fn subscribe_mode(&self) -> watch::Receiver<AppMode> {
        self.mode_tx.subscribe()
    }

    pub fn config_snapshot(&self) -> Config {
        self.config
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn update_config(&self, f: impl FnOnce(&mut Config)) {
        let updated = {
            let Ok(mut guard) = self.config.lock() else {
                return;
            };
            f(&mut guard);
            guard.normalize();
            guard.clone()
        };
        let _ = updated.save_to(&self.config_path);
    }
}

pub fn hwnd_from_window(window: &gpui::Window) -> Option<isize> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_speed(bps: u64) -> String {
    if bps == 0 {
        return "0 B/s".to_string();
    }
    format!("{}/s", format_bytes(bps))
}

pub fn format_eta(secs: Option<u64>) -> String {
    let Some(s) = secs else {
        return "—".to_string();
    };
    if s >= 3600 {
        format!("{}h {}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

pub fn format_tray_tooltip(snap: &EngineSnapshot) -> String {
    if snap.active_count > 0 {
        let pct = snap
            .aggregate_progress
            .map(|p| format!(" · {}%", (p * 100.0).round() as u32))
            .unwrap_or_default();
        format!(
            "LeanGet · {} active · {}{}",
            snap.active_count,
            format_speed(snap.total_speed_bps),
            pct
        )
    } else if snap.all_paused {
        "LeanGet · Paused".to_string()
    } else {
        "LeanGet · Idle".to_string()
    }
}

pub fn extract_http_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    for token in text.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>' | ',' | ';'));
        if let Ok(parsed) = Url::parse(trimmed)
            && matches!(parsed.scheme(), "http" | "https")
        {
            let s = parsed.to_string();
            if !urls.contains(&s) {
                urls.push(s);
            }
        }
    }
    urls
}

/// Detects a single direct downloadable file URL (e.g., `.zip`, `.iso`, `.exe`, `.7z`) for the
/// subtle clipboard-sniffer chip without popping up intrusive dialogs.
pub fn detect_direct_download_url(text: &str) -> Option<(String, String)> {
    const EXTENSIONS: [&str; 18] = [
        "zip", "7z", "rar", "tar", "gz", "xz", "zst", "exe", "msi", "msix", "iso", "img", "pdf",
        "mp4", "mkv", "dmg", "deb", "appimage",
    ];
    let trimmed = text.trim();
    if trimmed.contains(char::is_whitespace) {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let last_seg = parsed.path_segments()?.rfind(|s| !s.is_empty())?;
    let (_, ext) = last_seg.rsplit_once('.')?;
    if EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
        Some((parsed.to_string(), last_seg.to_string()))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_speed_and_eta() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024 * 1024 * 5), "5.0 MB");
        assert_eq!(format_speed(2 * 1024 * 1024), "2.0 MB/s");
        assert_eq!(format_eta(Some(125)), "2m 05s");
        assert_eq!(format_eta(None), "—");
    }

    #[test]
    fn extracts_valid_http_urls() {
        let input = "  https://example.com/a.zip\nftp://ignored.org/b  \"http://localhost:8080/c.exe\" ";
        assert_eq!(
            extract_http_urls(input),
            vec![
                "https://example.com/a.zip".to_string(),
                "http://localhost:8080/c.exe".to_string()
            ]
        );
    }

    #[test]
    fn formats_tray_tooltip_states() {
        let idle = EngineSnapshot::default();
        assert_eq!(format_tray_tooltip(&idle), "LeanGet · Idle");

        let active = EngineSnapshot {
            active_count: 2,
            total_speed_bps: 14 * 1024 * 1024,
            aggregate_progress: Some(0.64),
            ..Default::default()
        };
        assert_eq!(
            format_tray_tooltip(&active),
            "LeanGet · 2 active · 14.0 MB/s · 64%"
        );
    }

    #[test]
    fn detects_direct_download_urls_only() {
        assert_eq!(
            detect_direct_download_url("https://example.com/releases/app-1.2.zip"),
            Some((
                "https://example.com/releases/app-1.2.zip".to_string(),
                "app-1.2.zip".to_string()
            ))
        );
        assert_eq!(detect_direct_download_url("https://example.com/blog/post"), None);
        assert_eq!(detect_direct_download_url("not a url"), None);
    }
}
