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
//! The feed is trusted only with a valid Ed25519 signature over its exact bytes
//! ('releases.win.json.sig', LG-002); package assets are fetched from their
//! version-specific release URLs so multi-hop deltas resolve (LG-007).
//!
//! Every function here blocks: call them from a background thread, never from a Tokio worker
//! (`Handle::block_on` panics there) or the UI thread.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Client;
use reqwest::header::USER_AGENT;
use tokio::runtime::Handle;

use crate::core::log_redact::redact_log_text;
use velopack::bundle::Manifest;
use velopack::sources::{NoneSource, UpdateSource};
use velopack::{UpdateCheck, UpdateManager, VelopackAsset, VelopackAssetFeed};

pub use velopack::UpdateInfo as PackageUpdate;

/// Newest release's assets; GitHub redirects to the file of the latest non-prerelease release.
/// Only the feed itself comes from here: historical delta packages live in their own
/// release (LG-007), so package downloads use a version-specific URL below.
const FEED_BASE: &str = "https://github.com/rolarocka/LeanGet/releases/latest/download/";
/// Version-specific release download base: '.../releases/download/v<version>/<file>'.
const RELEASE_BASE: &str = "https://github.com/rolarocka/LeanGet/releases/download/";
/// Pinned Ed25519 public key for the update-feed signature (LG-002). The feed
/// ('releases.win.json') is trusted only with a valid signature in the sibling
/// 'releases.win.json.sig' file (128 hex chars), produced offline by
/// 'packaging/sign-release-feed.js'. The matching private key is held by the
/// project owner outside the repository ('%LOCALAPPDATA%\LeanGet\signing\' on the
/// release machine) and as the 'LEANGET_FEED_SIGNING_KEY' CI secret; it is never
/// committed. Rotating the key means shipping a build with a new pinned key here.
const FEED_SIGNING_PUBLIC_KEY: [u8; 32] = [
    0x71, 0x34, 0x77, 0xb4, 0xd2, 0x51, 0x74, 0x4b, 0x9f, 0x37, 0x91, 0x0c, 0x9f, 0x0c, 0x83, 0x94,
    0x90, 0x5a, 0xd5, 0x3c, 0xff, 0xf4, 0xe5, 0x45, 0xdc, 0x7b, 0x5e, 0x10, 0x4b, 0x29, 0xad, 0xcb,
];
/// An Ed25519 signature is 64 bytes; the '.sig' file carries it as 128 hex chars plus newline.
const FEED_SIGNATURE_BYTES: usize = 64;
const FEED_TIMEOUT: Duration = Duration::from_secs(15);
/// Whole-file budget for a package download (a full package is about 3 MB).
const PACKAGE_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_PACKAGE_BYTES: u64 = 128 * 1024 * 1024;

/// Set once an updater was told to apply a package when LeanGet exits, so a later
/// [`apply_pending_on_exit`] does not start a second one.
static APPLY_SCHEDULED: AtomicBool = AtomicBool::new(false);

/// Set synchronously on the UI thread when the user clicks "Restart to
/// update", before the apply thread spawns. The quit path yields to a
/// pending intent instead of silently downgrading the restart to an
/// on-exit apply. Cleared when the restart apply itself fails.
static RESTART_INTENT: AtomicBool = AtomicBool::new(false);

/// Records that a restart-apply was requested (UI thread, before spawn).
pub fn note_restart_intent() {
    RESTART_INTENT.store(true, Ordering::SeqCst);
    // Also mark running synchronously: the apply thread sets it again on
    // entry, but between spawn and entry quit's bounded wait must already
    // see the intent as pending (otherwise exit can kill the thread
    // pre-claim while the intent suppresses the on-exit apply).
    RESTART_APPLY_RUNNING.store(true, Ordering::SeqCst);
}

/// Clears a recorded restart intent whose apply thread never ran (spawn
/// failure) so the on-exit apply is not suppressed for the whole session.
pub fn clear_restart_intent() {
    RESTART_INTENT.store(false, Ordering::SeqCst);
    RESTART_APPLY_RUNNING.store(false, Ordering::SeqCst);
}

/// Set while the restart-apply thread runs (cleared by guard on every exit).
static RESTART_APPLY_RUNNING: AtomicBool = AtomicBool::new(false);

/// Whether a user-requested restart-apply thread is still running. The quit
/// path waits boundedly for it so process exit does not kill it mid-verify
/// while the intent silently suppresses the on-exit apply.
pub fn restart_intent_pending() -> bool {
    RESTART_INTENT.load(Ordering::SeqCst) && RESTART_APPLY_RUNNING.load(Ordering::SeqCst)
}

struct RestartApplyRunningGuard;
impl RestartApplyRunningGuard {
    fn enter() -> Self {
        RESTART_APPLY_RUNNING.store(true, Ordering::SeqCst);
        Self
    }
}
impl Drop for RestartApplyRunningGuard {
    fn drop(&mut self) {
        RESTART_APPLY_RUNNING.store(false, Ordering::SeqCst);
    }
}

/// Set while a package download runs on the detached update thread, so quit/apply
/// paths never race a half-staged package (its digest record is written only on
/// completion). The update UI thread is detached by design; this flag is the gate.
static DOWNLOAD_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// Whether a detached update download is currently running (quit path waits
/// boundedly for it instead of killing the write mid-package).
pub fn download_in_flight() -> bool {
    DOWNLOAD_IN_FLIGHT.load(Ordering::SeqCst)
}

struct DownloadInFlight;

impl DownloadInFlight {
    fn enter() -> Result<Self, String> {
        // Claim, don't blindly set: a second download (reopened update view
        // while a detached first thread still runs) must fail instead of
        // racing the same staged package path and clearing the flag under it.
        DOWNLOAD_IN_FLIGHT
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .map(|_| Self)
            .map_err(|_| "An update package is already downloading.".to_string())
    }
}

impl Drop for DownloadInFlight {
    fn drop(&mut self) {
        DOWNLOAD_IN_FLIGHT.store(false, Ordering::SeqCst);
    }
}

