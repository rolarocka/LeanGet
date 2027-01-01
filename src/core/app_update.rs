//! In-app updates for installed copies (Velopack; docs/RUNBOOK.md section 10 — the original
//! INSTALLER-PLAN.md step 5 was removed in the Dec 2026 cleanup and is preserved in git history).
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

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime};

use futures_util::StreamExt;
use reqwest::Client;
use reqwest::header::USER_AGENT;
use tokio::runtime::Handle;

use crate::core::log_redact::redact_log_text;
use velopack::bundle::{Manifest, parse_package_file_path, read_manifest_from_string};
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
/// A '.nupkg.download' temp younger than this may still belong to a crashed
/// or running download; the orphan sweep (LG-R18-006) only deletes older ones.
const STALE_DOWNLOAD_TEMP_AGE: Duration = Duration::from_secs(60 * 60);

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

/// Strict triplet parser for the monotonic (replay) check (LG-R13-009):
/// exactly `MAJOR.MINOR.PATCH` (all three parts present, digits only, no
/// extra components, no leading `v`, no missing minor/patch defaulting to
/// 0) with an optional `-prerelease`/`+build` suffix validated by
/// [`valid_release_version`]. The suffix is stripped for the compare only:
/// `0.6.0-beta` compares as triplet `(0, 6, 0)` and the persisted floor is
/// that triplet, so a prerelease can never lower the stored floor below
/// its triplet and suffix ordering is deliberately not distinguished here
/// (keep `max(stored, triplet)` semantics in [`enforce_feed_monotonic_at`]).
/// `pub(crate)` so the portable GitHub-release check in `crate::core::update`
/// can delegate to this one strict rule (it strips a single optional `v`/`V`
/// tag prefix first); no behaviour change for the Velopack path.
pub(crate) fn parse_version_tuple(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim();
    if !valid_release_version(trimmed) {
        return None;
    }
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    // LG-035: a fourth component is malformed, not silently ignored.
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// A parsed strict version with its prerelease, for semver precedence.
/// The monotonic floor stores this full form: a prerelease floor must not
/// be rounded up to its release triplet (that would refuse the release's
/// own later prereleases and misstate what was seen), and a release must
/// outrank its prereleases.
pub(crate) type VersionKey = (u64, u64, u64, Option<String>);

pub(crate) fn parse_version_key(raw: &str) -> Option<VersionKey> {
    let trimmed = raw.trim();
    if !valid_release_version(trimmed) {
        return None;
    }
    let (major, minor, patch) = parse_version_tuple(trimmed)?;
    let before_build = trimmed.split('+').next()?;
    let prerelease = before_build.split_once('-').map(|(_, pre)| pre.to_string());
    Some((major, minor, patch, prerelease))
}

pub(crate) fn format_version_key(key: &VersionKey) -> String {
    match &key.3 {
        Some(pre) => format!("{}.{}.{}-{}", key.0, key.1, key.2, pre),
        None => format!("{}.{}.{}", key.0, key.1, key.2),
    }
}

/// Semver §11 precedence. Numeric prerelease identifiers compare by
/// magnitude at any length (length-then-lexical on the digit string), so
/// a 30-digit identifier cannot overflow into the alphanumeric class.
pub(crate) fn compare_version_keys(a: &VersionKey, b: &VersionKey) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let core = (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2));
    if core != Ordering::Equal {
        return core;
    }
    match (&a.3, &b.3) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(left), Some(right)) => {
            let mut left_parts = left.split('.');
            let mut right_parts = right.split('.');
            loop {
                match (left_parts.next(), right_parts.next()) {
                    (None, None) => return Ordering::Equal,
                    (None, Some(_)) => return Ordering::Less,
                    (Some(_), None) => return Ordering::Greater,
                    (Some(l), Some(r)) => {
                        let l_num = l.bytes().all(|byte| byte.is_ascii_digit());
                        let r_num = r.bytes().all(|byte| byte.is_ascii_digit());
                        let ordering = match (l_num, r_num) {
                            (true, true) => {
                                let l_trim = l.trim_start_matches('0');
                                let r_trim = r.trim_start_matches('0');
                                l_trim
                                    .len()
                                    .cmp(&r_trim.len())
                                    .then_with(|| l_trim.cmp(r_trim))
                            }
                            (true, false) => Ordering::Less,
                            (false, true) => Ordering::Greater,
                            (false, false) => l.cmp(r),
                        };
                        if ordering != Ordering::Equal {
                            return ordering;
                        }
                    }
                }
            }
        }
    }
}

/// Highest strict version in the feed. Any asset whose version is not a
/// strict semver (e.g. `1.2.3.4`, `1.2`, `v1.2.3`, `01.2.3`) refuses the
/// whole feed instead of being silently skipped by a lenient `filter_map`.
fn feed_highest_version(feed: &VelopackAssetFeed) -> Result<Option<VersionKey>, String> {
    let mut highest: Option<VersionKey> = None;
    for asset in &feed.Assets {
        let parsed = parse_version_key(&asset.Version).ok_or_else(|| {
            format!(
                "update feed refused: asset version {:?} is not a strict MAJOR.MINOR.PATCH version",
                asset.Version
            )
        })?;
        highest = Some(match highest {
            None => parsed,
            Some(prev) => {
                if compare_version_keys(&parsed, &prev) == std::cmp::Ordering::Greater {
                    parsed
                } else {
                    prev
                }
            }
        });
    }
    Ok(highest)
}

