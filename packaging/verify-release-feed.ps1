# Verifies that a Velopack update feed and the release files shipped next to it agree (LG-034).
#
# Usage:
#   pwsh -File packaging\verify-release-feed.ps1 -AssetsDir release-assets [-FeedFile releases.win.json]
#
# Assertions (any failure exits non-zero before checksums/upload):
#   - the feed parses and lists at least one asset;
#   - every asset carries a plain-leaf FileName (no path separators, no '..' segment)
#     and a non-empty SHA256;
#   - every asset present in -AssetsDir carries a Size entry and matches its feed
#     Size (when non-zero) and SHA256 exactly;
#   - every asset of the feed's latest Version is present locally;
#   - at least one Full package asset (Type "Full" or *-full.nupkg) is present locally;
#   - the sibling Velopack feed files assets.win.json and RELEASES are present, non-empty
#     and version-consistent with the feed: each names the feed's latest Version and at
#     least one FileName of that version (raw-text containment, deliberately schema-free:
#     this gate must not invent a field layout for files `vpk pack` owns).
# Assets of older versions referenced by the feed but absent locally only warn: they
# belong to previous releases, whose files stay in their own GitHub release (the updater
# fetches each asset from its version-specific release URL, LG-007). A missing asset of
# the CURRENT (latest) version is a hard problem, never a warning.
# $env:LEANGET_FEED_PIN_PATH is cleared at start unless -AllowPinOverride is passed:
# the pin override exists for tests only and must never silently weaken this gate in a
# release run that happens to inherit the variable from its environment.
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
    [switch]$AllowUnsignedFeed,
    # Tests only: keep an inherited $env:LEANGET_FEED_PIN_PATH instead of clearing it.
    # No release caller (release.yml, release-local.ps1) passes this switch.
    [switch]$AllowPinOverride
)

$ErrorActionPreference = 'Stop'

if (-not $AllowPinOverride) {
    Remove-Item Env:LEANGET_FEED_PIN_PATH -ErrorAction SilentlyContinue
}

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

# Latest feed Version (parsed as [version] so 0.10.0 sorts above 0.9.0): assets of
# this version belong to THIS release and must be present; older ones may legitimately
# be absent (LG-007). Assets without a parseable Version never match and keep warning.
$feedVersions = @($assets | ForEach-Object {
        try { [version][string]$_.Version } catch { $null }
    } | Where-Object { $null -ne $_ })
$latestVersion = $feedVersions | Sort-Object -Descending | Select-Object -First 1

foreach ($asset in $assets) {
    $name = [string]$asset.FileName
    if ([string]::IsNullOrWhiteSpace($name)) {
        $problems.Add('feed asset without a FileName')
        continue
    }
    # Plain leaf names only: a FileName with separators or a '..' segment would let
    # Join-Path escape -AssetsDir and verify (or worse, ship) an unrelated file.
    if ($name.Contains('\') -or $name.Contains('/') -or (@($name -split '[\\/]') -contains '..')) {
        $problems.Add("asset FileName '$name' is not a plain file name")
        continue
    }
    $expectedHash = ([string]$asset.SHA256).Trim()
    if ([string]::IsNullOrWhiteSpace($expectedHash)) {
        $problems.Add("asset $name carries no SHA256 in the feed")
    }
    $localPath = Join-Path $AssetsDir $name
    if (-not (Test-Path $localPath)) {
        $assetVersion = $null
        try { $assetVersion = [version][string]$asset.Version } catch { $assetVersion = $null }
        if ($null -ne $latestVersion -and $null -ne $assetVersion -and $assetVersion -eq $latestVersion) {
            $problems.Add("feed asset $name (current version $latestVersion) is missing from this release folder")
        } else {
            $warnings.Add("feed asset $name is not in this release folder (previous release)")
        }
        continue
    }
    $actualSize = (Get-Item $localPath).Length
    if (-not $asset.PSObject.Properties['Size']) {
        $problems.Add("asset $name carries no Size in the feed")
    } else {
        $feedSize = [int64]$asset.Size
        if ($feedSize -ne 0 -and $actualSize -ne $feedSize) {
            $problems.Add("size mismatch for ${name}: feed says $feedSize bytes, file has $actualSize")
        }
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

# Velopack sibling feed files: releases.win.json alone is not the whole feed the updater
# reads. assets.win.json and RELEASES must ship next to it and agree with its latest
# version; a missing or stale sibling would publish a half-consistent feed.
foreach ($siblingName in 'assets.win.json', 'RELEASES') {
    $siblingPath = Join-Path $AssetsDir $siblingName
    if (-not (Test-Path $siblingPath)) {
        $problems.Add("sibling feed file $siblingName is missing from this release folder")
        continue
    }
    if ((Get-Item $siblingPath).Length -eq 0) {
        $problems.Add("sibling feed file $siblingName is empty")
        continue
    }
    if ($null -ne $latestVersion) {
        $siblingText = Get-Content $siblingPath -Raw
        if (-not $siblingText.Contains($latestVersion.ToString())) {
            $problems.Add("sibling feed file $siblingName does not name the latest feed version $latestVersion")
        }
        $latestNames = @($assets | Where-Object {
                $v = $null
                try { $v = [version][string]$_.Version } catch { $v = $null }
                $null -ne $v -and $v -eq $latestVersion -and -not [string]::IsNullOrWhiteSpace([string]$_.FileName)
            } | ForEach-Object { [string]$_.FileName })
        if ($latestNames.Count -gt 0 -and -not ($latestNames | Where-Object { $siblingText.Contains($_) })) {
            $problems.Add("sibling feed file $siblingName names none of the latest version's assets ($($latestNames -join ', '))")
        }
    }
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