fn parse_version_tuple(raw: &str) -> Option<(u64, u64, u64)> {
    let core = raw
        .trim()
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

fn feed_highest_version(feed: &VelopackAssetFeed) -> Option<(u64, u64, u64)> {
    feed.Assets
        .iter()
        .filter_map(|asset| parse_version_tuple(&asset.Version))
        .max()
}

/// Pure replay rule: a feed whose newest asset is older than the newest
/// feed version already seen is refused.
fn check_feed_monotonic(
    highest: Option<(u64, u64, u64)>,
    stored: Option<(u64, u64, u64)>,
) -> Result<(), String> {
    if let (Some(highest), Some(stored)) = (highest, stored)
        && highest < stored
    {
        return Err(format!(
            "update feed replay refused: feed offers {}.{}.{} but {}.{}.{} was already seen",
            highest.0, highest.1, highest.2, stored.0, stored.1, stored.2
        ));
    }
    Ok(())
}

const FEED_HIGHEST_VERSION_FILE: &str = "feed_highest_version.txt";

fn enforce_feed_monotonic(feed: &VelopackAssetFeed) -> Result<(), String> {
    let highest = feed_highest_version(feed);
    let path = crate::config::app_data_dir().join(FEED_HIGHEST_VERSION_FILE);
    let stored = crate::io::atomic_fs::read_capped(&path, 128)
        .and_then(|raw| String::from_utf8(raw).ok())
        .and_then(|text| parse_version_tuple(text.trim()));
    check_feed_monotonic(highest, stored)?;
    if let Some(highest) = highest
        && stored.is_none_or(|stored| highest > stored)
    {
        let text = format!("{}.{}.{}", highest.0, highest.1, highest.2);
        if let Err(err) = crate::io::atomic_fs::write_atomic(&path, text.as_bytes()) {
            crate::io::diag::note(&format!(
                "could not persist highest update-feed version: {err}"
            ));
        }
    }
    Ok(())
}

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
        let signature_url = format!("{url}.sig");
        let request = self.client.get(&url).header(USER_AGENT, Self::user_agent());
        let signature_request = self
            .client
            .get(&signature_url)
            .header(USER_AGENT, Self::user_agent());
        let client = self.client.clone();
        let body = self.runtime.block_on(async move {
            // Redirectless client + origin-guarded manual redirects: an
            // https -> http downgrade or non-http scheme on the feed chain
            // is rejected instead of being followed silently (LG-008).
            // One timeout covers send + body: a prompt-headers-then-stall
            // body must not hang the update thread unbounded (review P2-1).
            let bytes = tokio::time::timeout(FEED_TIMEOUT, async {
                let resp = crate::core::http::send_with_origin_guarded_redirects(&client, request)
                    .await
                    .map_err(redirect_network_error)?;
                if !resp.status().is_success() {
                    return Err(http_status_error("update feed", resp.status()));
                }
                crate::core::update::read_body_capped(
                    resp,
                    crate::core::update::MAX_FEED_JSON_BYTES,
                    "update feed",
                )
                .await
                .map_err(velopack::Error::Other)
            })
            .await
            .map_err(|_| velopack::Error::Other("update feed request timed out".into()))??;
            // LG-002: the feed is trusted only with a valid offline Ed25519 signature
            // over its exact bytes. A compromised GitHub release that rewrites both the
            // feed and the package SHA-256 still cannot forge this signature.
            let sig_bytes = tokio::time::timeout(FEED_TIMEOUT, async {
                let sig_resp = crate::core::http::send_with_origin_guarded_redirects(
                    &client,
                    signature_request,
                )
                .await
                .map_err(redirect_network_error)?;
                if !sig_resp.status().is_success() {
                    return Err(http_status_error(
                        "update feed signature",
                        sig_resp.status(),
                    ));
                }
                crate::core::update::read_body_capped(sig_resp, 4096, "update feed signature")
                    .await
                    .map_err(velopack::Error::Other)
            })
            .await
            .map_err(|_| {
                velopack::Error::Other("update feed signature request timed out".into())
            })??;
            let sig_text = String::from_utf8(sig_bytes).map_err(|err| {
                velopack::Error::Other(format!("update feed signature is not UTF-8: {err}"))
            })?;
            let signature = decode_hex_bytes(sig_text.trim()).map_err(velopack::Error::Other)?;
            verify_feed_signature(&bytes, &signature).map_err(velopack::Error::Other)?;
            String::from_utf8(bytes)
                .map_err(|err| velopack::Error::Other(format!("update feed is not UTF-8: {err}")))
        })?;
        let feed: VelopackAssetFeed = serde_json::from_str(&body)?;
        // Replay guard: a validly signed but old feed must not offer an
        // older vulnerable version once a newer feed was seen.
        enforce_feed_monotonic(&feed).map_err(velopack::Error::Other)?;
        Ok(feed)
    }

    fn download_release_entry(
        &self,
        asset: &VelopackAsset,
        local_file: &Path,
        progress_sender: Option<Sender<i16>>,
    ) -> Result<(), velopack::Error> {
        let url = asset_url(asset)?;
        let request = self.client.get(url).header(USER_AGENT, Self::user_agent());
        let client = self.client.clone();
        self.runtime.block_on(async move {
            let resp = tokio::time::timeout(
                FEED_TIMEOUT,
                crate::core::http::send_with_origin_guarded_redirects(&client, request),
            )
            .await
            .map_err(|_| velopack::Error::Other("update download request timed out".into()))?
            .map_err(redirect_network_error)?;
            if !resp.status().is_success() {
                return Err(http_status_error("update download", resp.status()));
            }
            if let Some(declared) = resp.content_length()
                && declared > MAX_PACKAGE_BYTES
            {
                return Err(velopack::Error::Other(format!(
                    "update package is too large ({declared} bytes; limit {MAX_PACKAGE_BYTES})"
                )));
            }
            let total = resp.content_length().filter(|&len| len > 0);
            if local_file
                .symlink_metadata()
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
            {
                let _ = std::fs::remove_file(local_file);
            }
            // Write to a sibling temp first and rename on completion: a
            // process exit mid-download then leaves an obvious .download
            // orphan instead of a partial package at the final path that
            // the next start could mistake for a staged update.
            let tmp_file = local_file.with_extension("nupkg.download");
            if tmp_file
                .symlink_metadata()
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
            {
                let _ = std::fs::remove_file(&tmp_file);
            }
            // Exclusive create where possible: a link planted after the
            // check above fails closed instead of truncating its target.
            let mut file = match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_file)
            {
                Ok(file) => file,
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    let _ = std::fs::remove_file(&tmp_file);
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&tmp_file)?
                }
                Err(err) => {
                    return Err(velopack::Error::Other(format!(
                        "could not create update temp file: {err}"
                    )));
                }
            };
            // Whole-body budget: a stalled CDN leg can never hang the
            // download (or quit's bounded wait for it) indefinitely.
            let write_result: Result<(), velopack::Error> =
                match tokio::time::timeout(PACKAGE_TIMEOUT, async {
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
                    file.sync_data()?;
                    Ok(())
                })
                .await
                {
                    Ok(result) => result,
                    Err(_elapsed) => Err(velopack::Error::Other(format!(
                        "update download timed out after {} seconds",
                        PACKAGE_TIMEOUT.as_secs()
                    ))),
                };
            if write_result.is_err() {
                drop(file);
                let _ = std::fs::remove_file(&tmp_file);
            } else {
                drop(file);
                // Defender-retry rename like every other publish; a failed
                // rename removes the temp best-effort instead of leaving a
                // complete-looking package behind (LG-008).
                if let Err(err) = crate::io::atomic_fs::rename_with_retry(&tmp_file, local_file) {
                    let _ = std::fs::remove_file(&tmp_file);
                    return Err(velopack::Error::Other(format!(
                        "could not publish update package: {}",
                        redact_log_text(&err.to_string())
                    )));
                }
            }
            write_result
        })
    }
}

fn redirect_network_error(err: crate::core::http::RedirectError) -> velopack::Error {
    match err {
        crate::core::http::RedirectError::Http(http_err) => network_error(http_err),
        other => velopack::Error::Other(format!(
            "network error: {}",
            redact_log_text(&other.to_string())
        )),
    }
}

fn network_error(err: reqwest::Error) -> velopack::Error {
    // LG-009: never surface a reqwest error (it can embed the signed feed/package URL) unredacted.
    velopack::Error::Other(format!(
        "network error: {}",
        redact_log_text(&err.to_string())
    ))
}

/// User-facing error for a non-success status. The release host answers 401/403/404 when its
/// assets are not public (GitHub does so for a private repository without a token), which is
/// worth saying next to the bare status code.
fn http_status_error(context: &str, status: reqwest::StatusCode) -> velopack::Error {
    let hint = crate::core::update::status_hint(status);
    velopack::Error::Other(format!("{context} returned HTTP {status}{hint}"))
}

fn feed_url(channel: &str) -> Result<String, velopack::Error> {
    let valid = !channel.is_empty()
        && channel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !valid {
        return Err(velopack::Error::Other(format!(
            "invalid update channel {channel:?}"
        )));
    }
    Ok(format!("{FEED_BASE}releases.{channel}.json"))
}

