<#
.SYNOPSIS
  Pre-flight checks for the gated go-live steps (repository public, store listings, signing,
  next release). Read-only: prints PASS/WARN/FAIL per check and exits 1 only on hard failures.

.DESCRIPTION
  Everything here is local and reversible; the script never publishes, submits, signs or
  changes repository visibility. Run it from anywhere:
    pwsh -File packaging\go-live-check.ps1
  WARN is expected pre-Go for: uncommitted prep changes, store IDs not set yet, manifest-key
  custody not yet recorded. Those become hard gates only at submission time (docs/RUNBOOK.md).
#>
$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent $PSScriptRoot
$savedLocation = (Get-Location).Path
Set-Location $repo

$results = [System.Collections.Generic.List[string]]::new()
$script:failures = 0
function Add-Result([string]$Level, [string]$Message) {
    $results.Add("$Level $Message")
    Write-Output "$Level $Message"
    if ($Level -eq 'FAIL') { $script:failures++ }
}
function Check([string]$Name, [bool]$Ok, [string]$Detail) {
    if ($Ok) { Add-Result 'PASS' "$Name $Detail" } else { Add-Result 'FAIL' "$Name $Detail" }
}

Write-Host 'LeanGet go-live pre-flight (local checks only; nothing is published)'
Write-Host ''

# --- git state ---------------------------------------------------------------
$branch = (git branch --show-current).Trim()
Check 'branch' ($branch -eq 'main') "(current: $branch)"
$dirty = @(git status --porcelain)
if ($dirty.Count -gt 0) {
    Add-Result 'WARN' "working tree has $($dirty.Count) changed file(s) — commit the prep before the real Go"
} else {
    Add-Result 'PASS' 'working tree clean'
}
$head = (git log --oneline -1).Trim()
Add-Result 'INFO' "HEAD $head"