/// Pure replay rule: a feed whose newest asset is older (semver
/// precedence, prereleases included) than the newest feed version
/// already seen is refused.
fn check_feed_monotonic(
    highest: Option<&VersionKey>,
    stored: Option<&VersionKey>,
) -> Result<(), String> {
    if let (Some(highest), Some(stored)) = (highest, stored)
        && compare_version_keys(highest, stored) == std::cmp::Ordering::Less
    {
        return Err(format!(
            "update feed replay refused: feed offers {} but {} was already seen",
            format_version_key(highest),
            format_version_key(stored)
        ));
    }
    Ok(())
}

const FEED_HIGHEST_VERSION_FILE: &str = "feed_highest_version.txt";

/// Reads the stored floor. `Ok(None)` means the file does not exist yet
/// (first seen — accepted, see [`enforce_feed_monotonic_at`]). A file that
/// EXISTS but is unreadable, non-UTF-8, oversized or unparseable by the
/// strict parser is fail-closed (`Err`): the old code collapsed all of
/// those to `stored = None` and then accepted any signed old feed.
fn read_stored_feed_highest(path: &Path) -> Result<Option<VersionKey>, String> {
    match path.symlink_metadata() {
        // NotADirectory (a parent component is a regular file) also means
        // "no stored file can exist there" — treat as missing so the
        // persist attempt below is what fails loudly (LG-R13-009(c)).
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(err) => {
            return Err(format!(
                "update feed replay guard: stored highest-version file {} could not be inspected ({err}); refusing the feed",
                path.display()
            ));
        }
        Ok(_) => {}
    }
    let raw = crate::io::atomic_fs::read_capped(path, 128).ok_or_else(|| {
        format!(
            "update feed replay guard: stored highest-version file {} exists but could not be read; refusing the feed",
            path.display()
        )
    })?;
    let text = String::from_utf8(raw).map_err(|_| {
        format!(
            "update feed replay guard: stored highest-version file {} is not valid UTF-8; refusing the feed",
            path.display()
        )
    })?;
    parse_version_key(text.trim()).map(Some).ok_or_else(|| {
        format!(
            "update feed replay guard: stored highest-version file {} is corrupt ({:?}); refusing the feed",
            path.display(),
            text.trim()
        )
    })
}

fn enforce_feed_monotonic(feed: &VelopackAssetFeed) -> Result<(), String> {
    let path = crate::config::app_data_dir().join(FEED_HIGHEST_VERSION_FILE);
    enforce_feed_monotonic_at(feed, &path)
}

/// Replay guard with an explicit stored-path seam (tests).
///
/// * Invalid asset version (strict parser) -> feed refused.
/// * Stored file exists but unreadable/corrupt -> fail-closed refuse.
/// * Stored file missing (first seen) -> accept and persist, but never
///   below the embedded floor ([`embedded_feed_floor`]): a *deleted*
///   stored file can no longer replay a feed older than this build.

/// * Prerelease feed versions compare/persist with their prerelease
///   (semver precedence) and never lower the floor.
/// * Persist failure after a new highest was accepted -> refuse this run
///   (`Err`, so `get_release_feed` offers/applies nothing) instead of the
///   old diag-only continue that offered an update whose floor was never
///   recorded.
/// Embedded anti-rollback floor: this binary never accepts a signed feed
/// whose newest asset is older than the version it was built as, even if
/// the stored high-water-mark file was deleted. Deleting local state can
/// therefore no longer replay a feed older than the installed build.
fn embedded_feed_floor() -> Option<VersionKey> {
    parse_version_key(env!("CARGO_PKG_VERSION"))
}

fn effective_feed_floor(
    stored: Option<VersionKey>,
    embedded: Option<VersionKey>,
) -> Option<VersionKey> {
    match (stored, embedded) {
        (Some(stored), Some(embedded)) => {
            if compare_version_keys(&embedded, &stored) == std::cmp::Ordering::Greater {
                Some(embedded)
            } else {
                Some(stored)
            }
        }
        (stored, embedded) => stored.or(embedded),
    }
}

fn enforce_feed_monotonic_at(feed: &VelopackAssetFeed, path: &Path) -> Result<(), String> {
    enforce_feed_monotonic_with_floor(feed, path, embedded_feed_floor())
}

fn enforce_feed_monotonic_with_floor(
    feed: &VelopackAssetFeed,
    path: &Path,
    embedded: Option<VersionKey>,
) -> Result<(), String> {
    let highest = feed_highest_version(feed)?;
    let stored = read_stored_feed_highest(path)?;
    let floor = effective_feed_floor(stored.clone(), embedded);
    check_feed_monotonic(highest.as_ref(), floor.as_ref())?;
    if let Some(highest) = &highest
        && stored.as_ref().is_none_or(|stored| {
            compare_version_keys(highest, stored) == std::cmp::Ordering::Greater
        })
    {
        // Persist the full version (prerelease included), never rounded
        // up to the release triplet.
        let text = format_version_key(highest);
        crate::io::atomic_fs::write_atomic(path, text.as_bytes()).map_err(|err| {
            crate::io::diag::note(&format!(
                "could not persist highest update-feed version: {err}"
            ));
            format!(
                "update feed replay guard: could not persist the new highest feed version {text} ({err}); refusing to offer or apply an update this run"
            )
        })?;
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
        && channel.len() <= 32
        && !channel.starts_with(['.', '-', '_'])
        && !channel.ends_with(['.', '-', '_'])
        && !channel.contains("..")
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
    // Strict semver: MAJOR.MINOR.PATCH with no leading zeros and a sane
    // magnitude cap (a 30-digit component is not a version, it is a path /
    // comparison attack), optional -prerelease (dot-separated
    // [0-9A-Za-z-] identifiers, numeric ones without leading zeros) and
    // optional +build (same identifier shape, leading zeros allowed).
    // Exactly one '+' and the prerelease '-' is the first '-' after core.
    if version.is_empty() || version.len() > 128 {
        return false;
    }
    let (before_build, build) = match version.split_once('+') {
        Some((before, build)) => (before, Some(build)),
        None => (version, None),
    };
    if build.is_some_and(|build| build.contains('+') || !valid_semver_identifiers(build, true)) {
        return false;
    }
    let (core, prerelease) = match before_build.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (before_build, None),
    };
    if prerelease.is_some_and(|pre| !valid_semver_identifiers(pre, false)) {
        return false;
    }
    let mut parts = core.split('.');
    (0..3).all(|_| {
        parts.next().is_some_and(|part| {
            !part.is_empty()
                && part.len() <= 9
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part.len() == 1 || !part.starts_with('0'))
        })
    }) && parts.next().is_none()
}

