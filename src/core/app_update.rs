//! In-app updates for installed copies (Velopack, docs/INSTALLER-PLAN.md step 5).
//!
//! Only the installer build can update itself: `UpdateManager::new` fails for the portable ZIP and
//! for development builds, which keep the release-page link from [`crate::core::update`].
//!
//! All traffic goes through LeanGet's own `reqwest` client, so the update check honours the proxy
//! from Settings, uses the bundled `rustls` roots and has timeouts. The feed is read from
//! `releases/latest/download/`, a plain GitHub redirect to the newest release's assets that needs
//! no API call (no 60-requests-per-hour limit, nothing but the file request is sent).
//!
//! Every function here blocks: call them from a background thread, never from a Tokio worker
//! (`Handle::block_on` panics there) or the UI thread.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Client;
use reqwest::header::USER_AGENT;
use tokio::runtime::Handle;
use velopack::bundle::Manifest;
use velopack::sources::{NoneSource, UpdateSource};
use velopack::{UpdateCheck, UpdateManager, VelopackAsset, VelopackAssetFeed};

pub use velopack::UpdateInfo as PackageUpdate;

/// Newest release's assets; GitHub redirects to the file of the latest non-prerelease release.
const FEED_BASE: &str = "https://github.com/rolarocka/LeanGet/releases/latest/download/";
const FEED_TIMEOUT: Duration = Duration::from_secs(15);
/// Whole-file budget for a package download (a full package is about 3 MB).
const PACKAGE_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_PACKAGE_BYTES: u64 = 128 * 1024 * 1024;

/// Set once an updater was told to apply a package when LeanGet exits, so a later
/// [`apply_pending_on_exit`] does not start a second one.
static APPLY_SCHEDULED: AtomicBool = AtomicBool::new(false);

/// Release feed and package source backed by the engine's HTTP client.
struct ReqwestSource {
    client: Client,
    runtime: Handle,
}

impl ReqwestSource {
    fn user_agent() -> String {
        format!("LeanGet/{}", env!("CARGO_PKG_VERSION"))
    }
}

impl UpdateSource for ReqwestSource {
    fn get_release_feed(
        &self,
        channel: &str,
        _app: &Manifest,
        _staged_user_id: &str,
    ) -> Result<VelopackAssetFeed, velopack::Error> {
        let url = feed_url(channel)?;
        let request = self
            .client
            .get(url)
            .header(USER_AGENT, Self::user_agent())
            .timeout(FEED_TIMEOUT);
        let body = self.runtime.block_on(async move {
            let resp = request.send().await.map_err(network_error)?;
            if !resp.status().is_success() {
                return Err(velopack::Error::Other(format!(
                    "update feed returned HTTP {}",
                    resp.status()
                )));
            }
            let bytes = crate::core::update::read_body_capped(
                resp,
                crate::core::update::MAX_FEED_JSON_BYTES,
                "update feed",
            )
            .await
            .map_err(velopack::Error::Other)?;
            String::from_utf8(bytes)
                .map_err(|err| velopack::Error::Other(format!("update feed is not UTF-8: {err}")))
        })?;
        Ok(serde_json::from_str(&body)?)
    }

    fn download_release_entry(
        &self,
        asset: &VelopackAsset,
        local_file: &Path,
        progress_sender: Option<Sender<i16>>,
    ) -> Result<(), velopack::Error> {
        let url = asset_url(&asset.FileName)?;
        let request = self
            .client
            .get(url)
            .header(USER_AGENT, Self::user_agent())
            .timeout(PACKAGE_TIMEOUT);
        self.runtime.block_on(async move {
            let resp = request.send().await.map_err(network_error)?;
            if !resp.status().is_success() {
                return Err(velopack::Error::Other(format!(
                    "update download returned HTTP {}",
                    resp.status()
                )));
            }
            if let Some(declared) = resp.content_length()
                && declared > MAX_PACKAGE_BYTES
            {
                return Err(velopack::Error::Other(format!(
                    "update package is too large ({declared} bytes; limit {MAX_PACKAGE_BYTES})"
                )));
            }
            let total = resp.content_length().filter(|&len| len > 0);
            let mut file = std::fs::File::create(local_file)?;
            let write_result: Result<(), velopack::Error> = async {
                let mut done: u64 = 0;
                let mut last_percent: i16 = -1;
                let mut body = resp.bytes_stream();
                while let Some(chunk) = body.next().await {
                    let chunk = chunk.map_err(network_error)?;
                    done = done.saturating_add(chunk.len() as u64);
                    if done > MAX_PACKAGE_BYTES {
                        return Err(velopack::Error::Other(format!(
                            "update package exceeds the {MAX_PACKAGE_BYTES}-byte limit"
                        )));
                    }
                    // WHY blocking write here: this future runs on the caller's background thread
                    // via `block_on`, not on a runtime worker, so it cannot stall downloads.
                    file.write_all(&chunk)?;
                    if let (Some(total), Some(sender)) = (total, progress_sender.as_ref()) {
                        let percent = progress_percent(done, total);
                        if percent != last_percent {
                            last_percent = percent;
                            let _ = sender.send(percent);
                        }
                    }
                }
                file.flush()?;
                Ok(())
            }
            .await;
            if write_result.is_err() {
                drop(file);
                let _ = std::fs::remove_file(local_file);
            }
            write_result
        })
    }
}

fn network_error(err: reqwest::Error) -> velopack::Error {
    velopack::Error::Other(format!("network error: {err}"))
}

fn feed_url(channel: &str) -> Result<String, velopack::Error> {
    let valid = !channel.is_empty()
        && channel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !valid {
        return Err(velopack::Error::Other(format!("invalid update channel {channel:?}")));
    }
    Ok(format!("{FEED_BASE}releases.{channel}.json"))
}