/// Strict 'MAJOR.MINOR.PATCH' with optional '-prerelease' / '+build' suffix made of
/// dot-separated alphanumeric segments (LG-007). Anything else — slashes, '..', a
/// leading 'v' — is rejected so a forged feed cannot steer the download path.
fn valid_release_version(version: &str) -> bool {
    let (core, suffix) = match version.split_once(['-', '+']) {
        Some((core, suffix)) => (core, Some(suffix)),
        None => (version, None),
    };
    let mut parts = core.split('.');
    let core_ok = (0..3).all(|_| {
        parts
            .next()
            .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    }) && parts.next().is_none();
    if !core_ok {
        return false;
    }
    match suffix {
        None => true,
        Some(suffix) => {
            // '-prerelease' and '+build' segments: dot/hyphen/plus separated,
            // every segment non-empty alphanumeric (rejects '..', trailing separators).
            !suffix.is_empty()
                && suffix
                    .split(['-', '+', '.'])
                    .all(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_alphanumeric()))
        }
    }
}

/// Asset names and versions come from the downloaded feed; only plain file names and a
/// strict semver triplet are accepted, so a feed can never point the request somewhere
/// else. The URL is version-specific (LG-007): a multi-hop delta (e.g. 0.1.8 while the
/// client updates to 0.1.9) lives in the older release, not under 'releases/latest/'.
fn is_plain_asset_name(file_name: &str) -> bool {
    !file_name.is_empty()
        && !file_name.starts_with('.')
        && file_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
}

fn asset_url(asset: &VelopackAsset) -> Result<String, velopack::Error> {
    let file_name = &asset.FileName;
    let valid = is_plain_asset_name(file_name);
    if !valid {
        return Err(velopack::Error::Other(format!(
            "invalid package name {file_name:?} in the update feed"
        )));
    }
    if !valid_release_version(&asset.Version) {
        return Err(velopack::Error::Other(format!(
            "invalid package version {:?} in the update feed",
            asset.Version
        )));
    }
    Ok(format!("{RELEASE_BASE}v{}/{file_name}", asset.Version))
}

/// Ed25519 verification against an explicit public key (seam for tests).
fn verify_signature_with_key(message: &[u8], signature: &[u8], public_key: &[u8]) -> bool {
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public_key)
        .verify(message, signature)
        .is_ok()
}

/// Fails closed unless 'signature' is a valid Ed25519 signature over the exact feed
/// bytes under the pinned key (LG-002). Wrong length, garbage and valid signatures
/// over other bytes are all rejected with the same message.
fn verify_feed_signature(feed: &[u8], signature: &[u8]) -> Result<(), String> {
    if signature.len() != FEED_SIGNATURE_BYTES
        || !verify_signature_with_key(feed, signature, &FEED_SIGNING_PUBLIC_KEY)
    {
        return Err(
            "update feed signature verification failed; refusing to use this feed".to_string(),
        );
    }
    Ok(())
}

fn hex_value(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err("invalid character in hex value".to_string()),
    }
}

/// Strict hex decoding for the '.sig' file: even length, hex digits only.
fn decode_hex_bytes(text: &str) -> Result<Vec<u8>, String> {
    let trimmed = text.trim();
    if !trimmed.len().is_multiple_of(2) {
        return Err("hex value has an odd length".to_string());
    }
    let bytes = trimmed.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        out.push((hex_value(pair[0])? << 4) | hex_value(pair[1])?);
    }
    Ok(out)
}

fn progress_percent(done: u64, total: u64) -> i16 {
    if total == 0 {
        return 0;
    }
    let percent = u128::from(done) * 100 / u128::from(total);
    percent.min(100) as i16
}

/// Update manager for an installed copy, or `None` for portable and development builds.
///
/// A broken install must not look like a portable one: silently returning `None` would fall back
/// to the release-page check and hide that the in-app updater cannot read its own metadata.
pub fn installed_manager(client: Client, runtime: Handle) -> Result<Option<UpdateManager>, String> {
    classify_manager(UpdateManager::new(
        ReqwestSource { client, runtime },
        None,
        None,
    ))
}

fn classify_manager(
    result: Result<UpdateManager, velopack::Error>,
) -> Result<Option<UpdateManager>, String> {
    match result {
        Ok(manager) => Ok(Some(manager)),
        Err(velopack::Error::NotInstalled(_)) => Ok(None),
        Err(err) => Err(format!(
            "The installed copy's update metadata is unreadable: {err}"
        )),
    }
}

/// A package a previous download left waiting for a restart, resolved without touching the
/// network. Checked before the feed so an offline machine or a broken proxy still offers the
/// update that is already on disk, provided LeanGet recorded its signed-feed digest.
pub fn pending_restart() -> Option<(String, UpdateManager)> {
    let manager = UpdateManager::new(NoneSource {}, None, None).ok()?;
    let pending = manager.get_update_pending_restart()?;
    if !pending_has_matching_record(&pending) {
        return None;
    }
    Some((pending.Version, manager))
}

/// Result of a check on an installed copy.
pub enum InstalledCheck {
    UpToDate {
        current: String,
    },
    /// A package for this version is already downloaded and waits for a restart.
    Ready {
        version: String,
    },
    Available {
        version: String,
        update: Box<PackageUpdate>,
    },
}

/// Pure check behind [`pending_has_matching_record`] so callers and tests share one rule.
fn pending_asset_matches_record(
    pending: &VelopackAsset,
    record: &Result<Option<StagedPackage>, String>,
) -> bool {
    matches!(
        record,
        Ok(Some(record))
            if record.version == pending.Version
                && record.file_name == pending.FileName
                && !record.sha256.trim().is_empty()
    )
}

/// True only when LeanGet's own digest record describes exactly this
/// pending package. A missing/corrupt/mismatched record is not a match.
fn pending_has_matching_record(pending: &VelopackAsset) -> bool {
    pending_asset_matches_record(pending, &read_staged_package_strict())
}

/// Checks the feed. A package that was downloaded earlier (and not applied yet) wins, so the user
/// is not asked to download it again.
pub fn check(manager: &UpdateManager) -> Result<InstalledCheck, String> {
    if let Some(pending) = manager.get_update_pending_restart()
        && pending_has_matching_record(&pending)
    {
        return Ok(InstalledCheck::Ready {
            version: pending.Version,
        });
    }
    // A pending package without a matching signed-feed digest record is
    // never "Ready": it may be a legacy/planted .nupkg LeanGet never
    // downloaded. Fall through to the signed feed so it is re-downloaded
    // (and recorded) instead of applied unverified.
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
    let _in_flight = DownloadInFlight::enter()?;
    if staged_package_for(update).is_none() {
        return Err(
            "Update feed carries no valid SHA-256 for the package; refusing to download an update that could not be verified before applying."
                .to_string(),
        );
    }
    manager
        .download_updates(update, Some(progress))
        .map_err(|err| format!("Update download failed: {err}"))?;
    let staged = measure_staged_package(update).and_then(|staged| {
        record_staged_package(&staged)?;
        Ok(staged)
    });
    match staged {
        Ok(_) => Ok(()),
        Err(err) => {
            // Quarantine the staged package: leaving it in place would let the
            // next check short-circuit to Ready and apply it without the digest
            // record this download failed to persist. Removal is verified;
            // if it fails, rename aside so the final path is never Ready.
            if let Ok(locator) = velopack::locator::auto_locate_app_manifest(
                velopack::locator::LocationContext::FromCurrentExe,
            ) {
                let pkg = locator
                    .get_packages_dir()
                    .join(&update.TargetFullRelease.FileName);
                if std::fs::remove_file(&pkg).is_err() {
                    let aside = pkg.with_extension("nupkg.quarantined");
                    let _ = std::fs::rename(&pkg, &aside);
                }
            }
            let _ = std::fs::remove_file(staged_package_path());
            Err(err)
        }
    }
}