# --- version consistency ------------------------------------------------------
$cargoVersion = (Select-String -Path 'Cargo.toml' -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$manifest = Get-Content 'extension\manifest.json' -Raw | ConvertFrom-Json
$changelog = Get-Content 'CHANGELOG.md' -Raw
# LG-026: website/index.html is a version site too (release.yml checks it), so scan it here.
$website = Get-Content 'website\index.html' -Raw
$websiteOk = $website.Contains("v$cargoVersion")
$versionOk = ($manifest.version -eq $cargoVersion) -and ($changelog -match [regex]::Escape("## [$cargoVersion]")) -and $websiteOk
Check 'version consistency' $versionOk "cargo=$cargoVersion manifest=$($manifest.version) changelogSection=$($changelog -match [regex]::Escape("## [$cargoVersion]")) websiteV$cargoVersion=$websiteOk"

# --- velopack pin consistency (Cargo.toml = CI tool version = release-local) ------------
$cargoMatch = Select-String -Path 'Cargo.toml' -Pattern 'velopack[^\n]*?version\s*=\s*"=([0-9.]+)"' | Select-Object -First 1
$cargoPin = if ($cargoMatch) { $cargoMatch.Matches[0].Groups[1].Value } else { '' }
$ciPin = (Select-String -Path '.github\workflows\release.yml' -Pattern '--version\s+([0-9.]+)' | Select-Object -First 1).Matches[0].Groups[1].Value
$localPin = (Select-String -Path 'packaging\release-local.ps1' -Pattern '\$VpkVersion\s*=\s*''([0-9.]+)''' | Select-Object -First 1).Matches[0].Groups[1].Value
$pinOk = ($cargoPin -eq $ciPin) -and ($cargoPin -eq $localPin)
Check 'velopack pin consistency' $pinOk "cargo=$cargoPin ci=$ciPin release-local=$localPin"

# --- whitespace ----------------------------------------------------------------
$null = git grep -nI -E '[[:blank:]]+$' 2>$null
if ($LASTEXITCODE -eq 1) {
    Add-Result 'PASS' 'no trailing whitespace in tracked files'
} elseif ($LASTEXITCODE -eq 0) {
    Add-Result 'FAIL' 'trailing whitespace found (see git grep -nI -E ''[[:blank:]]+$'')'
} else {
    Add-Result 'WARN' 'whitespace scan could not run (git grep exit)'
}

# --- secret / local-path leak scan --------------------------------------------
# LG-003: no exclusion for current docs — RUNBOOK/HANDOFF user paths are anonymized, so the
# scan covers every tracked file except the historical archive. Unit-test fixtures use a
# synthetic test-user path that never matches the current-user pattern below.
# LG-026: cover backslash and forward-slash profile paths plus the computer
# name (UNC/share and /host/ forms). The pattern is built from the escaped
# current values, so this script does not match itself.
$userEsc = [regex]::Escape($env:USERNAME)
$hostEsc = [regex]::Escape($env:COMPUTERNAME)
$leakPattern = 'BEGIN (RSA |EC |OPENSSH )?PRIVATE KEY|ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}|C:\\Users\\' + $userEsc + '\\|C:/Users/' + $userEsc + '/|/Users/' + $userEsc + '/|\\\\' + $hostEsc + '\\|/' + $hostEsc + '/'
$leaks = git grep -nI -E $leakPattern -- . ':(exclude)docs/archive/**' 2>$null
if ($LASTEXITCODE -eq 1) {
    Add-Result 'PASS' 'no secrets or current-user paths in tracked files (archive excluded)'
} elseif ($LASTEXITCODE -eq 0) {
    Add-Result 'FAIL' "potential leak(s):`n$($leaks | Select-Object -First 10)"
} else {
    Add-Result 'WARN' 'leak scan could not run (git grep exit)'
}

# --- toolchain -------------------------------------------------------------------
$vpk = Join-Path $env:USERPROFILE '.dotnet\tools\vpk.exe'
if (Test-Path $vpk) {
    $vpkVersion = (Get-Item $vpk).VersionInfo.FileVersion
    Check 'vpk 1.2.161' ($vpkVersion -like '1.2.161*') "($vpkVersion at $vpk)"
} else {
    Add-Result 'FAIL' "vpk not found at $vpk — install: dotnet tool install -g vpk --version 1.2.161"
}

# --- store-listing readiness (informational until Go) -----------------------------
$reg = Get-Content 'src\io\native_host_reg.rs' -Raw
foreach ($name in 'CHROME_STORE_EXTENSION_ID', 'EDGE_STORE_EXTENSION_ID') {
    $nonePattern = 'const ' + $name + ': Option<&str> = None'
    if ($reg -match $nonePattern) {
        Add-Result 'WARN' "$name is None (expected before the listings are live)"
    } else {
        $someMatch = [regex]::Match($reg, 'const ' + $name + ': Option<&str> = Some\("([^"]+)"\)')
        if ($someMatch.Success) {
            Add-Result 'PASS' "$name = $($someMatch.Groups[1].Value)"
        } else {
            Add-Result 'FAIL' "$name not found in native_host_reg.rs"
        }
    }
}
if ($manifest.PSObject.Properties.Name -contains 'key') {
    Add-Result 'PASS' 'manifest.json carries the pinned-ID key (store package strips it)'
} else {
    Add-Result 'WARN' 'manifest.json has no key — pinned ID cannot be kept at Chrome Web Store'
}
# LG-026: docs/STORE-LISTING.md was intentionally removed (see docs/RUNBOOK.md);
# its content survives in git history. Custody of the manifest key is an owner
# action before submission, not a file-presence gate here.
Add-Result 'INFO' 'docs/STORE-LISTING.md intentionally removed (content in git history; see docs/RUNBOOK.md) — manifest-key custody is an owner action before submission'

# --- setup artifact in Downloads --------------------------------------------------
$downloads = [Environment]::GetFolderPath('UserProfile') + '\Downloads'
$setupName = "LeanGet.App-$cargoVersion-win-Setup.exe"
$setupPath = Join-Path $downloads $setupName
if (Test-Path $setupPath) {
    $hash = (Get-FileHash $setupPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $sumsPath = Join-Path $env:TEMP 'leanget-release-assets\assets\SHA256SUMS.txt'
    $sumLine = if (Test-Path $sumsPath) { (Get-Content $sumsPath | Select-String -SimpleMatch 'LeanGet.App-win-Setup.exe' | Select-Object -First 1).Line } else { $null }
    if ($sumLine -and $sumLine.StartsWith($hash)) {
        Add-Result 'PASS' "current setup in Downloads matches SHA256SUMS.txt ($hash)"
    } elseif ($sumLine) {
        Add-Result 'FAIL' "Downloads setup hash $hash does not match SHA256SUMS.txt entry: $sumLine"
    } else {
        Add-Result 'WARN' "setup present in Downloads but no local SHA256SUMS.txt to compare ($setupPath)"
    }
} else {
    Add-Result 'WARN' "no $setupName in Downloads yet — run packaging\release-local.ps1 before Go"
}

# --- third-party license texts freshness ---------------------------------------------
$freshLicenses = Join-Path $env:TEMP 'leanget-THIRD_PARTY_LICENSES.fresh.txt'
$prevLicensesStrict = $env:LEANGET_LICENSES_STRICT
try {
    $meta = cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc 2>$null
    if ($LASTEXITCODE -eq 0 -and $meta) {
        $env:LEANGET_LICENSES_STRICT = '1'
        $meta | node packaging\gen-third-party-licenses.js $freshLicenses 2>$null
        if ($LASTEXITCODE -eq 0 -and (Test-Path $freshLicenses)) {
            $currentHash = (Get-FileHash 'THIRD_PARTY_LICENSES.txt' -Algorithm SHA256).Hash
            $freshHash = (Get-FileHash $freshLicenses -Algorithm SHA256).Hash
            if ($currentHash -eq $freshHash) {
                Add-Result 'PASS' 'THIRD_PARTY_LICENSES.txt matches Cargo.lock (generator check)'
            } else {
                Add-Result 'FAIL' 'THIRD_PARTY_LICENSES.txt is stale — regenerate: cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc | node packaging\gen-third-party-licenses.js THIRD_PARTY_LICENSES.txt'
            }
        } else {
            Add-Result 'FAIL' 'license generator could not run (node missing?) — freshness unverified (a gate that cannot run does not pass)'
        }
    } else {
        Add-Result 'FAIL' 'cargo metadata failed — license freshness unverified (a gate that cannot run does not pass)'
    }
} catch {
    Add-Result 'FAIL' "license freshness check could not run ($($_.Exception.Message))"
}
Remove-Item $freshLicenses -ErrorAction SilentlyContinue
# Restore the caller's environment and location: this check must not leak its
# strict-mode switch (or a changed directory) into the invoking shell/session.
if ($null -eq $prevLicensesStrict) {
    Remove-Item Env:LEANGET_LICENSES_STRICT -ErrorAction SilentlyContinue
} else {
    $env:LEANGET_LICENSES_STRICT = $prevLicensesStrict
}
Set-Location $savedLocation

Write-Host ''
Write-Host "--- summary: $($results | Where-Object { $_ -like 'PASS*' } | Measure-Object | Select-Object -ExpandProperty Count) PASS, $($results | Where-Object { $_ -like 'WARN*' } | Measure-Object | Select-Object -ExpandProperty Count) WARN, $script:failures FAIL ---"
if ($script:failures -gt 0) { exit 1 } else { exit 0 }
