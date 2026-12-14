<#
.SYNOPSIS
  Builds a clean local release (Velopack installer + update feed, portable ZIP, SHA256SUMS.txt)
  without GitHub Actions.

.DESCRIPTION
  Mirrors .github/workflows/release.yml for the case that Actions is unavailable (for example the
  account's Actions quota is used up). Steps: lint + test (unless -SkipChecks), release build with
  the home directory remapped out of every embedded path, a scan of both executables for the
  build machine's user profile path and computer name, packaging (portable ZIP plus Velopack
  installer and update feed), checksums and a smoke test.
  It does NOT publish anything; the final lines print the `gh` commands (see docs/RUNBOOK.md).

.EXAMPLE
  pwsh -File packaging\release-local.ps1
  pwsh -File packaging\release-local.ps1 -Tag v0.1.1 -SkipChecks
#>
param(
    [string]$Tag = '',
    [string]$TargetDir = (Join-Path $env:TEMP 'leanget-release-target'),
    [string]$OutDir = (Join-Path $env:TEMP 'leanget-release-assets'),
    [string]$Vpk = (Join-Path $env:USERPROFILE '.dotnet\tools\vpk.exe'),
    [string]$VpkVersion = '1.2.161',
    [switch]$SkipChecks
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo

if (-not $Tag) {
    $version = (Select-String -Path 'Cargo.toml' -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
    $Tag = "v$version"
}
$cargoVersion = (Select-String -Path 'Cargo.toml' -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if ("v$cargoVersion" -ne $Tag) { throw "Cargo.toml version $cargoVersion does not match tag $Tag" }
$manifestVersion = (Get-Content 'extension\manifest.json' -Raw | ConvertFrom-Json).version
if ("v$manifestVersion" -ne $Tag) { throw "extension/manifest.json version $manifestVersion does not match tag $Tag" }
$issVersion = (Select-String -Path 'packaging\leanget.iss' -Pattern '#define MyAppVersion "([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if ("v$issVersion" -ne $Tag) { throw "packaging/leanget.iss version $issVersion does not match tag $Tag" }
$changelogVersion = $Tag.TrimStart('v')
if (-not (Select-String -Path 'CHANGELOG.md' -Pattern "\[${changelogVersion}\]")) { throw "CHANGELOG.md has no [$changelogVersion] section" }
Write-Host "Release tag: $Tag"

if ($SkipChecks) {
    Write-Warning 'SkipChecks: clippy, tests, JS tests and license-freshness checks are SKIPPED — this build is unverified. Do not publish from it without running the gates separately.'
}
if (-not $SkipChecks) {
    cargo clippy --locked --all-targets -- -D warnings
    if ($LASTEXITCODE -ne 0) { throw 'clippy failed' }
    cargo test --locked
    if ($LASTEXITCODE -ne 0) { throw 'tests failed' }
    foreach ($jsTest in @(Get-ChildItem 'extension\*.test.js') + @(Get-ChildItem 'packaging\sign-release-feed.test.js')) {
        node $jsTest.FullName
        if ($LASTEXITCODE -ne 0) { throw "$($jsTest.Name) failed" }
    }
    $freshLicenses = Join-Path $env:TEMP 'leanget-THIRD_PARTY_LICENSES.fresh.txt'
    $env:LEANGET_LICENSES_STRICT = '1'
    # Feed via a temp file instead of a pwsh native pipeline: piping the
    # multi-MB cargo metadata output through pwsh can break the pipe.
    $metadataJson = Join-Path $env:TEMP 'leanget-cargo-metadata.json'
    cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc > $metadataJson
    if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
    $genCmd = 'node packaging\gen-third-party-licenses.js "' + $freshLicenses + '" < "' + $metadataJson + '"'
    & cmd.exe /c $genCmd
    if ($LASTEXITCODE -ne 0) { throw 'license generator failed' }
    Remove-Item $metadataJson -ErrorAction SilentlyContinue
    if ((Get-FileHash 'THIRD_PARTY_LICENSES.txt' -Algorithm SHA256).Hash -ne (Get-FileHash $freshLicenses -Algorithm SHA256).Hash) {
        throw 'THIRD_PARTY_LICENSES.txt is stale; regenerate and commit'
    }
    Remove-Item $freshLicenses -ErrorAction SilentlyContinue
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
$assets = Join-Path $OutDir 'assets'
Remove-Item $OutDir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $assets | Out-Null

# Portable ZIP. No standalone exe any more: without leanget-host.exe and the extension folder it
# could not set up the browser bridge and only confused people.
$stage = Join-Path $OutDir "stage\LeanGet-$Tag-win64-portable"
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item (Join-Path $rel 'leanget.exe'), (Join-Path $rel 'leanget-host.exe') $stage
Copy-Item -Recurse 'extension' (Join-Path $stage 'extension')
Remove-Item (Join-Path $stage 'extension\*.test.js') -ErrorAction SilentlyContinue
Copy-Item 'LICENSE', 'PRIVACY.md', 'THIRD_PARTY_NOTICES.md', 'THIRD_PARTY_LICENSES.txt', 'README.md' $stage
Set-Content -Path (Join-Path $stage 'portable.flag') -Value 'portable=1' -NoNewline
Compress-Archive -Path "$stage\*" -DestinationPath (Join-Path $assets "LeanGet-$Tag-win64-portable.zip") -Force

# Velopack installer and update feed (docs/INSTALLER-PLAN.md step 7). The pack id is read from
# PACK_ID in src/io/velopack_hooks.rs so the installer and the hooks cannot drift apart; it
# installs into %LocalAppData%\<packId>\.
$packIdLine = Select-String -Path 'src\io\velopack_hooks.rs' -Pattern 'pub const PACK_ID: &str = "([^"]+)"' | Select-Object -First 1
if (-not $packIdLine) { throw 'PACK_ID not found in src\io\velopack_hooks.rs' }
$packId = $packIdLine.Matches[0].Groups[1].Value
$packVersion = $Tag -replace '^v', ''
if (-not (Test-Path $Vpk)) {
    throw "vpk not found at $Vpk; install it with: dotnet tool install -g vpk --version $VpkVersion"
}
# A framework-dependent dotnet tool needs a runtime; the SDK may be installed per user only.
$userDotnet = Join-Path $env:LOCALAPPDATA 'Microsoft\dotnet'
if (-not $env:DOTNET_ROOT -and (Test-Path (Join-Path $userDotnet 'dotnet.exe'))) {
    $env:DOTNET_ROOT = $userDotnet
}
# vpk has no --version; the tool's file version carries it. Refuse a different build.
$foundVpk = (Get-Item $Vpk).VersionInfo.FileVersion
if ($foundVpk -ne $VpkVersion -and $foundVpk -notlike "$VpkVersion.*") {
    throw "vpk $VpkVersion required, found $foundVpk at $Vpk"
}

$packDir = Join-Path $OutDir 'velopack\stage'
New-Item -ItemType Directory -Force -Path $packDir | Out-Null
Copy-Item (Join-Path $rel 'leanget.exe'), (Join-Path $rel 'leanget-host.exe') $packDir
Copy-Item -Recurse 'extension' (Join-Path $packDir 'extension')
Remove-Item (Join-Path $packDir 'extension\*.test.js') -ErrorAction SilentlyContinue
Copy-Item 'LICENSE', 'PRIVACY.md', 'THIRD_PARTY_NOTICES.md', 'THIRD_PARTY_LICENSES.txt', 'README.md' $packDir
# No portable.flag here: an installed copy must never run in portable mode.

$velopackOut = Join-Path $OutDir 'velopack\Releases'
New-Item -ItemType Directory -Force -Path $velopackOut | Out-Null
# Delta updates: vpk builds a delta only when the previous release's full package and feed sit in
# the output folder. Fetch them from the latest GitHub release (needs a public repository or
# GITHUB_TOKEN); the first Velopack release has no predecessor, so a failure only skips the delta.
$downloadArgs = @('download', 'github', '--repoUrl', 'https://github.com/rolarocka/LeanGet', '-o', $velopackOut)
if ($env:GITHUB_TOKEN) { $downloadArgs += @('--token', $env:GITHUB_TOKEN) }
& $Vpk @downloadArgs
if ($LASTEXITCODE -ne 0) { Write-Warning 'No previous Velopack release downloaded; this release ships without a delta package.' }
$previousFiles = @(Get-ChildItem $velopackOut -File | Select-Object -ExpandProperty Name)
& $Vpk pack -u $packId -v $packVersion -p $packDir -e 'leanget.exe' `
    --packTitle 'LeanGet' --packAuthors 'rolarocka' --icon (Join-Path $repo 'resources\leanget.ico') `
    --runtime win-x64 --noPortable -o $velopackOut
if ($LASTEXITCODE -ne 0) { throw "vpk pack failed with exit code $LASTEXITCODE" }
if (-not (Test-Path (Join-Path $velopackOut "$packId-win-Setup.exe"))) {
    throw "vpk did not produce $packId-win-Setup.exe"
}
# Setup.exe plus the update feed: full (and delta) package, releases.win.json, assets.win.json,
# RELEASES. The previous release's package stays where it was published; the feed files are
# rewritten by vpk and always belong to the new release.
$feedFiles = @('releases.win.json', 'assets.win.json', 'RELEASES')
Get-ChildItem $velopackOut -File |
    Where-Object { $previousFiles -notcontains $_.Name -or $feedFiles -contains $_.Name } |
    Copy-Item -Destination $assets

# LG-002: sign the feed with the offline-held Ed25519 key before verification/checksums.
# Installed clients refuse feeds without a valid signature, so a missing key fails the
# release here, not on user machines (generate one with:
#   node packaging\sign-release-feed.js --generate <path>  and pin the printed public key).
$feedToSign = Join-Path $assets 'releases.win.json'
& node (Join-Path $PSScriptRoot 'sign-release-feed.js') $feedToSign "$feedToSign.sig"
if ($LASTEXITCODE -ne 0) { throw "update feed signing failed with exit code $LASTEXITCODE" }

# LG-034: feed and shipped files must agree (sizes + SHA-256, full package present) before
# anything is checksummed or published; a corrupt feed fails here, not on user machines.
& (Join-Path $PSScriptRoot 'verify-release-feed.ps1') -AssetsDir $assets

Get-FileHash "$assets\*" -Algorithm SHA256 | ForEach-Object {
    "$($_.Hash.ToLowerInvariant())  $(Split-Path $_.Path -Leaf)"
} | Set-Content (Join-Path $assets 'SHA256SUMS.txt') -Encoding utf8

# Smoke test (the GUI exe returns its exit code only when awaited). Run a copy from a scratch
# folder with portable.flag: without it the app writes config, state and the diagnostic log into
# the build machine's real %APPDATA%\LeanGet\, and a release script must not touch that.
$smokeDir = Join-Path $OutDir 'smoke'
New-Item -ItemType Directory -Force -Path $smokeDir | Out-Null
Copy-Item (Join-Path $stage 'leanget.exe') $smokeDir -Force
Set-Content -Path (Join-Path $smokeDir 'portable.flag') -Value 'portable=1' -NoNewline
$smoke = Start-Process (Join-Path $smokeDir 'leanget.exe') -ArgumentList '--smoke-exit-ms', '1200' -Wait -PassThru
if ($smoke.ExitCode -ne 0) { throw "smoke test exit code $($smoke.ExitCode)" }
# Portable mode keeps its data next to the exe; the log is also proof that a window opened
# (`main` exits 1 when no window could be created, but a smoke run shows no dialog to explain it).
$smokeLog = Join-Path $smokeDir 'data\leanget.log'
if (-not (Test-Path $smokeLog)) {
    throw 'smoke test did not run in portable mode (no data\leanget.log)'
}
if (-not (Select-String -Path $smokeLog -Pattern 'full view open' -Quiet)) {
    throw "smoke test did not open the main window:`n$(Get-Content $smokeLog -Raw)"
}
# Tray smoke (LG-009): the headless tray lifecycle must start, wait, and quit cleanly too.
$traySmoke = Start-Process (Join-Path $smokeDir 'leanget.exe') -ArgumentList '--smoke-exit-ms', '1200', '--tray' -Wait -PassThru
if ($traySmoke.ExitCode -ne 0) { throw "tray smoke test exit code $($traySmoke.ExitCode)" }
if (-not (Select-String -Path $smokeLog -Pattern 'tray mode: waiting' -Quiet)) {
    throw "tray smoke test did not enter tray mode:`n$(Get-Content $smokeLog -Raw)"
}

Get-ChildItem $assets | Select-Object Name, Length | Format-Table -AutoSize
Write-Host "Assets in: $assets"

# Always hand the installer to whoever ran the build: the asset folder sits under %TEMP% and is
# easy to lose. The Downloads folder is read from the shell, never hardcoded here.
$downloads = (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders' -ErrorAction SilentlyContinue).'{374DE290-123F-4565-9164-39C4925E467B}'
$downloads = if ($downloads) { [Environment]::ExpandEnvironmentVariables($downloads) } else { Join-Path $env:USERPROFILE 'Downloads' }
if (Test-Path $downloads) {
    $setup = Join-Path $assets "$packId-win-Setup.exe"
    # Versioned name so a new build never overwrites the previous installer in Downloads. The
    # release asset keeps the plain name that the update feed expects.
    $downloadCopy = Join-Path $downloads "$packId-$packVersion-win-Setup.exe"
    Copy-Item $setup $downloadCopy -Force
    Write-Host "Installer in Downloads: $downloadCopy"
    Write-Host "Installer SHA256: $((Get-FileHash $setup -Algorithm SHA256).Hash.ToLowerInvariant())"
} else {
    Write-Warning "Downloads folder not found ($downloads); copy $packId-win-Setup.exe by hand"
}

Write-Host "Publish (needs the user's explicit OK): see docs/RUNBOOK.md, section 'Publish the release'."