/// How a downloaded package is handed to the Velopack updater.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApplyMode {
    /// From "Restart to update": apply the package and start LeanGet again.
    RestartNow,
    /// When LeanGet quits: apply silently and stay closed.
    OnExit,
}

impl ApplyMode {
    /// Velopack's `wait_exit_then_apply_updates(package, silent, restart, args)` takes two
    /// adjacent bools, so the call sites go through this test-pinned mapping and do not repeat
    /// literals that are easy to transpose.
    fn velopack_flags(self) -> (bool, bool) {
        match self {
            Self::RestartNow => (false, true),
            Self::OnExit => (true, false),
        }
    }
}

/// Case-insensitive SHA-256 hex comparison; an empty expected hash never matches (LG-004).
fn package_hash_matches(expected: &str, actual: &str) -> bool {
    !expected.trim().is_empty() && expected.eq_ignore_ascii_case(actual)
}

/// Size and SHA-256 LeanGet recorded for one staged package at the end of its verified download.
///
/// Velopack's `get_update_pending_restart` rebuilds its asset from the package on disk with
/// `local_path_to_asset`, which hard-codes `SHA256: String::new()` (velopack 1.2.161), so the
/// pending asset itself carries no digest to compare against at apply time (P1-1). LeanGet
/// records the digest of the staged bytes here after a successful download (the signed-feed
/// digest for a full download, the measured digest of the re-packed full package for a delta
/// download) and re-checks the staged package against it immediately before applying.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct StagedPackage {
    version: String,
    file_name: String,
    sha256: String,
    size: u64,
}

/// LeanGet-owned record written next to `config.toml` after a successful update download.
const STAGED_PACKAGE_FILE: &str = "pending_update.toml";

fn staged_package_path() -> PathBuf {
    crate::config::app_data_dir().join(STAGED_PACKAGE_FILE)
}

/// The signed-feed digest for `update`, or `None` when the feed carries no SHA-256.
/// `packaging/verify-release-feed.ps1` requires a non-empty SHA-256 on every published asset.
fn staged_package_for(update: &PackageUpdate) -> Option<StagedPackage> {
    let asset = &update.TargetFullRelease;
    let sha256 = asset.SHA256.trim();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(StagedPackage {
        version: asset.Version.clone(),
        file_name: asset.FileName.clone(),
        sha256: sha256.to_ascii_lowercase(),
        size: asset.Size,
    })
}

/// Measures the package Velopack left in the packages directory after a successful download
/// and turns it into the record the apply step re-checks against.
fn measure_staged_package(update: &PackageUpdate) -> Result<StagedPackage, String> {
    let name = &update.TargetFullRelease.FileName;
    if !is_plain_asset_name(name) {
        return Err(format!(
            "invalid package name {name:?} in the update feed; refusing to stage it"
        ));
    }
    let locator = velopack::locator::auto_locate_app_manifest(
        velopack::locator::LocationContext::FromCurrentExe,
    )
    .map_err(|err| format!("could not locate the Velopack install: {err}"))?;
    let package = locator.get_packages_dir().join(name);
    let sha256 = crate::core::hash::compute_sha256_hex(&package)
        .map_err(|err| format!("could not hash the downloaded update package {name}: {err}"))?;
    let size = std::fs::metadata(&package)
        .map_err(|err| format!("could not read the downloaded update package {name}: {err}"))?
        .len();
    staged_record_from_download(update, &sha256, size)
}

/// Digest record for a package Velopack just staged, built from the bytes on disk.
///
/// A full download is checksum-verified by Velopack against the signed feed, so the measured
/// bytes equal the feed's SHA-256 and size. A delta download patches the installed base
/// package with the checksum-verified delta and re-packs a new full package whose bytes and
/// size differ from the published full release (observed for 0.1.11 -> 0.1.12: 8,257,957 B /
/// `6a4616f0...` against 8,056,778 B / `6d1c5052...`), so the full release's feed digest does
/// not describe it. Either way the record binds the bytes the verified download produced to
/// the bytes re-checked right before applying (P1-1, LG-004); a full download whose bytes do
/// not match the feed digest is refused.
fn staged_record_from_download(
    update: &PackageUpdate,
    measured_sha256: &str,
    measured_size: u64,
) -> Result<StagedPackage, String> {
    let feed = staged_package_for(update).ok_or_else(|| {
        "update feed carries no valid SHA-256 for the package; refusing to stage it".to_string()
    })?;
    let measured_sha256 = measured_sha256.trim().to_ascii_lowercase();
    if measured_sha256.len() != 64 || !measured_sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("staged update package has no valid SHA-256; refusing to stage it".to_string());
    }
    if package_hash_matches(&feed.sha256, &measured_sha256)
        && (feed.size == 0 || feed.size == measured_size)
    {
        return Ok(feed);
    }
    if update.BaseRelease.is_some() && !update.DeltasToTarget.is_empty() {
        // Delta path: Velopack verified the delta file against the signed feed, patched the
        // local base package and re-packed the result; record those exact bytes.
        return Ok(StagedPackage {
            version: feed.version,
            file_name: feed.file_name,
            sha256: measured_sha256,
            size: measured_size,
        });
    }
    Err(format!(
        "staged update package is {measured_size} bytes with SHA-256 {measured_sha256}, but the signed feed announced {} bytes with {}; refusing to stage it",
        feed.size, feed.sha256
    ))
}

/// Persists the staged-package digest record. A failed write is fatal to the
/// download: without the record the apply step would have to accept the staged
/// package on Velopack's download-time check alone, and a package swapped in
/// between would then go unverified (the caller quarantines the package).
fn record_staged_package(staged: &StagedPackage) -> Result<(), String> {
    let bytes = toml::to_string(staged)
        .map_err(|err| format!("could not serialise the staged-package digest: {err}"))?;
    crate::io::atomic_fs::write_atomic(&staged_package_path(), bytes.as_bytes())
        .map_err(|err| format!("could not persist the staged-package digest: {err}"))
}

/// Strict variant for the apply path: a record file that exists but cannot
/// be read or parsed is corruption, not the legacy no-record case. Treating
/// it as "no digest" would silently downgrade the pre-apply hash check for
/// a package somebody may have swapped after download.
fn read_staged_package_strict() -> Result<Option<StagedPackage>, String> {
    let path = staged_package_path();
    if !path.exists() {
        return Ok(None);
    }
    let raw = crate::io::atomic_fs::read_capped(&path, 64 * 1024)
        .ok_or_else(|| "staged-package digest record could not be read".to_string())?;
    let raw = String::from_utf8(raw)
        .map_err(|_| "staged-package digest record is not valid UTF-8".to_string())?;
    toml::from_str(&raw)
        .map(Some)
        .map_err(|err| format!("staged-package digest record is corrupt: {err}"))
}

/// Picks the digest the staged package must match: only the digest LeanGet
/// recorded at download time. A digest carried on the pending asset itself
/// comes from the local package manifest, never from an authenticated source,
/// so it is never used. `None` means no recorded digest is available and the
/// apply must be refused.
fn expected_staged_digest(
    pending: &VelopackAsset,
    record: Option<&StagedPackage>,
) -> Option<StagedPackage> {
    if let Some(record) = record
        && record.version == pending.Version
        && record.file_name == pending.FileName
        && !record.sha256.trim().is_empty()
    {
        return Some(record.clone());
    }
    None
}