/// Asset names come from the downloaded feed; only plain file names are accepted, so a feed can
/// never point the request somewhere else.
fn asset_url(file_name: &str) -> Result<String, velopack::Error> {
    let valid = !file_name.is_empty()
        && !file_name.starts_with('.')
        && file_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'));
    if !valid {
        return Err(velopack::Error::Other(format!(
            "invalid package name {file_name:?} in the update feed"
        )));
    }
    Ok(format!("{FEED_BASE}{file_name}"))
}

fn progress_percent(done: u64, total: u64) -> i16 {
    if total == 0 {
        return 0;
    }
    let percent = u128::from(done) * 100 / u128::from(total);
    percent.min(100) as i16
}

/// Update manager for an installed copy, or `None` for portable and development builds.
pub fn installed_manager(client: Client, runtime: Handle) -> Option<UpdateManager> {
    UpdateManager::new(ReqwestSource { client, runtime }, None, None).ok()
}

/// Result of a check on an installed copy.
pub enum InstalledCheck {
    UpToDate { current: String },
    /// A package for this version is already downloaded and waits for a restart.
    Ready { version: String },
    Available { version: String, update: Box<PackageUpdate> },
}

/// Checks the feed. A package that was downloaded earlier (and not applied yet) wins, so the user
/// is not asked to download it again.
pub fn check(manager: &UpdateManager) -> Result<InstalledCheck, String> {
    if let Some(pending) = manager.get_update_pending_restart() {
        return Ok(InstalledCheck::Ready {
            version: pending.Version,
        });
    }
    let current = manager.get_current_version_as_string();
    match manager.check_for_updates() {
        Ok(UpdateCheck::UpdateAvailable(update)) => Ok(InstalledCheck::Available {
            version: update.TargetFullRelease.Version.clone(),
            update,
        }),
        Ok(UpdateCheck::NoUpdateAvailable | UpdateCheck::RemoteIsEmpty) => {
            Ok(InstalledCheck::UpToDate { current })
        }
        Err(err) => Err(format!("Update check failed: {err}")),
    }
}

/// Downloads (and checksum-verifies) the package; progress is reported as 0..=100.
pub fn download(
    manager: &UpdateManager,
    update: &PackageUpdate,
    progress: Sender<i16>,
) -> Result<(), String> {
    manager
        .download_updates(update, Some(progress))
        .map_err(|err| format!("Update download failed: {err}"))
}

/// Starts the Velopack updater, which waits for this process to exit, applies the downloaded
/// package and starts LeanGet again. The caller must then quit LeanGet normally (state flush).
pub fn restart_to_apply(manager: &UpdateManager) -> Result<(), String> {
    let pending = manager
        .get_update_pending_restart()
        .ok_or_else(|| "No downloaded update was found.".to_string())?;
    if APPLY_SCHEDULED.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    manager
        .wait_exit_then_apply_updates(&pending, false, true, Vec::<String>::new())
        .map_err(|err| {
            APPLY_SCHEDULED.store(false, Ordering::SeqCst);
            format!("Could not start the updater: {err}")
        })
}

/// Called last when LeanGet exits: a downloaded but not yet applied package is installed silently
/// after the process ends, without restarting LeanGet. Offline and never fails the exit.
pub fn apply_pending_on_exit() -> Option<String> {
    if APPLY_SCHEDULED.load(Ordering::SeqCst) {
        return None;
    }
    let manager = UpdateManager::new(NoneSource {}, None, None).ok()?;
    let pending = manager.get_update_pending_restart()?;
    APPLY_SCHEDULED.store(true, Ordering::SeqCst);
    match manager.wait_exit_then_apply_updates(&pending, true, false, Vec::<String>::new()) {
        Ok(()) => Some(format!("update {} applies after exit", pending.Version)),
        Err(err) => Some(format!("update {} could not be scheduled: {err}", pending.Version)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_and_asset_urls_stay_on_the_latest_release_download_path() {
        assert_eq!(
            feed_url("win").expect("win channel"),
            "https://github.com/rolarocka/LeanGet/releases/latest/download/releases.win.json"
        );
        assert_eq!(
            asset_url("LeanGet.App-0.1.5-full.nupkg").expect("package"),
            "https://github.com/rolarocka/LeanGet/releases/latest/download/LeanGet.App-0.1.5-full.nupkg"
        );
        for bad in ["", "../x.nupkg", "a/b.nupkg", "https://evil.example/x", ".hidden", "a b"] {
            assert!(asset_url(bad).is_err(), "{bad:?} must be rejected");
        }
        assert!(feed_url("win/../x").is_err());
        assert!(feed_url("").is_err());
    }

    #[test]
    fn progress_is_clamped_to_whole_percent() {
        assert_eq!(progress_percent(0, 100), 0);
        assert_eq!(progress_percent(50, 200), 25);
        assert_eq!(progress_percent(300, 200), 100);
        assert_eq!(progress_percent(5, 0), 0);
        assert_eq!(progress_percent(u64::MAX, u64::MAX), 100);
    }

    #[test]
    fn package_download_cap_rejects_oversized_streams() {
        assert_eq!(MAX_PACKAGE_BYTES, 128 * 1024 * 1024);
        assert!(!crate::core::update::body_over_cap(
            MAX_PACKAGE_BYTES,
            0,
            MAX_PACKAGE_BYTES
        ));
        assert!(crate::core::update::body_over_cap(
            MAX_PACKAGE_BYTES - 1,
            2,
            MAX_PACKAGE_BYTES
        ));
    }

    #[test]
    fn development_builds_are_not_installed() {
        // Test binaries never live in a Velopack install folder.
        assert!(UpdateManager::new(NoneSource {}, None, None).is_err());
    }
}
