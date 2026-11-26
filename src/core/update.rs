use reqwest::Client;
use reqwest::header::USER_AGENT;
use serde::Deserialize;

const LATEST_RELEASE_API: &str = "https://api.github.com/repos/rolarocka/LeanGet/releases/latest";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub latest_tag: String,
    pub html_url: String,
    pub is_newer: bool,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
}

fn parse_semver_triplet(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?.trim();
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().and_then(|p| p.parse::<u64>().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|p| p.parse::<u64>().ok()).unwrap_or(0);
    Some((major, minor, patch))
}

/// Returns true if `latest_tag` parses to a strictly higher `(major, minor, patch)` version than `current`.
pub fn is_newer_version(current: &str, latest_tag: &str) -> bool {
    match (parse_semver_triplet(current), parse_semver_triplet(latest_tag)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

/// Opt-in manual check against GitHub Releases using the caller's HTTP client (proxy-aware).
pub async fn check_latest_release(
    client: &Client,
    current_version: &str,
) -> Result<UpdateInfo, String> {
    let ua = format!("LeanGet/{current_version}");
    let resp = client
        .get(LATEST_RELEASE_API)
        .header(USER_AGENT, ua)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("Update check failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("GitHub returned HTTP {}", resp.status()));
    }
    let body = resp
        .text()
        .await
        .map_err(|e| format!("Failed to read release response: {e}"))?;
    let release: GitHubRelease =
        serde_json::from_str(&body).map_err(|e| format!("Invalid release metadata: {e}"))?;

    let is_newer = is_newer_version(current_version, &release.tag_name);
    Ok(UpdateInfo {
        latest_tag: release.tag_name,
        html_url: release.html_url,
        is_newer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_v_prefix_and_prereleases() {
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("0.1.0", "0.1.1"));
        assert!(is_newer_version("0.1.9", "v1.0.0"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
        assert!(!is_newer_version("0.2.0", "invalid"));
    }
}