/// Digest rule for the package that is about to be applied. An unreadable
/// package, a missing authenticated digest, and a size or SHA-256 mismatch
/// are all errors: no record, no apply.
fn verify_staged_package(
    path: &Path,
    file_name: &str,
    expected: Option<&StagedPackage>,
) -> Result<(), String> {
    let actual = crate::core::hash::compute_sha256_hex(path).map_err(|err| {
        format!(
            "could not read downloaded update package {file_name} for its integrity check: {err}"
        )
    })?;
    let Some(expected) = expected else {
        return Err(format!(
            "no signed-feed digest recorded for downloaded update package {file_name}; refusing to apply unverified"
        ));
    };
    let size = std::fs::metadata(path).map(|meta| meta.len()).map_err(|err| {
        format!(
            "could not read downloaded update package {file_name} for its integrity check: {err}"
        )
    })?;
    if expected.size != 0 && expected.size != size {
        return Err(format!(
            "downloaded update package {file_name} has {size} bytes, but the signed feed announced {}; refusing to apply",
            expected.size
        ));
    }
    if !package_hash_matches(&expected.sha256, &actual) {
        return Err(format!(
            "downloaded update package {file_name} failed its integrity check (expected {}, got {actual}); refusing to apply",
            expected.sha256
        ));
    }
    Ok(())
}

/// Re-verifies the pending package on disk against the digest LeanGet recorded when it
/// downloaded the update (the signed feed's SHA-256 for a full download, or the measured digest
/// of the delta-reconstructed package; LG-004). Velopack 1.2.161 checks the feed digest at
/// download time (`verify_package_checksum`), but `get_update_pending_restart` rebuilds the asset
/// with an empty `SHA256`, so that value cannot be the pre-apply source (P1-1). This second
/// check closes the window in which the staged package in
/// `%LOCALAPPDATA%\LeanGet.App\packages\` could be swapped between download and
/// restart/exit-apply. A package without a matching
/// `pending_update.toml` (legacy or planted) is discarded and must be
/// re-downloaded through the signed feed; it is never applied on readability
/// alone. The feed itself is authenticated by the pinned Ed25519 signature
/// (LG-002, verified in 'get_release_feed').
fn verify_pending_package(pending: &VelopackAsset) -> Result<(), String> {
    // Re-validate before joining: a crafted staged manifest must never aim
    // the hash read (or the quarantine deletes below) outside the packages dir.
    if !is_plain_asset_name(&pending.FileName) {
        return Err(format!(
            "invalid package name {:?} in the staged update",
            pending.FileName
        ));
    }
    // Same public locator Velopack's own manager builds from the current exe.
    let locator = velopack::locator::auto_locate_app_manifest(
        velopack::locator::LocationContext::FromCurrentExe,
    )
    .map_err(|err| format!("could not locate the Velopack install: {err}"))?;
    let path = locator.get_packages_dir().join(&pending.FileName);
    let record = match read_staged_package_strict() {
        Ok(record) => record,
        Err(err) => {
            // Existing-but-corrupt record: quarantine package + record so
            // the next start does not loop, and refuse this apply.
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_file(staged_package_path());
            return Err(err);
        }
    };
    // An existing record that does not describe this pending package (stale
    // or displaced) must not silently downgrade the apply to the
    // no-digest legacy path: fail, and drop only the record (the package
    // itself is Velopack's pending file; a fresh check re-records it).
    if let Some(record) = &record
        && (record.version != pending.Version
            || record.file_name != pending.FileName
            || record.sha256.trim().is_empty())
    {
        // Package too: deleting only the record would let the next check
        // short-circuit to Ready and apply it with no digest at all.
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(staged_package_path());
        return Err(
            "staged-package digest record does not match the pending update; refusing to apply unverified"
                .to_string(),
        );
    }
    if record.is_none() {
        // No digest record at all: discard the unverifiable package so the
        // next check re-downloads it through the signed feed instead of
        // short-circuiting to Ready / auto-applying on quit.
        let _ = std::fs::remove_file(&path);
        return Err(
            "no signed-feed digest recorded for the pending update; refusing to apply unverified"
                .to_string(),
        );
    }
    let result = verify_staged_package_with_record(pending, &path, record.as_ref());
    if let Err(err) = &result
        && (err.contains("failed its integrity check") || err.contains("signed feed announced"))
    {
        // Digest mismatch: the staged bytes are not what the signed feed
        // announced. Quarantine package + record so the next check does not
        // loop Ready→fail on the same bad bytes.
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(staged_package_path());
    }
    result
}

/// The apply-path rule with the staged path and recorded digest injected, so the
/// empty-digest / matching / wrong / missing-package cases are testable without a Velopack install
/// (AIO P3-10). [`verify_pending_package`] is the only production caller and only supplies the
/// locator path and LeanGet's `pending_update.toml` record.
fn verify_staged_package_with_record(
    pending: &VelopackAsset,
    path: &Path,
    record: Option<&StagedPackage>,
) -> Result<(), String> {
    let expected = expected_staged_digest(pending, record);
    verify_staged_package(path, &pending.FileName, expected.as_ref())
}

fn apply_pending(
    manager: &UpdateManager,
    pending: &VelopackAsset,
    mode: ApplyMode,
) -> Result<(), velopack::Error> {
    verify_pending_package(pending).map_err(velopack::Error::Other)?;
    let (silent, restart) = mode.velopack_flags();
    manager.wait_exit_then_apply_updates(pending, silent, restart, Vec::<String>::new())
}