fn valid_semver_identifiers(text: &str, allow_numeric_leading_zero: bool) -> bool {
    !text.is_empty()
        && text.split('.').all(|ident| {
            !ident.is_empty()
                && ident.len() <= 64
                && ident
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && (allow_numeric_leading_zero
                    || !ident.bytes().all(|b| b.is_ascii_digit())
                    || ident.len() == 1
                    || !ident.starts_with('0'))
        })
}

/// Asset names and versions come from the downloaded feed; only plain file names and a
/// strict semver triplet are accepted, so a feed can never point the request somewhere
/// else. The URL is version-specific (LG-007): a multi-hop delta (e.g. 0.1.8 while the
/// client updates to 0.1.9) lives in the older release, not under 'releases/latest/'.
fn is_plain_asset_name(file_name: &str) -> bool {
    !file_name.is_empty()
        && file_name.len() <= 255
        && !file_name.starts_with('.')
        && !file_name.ends_with('.')
        && !file_name.contains("..")
        && file_name.to_ascii_lowercase().ends_with(".nupkg")
        && file_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
}

/// A feed asset name must also *be* the package it claims: Velopack name
/// shape, this app's PackageId, the asset's own version, and full/delta
/// matching `Type`. A signed feed naming another app's package (or a
/// delta where a full was announced) is refused before any download.
fn asset_name_matches_claim(asset: &VelopackAsset) -> bool {
    if !asset
        .PackageId
        .eq_ignore_ascii_case(crate::io::velopack_hooks::PACK_ID)
    {
        return false;
    }
    let Some(entry) = parse_package_file_path(Path::new(&asset.FileName)) else {
        return false;
    };
    let type_is_delta = match asset.Type.to_ascii_lowercase().as_str() {
        "full" => false,
        "delta" => true,
        _ => return false,
    };
    // The id parsed out of the file name must be LeanGet's too: checking
    // only the feed's `PackageId` field would let a feed claim
    // `LeanGet.App` while naming another app's package file.
    entry
        .name
        .eq_ignore_ascii_case(crate::io::velopack_hooks::PACK_ID)
        && entry.is_delta == type_is_delta
        && parse_version_key(&entry.version.to_string()) == parse_version_key(&asset.Version)
}

/// The only way update code may build a path inside the Velopack packages
/// directory (LG-R18-005): `file_name` must be a plain asset name (so a
/// crafted feed or staged manifest cannot aim a read/delete/rename outside
/// the packages dir with `../`, an absolute path or a separator) and the
/// packages dir's final component itself must not be a symlink or reparse
/// point (a junctioned packages dir would silently redirect every join).
fn checked_package_path(packages_dir: &Path, file_name: &str) -> Result<PathBuf, String> {
    if !is_plain_asset_name(file_name) {
        return Err(format!(
            "invalid package name {file_name:?} in the update feed; refusing to use it as a package path"
        ));
    }
    if crate::core::archive::is_reparse_or_symlink(packages_dir) {
        return Err(format!(
            "update packages directory {} is a symlink or reparse point; refusing to follow it",
            packages_dir.display()
        ));
    }
    Ok(packages_dir.join(file_name))
}

