<#
.SYNOPSIS
  Builds a clean local release (portable ZIP, standalone exe, SHA256SUMS.txt) without GitHub Actions.

.DESCRIPTION
  Mirrors .github/workflows/release.yml for the case that Actions is unavailable (for example the
  account's Actions quota is used up). Steps: lint + test (unless -SkipChecks), release build with
  the home directory remapped out of every embedded path, a scan of both executables for the
  build machine's user profile path and computer name, packaging, checksums and a smoke test.
  It does NOT publish anything; the final lines print the `gh` commands (see docs/RUNBOOK.md).

.EXAMPLE
  pwsh -File packaging\release-local.ps1
  pwsh -File packaging\release-local.ps1 -Tag v0.1.1 -SkipChecks
#>
param(
    [string]$Tag = '',
    [string]$TargetDir = (Join-Path $env:TEMP 'leanget-release-target'),
    [string]$OutDir = (Join-Path $env:TEMP 'leanget-release-assets'),
    [switch]$SkipChecks
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo

if (-not $Tag) {
    $version = (Select-String -Path 'Cargo.toml' -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
    $Tag = "v$version"
}
Write-Host "Release tag: $Tag"

if (-not $SkipChecks) {
    cargo clippy --locked --all-targets -- -D warnings
    if ($LASTEXITCODE -ne 0) { throw 'clippy failed' }
    cargo test --locked
    if ($LASTEXITCODE -ne 0) { throw 'tests failed' }
    foreach ($jsTest in 'extension\batch.test.js', 'extension\sender.test.js') {
        node $jsTest
        if ($LASTEXITCODE -ne 0) { throw "$jsTest failed" }
    }
    cargo fmt --check
    if ($LASTEXITCODE -ne 0) {
        Write-Warning 'cargo fmt --check failed; repo-wide formatting cleanup is still pending'
    }
    $badWhitespace = git grep -nI -E '[[:blank:]]+$'
    if ($LASTEXITCODE -eq 0) { throw "Trailing whitespace:`n$badWhitespace" }
    if ($LASTEXITCODE -ne 1) { throw "git grep failed with exit code $LASTEXITCODE" }
}

# Remap the user profile so source/registry paths in panic messages do not carry the user name.
# (`trim-paths` is not stable in current Cargo, and env!("CARGO_MANIFEST_DIR") must stay unused.)
$profileDir = $env:USERPROFILE
$remap = @("--remap-path-prefix=$profileDir=C:\build", "--remap-path-prefix=$($profileDir -replace '\\', '/')=C:/build")
# RUSTFLAGS replaces .cargo/config.toml, so the static C runtime flag must be repeated here.
$env:RUSTFLAGS = (@('-C', 'target-feature=+crt-static') + $remap) -join ' '
$env:CARGO_TARGET_DIR = $TargetDir
cargo build --locked --release
if ($LASTEXITCODE -ne 0) { throw 'release build failed' }
$rel = Join-Path $TargetDir 'release'

# Personal-data scan of the binaries: user profile path (both slashes) and computer name.
function Find-Bytes([byte[]]$Haystack, [string]$Needle) {
    foreach ($enc in @([Text.Encoding]::Latin1, [Text.Encoding]::Unicode)) {
        $n = $enc.GetBytes($Needle)
        for ($i = 0; $i -le $Haystack.Length - $n.Length; $i++) {
            if ($Haystack[$i] -ne $n[0]) { continue }
            $hit = $true
            for ($j = 1; $j -lt $n.Length; $j++) { if ($Haystack[$i + $j] -ne $n[$j]) { $hit = $false; break } }
            if ($hit) { return $true }
        }
    }
    return $false
}
$needles = @("Users\$env:USERNAME", "Users/$env:USERNAME", $env:COMPUTERNAME)
foreach ($exe in 'leanget.exe', 'leanget-host.exe') {
    $bytes = [IO.File]::ReadAllBytes((Join-Path $rel $exe))
    foreach ($needle in $needles) {
        if (Find-Bytes $bytes $needle) { throw "$exe contains '$needle': do not publish this build" }
    }
}
Write-Host 'Binary scan clean.'

# Runtime scan: a clean Windows has no Visual C++ Redistributable, so the exes must not import it.
foreach ($exe in 'leanget.exe', 'leanget-host.exe') {
    $bytes = [IO.File]::ReadAllBytes((Join-Path $rel $exe))
    foreach ($dll in 'VCRUNTIME140.dll', 'VCRUNTIME140_1.dll', 'MSVCP140.dll') {
        if (Find-Bytes $bytes $dll) { throw "$exe imports ${dll}: build with -C target-feature=+crt-static" }
    }
}
Write-Host 'Runtime scan clean (static C runtime).'

# Package exactly like release.yml.
$stage = Join-Path $OutDir "stage\LeanGet-$Tag-win64-portable"
Remove-Item $OutDir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item (Join-Path $rel 'leanget.exe'), (Join-Path $rel 'leanget-host.exe') $stage
Copy-Item -Recurse 'extension' (Join-Path $stage 'extension')
Copy-Item 'LICENSE', 'PRIVACY.md', 'THIRD_PARTY_NOTICES.md', 'THIRD_PARTY_LICENSES.txt', 'README.md' $stage
Set-Content -Path (Join-Path $stage 'portable.flag') -Value 'portable=1' -NoNewline
$assets = Join-Path $OutDir 'assets'
New-Item -ItemType Directory -Force -Path $assets | Out-Null
Compress-Archive -Path "$stage\*" -DestinationPath (Join-Path $assets "LeanGet-$Tag-win64-portable.zip") -Force
Copy-Item (Join-Path $rel 'leanget.exe') (Join-Path $assets "leanget-$Tag-win64.exe")
Get-FileHash "$assets\*" -Algorithm SHA256 | ForEach-Object {
    "$($_.Hash.ToLowerInvariant())  $(Split-Path $_.Path -Leaf)"
} | Set-Content (Join-Path $assets 'SHA256SUMS.txt') -Encoding utf8

# Smoke test (the GUI exe returns its exit code only when awaited).
$smoke = Start-Process (Join-Path $assets "leanget-$Tag-win64.exe") -ArgumentList '--smoke-exit-ms', '1200' -Wait -PassThru
if ($smoke.ExitCode -ne 0) { throw "smoke test exit code $($smoke.ExitCode)" }

Get-ChildItem $assets | Select-Object Name, Length | Format-Table -AutoSize
Write-Host "Assets in: $assets"
Write-Host "Publish (needs the user's explicit OK): see docs/RUNBOOK.md, section 'Publish the release'."