/// Starts the Velopack updater, which waits for this process to exit, applies the downloaded
/// package and starts LeanGet again. The caller must then quit LeanGet normally (state flush).
pub fn restart_to_apply(manager: &UpdateManager) -> Result<(), String> {
    let _running = RestartApplyRunningGuard::enter();
    // Claim apply first, then the download gate, and only then fetch the
    // pending asset: no new download can rewrite the staged package (or its
    // digest record) in the window between claiming and applying. The claim
    // is retried boundedly: the quit path may hold it briefly (verify), and
    // this thread must not silently no-op into an on-exit apply when the
    // user explicitly asked for a restart.
    let claim_deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        if !APPLY_SCHEDULED.swap(true, Ordering::SeqCst) {
            break;
        }
        if std::time::Instant::now() >= claim_deadline {
            // Surface the failure (and clear the intent) instead of a
            // silent Ok(()) that strands RESTART_INTENT for the session.
            RESTART_INTENT.store(false, Ordering::SeqCst);
            return Err(
                "another apply is already scheduled; restart-to-update did not run".to_string(),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let in_flight = match DownloadInFlight::enter() {
        Ok(guard) => guard,
        Err(err) => {
            APPLY_SCHEDULED.store(false, Ordering::SeqCst);
            RESTART_INTENT.store(false, Ordering::SeqCst);
            return Err(err);
        }
    };
    let result = (|| {
        let pending = manager
            .get_update_pending_restart()
            .ok_or_else(|| "No downloaded update was found.".to_string())?;
        apply_pending(manager, &pending, ApplyMode::RestartNow)
            .map_err(|err| format!("Could not start the updater: {err}"))
    })();
    drop(in_flight);
    if result.is_err() {
        APPLY_SCHEDULED.store(false, Ordering::SeqCst);
        RESTART_INTENT.store(false, Ordering::SeqCst);
    }
    result
}

/// Called last when LeanGet exits: a downloaded but not yet applied package is installed silently
/// after the process ends, without restarting LeanGet. Offline and never fails the exit.
pub fn apply_pending_on_exit() -> Option<String> {
    // A user-requested restart owns the apply; do not claim first and
    // silently downgrade it to a silent on-exit install.
    if RESTART_INTENT.load(Ordering::SeqCst) {
        return Some("restart-to-update scheduled; on-exit apply skipped".to_string());
    }
    // Single swap claim at entry (mirrors restart_to_apply): a detached
    // restart task and this quit path can never both schedule an apply.
    if APPLY_SCHEDULED.swap(true, Ordering::SeqCst) {
        return None;
    }
    // Claim the download gate itself (not just load it): a download starting
    // after this check would rewrite the staged package under the verify.
    let in_flight = match DownloadInFlight::enter() {
        Ok(guard) => guard,
        Err(_) => {
            APPLY_SCHEDULED.store(false, Ordering::SeqCst);
            return None;
        }
    };
    let result = (|| {
        let manager = UpdateManager::new(NoneSource {}, None, None).ok()?;
        let pending = manager.get_update_pending_restart()?;
        match apply_pending(&manager, &pending, ApplyMode::OnExit) {
            Ok(()) => Some(format!("update {} applies after exit", pending.Version)),
            Err(err) => Some(format!(
                "update {} could not be scheduled: {err}",
                pending.Version
            )),
        }
    })();
    drop(in_flight);
    if result.is_none() {
        APPLY_SCHEDULED.store(false, Ordering::SeqCst);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(version: &str, file_name: &str) -> VelopackAsset {
        VelopackAsset {
            Version: version.to_string(),
            FileName: file_name.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn feed_stays_on_latest_but_asset_urls_are_version_specific() {
        assert_eq!(
            feed_url("win").expect("win channel"),
            "https://github.com/rolarocka/LeanGet/releases/latest/download/releases.win.json"
        );
        assert_eq!(
            asset_url(&asset("0.1.5", "LeanGet.App-0.1.5-full.nupkg")).expect("package"),
            "https://github.com/rolarocka/LeanGet/releases/download/v0.1.5/LeanGet.App-0.1.5-full.nupkg"
        );
        // LG-007: an older delta lives in its own release, not under 'latest'.
        assert_eq!(
            asset_url(&asset("0.1.8", "LeanGet.App-0.1.8-delta.nupkg")).expect("delta"),
            "https://github.com/rolarocka/LeanGet/releases/download/v0.1.8/LeanGet.App-0.1.8-delta.nupkg"
        );
        for bad in [
            "",
            "../x.nupkg",
            "a/b.nupkg",
            "https://evil.example/x",
            ".hidden",
            "a b",
        ] {
            assert!(
                asset_url(&asset("0.1.8", bad)).is_err(),
                "{bad:?} must be rejected as a file name"
            );
        }
        for bad_version in [
            "", "0.1", "v0.1.8", "0.1.8.1", "../0.1.8", "0.1.8/x", "0.1.8-", "0.1.8-..", "a.b.c",
        ] {
            assert!(
                asset_url(&asset(bad_version, "LeanGet.App-0.1.8-delta.nupkg")).is_err(),
                "{bad_version:?} must be rejected as a version"
            );
        }
        assert!(valid_release_version("0.1.8-beta.1+build5"));
        assert!(feed_url("win/../x").is_err());
        assert!(feed_url("").is_err());
    }

    #[test]
    fn feed_signature_verification_accepts_only_valid_offline_signatures() {
        // Fixed Ed25519 test vector over the empty message, generated independently
        // with Node's crypto (not LeanGet's key and not this code path).
        let public_key =
            decode_hex_bytes("7416456745381f5d49f1329d4c9eee67d4fdb6528a720c3642d074bbe360708a")
                .expect("vector public key");
        let signature = decode_hex_bytes(
            "ce44161f8129a40953a6624d335000f0ffbf73bc6aae33134dc5d5fe5b724477f4aa1935a512b6c80fa02db58f2198d48e0f332caf814dfc455b8a593461d809",
        )
        .expect("vector signature");
        assert!(verify_signature_with_key(b"", &signature, &public_key));
        assert!(!verify_signature_with_key(
            b"tampered",
            &signature,
            &public_key
        ));
        let mut forged = signature.clone();
        forged[0] ^= 1;
        assert!(!verify_signature_with_key(b"", &forged, &public_key));
        assert!(!verify_signature_with_key(
            b"",
            &signature[..63],
            &public_key
        ));
    }

    #[test]
    fn pinned_feed_key_rejects_unsigned_or_forged_feeds() {
        // No valid signature for the pinned production key exists in a test: every
        // presented value must fail closed, even with a matching package SHA-256.
        assert!(verify_feed_signature(b"{\"Assets\":[]}", &[0u8; 64]).is_err());
        assert!(verify_feed_signature(b"{}", &[]).is_err());
        assert!(verify_feed_signature(b"{}", &[7u8; 63]).is_err());
    }

    #[test]
    fn hex_signature_decoding_is_strict() {
        assert_eq!(
            decode_hex_bytes("00ff10").expect("lowercase hex"),
            vec![0, 255, 16]
        );
        assert_eq!(
            decode_hex_bytes("  00FF10\n").expect("trimmed uppercase hex"),
            vec![0, 255, 16]
        );
        assert!(decode_hex_bytes("abc").is_err(), "odd length");
        assert!(decode_hex_bytes("zz").is_err(), "non-hex");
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
    fn package_hash_matching_is_case_insensitive_and_never_matches_empty() {
        assert!(package_hash_matches("AB12", "ab12"));
        assert!(package_hash_matches("ab12", "ab12"));
        assert!(!package_hash_matches("", ""));
        assert!(!package_hash_matches("   ", "   "));
        assert!(!package_hash_matches("ab12", "ab13"));
    }

    #[test]
    fn apply_mode_matches_velopack_flag_order() {
        // Velopack: wait_exit_then_apply_updates(package, silent, restart, args).
        assert_eq!(ApplyMode::RestartNow.velopack_flags(), (false, true));
        assert_eq!(ApplyMode::OnExit.velopack_flags(), (true, false));
    }

    #[test]
    fn http_errors_name_private_or_missing_release_assets() {
        let missing = http_status_error("update feed", reqwest::StatusCode::NOT_FOUND).to_string();
        assert!(missing.contains("404"), "{missing}");
        assert!(missing.contains("must be public"), "{missing}");
        let server = http_status_error(
            "update download",
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
        )
        .to_string();
        assert_eq!(
            server,
            "update download returned HTTP 500 Internal Server Error"
        );
    }

    #[test]
    fn manager_classification_reports_a_broken_install() {
        let portable = classify_manager(Err(velopack::Error::NotInstalled("not installed".into())));
        assert!(matches!(portable, Ok(None)));
        let broken =
            match classify_manager(Err(velopack::Error::Other("sq.version is corrupt".into()))) {
                Err(err) => err,
                Ok(_) => panic!("a broken install must surface"),
            };
        assert!(broken.contains("unreadable"), "{broken}");
        assert!(broken.contains("sq.version is corrupt"), "{broken}");
    }

    #[test]
    fn feed_replay_below_the_highest_seen_version_is_refused() {
        assert_eq!(parse_version_tuple("v0.1.8"), Some((0, 1, 8)));
        assert_eq!(parse_version_tuple("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version_tuple("junk"), None);
        assert!(check_feed_monotonic(Some((0, 1, 7)), Some((0, 1, 8))).is_err());
        assert!(check_feed_monotonic(Some((0, 1, 8)), Some((0, 1, 8))).is_ok());
        assert!(check_feed_monotonic(Some((0, 2, 0)), Some((0, 1, 8))).is_ok());
        assert!(check_feed_monotonic(Some((0, 1, 7)), None).is_ok());
        assert!(check_feed_monotonic(None, Some((0, 1, 8))).is_ok());
    }

    #[test]
    fn development_builds_are_not_installed() {
        // Test binaries never live in a Velopack install folder.
        assert!(UpdateManager::new(NoneSource {}, None, None).is_err());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("leanget_app_update_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn staged(version: &str, file_name: &str, sha256: &str, size: u64) -> StagedPackage {
        StagedPackage {
            version: version.to_string(),
            file_name: file_name.to_string(),
            sha256: sha256.to_string(),
            size,
        }
    }

    #[test]
    fn pending_asset_rebuilt_by_velopack_has_no_digest() {
        // `local_path_to_asset` in velopack 1.2.161 always builds the pending asset this way.
        let pending = asset("0.1.8", "LeanGet.App-0.1.8-full.nupkg");
        assert_eq!(pending.SHA256, "");
        assert_eq!(expected_staged_digest(&pending, None), None);
    }

    #[test]
    fn staged_digest_prefers_the_recorded_feed_digest() {
        let pending = asset("0.1.8", "LeanGet.App-0.1.8-full.nupkg");
        let record = staged("0.1.8", "LeanGet.App-0.1.8-full.nupkg", "AABB", 42);
        assert_eq!(
            expected_staged_digest(&pending, Some(&record)),
            Some(record)
        );
    }

    #[test]
    fn staged_digest_ignores_records_for_other_packages() {
        let pending = asset("0.1.8", "LeanGet.App-0.1.8-full.nupkg");
        let wrong_name = staged("0.1.8", "LeanGet.App-0.1.7-full.nupkg", "aabb", 42);
        let wrong_version = staged("0.1.7", "LeanGet.App-0.1.8-full.nupkg", "aabb", 42);
        assert_eq!(expected_staged_digest(&pending, Some(&wrong_name)), None);
        assert_eq!(expected_staged_digest(&pending, Some(&wrong_version)), None);
    }

    #[test]
    fn staged_digest_never_trusts_the_pending_assets_own_digest() {
        // The pending asset is rebuilt from the local package; its SHA256
        // field is not signed-feed data and must not authorise an apply.
        let mut pending = asset("0.1.8", "LeanGet.App-0.1.8-full.nupkg");
        pending.SHA256 = "a".repeat(64);
        pending.Size = 42;
        assert_eq!(expected_staged_digest(&pending, None), None);
    }

    #[test]
    fn staged_package_record_round_trips_through_toml() {
        let record = staged("0.1.8", "LeanGet.App-0.1.8-full.nupkg", "aabb", 42);
        let text = toml::to_string(&record).expect("serialise");
        assert_eq!(
            toml::from_str::<StagedPackage>(&text).expect("parse"),
            record
        );
    }

    #[test]
    fn missing_package_is_reported_even_without_a_digest() {
        let dir = temp_dir("missing");
        let path = dir.join("missing.nupkg");
        let err = verify_staged_package(&path, "missing.nupkg", None).expect_err("missing package");
        assert!(err.contains("could not read"), "{err}");
    }

    #[test]
    fn package_without_a_recorded_digest_is_refused() {
        let dir = temp_dir("no_digest");
        let path = dir.join("pkg.nupkg");
        std::fs::write(&path, b"package bytes").expect("write package");
        let err = verify_staged_package(&path, "pkg.nupkg", None).expect_err("no record, no apply");
        assert!(err.contains("refusing to apply unverified"), "{err}");
    }

    #[test]
    fn matching_package_matches_a_case_insensitive_feed_digest() {
        let dir = temp_dir("match");
        let path = dir.join("pkg.nupkg");
        std::fs::write(&path, b"package bytes").expect("write package");
        let digest = crate::core::hash::compute_sha256_hex(&path).expect("hash");
        let size = std::fs::metadata(&path).expect("metadata").len();
        let expected = staged("0.1.8", "pkg.nupkg", &digest.to_ascii_uppercase(), size);
        assert!(verify_staged_package(&path, "pkg.nupkg", Some(&expected)).is_ok());
    }

    #[test]
    fn tampered_package_fails_its_integrity_check() {
        let dir = temp_dir("tamper");
        let path = dir.join("pkg.nupkg");
        std::fs::write(&path, b"tampered bytes").expect("write package");
        let size = std::fs::metadata(&path).expect("metadata").len();
        let zero_digest = "0".repeat(64);
        let expected = staged("0.1.8", "pkg.nupkg", &zero_digest, size);
        let err = verify_staged_package(&path, "pkg.nupkg", Some(&expected)).expect_err("tampered");
        assert!(err.contains("integrity check"), "{err}");
    }

    #[test]
    fn size_mismatch_is_rejected_even_when_the_digest_matches() {
        let dir = temp_dir("size");
        let path = dir.join("pkg.nupkg");
        std::fs::write(&path, b"package bytes").expect("write package");
        let digest = crate::core::hash::compute_sha256_hex(&path).expect("hash");
        let size = std::fs::metadata(&path).expect("metadata").len();
        let expected = staged("0.1.8", "pkg.nupkg", &digest, size + 1);
        let err = verify_staged_package(&path, "pkg.nupkg", Some(&expected)).expect_err("size");
        assert!(
            err.contains("bytes, but the signed feed announced"),
            "{err}"
        );
    }

    /// AIO P3-10: the apply-path harness around the exact rule production
    /// uses. A pending asset rebuilt by Velopack carries an empty `SHA256`;
    /// with no LeanGet record the package is refused, never auto-applied.
    #[test]
    fn apply_path_refuses_a_digestless_pending_asset_without_a_record() {
        let dir = temp_dir("harness_empty");
        let path = dir.join("LeanGet.App-0.1.8-full.nupkg");
        std::fs::write(&path, b"package bytes").expect("write package");
        let pending = asset("0.1.8", "LeanGet.App-0.1.8-full.nupkg");

        let err = verify_staged_package_with_record(&pending, &path, None)
            .expect_err("a planted/legacy package must not be applied");
        assert!(err.contains("refusing to apply unverified"), "{err}");
    }

    #[test]
    fn apply_path_reports_a_missing_package_even_for_a_digestless_asset() {
        let dir = temp_dir("harness_missing");
        let path = dir.join("missing.nupkg");
        let pending = asset("0.1.8", "missing.nupkg");

        let err = verify_staged_package_with_record(&pending, &path, None)
            .expect_err("a missing package must not be applied");
        assert!(err.contains("could not read"), "{err}");
    }

    #[test]
    fn apply_path_accepts_a_package_matching_the_recorded_feed_digest() {
        let dir = temp_dir("harness_match");
        let path = dir.join("pkg.nupkg");
        std::fs::write(&path, b"package bytes").expect("write package");
        let digest = crate::core::hash::compute_sha256_hex(&path).expect("hash");
        let size = std::fs::metadata(&path).expect("metadata").len();
        let pending = asset("0.1.8", "pkg.nupkg");
        let record = staged("0.1.8", "pkg.nupkg", &digest.to_ascii_uppercase(), size);

        assert_eq!(
            verify_staged_package_with_record(&pending, &path, Some(&record)),
            Ok(())
        );
    }

    #[test]
    fn apply_path_rejects_a_package_that_no_longer_matches_the_recorded_digest() {
        let dir = temp_dir("harness_swap");
        let path = dir.join("pkg.nupkg");
        std::fs::write(&path, b"package bytes").expect("write package");
        let size = std::fs::metadata(&path).expect("metadata").len();
        let pending = asset("0.1.8", "pkg.nupkg");
        // The signed feed announced a different package than the one now on disk.
        let record = staged("0.1.8", "pkg.nupkg", &"0".repeat(64), size);

        let err = verify_staged_package_with_record(&pending, &path, Some(&record))
            .expect_err("a swapped package must be refused");
        assert!(err.contains("integrity check"), "{err}");
    }

    #[test]
    fn apply_path_refuses_a_record_for_another_version_or_an_empty_digest() {
        let dir = temp_dir("harness_stale_record");
        let path = dir.join("pkg.nupkg");
        std::fs::write(&path, b"package bytes").expect("write package");
        let size = std::fs::metadata(&path).expect("metadata").len();
        let pending = asset("0.1.8", "pkg.nupkg");

        // A stale record (another version) and an empty digest are both
        // "no authenticated digest for this package": refuse the apply.
        let stale = staged("0.1.7", "pkg.nupkg", &"0".repeat(64), size);
        assert!(verify_staged_package_with_record(&pending, &path, Some(&stale)).is_err());
        let empty = staged("0.1.8", "pkg.nupkg", "", size);
        assert!(verify_staged_package_with_record(&pending, &path, Some(&empty)).is_err());
    }

    fn staged_update(
        version: &str,
        file_name: &str,
        sha256: &str,
        size: u64,
        delta: bool,
    ) -> PackageUpdate {
        let target = VelopackAsset {
            PackageId: "LeanGet.App".to_string(),
            Version: version.to_string(),
            Type: "Full".to_string(),
            FileName: file_name.to_string(),
            SHA256: sha256.to_string(),
            Size: size,
            ..Default::default()
        };
        if delta {
            PackageUpdate {
                TargetFullRelease: target,
                BaseRelease: Some(VelopackAsset {
                    PackageId: "LeanGet.App".to_string(),
                    Version: "0.1.11".to_string(),
                    Type: "Full".to_string(),
                    FileName: "LeanGet.App-0.1.11-full.nupkg".to_string(),
                    ..Default::default()
                }),
                DeltasToTarget: vec![VelopackAsset {
                    PackageId: "LeanGet.App".to_string(),
                    Version: version.to_string(),
                    Type: "Delta".to_string(),
                    FileName: format!("LeanGet.App-{version}-delta.nupkg"),
                    ..Default::default()
                }],
                IsDowngrade: false,
            }
        } else {
            PackageUpdate {
                TargetFullRelease: target,
                BaseRelease: None,
                DeltasToTarget: Vec::new(),
                IsDowngrade: false,
            }
        }
    }

    #[test]
    fn full_download_records_the_feed_digest_of_the_staged_bytes() {
        let feed_sha = "A".repeat(64);
        let update = staged_update(
            "0.1.12",
            "LeanGet.App-0.1.12-full.nupkg",
            &feed_sha,
            100,
            false,
        );
        let record = staged_record_from_download(&update, &feed_sha.to_ascii_lowercase(), 100)
            .expect("full download matches the feed");
        assert_eq!(record.sha256, feed_sha.to_ascii_lowercase());
        assert_eq!(record.size, 100);
        assert_eq!(record.file_name, "LeanGet.App-0.1.12-full.nupkg");
        assert_eq!(record.version, "0.1.12");
    }

    #[test]
    fn full_download_that_differs_from_the_feed_digest_is_refused() {
        let update = staged_update(
            "0.1.12",
            "LeanGet.App-0.1.12-full.nupkg",
            &"a".repeat(64),
            100,
            false,
        );
        let err = staged_record_from_download(&update, &"b".repeat(64), 100)
            .expect_err("a full download must match the signed feed");
        assert!(err.contains("refusing to stage"), "{err}");
        let size_err = staged_record_from_download(&update, &"a".repeat(64), 101)
            .expect_err("a full download's size must match the signed feed");
        assert!(size_err.contains("refusing to stage"), "{size_err}");
    }

    #[test]
    fn delta_download_records_the_reconstructed_package_digest() {
        // 0.1.12 observed: the delta-reconstructed full package is 8,257,957 B with SHA-256
        // 6a4616f0..., while the feed's full asset is 8,056,778 B with SHA-256 6d1c5052....
        let feed_sha = "6d1c5052".repeat(8);
        let reconstructed_sha = "6a4616f0".repeat(8);
        let update = staged_update(
            "0.1.12",
            "LeanGet.App-0.1.12-full.nupkg",
            &feed_sha,
            8_056_778,
            true,
        );
        let record = staged_record_from_download(&update, &reconstructed_sha, 8_257_957)
            .expect("a delta-reconstructed package is recorded by its measured bytes");
        assert_eq!(record.sha256, reconstructed_sha);
        assert_eq!(record.size, 8_257_957);
        assert_eq!(record.file_name, "LeanGet.App-0.1.12-full.nupkg");
        assert_eq!(record.version, "0.1.12");
    }

    #[test]
    fn delta_fallback_full_download_keeps_the_feed_digest() {
        // Velopack falls back to downloading the full package when the delta fails; those
        // bytes match the feed digest even though the update carries a delta list.
        let feed_sha = "c".repeat(64);
        let update = staged_update(
            "0.1.12",
            "LeanGet.App-0.1.12-full.nupkg",
            &feed_sha,
            100,
            true,
        );
        let record = staged_record_from_download(&update, &feed_sha, 100)
            .expect("fallback full download matches the feed");
        assert_eq!(record.sha256, feed_sha);
        assert_eq!(record.size, 100);
    }

    #[test]
    fn staged_record_requires_a_valid_feed_digest_and_measured_digest() {
        let update = staged_update("0.1.12", "LeanGet.App-0.1.12-full.nupkg", "", 100, true);
        let err = staged_record_from_download(&update, &"d".repeat(64), 100)
            .expect_err("a feed without a digest must not stage");
        assert!(err.contains("no valid SHA-256"), "{err}");

        let valid = staged_update(
            "0.1.12",
            "LeanGet.App-0.1.12-full.nupkg",
            &"e".repeat(64),
            100,
            true,
        );
        assert!(staged_record_from_download(&valid, "not-a-digest", 100).is_err());
    }

    #[test]
    fn pending_asset_requires_matching_non_empty_digest_record() {
        let pending = asset("0.1.13", "LeanGet.App-0.1.13-full.nupkg");
        let good = Ok(Some(staged(
            "0.1.13",
            "LeanGet.App-0.1.13-full.nupkg",
            &"a".repeat(64),
            100,
        )));
        assert!(pending_asset_matches_record(&pending, &good));
        assert!(!pending_asset_matches_record(&pending, &Ok(None)));
        assert!(!pending_asset_matches_record(
            &pending,
            &Err("corrupt".to_string())
        ));
        let wrong_version = Ok(Some(staged(
            "0.1.12",
            "LeanGet.App-0.1.13-full.nupkg",
            &"a".repeat(64),
            100,
        )));
        assert!(!pending_asset_matches_record(&pending, &wrong_version));
        let empty_digest = Ok(Some(staged(
            "0.1.13",
            "LeanGet.App-0.1.13-full.nupkg",
            "   ",
            100,
        )));
        assert!(!pending_asset_matches_record(&pending, &empty_digest));
    }

    #[test]
    fn clear_restart_intent_resets_both_intent_and_running_flags() {
        note_restart_intent();
        assert!(restart_intent_pending());
        assert!(RESTART_APPLY_RUNNING.load(Ordering::SeqCst));

        clear_restart_intent();
        assert!(!restart_intent_pending());
        assert!(!RESTART_INTENT.load(Ordering::SeqCst));
        assert!(!RESTART_APPLY_RUNNING.load(Ordering::SeqCst));
    }
}