/// Deletes one quarantined package/record file. `false` only for a real
/// failure: an already-missing file has reached the goal state and counts
/// as removed, so a raced-cleanup `NotFound` is not a failure (LG-R18-006).
fn remove_quarantine_file(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

/// Surfaces a counted quarantine-delete failure instead of the old silent
/// `let _ =` (LG-R18-006): the apply/download is still refused, but the
/// leftover on disk is visible in the diagnostics.
fn note_quarantine_delete_failures(context: &str, failures: usize) {
    if failures > 0 {
        crate::io::diag::note(&format!(
            "quarantine cleanup for {context}: {failures} file(s) could not be deleted; leaving them in place (they must not be applied)"
        ));
    }
}

/// Per-sweep deletion caps: a packages dir stuffed with thousands of
/// lookalike files must not turn one update check into an unbounded
/// delete storm; the rest is left for later sweeps and logged.
const MAX_ORPHAN_DELETES_PER_SWEEP: usize = 64;
const MAX_ORPHAN_DELETE_BYTES_PER_SWEEP: u64 = 512 * 1024 * 1024;

/// Only LeanGet's own package artifacts are sweep candidates: the name
/// must parse as a Velopack package of this app (quarantine asides carry
/// `.<pid>.<seq>` before the suffix), never any `*.nupkg.quarantined`
/// a foreign tool dropped there.
fn is_own_orphan_artifact(file_name: &str, suffix: &str) -> bool {
    let Some(stem) = file_name.strip_suffix(suffix) else {
        return false;
    };
    // stem is `<package>.nupkg` or `<package>.nupkg.<pid>.<seq>`
    let package_name = match stem.rfind(".nupkg") {
        Some(idx) => &stem[..idx + ".nupkg".len()],
        None => return false,
    };
    if !is_plain_asset_name(package_name) {
        return false;
    }
    // Exact parsed id, not a prefix: `LeanGet.AppEvil-…` is a foreign
    // package and must never be swept as LeanGet's own orphan.
    parse_package_file_path(Path::new(package_name)).is_some_and(|entry| {
        entry
            .name
            .eq_ignore_ascii_case(crate::io::velopack_hooks::PACK_ID)
    })
}

/// Orphan sweep at check/download start (LG-R18-006): deletes aged
/// `*.nupkg.quarantined` leftovers of this app's packages (the age guard
/// spares a quarantine another process just created) and stale
/// (`> [`STALE_DOWNLOAD_TEMP_AGE`]`) `*.nupkg.download` temps that are not
/// the in-flight download's own temp name, capped per sweep by count and
/// bytes. A candidate whose final component is a symlink/reparse point
/// is skipped and logged, never unlinked through the link, and the whole
/// sweep is skipped when the packages dir itself is a reparse point.
/// Returns `(quarantined_deleted, stale_temps_deleted)`.
fn sweep_orphan_update_artifacts(
    packages_dir: &Path,
    in_flight_file_name: Option<&str>,
    now: SystemTime,
) -> (usize, usize) {
    if crate::core::archive::is_reparse_or_symlink(packages_dir) {
        crate::io::diag::note(&format!(
            "orphan update sweep skipped: packages directory {} is a symlink or reparse point",
            packages_dir.display()
        ));
        return (0, 0);
    }
    let Ok(entries) = std::fs::read_dir(packages_dir) else {
        return (0, 0);
    };
    let in_flight_temp = in_flight_file_name.and_then(|name| {
        Path::new(name)
            .with_extension("nupkg.download")
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    });
    let mut quarantined_deleted = 0usize;
    let mut stale_temps_deleted = 0usize;
    let mut failures = 0usize;
    let mut deleted_bytes = 0u64;
    let mut capped = 0usize;
    for entry in entries.flatten() {
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let is_quarantined = file_name.ends_with(".quarantined")
            && is_own_orphan_artifact(&file_name, ".quarantined");
        let is_download_temp = file_name.ends_with(".nupkg.download")
            && is_own_orphan_artifact(&file_name, ".download");
        if !is_quarantined && !is_download_temp {
            continue;
        }
        if quarantined_deleted + stale_temps_deleted >= MAX_ORPHAN_DELETES_PER_SWEEP
            || deleted_bytes >= MAX_ORPHAN_DELETE_BYTES_PER_SWEEP
        {
            capped += 1;
            continue;
        }
        let path = entry.path();
        if crate::core::archive::is_reparse_or_symlink(&path) {
            crate::io::diag::note(&format!(
                "orphan update sweep skipping reparse candidate {}; keeping it",
                path.display()
            ));
            continue;
        }
        if is_quarantined {
            let meta = entry.metadata().ok();
            let is_aged = meta
                .as_ref()
                .and_then(|meta| meta.modified().ok())
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age >= STALE_DOWNLOAD_TEMP_AGE);
            if !is_aged {
                continue;
            }
            if remove_quarantine_file(&path) {
                quarantined_deleted += 1;
                deleted_bytes += meta.map_or(0, |meta| meta.len());
            } else {
                failures += 1;
            }
            continue;
        }
        // '.nupkg.download': the current download's own temp (by name) and
        // any fresh temp (age guard, maybe another crashed-but-recent run)
        // are spared; only an older, unrelated temp is an orphan.
        if in_flight_temp.as_deref() == Some(file_name.as_str()) {
            continue;
        }
        let is_stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= STALE_DOWNLOAD_TEMP_AGE);
        if is_stale {
            if remove_quarantine_file(&path) {
                stale_temps_deleted += 1;
                deleted_bytes += entry.metadata().map_or(0, |meta| meta.len());
            } else {
                failures += 1;
            }
        }
    }
    if quarantined_deleted > 0 || stale_temps_deleted > 0 || failures > 0 || capped > 0 {
        crate::io::diag::note(&format!(
            "orphan update sweep: deleted {quarantined_deleted} quarantined package(s) and {stale_temps_deleted} stale download temp(s); {failures} delete(s) failed; {capped} candidate(s) left for a later sweep (per-sweep cap)"
        ));
    }
    (quarantined_deleted, stale_temps_deleted)
}

