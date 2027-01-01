<#
.SYNOPSIS
  Builds the Chrome Web Store / Edge Add-ons upload zip for the browser extension.

.DESCRIPTION
  Stages extension/ without the Node tests and without the manifest "key" (both stores assign
  or derive their own signing key; the pinned unpacked ID key must not be uploaded), then zips
  the stage with manifest.json at the archive root. Local preparation only — uploading to a
  store happens manually in the developer dashboards after the repository is public
  (docs/RUNBOOK.md). The same zip is used for both stores.

.EXAMPLE
  pwsh -File packaging\build-extension-store-package.ps1
  pwsh -File packaging\build-extension-store-package.ps1 -OutputDir "$env:TEMP\leanget-extension-store"
#>
[CmdletBinding()]
param(
    [string]$OutputDir = (Join-Path $env:TEMP 'leanget-extension-store')
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo

$manifestPath = 'extension\manifest.json'
$manifest = Get-Content $manifestPath -Raw | ConvertFrom-Json
$version = $manifest.version
# The version becomes part of the stage directory and zip file names below; refuse
# anything that is not a plain X.Y.Z so a crafted manifest cannot traverse out of
# -OutputDir (e.g. via '..' or path separators).
if ($version -notmatch '^\d+\.\d+\.\d+$') {
    throw "extension/manifest.json version '$version' is not in X.Y.Z form; refusing to build the store package"
}
Write-Host "Extension version: $version"

$stage = Join-Path $OutputDir "stage-$version"
# LG-055: containment/reparse guard before wiping $stage, mirroring
# release-local.ps1. -OutputDir must resolve to the dedicated
# 'leanget-extension-store' folder strictly under %TEMP% — never the repo, the
# home directory, or %TEMP% itself — and neither it nor the stage folder may
# be a reparse point (a planted junction at the leaf would pass the logical
# GetFullPath checks but delete through the link).
$resolvedOutputDir = [IO.Path]::GetFullPath($OutputDir).TrimEnd('\')
$resolvedTemp = [IO.Path]::GetFullPath($env:TEMP).TrimEnd('\')
$resolvedStage = [IO.Path]::GetFullPath($stage).TrimEnd('\')
if ((Split-Path $resolvedOutputDir -Leaf) -ne 'leanget-extension-store' -or -not $resolvedOutputDir.StartsWith($resolvedTemp + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw "refusing recursive delete of '$resolvedStage': -OutputDir must be the 'leanget-extension-store' folder under %TEMP%"
}
foreach ($protectedRoot in @($resolvedTemp, [IO.Path]::GetFullPath($repo).TrimEnd('\'), [IO.Path]::GetFullPath($HOME).TrimEnd('\'))) {
    if ($resolvedStage -eq $protectedRoot -or $protectedRoot.StartsWith($resolvedStage + '\', [StringComparison]::OrdinalIgnoreCase)) {
        throw "refusing recursive delete of '$resolvedStage': it equals or contains the protected path '$protectedRoot'"
    }
}
foreach ($guardPath in @($resolvedOutputDir, $resolvedStage)) {
    if ((Test-Path -LiteralPath $guardPath) -and ((Get-Item -LiteralPath $guardPath -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "refusing recursive delete of '$resolvedStage': '$guardPath' is a reparse point (junction/symlink)"
    }
}
Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item -Recurse 'extension\*' $stage
Get-ChildItem $stage -Recurse -Filter '*.test.js' | Remove-Item -Force
# The Node browser harness is test tooling, not extension code: never ship it to a store.
Remove-Item (Join-Path $stage 'browser-e2e.js') -Force -ErrorAction SilentlyContinue

$stageManifestPath = Join-Path $stage 'manifest.json'
$stageManifest = Get-Content $stageManifestPath -Raw | ConvertFrom-Json
if ($stageManifest.PSObject.Properties.Name -contains 'key') {
    $stageManifest.PSObject.Properties.Remove('key')
    Write-Host 'Removed manifest key for store upload (stores assign their own).'
}
$stageManifest | ConvertTo-Json -Depth 10 | Set-Content $stageManifestPath -Encoding utf8NoBOM

$zipPath = Join-Path $OutputDir "LeanGet-extension-$version-store.zip"
Remove-Item $zipPath -Force -ErrorAction SilentlyContinue
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zipPath -Force

# Verify the archive: manifest at root, no test files, no key.
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [IO.Compression.ZipFile]::OpenRead($zipPath)
try {
    $names = @($zip.Entries | ForEach-Object { $_.FullName })
    if ($names -notcontains 'manifest.json') { throw 'manifest.json is not at the zip root' }
    if ($names | Where-Object { $_ -like '*.test.js' -or $_ -eq 'browser-e2e.js' }) { throw 'zip still contains test files' }
    $entry = $zip.Entries | Where-Object { $_.FullName -eq 'manifest.json' } | Select-Object -First 1
    $reader = [IO.StreamReader]::new($entry.Open())
    try { $entryText = $reader.ReadToEnd() } finally { $reader.Dispose() }
    if ($entryText -match '"key"\s*:') { throw 'zip manifest still carries a key' }
    Write-Host "Zip OK: $($names.Count) entries, manifest.json at root, no tests/e2e harness, no key."
}
finally {
    $zip.Dispose()
}

$hash = (Get-FileHash $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
Write-Host "Store package: $zipPath"
Write-Host "Size: $((Get-Item $zipPath).Length) bytes  SHA256: $hash"
