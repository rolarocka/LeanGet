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
# releases, whose files stay in their own GitHub release (the updater only ever fetches the
# newest full package via releases/latest/download/).
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$AssetsDir,
    [string]$FeedFile = 'releases.win.json'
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