/// Best-effort sweep against the installed copy's packages dir, locating it
/// the same way the verify/measure paths do. Never fails the caller: a
/// missing install or unreadable dir just leaves the orphans for next time.
fn sweep_orphans_at_install(in_flight_file_name: Option<&str>) {
    match velopack::locator::auto_locate_app_manifest(
        velopack::locator::LocationContext::FromCurrentExe,
    ) {
        Ok(locator) => {
            let packages_dir = locator.get_packages_dir();
            sweep_orphan_update_artifacts(&packages_dir, in_flight_file_name, SystemTime::now());
        }
        Err(err) => {
            crate::io::diag::note(&format!(
                "orphan update sweep skipped: could not locate the Velopack install: {err}"
            ));
        }
    }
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
    if !asset_name_matches_claim(asset) {
        return Err(velopack::Error::Other(format!(
            "package name {file_name:?} does not match its claimed id/version/type in the update feed"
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
    // PackageId too: a package claiming another app's identity must
    // never read as Ready (apply would refuse it and loop Ready->fail).
    pending
        .PackageId
        .eq_ignore_ascii_case(crate::io::velopack_hooks::PACK_ID)
        && matches!(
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
    // LG-R18-006: clear failed-quarantine and crashed-download leftovers
    // before they pile up; no download is in flight under this call.
    sweep_orphans_at_install(None);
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
    // LG-R18-006: sweep orphans first, sparing this download's own temp name.
    sweep_orphans_at_install(Some(&update.TargetFullRelease.FileName));
    if staged_package_for(update).is_none() {
        return Err(
            "Update feed carries no valid SHA-256 for the package; refusing to download an update that could not be verified before applying."
                .to_string(),
        );
    }
    // LG-R21-002 (DELTAFIX item 1): a package left at the final path from an
    // earlier run must not be trusted by `download_updates` sight-unseen.
    // Velopack may skip/reuse an existing full package, and for a delta it
    // patches the installed base — a stale or planted file at the target
    // name would then be measured/recorded as if this download produced it.
    // Hash any pre-existing file through the locked staged-package handle:
    // a match with the signed feed stays (idempotent), a mismatch is
    // quarantined so the real download/patch below produces the bytes.
    guard_preexisting_package(update)?;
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
            match velopack::locator::auto_locate_app_manifest(
                velopack::locator::LocationContext::FromCurrentExe,
            ) {
                Ok(locator) => {
                    let packages_dir = locator.get_packages_dir();
                    // LG-R18-005: the quarantine delete/rename goes through
                    // the same checked join as measure/verify — a crafted
                    // file name or a junctioned packages dir must not aim
                    // the delete outside the packages dir.
                    match checked_package_path(&packages_dir, &update.TargetFullRelease.FileName) {
                        Ok(pkg) => {
                            if std::fs::remove_file(&pkg)
                                .is_err_and(|err| err.kind() != std::io::ErrorKind::NotFound)
                            {
                                let aside = quarantine_aside_path(&pkg);
                                // LG-R18-006: keep the rename-aside behaviour
                                // (never remove the destination first), but
                                // surface a failed rename loudly — e.g. when
                                // the aside name already exists — instead of
                                // silently leaving the unverified package at
                                // its final path.
                                if let Err(rename_err) = std::fs::rename(&pkg, &aside) {
                                    crate::io::diag::note(&format!(
                                        "update quarantine rename-aside failed for {} -> {}: {rename_err}; the unverified package was left at its final path and must not be applied",
                                        pkg.display(),
                                        aside.display()
                                    ));
                                }
                            }
                        }
                        Err(check_err) => {
                            crate::io::diag::note(&format!(
                                "update quarantine skipped: {check_err}"
                            ));
                        }
                    }
                }
                Err(locator_err) => {
                    crate::io::diag::note(&format!(
                        "update quarantine skipped: could not locate the Velopack install: {locator_err}"
                    ));
                }
            }
            if !remove_quarantine_file(&staged_package_path()) {
                note_quarantine_delete_failures("failed download", 1);
            }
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

/// Pure pre-existence decision (DELTAFIX item 1): the bytes already at the
/// staged path may stay only when their digest equals the signed-feed digest
/// (compared case-insensitively, never on an empty feed digest).
fn preexisting_package_matches_feed(existing_sha256: &str, feed_sha256: &str) -> bool {
    package_hash_matches(feed_sha256, existing_sha256)
}

/// Quarantine-delete verified-or-log (DELTAFIX item 1): removal is attempted
/// first; a failure other than already-missing tries the rename-aside used by
/// the download error quarantine, and any remaining failure is logged instead
/// of silently leaving the stale file looking staged.
fn remove_preexisting_package(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            let aside = quarantine_aside_path(path);
            match std::fs::rename(path, &aside) {
                Ok(()) => crate::io::diag::note(&format!(
                    "pre-existing staged update package {} did not match the signed feed and was quarantined aside to {} (remove failed: {err})",
                    path.display(),
                    aside.display()
                )),
                Err(rename_err) => crate::io::diag::note(&format!(
                    "pre-existing staged update package {} could not be quarantined (remove: {err}; rename-aside: {rename_err}); it was left in place and must not be applied",
                    path.display()
                )),
            }
        }
    }
}

/// Pre-existence guard run before `download_updates` (DELTAFIX item 1,
/// LG-R21-002): if a package already sits at the checked target path, hash it
/// through the locked staged-package handle. Matching the signed feed leaves
/// it (idempotent); mismatching quarantines it via
/// [`remove_preexisting_package`] and proceeds so the download/patch below
/// produces the bytes. A checked-path error (traversal in the feed file name
/// or a reparse/symlink packages dir), an unreadable existing file, or a
/// locator failure aborts the download fail-closed.
fn guard_preexisting_package(update: &PackageUpdate) -> Result<(), String> {
    let Some(feed) = staged_package_for(update) else {
        return Err(
            "Update feed carries no valid SHA-256 for the package; refusing to download an update that could not be verified before applying."
                .to_string(),
        );
    };
    let locator = velopack::locator::auto_locate_app_manifest(
        velopack::locator::LocationContext::FromCurrentExe,
    )
    .map_err(|err| format!("could not locate the Velopack install: {err}"))?;
    let package =
        checked_package_path(&locator.get_packages_dir(), &feed.file_name).map_err(|err| {
            crate::io::diag::note(&format!("update download refused before starting: {err}"));
            err
        })?;
    match package.symlink_metadata() {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            let message = format!(
                "could not inspect a pre-existing update package at {} before downloading ({err}); refusing to download over it",
                package.display()
            );
            crate::io::diag::note(&message);
            return Err(message);
        }
    }
    let mut file = open_staged_package(&package).map_err(|err| {
        let message = format!(
            "could not read the pre-existing update package {} before downloading ({err}); refusing to download over it",
            package.display()
        );
        crate::io::diag::note(&message);
        message
    })?;
    let (existing_sha256, _size) =
        crate::core::hash::compute_sha256_hex_from_reader(&mut file).map_err(|err| {
            let message = format!(
                "could not hash the pre-existing update package {} before downloading ({err}); refusing to download over it",
                package.display()
            );
            crate::io::diag::note(&message);
            message
        })?;
    if preexisting_package_matches_feed(&existing_sha256, &feed.sha256) {
        return Ok(());
    }
    crate::io::diag::note(&format!(
        "pre-existing staged update package {} does not match the signed feed SHA-256 {}; quarantining it before download",
        package.display(),
        feed.sha256
    ));
    remove_preexisting_package(&package);
    Ok(())
}

/// Opens the staged package exactly once for measuring or verifying it (P1-1): read-only
/// with `FILE_SHARE_READ` as the only sharing, so no other process can open the file for
/// writing or delete/replace it while the handle lives. `FILE_FLAG_OPEN_REPARSE_POINT`
/// binds the final path component itself and the handle is then refused when it proves to
/// be a reparse point (same pattern as `ipc_trust::read_discovery_handle_safe`), so hash
/// and size taken through this one handle cannot be desynchronised by a path swap or a
/// mid-read rewrite. A swap *before* this locked open remains possible; the lock does not
/// authenticate which package Velopack staged, it only binds digest and size to one file
/// object from here on.
fn open_staged_package(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    // LG-015: attribute read lives in src/io (unsafe containment).
    let attrs = crate::io::atomic_fs::handle_file_attributes(&file)?;
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "staged update package is a reparse point; refusing to follow it",
        ));
    }
    Ok(file)
}

