# Verifies that a Velopack update feed and the release files shipped next to it agree (LG-034).
#
# Usage:
#   pwsh -File packaging\verify-release-feed.ps1 -AssetsDir release-assets [-FeedFile releases.win.json]
#
# Assertions (any failure exits non-zero before checksums/upload):
#   - the feed parses and lists at least one asset;
#   - every asset carries a FileName and a non-empty SHA256;
#   - every asset that is present in -AssetsDir matches its feed Size and SHA256 exactly;
#   - at least one Full package asset (Type "Full" or *-full.nupkg) is present locally.
# Assets referenced by the feed but absent locally only warn: they belong to previous
# releases, whose files stay in their own GitHub release (the updater fetches each asset
# from its version-specific release URL, LG-007).
#   - the sibling '<feed>.sig' exists and is a 128-hex-char Ed25519 signature (LG-002) that
#     verifies against FEED_SIGNING_PUBLIC_KEY in src/core/app_update.rs (RB-02), so a feed
#     signed with a rotated/wrong key fails here instead of on every installed client;
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$AssetsDir,
    [string]$FeedFile = 'releases.win.json',
    # Manual-dispatch dry runs only: the signing secret is withheld there,
    # so the signature check is skipped. Tag/publish runs must never pass it.
    [switch]$AllowUnsignedFeed
)

$ErrorActionPreference = 'Stop'

$feedPath = Join-Path $AssetsDir $FeedFile
if (-not (Test-Path $feedPath)) {
    throw "verify-release-feed: feed file not found: $feedPath"
}
try {
    $feed = Get-Content $feedPath -Raw | ConvertFrom-Json
}
catch {
    throw "verify-release-feed: feed does not parse as JSON ($feedPath): $_"
}

$assets = @($feed.Assets)
if ($assets.Count -eq 0) {
    throw "verify-release-feed: feed $feedPath lists no assets"
}

$problems = [System.Collections.Generic.List[string]]::new()
$warnings = [System.Collections.Generic.List[string]]::new()
$fullPresent = $false

foreach ($asset in $assets) {
    $name = [string]$asset.FileName
    if ([string]::IsNullOrWhiteSpace($name)) {
        $problems.Add('feed asset without a FileName')
        continue
    }
    $expectedHash = ([string]$asset.SHA256).Trim()
    if ([string]::IsNullOrWhiteSpace($expectedHash)) {
        $problems.Add("asset $name carries no SHA256 in the feed")
    }
    $localPath = Join-Path $AssetsDir $name
    if (-not (Test-Path $localPath)) {
        $warnings.Add("feed asset $name is not in this release folder (previous release)")
        continue
    }
    $actualSize = (Get-Item $localPath).Length
    $feedSize = [int64]$asset.Size
    if ($feedSize -gt 0 -and $actualSize -ne $feedSize) {
        $problems.Add("size mismatch for ${name}: feed says $feedSize bytes, file has $actualSize")
    }
    if (-not [string]::IsNullOrWhiteSpace($expectedHash)) {
        $actualHash = (Get-FileHash $localPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualHash -ne $expectedHash.ToLowerInvariant()) {
            $problems.Add("SHA256 mismatch for ${name}: feed says $expectedHash, file hashes to $actualHash")
        }
    }
    if ($asset.Type -eq 'Full' -or $name -like '*-full.nupkg') {
        $fullPresent = $true
    }
}

if (-not $fullPresent) {
    $problems.Add('no Full package asset of this release is present in the release folder')
}

# LG-002: the feed signature companion must exist and look like a 64-byte Ed25519 signature
# in hex; installed clients refuse unsigned feeds, so an unsigned release fails here instead.
$sigPath = "$feedPath.sig"
if ($AllowUnsignedFeed) {
    Write-Warning "verify-release-feed: signature check skipped (-AllowUnsignedFeed dry run)"
} elseif (-not (Test-Path $sigPath)) {
    $problems.Add("update feed signature missing: $sigPath (sign it with packaging/sign-release-feed.js)")
} elseif ((Get-Content $sigPath -Raw).Trim() -notmatch '^[0-9a-fA-F]{128}$') {
    $problems.Add("update feed signature is not 128 hex characters: $sigPath")
} else {
    # RB-02: the 128-hex shape alone lets a feed signed with a rotated or wrong private key
    # pass this gate, and every installed client then rejects the published feed. Verify the
    # signature against the same pinned key the clients use (src/core/app_update.rs).
    $signer = Join-Path $PSScriptRoot 'sign-release-feed.js'
    $verifyOutput = & node $signer --verify $feedPath $sigPath 2>&1
    if ($LASTEXITCODE -ne 0) {
        $detail = (($verifyOutput | Out-String).Trim())
        $problems.Add("update feed signature does not match the pinned public key: $detail")
    }
}

foreach ($warning in $warnings) {
    Write-Warning "verify-release-feed: $warning"
}
if ($problems.Count -gt 0) {
    foreach ($problem in $problems) {
        Write-Host "verify-release-feed: ERROR: $problem"
    }
    throw "verify-release-feed: $($problems.Count) integrity problem(s) — refusing to checksum/publish"
}

Write-Host "verify-release-feed: OK — $($assets.Count) feed asset(s) checked, full package present and digest-verified."
