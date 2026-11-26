use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::model::{DownloadItem, DownloadStatus};
use crate::io::atomic_fs::{self, FsError};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("filesystem error: {0}")]
    Fs(#[from] FsError),
    #[error("TOML serialization error: {0}")]
    Serialize(#[from] toml::ser::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    OledDark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CloseBehavior {
    #[default]
    MinimizeToTray,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LastVisibleMode {
    #[default]
    Full,
    Mini,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BrowserDownloadBehavior {
    #[default]
    StayInTray,
    ShowMini,
    ShowFull,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniWindowPos {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub download_dir: PathBuf,
    pub global_speed_limit_bps: u64,
    pub max_concurrent_downloads: usize,
    pub segments_per_download: u8,
    pub theme: ThemeMode,
    pub close_behavior: CloseBehavior,
    pub extension_id: String,
    pub mini_window_pos: Option<MiniWindowPos>,
    pub last_visible_mode: LastVisibleMode,
    pub start_with_windows: bool,
    pub start_minimized_to_tray: bool,
    pub on_browser_download: BrowserDownloadBehavior,
    pub notify_on_complete: bool,
    pub auto_clear_completed_on_exit: bool,
    pub organize_by_file_type: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            download_dir: default_download_dir(),
            global_speed_limit_bps: 0,
            max_concurrent_downloads: 3,
            segments_per_download: 4,
            theme: ThemeMode::System,
            close_behavior: CloseBehavior::MinimizeToTray,
            extension_id: String::new(),
            mini_window_pos: None,
            last_visible_mode: LastVisibleMode::Full,
            start_with_windows: false,
            start_minimized_to_tray: false,
            on_browser_download: BrowserDownloadBehavior::StayInTray,
            notify_on_complete: true,
            auto_clear_completed_on_exit: false,
            organize_by_file_type: false,
        }
    }
}

impl Config {
    pub fn normalize(&mut self) {
        self.max_concurrent_downloads = self.max_concurrent_downloads.clamp(1, 6);
        self.segments_per_download = self.segments_per_download.clamp(1, 8);
        if self.download_dir.as_os_str().is_empty() {
            self.download_dir = default_download_dir();
        }
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };

        match toml::from_str::<Self>(&raw) {
            Ok(mut cfg) => {
                cfg.normalize();
                cfg
            }
            Err(_) => {
                backup_corrupt_file(path);
                Self::default()
            }
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<(), ConfigError> {
        let mut normalized = self.clone();
        normalized.normalize();
        let encoded = toml::to_string_pretty(&normalized)?;
        atomic_fs::write_atomic(path, encoded.as_bytes())?;
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedState {
    pub items: Vec<DownloadItem>,
}

impl PersistedState {
    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };

        match toml::from_str::<Self>(&raw) {
            Ok(mut state) => {
                for item in &mut state.items {
                    if matches!(
                        item.status,
                        DownloadStatus::Downloading | DownloadStatus::Probing | DownloadStatus::Queued
                    ) {
                        item.status = DownloadStatus::Paused;
                    }
                    item.speed_bps = 0;
                    item.eta_secs = None;
                }
                state
            }
            Err(_) => {
                backup_corrupt_file(path);
                Self::default()
            }
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<(), ConfigError> {
        let encoded = toml::to_string_pretty(self)?;
        atomic_fs::write_atomic(path, encoded.as_bytes())?;
        Ok(())
    }
}

fn backup_corrupt_file(path: &Path) {
    let corrupt_path = path.with_extension("toml.corrupt");
    let _ = fs::rename(path, corrupt_path);
}

pub fn app_data_dir() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata).join("LeanGet");
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        return PathBuf::from(profile).join(".leanget");
    }
    PathBuf::from(".leanget")
}

pub fn config_path() -> PathBuf {
    app_data_dir().join("config.toml")
}

pub fn state_path() -> PathBuf {
    app_data_dir().join("state.toml")
}

fn default_download_dir() -> PathBuf {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let base = PathBuf::from(profile);
        let downloads = base.join("Downloads");
        if downloads.exists() {
            return downloads;
        }
        return base;
    }
    PathBuf::from(".")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::DownloadId;

    #[test]
    fn config_round_trip_and_clamping() {
        let dir = std::env::temp_dir().join(format!("leanget_cfg_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("config.toml");

        let cfg = Config {
            download_dir: dir.clone(),
            global_speed_limit_bps: 5_000_000,
            max_concurrent_downloads: 99,
            segments_per_download: 0,
            theme: ThemeMode::OledDark,
            close_behavior: CloseBehavior::Quit,
            extension_id: "abcdefghijklmnop".to_string(),
            mini_window_pos: Some(MiniWindowPos { x: 100, y: 200 }),
            last_visible_mode: LastVisibleMode::Mini,
            ..Config::default()
        };
        cfg.save_to(&path).expect("save config");

        let loaded = Config::load_from(&path);
        assert_eq!(loaded.max_concurrent_downloads, 6);
        assert_eq!(loaded.segments_per_download, 1);
        assert_eq!(loaded.global_speed_limit_bps, 5_000_000);
        assert_eq!(loaded.theme, ThemeMode::OledDark);
        assert_eq!(loaded.mini_window_pos, Some(MiniWindowPos { x: 100, y: 200 }));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_config_recovers_with_backup() {
        let dir = std::env::temp_dir().join(format!("leanget_corrupt_cfg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("config.toml");
        fs::write(&path, "not = [valid toml").expect("write corrupt");

        let loaded = Config::load_from(&path);
        assert_eq!(loaded.max_concurrent_downloads, 3);
        assert!(dir.join("config.toml.corrupt").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_load_normalizes_in_flight_to_paused() {
        let dir = std::env::temp_dir().join(format!("leanget_state_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("state.toml");

        let state = PersistedState {
            items: vec![DownloadItem {
                id: DownloadId(1),
                url: "https://example.com/file.zip".into(),
                filename: "file.zip".into(),
                target_path: dir.join("file.zip"),
                part_path: dir.join("file.zip.leanget.part"),
                meta_path: dir.join("file.zip.leanget.meta"),
                status: DownloadStatus::Downloading,
                total_bytes: Some(1000),
                downloaded_bytes: 500,
                speed_bps: 12345,
                eta_secs: Some(10),
                supports_ranges: true,
                etag: None,
                last_modified: None,
                referrer: None,
                user_agent: None,
                cookies: None,
                created_at_unix: 1,
                segment_progress: Vec::new(),
            }],
        };
        state.save_to(&path).expect("save state");

        let loaded = PersistedState::load_from(&path);
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].status, DownloadStatus::Paused);
        assert_eq!(loaded.items[0].speed_bps, 0);
        assert_eq!(loaded.items[0].eta_secs, None);

        let _ = fs::remove_dir_all(&dir);
    }
}