/// Measures the package Velopack left in the packages directory after a successful download
/// and turns it into the record the apply step re-checks against.
fn measure_staged_package(update: &PackageUpdate) -> Result<StagedPackage, String> {
    let name = &update.TargetFullRelease.FileName;
    let locator = velopack::locator::auto_locate_app_manifest(
        velopack::locator::LocationContext::FromCurrentExe,
    )
    .map_err(|err| format!("could not locate the Velopack install: {err}"))?;
    // LG-R18-005: plain-name + non-reparse packages-dir check before joining.
    let packages_dir = locator.get_packages_dir();
    let package = checked_package_path(&packages_dir, name)?;
    // One locked handle for digest and size (P1-1): the size is the hashed byte count
    // from the same locked-handle pass, so digest and size cannot be desynchronised by
    // a path swap or a mid-read rewrite, and there is no path TOCTOU between them.
    let mut file = open_staged_package(&package)
        .map_err(|err| format!("could not hash the downloaded update package {name}: {err}"))?;
    let (sha256, size) = crate::core::hash::compute_sha256_hex_from_reader(&mut file)
        .map_err(|err| format!("could not hash the downloaded update package {name}: {err}"))?;
    // DELTAFIX item 2 (LG-R21-002): on the delta branch the recorded digest is
    // the *measured* digest of whatever bytes Velopack re-packed, which the
    // signed feed never describes. Before trusting those bytes, bind them to
    // the signed-feed target by their own nuspec identity (id + version) and
    // the full-package file name. A mismatch returns `Err` here, and the
    // caller (`download`) quarantines the staged package + record on any
    // measure error, so a foreign package swapped in before the locked open
    // cannot be recorded as the update. `mainExe` is pinned too (real
    // v1.0.0 nuspec shape: `leanget.exe`).
    if delta_reconstruction_measured(update, &sha256, size) {
        let manifest = read_staged_nuspec_manifest(&mut file)?;
        let feed = &update.TargetFullRelease;
        if !manifest_identity_matches(
            &manifest.id,
            &manifest.version.to_string(),
            &feed.FileName,
            &feed.PackageId,
            &feed.Version,
            &manifest.main_exe,
        ) {
            return Err(format!(
                "delta-reconstructed update package manifest (id {:?}, version {}) does not match the signed feed target (id {:?}, version {}, file {:?}); refusing to stage it",
                manifest.id, manifest.version, feed.PackageId, feed.Version, feed.FileName
            ));
        }
    }
    staged_record_from_download(update, &sha256, size)
}

/// Whether the measured bytes take the delta branch of
/// [`staged_record_from_download`]: they do not match the signed feed's full
/// digest/size, and the update carries a base plus deltas to the target.
/// Pure mirror of that branch condition so the manifest check in
/// `measure_staged_package` fires exactly when the measured (not feed)
/// digest is about to be recorded.
fn delta_reconstruction_measured(
    update: &PackageUpdate,
    measured_sha256: &str,
    measured_size: u64,
) -> bool {
    let Some(feed) = staged_package_for(update) else {
        return false;
    };
    let full_matches = package_hash_matches(&feed.sha256, measured_sha256)
        && (feed.size == 0 || feed.size == measured_size);
    !full_matches && update.BaseRelease.is_some() && !update.DeltasToTarget.is_empty()
}

