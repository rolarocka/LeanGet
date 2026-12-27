<#
.SYNOPSIS
  Builds a clean local release (Velopack installer + update feed, portable ZIP, SHA256SUMS.txt)
  without GitHub Actions.

.DESCRIPTION
  Fallback mirror of .github/workflows/release.yml for the case that Actions is unavailable (for
  example the account's Actions quota is used up); the CI workflow on version tags is the release
  path, this script only mirrors it locally. Steps: lint + test (unless -SkipChecks), release build with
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

# Provenance gate (CI parity): a local release must be built from a clean tree at a
# known commit, and a given -Tag must peel to exactly HEAD — otherwise the shipped
# digests would claim a source they were not built from. Untracked files (e.g.
# .agents/ in agent worktrees) intentionally trip the dirty-tree throw below.
$tagWasGiven = -not [string]::IsNullOrWhiteSpace($Tag)
$sourceCommitRaw = git rev-parse HEAD 2>$null
$sourceCommit = if ($null -eq $sourceCommitRaw) { '' } else { ([string]$sourceCommitRaw).Trim() }
if ($LASTEXITCODE -ne 0 -or $sourceCommit -notmatch '^[0-9a-f]{40}$') {
    throw 'could not resolve the source commit (git rev-parse HEAD)'
}
$dirtyTree = @(git status --porcelain)
if ($LASTEXITCODE -ne 0) { throw "git status failed with exit code $LASTEXITCODE" }
if ($dirtyTree.Count -gt 0) {
    throw "dirty tree: uncommitted changes present, refusing a provenance-less local release:`n$($dirtyTree -join "`n")"
}
if ($tagWasGiven) {
    $tagCommitRaw = git rev-list -n 1 $Tag 2>$null
    $tagCommit = if ($null -eq $tagCommitRaw) { '' } else { ([string]$tagCommitRaw).Trim() }
    if ($LASTEXITCODE -ne 0 -or $tagCommit -ne $sourceCommit) {
        throw "tag $Tag peels to $tagCommit, but HEAD is $sourceCommit; refusing to label this build with tag $Tag"
    }
}

if (-not $Tag) {
    $version = (Select-String -Path 'Cargo.toml' -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
    $Tag = "v$version"
}
$cargoVersion = (Select-String -Path 'Cargo.toml' -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if ("v$cargoVersion" -ne $Tag) { throw "Cargo.toml version $cargoVersion does not match tag $Tag" }
$manifestVersion = (Get-Content 'extension\manifest.json' -Raw | ConvertFrom-Json).version
if ("v$manifestVersion" -ne $Tag) { throw "extension/manifest.json version $manifestVersion does not match tag $Tag" }
$changelogVersion = $Tag.TrimStart('v')
if (-not (Select-String -Path 'CHANGELOG.md' -Pattern "\[${changelogVersion}\]")) { throw "CHANGELOG.md has no [$changelogVersion] section" }
# LG-024d (release.yml parity): the website must name the current version and the
# Velopack pin must agree across Cargo.toml, release.yml and this script.
if (-not (Select-String -Path 'website\index.html' -SimpleMatch -Pattern "v$cargoVersion")) {
    throw "website/index.html does not contain the current version v$cargoVersion"
}
$cargoPinMatch = Select-String -Path 'Cargo.toml' -Pattern 'velopack\s*=\s*(?:\{[^}]*version\s*=\s*)?"=([0-9.]+)"' | Select-Object -First 1
if (-not $cargoPinMatch) { throw 'Velopack pin not found in Cargo.toml (expected velopack version = "=<x.y.z>")' }
$cargoPin = $cargoPinMatch.Matches[0].Groups[1].Value
$ciPinMatch = Select-String -Path '.github\workflows\release.yml' -Pattern '--version\s+([0-9.]+)' | Select-Object -First 1
if (-not $ciPinMatch) { throw 'Velopack pin not found in .github/workflows/release.yml (expected vpk --version <x.y.z>)' }
$ciPin = $ciPinMatch.Matches[0].Groups[1].Value
$localPinMatch = Select-String -Path 'packaging\release-local.ps1' -Pattern '\$VpkVersion\s*=\s*''([0-9.]+)''' | Select-Object -First 1
if (-not $localPinMatch) { throw 'Velopack pin not found in packaging/release-local.ps1 (expected $VpkVersion = ''<x.y.z>'')' }
$localPin = $localPinMatch.Matches[0].Groups[1].Value
if ($cargoPin -ne $ciPin -or $cargoPin -ne $localPin) { throw "Velopack pin mismatch (Cargo.toml=$cargoPin, workflow=$ciPin, release-local=$localPin)" }
Write-Host "Release tag: $Tag"

if ($SkipChecks) {
    Write-Warning 'SkipChecks: clippy, tests, JS tests and license-freshness checks are SKIPPED — this build is unverified. Do not publish from it without running the gates separately.'
}
if (-not $SkipChecks) {
    cargo clippy --locked --all-targets -- -D warnings
    if ($LASTEXITCODE -ne 0) { throw 'clippy failed' }
    cargo test --locked
    if ($LASTEXITCODE -ne 0) { throw 'tests failed' }
    foreach ($jsTest in @(Get-ChildItem 'extension\*.test.js') + @(Get-ChildItem 'packaging\sign-release-feed.test.js') + @(Get-ChildItem 'packaging\gen-third-party-licenses.test.js')) {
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
    # LG-059: feed stdin via Start-Process -RedirectStandardInput (as in
    # release.yml) instead of a cmd.exe /c redirect.
    $genProc = Start-Process -FilePath 'node' `
        -ArgumentList @('packaging\gen-third-party-licenses.js', $freshLicenses) `
        -RedirectStandardInput $metadataJson -NoNewWindow -Wait -PassThru
    if ($genProc.ExitCode -ne 0) { throw 'license generator failed' }
    Remove-Item $metadataJson -ErrorAction SilentlyContinue
    if ((Get-FileHash 'THIRD_PARTY_LICENSES.txt' -Algorithm SHA256).Hash -ne (Get-FileHash $freshLicenses -Algorithm SHA256).Hash) {
        throw 'THIRD_PARTY_LICENSES.txt is stale; regenerate and commit'
    }
    Remove-Item $freshLicenses -ErrorAction SilentlyContinue
    # LG-024b: formatting is a hard gate here too (release.yml parity), not a warning.
    cargo fmt --check
    if ($LASTEXITCODE -ne 0) { throw 'cargo fmt --check failed' }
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
# Recursive-delete containment (P2-2): $OutDir is wiped below, so it must resolve to
# exactly the dedicated release-assets folder strictly under %TEMP% — never the repo,
# the home directory, or %TEMP% itself, even if -OutDir was passed a hostile value.
$resolvedOutDir = [IO.Path]::GetFullPath($OutDir).TrimEnd('\')
$resolvedTemp = [IO.Path]::GetFullPath($env:TEMP).TrimEnd('\')
$outLeaf = Split-Path $resolvedOutDir -Leaf
if ($outLeaf -ne 'leanget-release-assets' -or -not $resolvedOutDir.StartsWith($resolvedTemp + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw "refusing recursive delete of '$resolvedOutDir': -OutDir must be the 'leanget-release-assets' folder under %TEMP%"
}
foreach ($protectedRoot in @($resolvedTemp, [IO.Path]::GetFullPath($repo).TrimEnd('\'), [IO.Path]::GetFullPath($HOME).TrimEnd('\'))) {
    if ($resolvedOutDir -eq $protectedRoot -or $protectedRoot.StartsWith($resolvedOutDir + '\', [StringComparison]::OrdinalIgnoreCase)) {
        throw "refusing recursive delete of '$resolvedOutDir': it equals or contains the protected path '$protectedRoot'"
    }
}
# Defense in depth (same-user %TEMP% threat model; the exact leaf under %TEMP% is
# the containment): a planted junction at that leaf would pass the logical
# GetFullPath checks above — refuse to delete through a reparse point.
if ((Test-Path -LiteralPath $resolvedOutDir) -and ((Get-Item -LiteralPath $resolvedOutDir -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw "refusing recursive delete of '$resolvedOutDir': it is a reparse point (junction/symlink)"
}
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

# Velopack installer and update feed (docs/RUNBOOK.md section 4). The pack id is read from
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
$downloadExitCode = $LASTEXITCODE
if ($downloadExitCode -ne 0) {
    # LG-024c (release.yml parity): a failed download that left files behind is
    # partial/corrupt and must not become the delta base for `vpk pack`. Only a
    # completely empty download falls back to "no delta" (settled decision).
    $downloaded = @(Get-ChildItem $velopackOut -File -ErrorAction SilentlyContinue)
    if ($downloaded.Count -gt 0) {
        $downloadedNames = ($downloaded.Name -join ', ')
        throw "vpk download failed with exit code $downloadExitCode but $velopackOut contains $($downloaded.Count) file(s) ($downloadedNames); refusing to use a partial previous release as the delta base"
    }
    Write-Warning 'No previous Velopack release downloaded; this release ships without a delta package.'
}
elseif (@(Get-ChildItem $velopackOut -File -ErrorAction SilentlyContinue).Count -eq 0) {
    # A "successful" download that left no artifacts behind is not a usable delta
    # base either — gate before `vpk pack` instead of feeding it an empty folder.
    throw "vpk download reported success but $velopackOut contains no previous-release artifacts; refusing to pack against a missing delta base"
}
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

# Digest manifest with source provenance, mirroring release.yml exactly (sorted leaf
# names, the manifest excludes itself, lowercase hex + two-space separator, header lines
# binding the digests to tag, source commit and workflow run). Generated AFTER the smoke
# tests so a failed smoke run never leaves a finished-looking manifest behind.
$manifestPath = Join-Path $assets 'SHA256SUMS.txt'
Remove-Item $manifestPath -ErrorAction SilentlyContinue
$workflowRun = if ($env:GITHUB_RUN_ID) { $env:GITHUB_RUN_ID } else { 'local' }
$sumLines = @(
    "# LeanGet $Tag",
    "# source-commit: $sourceCommit",
    "# workflow-run: $workflowRun"
)
Get-ChildItem $assets -File |
    Where-Object { $_.Name -ne 'SHA256SUMS.txt' } |
    Sort-Object Name |
    ForEach-Object {
        $hash = (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $sumLines += "$hash  $($_.Name)"
    }
Set-Content -Path $manifestPath -Value $sumLines -Encoding utf8

# Self-verify (CI parity): every shipped file is listed and every listed digest
# recomputes to the file on disk (the hashtable would collapse a duplicate listing;
# the generated manifest above contains none).
$listed = @{}
foreach ($line in Get-Content $manifestPath) {
    if ($line -match '^([0-9a-f]{64})  (.+)$') {
        $listed[$Matches[2]] = $Matches[1]
    }
}
$sumProblems = [System.Collections.Generic.List[string]]::new()
Get-ChildItem $assets -File | Where-Object { $_.Name -ne 'SHA256SUMS.txt' } | ForEach-Object {
    $name = $_.Name
    if (-not $listed.ContainsKey($name)) {
        $sumProblems.Add("$name is not listed in SHA256SUMS.txt")
        return
    }
    $actual = (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $listed[$name]) {
        $sumProblems.Add("$name hashes to $actual but SHA256SUMS.txt says $($listed[$name])")
    }
}
foreach ($listedName in $listed.Keys) {
    if (-not (Test-Path (Join-Path $assets $listedName))) {
        $sumProblems.Add("$listedName is listed in SHA256SUMS.txt but missing from the asset folder")
    }
}
if ($sumProblems.Count -gt 0) {
    throw "digest manifest problems:`n$($sumProblems -join "`n")"
}
Write-Host "SHA256SUMS.txt lists $($listed.Count) asset(s) for $Tag at $sourceCommit."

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