/// Pure nuspec-identity rule for a delta-reconstructed package (DELTAFIX
/// item 2): the manifest id must equal both the signed feed's package id and
/// LeanGet's pinned pack id (case-insensitively), the manifest version must
/// parse (strict triplet) to the feed version's triplet, and the target file
/// name must parse as a *full* (not delta) package of that same version.
/// `parse_package_file_name` is private in vendored velopack 1.2.161, so the
/// public `parse_package_file_path` seam is used. No plumbing (zip/network)
/// lives here, so the whole matrix is unit-testable.
fn manifest_identity_matches(
    manifest_id: &str,
    manifest_version_str: &str,
    file_name: &str,
    feed_package_id: &str,
    feed_version: &str,
    manifest_main_exe: &str,
) -> bool {
    // `mainExe` pinned to the shipped executable name (real v1.0.0 nuspec
    // carries `leanget.exe`); a delta-reconstructed package naming any other
    // entry point must not stage, even with id/version/file-name agreeing.
    if !manifest_main_exe.eq_ignore_ascii_case("leanget.exe") {
        return false;
    }
    if manifest_id.is_empty()
        || !manifest_id.eq_ignore_ascii_case(feed_package_id)
        || !manifest_id.eq_ignore_ascii_case(crate::io::velopack_hooks::PACK_ID)
    {
        return false;
    }
    let Some(feed_tuple) = parse_version_tuple(feed_version) else {
        return false;
    };
    if parse_version_tuple(manifest_version_str) != Some(feed_tuple) {
        return false;
    }
    let Some(entry) = parse_package_file_path(Path::new(file_name)) else {
        return false;
    };
    // The id inside the file name must agree as well, not just the
    // manifest/feed ids: `Other.App-0.1.12-full.nupkg` is not LeanGet's
    // package however its manifest reads.
    entry.name.eq_ignore_ascii_case(manifest_id)
        && !entry.is_delta
        && parse_version_tuple(&entry.version.to_string()) == Some(feed_tuple)
}

/// Reads and parses the `*.nuspec` entry of the staged package through the
/// same locked handle that was just hashed (rewound to the start), capped at
/// 64 KiB like the digest-record read. Exactly one root `.nuspec` must exist; a
/// bundle without one, an oversized entry, non-UTF-8 bytes, or an unparsable
/// manifest is an `Err` (fail-closed: the caller quarantines the package).
/// `mainExe` is pinned by `manifest_identity_matches` to `leanget.exe`.
fn read_staged_nuspec_manifest(file: &mut std::fs::File) -> Result<Manifest, String> {
    const MAX_NUSPEC_BYTES: u64 = 64 * 1024;
    file.seek(SeekFrom::Start(0)).map_err(|err| {
        format!("could not rewind the downloaded update package to read its manifest: {err}")
    })?;
    let mut archive = zip::ZipArchive::new(&mut *file)
        .map_err(|err| format!("downloaded update package is not a readable zip bundle: {err}"))?;
    // Only a root-level .nuspec is the package manifest; a nested one is
    // payload. More than one root .nuspec is ambiguous — which identity
    // Velopack would read is not ours to guess — so refuse.
    let mut nuspec_index = None;
    for idx in 0..archive.len() {
        let Ok(entry) = archive.by_index(idx) else {
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let Ok(name) = entry.name() else {
            continue;
        };
        let is_root = !name.contains('/') && !name.contains('\\');
        if is_root && name.to_ascii_lowercase().ends_with(".nuspec") {
            if nuspec_index.is_some() {
                return Err(
                    "delta-reconstructed update package carries multiple root .nuspec manifests; refusing to stage it"
                        .to_string(),
                );
            }
            nuspec_index = Some(idx);
        }
    }
    let Some(idx) = nuspec_index else {
        return Err(
            "delta-reconstructed update package carries no .nuspec manifest; refusing to stage it"
                .to_string(),
        );
    };
    let entry = archive.by_index(idx).map_err(|err| {
        format!("could not open the .nuspec entry of the downloaded update package: {err}")
    })?;
    if entry.size() > MAX_NUSPEC_BYTES {
        return Err(format!(
            ".nuspec entry of the downloaded update package is {} bytes, over the {MAX_NUSPEC_BYTES}-byte cap; refusing to stage it",
            entry.size()
        ));
    }
    let mut bytes = Vec::new();
    entry
        .take(MAX_NUSPEC_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| {
            format!("could not read the .nuspec entry of the downloaded update package: {err}")
        })?;
    if bytes.len() as u64 > MAX_NUSPEC_BYTES {
        return Err(format!(
            ".nuspec entry of the downloaded update package exceeds the {MAX_NUSPEC_BYTES}-byte cap; refusing to stage it"
        ));
    }
    let xml = String::from_utf8(bytes).map_err(|_| {
        "the .nuspec entry of the downloaded update package is not valid UTF-8; refusing to stage it"
            .to_string()
    })?;
    read_manifest_from_string(&xml).map_err(|err| {
        format!("the .nuspec manifest of the downloaded update package could not be parsed ({err}); refusing to stage it")
    })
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
        // local base package and re-packed the result; record those exact bytes. Honest
        // residual window (P1-1): digest and size (the hashed byte count) were measured in
        // one locked-handle pass (deny-write/delete sharing, reparse points refused), so a
        // swap during the read cannot desynchronise them and there is no path TOCTOU
        // between hash and size. A
        // swap before that handled open is still possible, but since DELTAFIX
        // item 2 `measure_staged_package` additionally requires the staged
        // bytes' nuspec identity (id + version + full file name) to match the
        // signed-feed target before this branch can record them; a swapped-in
        // foreign package fails that check and is quarantined by the caller.
        // The lock binds digest, size and manifest to one file object.
        // Accepted residual (LG-R18-004): this delta digest is self-attested
        // from the measured repacked bytes -- the trust chain ends at
        // Velopack's internal delta checksum, not at an independently signed
        // full-package digest. The manifest check binds which package was
        // staged, not the delta content itself. The same-user packages-dir
        // write boundary is trusted (anti-corruption, not anti-malware).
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
        // DELTAFIX item 3: bind the apply too. Velopack rebuilds the pending
        // asset from the staged package's own manifest
        // (`local_path_to_asset` copies `manifest.id` into `PackageId`), so a
        // package claiming another app's identity must not be applied on the
        // strength of a digest record that happens to match version/name.
        && pending
            .PackageId
            .eq_ignore_ascii_case(crate::io::velopack_hooks::PACK_ID)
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
    // One locked handle for digest and size (P1-1), mirroring the measure at download
    // time: the size is the hashed byte count from the same locked-handle pass, so the
    // staged bytes cannot be swapped between hashing and sizing.
    let mut file = open_staged_package(path).map_err(|err| {
        format!(
            "could not read downloaded update package {file_name} for its integrity check: {err}"
        )
    })?;
    let (actual, size) = crate::core::hash::compute_sha256_hex_from_reader(&mut file)
        .map_err(|err| {
        format!(
            "could not read downloaded update package {file_name} for its integrity check: {err}"
        )
    })?;
    let Some(expected) = expected else {
        return Err(format!(
            "no signed-feed digest recorded for downloaded update package {file_name}; refusing to apply unverified"
        ));
    };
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
/// LG-037: removes a staged artifact, renaming it aside when a lock
/// blocks the delete so the final path can never be taken for Ready.
/// Unique quarantine-aside path: a fixed `.quarantined` name that already
/// exists makes the rename fail and leaves the unverified package at its
/// final (Ready) path — the quarantine/Ready loop. Pid + a monotonic
/// counter make collisions practically impossible; the orphan sweep
/// still recognises the `.nupkg.quarantined` suffix.
fn quarantine_aside_path(path: &Path) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::SeqCst);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "package".to_string());
    path.with_file_name(format!("{name}.{}.{seq}.quarantined", std::process::id()))
}

fn remove_or_quarantine(path: &Path) {
    if std::fs::remove_file(path).is_err_and(|err| err.kind() != std::io::ErrorKind::NotFound) {
        let aside = quarantine_aside_path(path);
        if let Err(rename_err) = std::fs::rename(path, &aside) {
            crate::io::diag::note(&format!(
                "update quarantine failed for {} -> {}: {rename_err}; the unverified package was left at its final path and must not be applied",
                path.display(),
                aside.display()
            ));
        }
    }
}

fn verify_pending_package(pending: &VelopackAsset) -> Result<(), String> {
    // Same public locator Velopack's own manager builds from the current exe.
    let locator = velopack::locator::auto_locate_app_manifest(
        velopack::locator::LocationContext::FromCurrentExe,
    )
    .map_err(|err| format!("could not locate the Velopack install: {err}"))?;
    // LG-R18-005: re-validate before joining — a crafted staged manifest must
    // never aim the hash read (or the quarantine deletes below) outside the
    // packages dir, and a junctioned packages dir must not redirect them.
    let packages_dir = locator.get_packages_dir();
    let path = checked_package_path(&packages_dir, &pending.FileName)?;
    let record = match read_staged_package_strict() {
        Ok(record) => record,
        Err(err) => {
            // Existing-but-corrupt record: quarantine package + record so
            // the next start does not loop, and refuse this apply.
            remove_or_quarantine(&path);
            remove_or_quarantine(&staged_package_path());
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
        remove_or_quarantine(&path);
        remove_or_quarantine(&staged_package_path());
        return Err(
            "staged-package digest record does not match the pending update; refusing to apply unverified"
                .to_string(),
        );
    }
    if record.is_none() {
        // No digest record at all: discard the unverifiable package so the
        // next check re-downloads it through the signed feed instead of
        // short-circuiting to Ready / auto-applying on quit.
        remove_or_quarantine(&path);
        return Err(
            "no signed-feed digest recorded for the pending update; refusing to apply unverified"
                .to_string(),
        );
    }
    if !pending
        .PackageId
        .eq_ignore_ascii_case(crate::io::velopack_hooks::PACK_ID)
    {
        remove_or_quarantine(&path);
        remove_or_quarantine(&staged_package_path());
        return Err(format!(
            "pending update package claims package id {:?}, not LeanGet; refusing to apply",
            pending.PackageId
        ));
    }
    let result = verify_staged_package_with_record(pending, &path, record.as_ref());
    if let Err(err) = &result
        && (err.contains("failed its integrity check")
            || err.contains("signed feed announced")
            || err.contains("no signed-feed digest"))
    {
        // Digest mismatch: the staged bytes are not what the signed feed
        // announced. Quarantine package + record so the next check does not
        // loop Ready→fail on the same bad bytes.
        remove_or_quarantine(&path);
        remove_or_quarantine(&staged_package_path());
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
mod tests;
