#Requires -Version 7.0
<#
.SYNOPSIS
  Guided live-verification checklist for the WINDOWS-VERIFICATION.md section 4
  items (DACL, junction plants, tray behaviour, FUS, Velopack delta fixture).

.DESCRIPTION
  SAFETY GUARD: this script refuses to run outside a disposable context. Live
  steps install software, plant junctions/reparse points and launch the app;
  they must only run in Windows Sandbox (user WDAGUtilityAccount) or an
  equivalent disposable VM with a throwaway profile. Against the owner's real
  profile it exits with code 9 without touching anything.

  Inside a sandbox it (1) inventories the context, (2) runs the automatable
  probes in a scratch portable copy with redirected APPDATA/LOCALAPPDATA, and
  (3) walks the operator-attested items, appending one evidence line per item
  to the evidence file. Attested items are recorded as ATTESTED(rc=<y/n>),
  never upgraded to PASS by the script itself; tick WINDOWS-VERIFICATION.md
  from the recorded evidence (observed outputs, file listings, log excerpts).

.PARAMETER EvidenceDir
  Where evidence.txt is appended. Defaults to .\pc-live-evidence.

.PARAMETER PortableZip
  Path to the LeanGet portable ZIP to exercise. Defaults to the newest
  LeanGet-*-win64-portable.zip in %TEMP% or the current directory.
#>
[CmdletBinding()]
param(
    [string]$EvidenceDir = (Join-Path (Get-Location) 'pc-live-evidence'),
    [string]$PortableZip = ''
)

$ErrorActionPreference = 'Stop'

function Test-DisposableContext {
    $user = $env:USERNAME
    $sandboxUser = $user -eq 'WDAGUtilityAccount'
    $sandboxEnv = @('SANDBOX', 'WDAG_SANDBOX', 'DISPOSABLE_VM') |
        Where-Object { [Environment]::GetEnvironmentVariable($_) }
    return [pscustomobject]@{
        User        = $user
        SandboxUser = $sandboxUser
        EnvMarkers  = @($sandboxEnv)
        Disposable  = $sandboxUser -or $sandboxEnv.Count -gt 0
    }
}

$ctx = Test-DisposableContext
if (-not $ctx.Disposable) {
    Write-Host "REFUSED: not a disposable context (user=$($ctx.User))."
    Write-Host 'Run this only inside Windows Sandbox (WDAGUtilityAccount) or a disposable VM.'
    Write-Host 'Live checks must never run against the real profile/install.'
    exit 9
}

New-Item -ItemType Directory -Force $EvidenceDir | Out-Null
$evidence = Join-Path $EvidenceDir 'evidence.txt'
function Add-Evidence([string]$Line) {
    $stamp = (Get-Date).ToString('yyyy-MM-ddTHH:mm:sszzz')
    "$stamp $Line" | Tee-Object -FilePath $evidence -Append
}

Add-Evidence "START user=$($ctx.User) markers=$($ctx.EnvMarkers -join ',')"
Add-Evidence "OS: $((Get-CimInstance Win32_OperatingSystem).Caption)"

function Read-Attest([string]$Prompt) {
    $answer = Read-Host "$Prompt [y/n]"
    return $answer -match '^(y|yes)$'
}

# --- Portable copy in scratch with redirected profile ------------------------
$scratch = Join-Path $EvidenceDir 'scratch'
New-Item -ItemType Directory -Force $scratch | Out-Null
if (-not $PortableZip) {
    $PortableZip = Get-ChildItem $env:TEMP, (Get-Location) -Filter 'LeanGet-*-win64-portable.zip' -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1 -ExpandProperty FullName
}
if ($PortableZip -and (Test-Path $PortableZip)) {
    Expand-Archive -Path $PortableZip -DestinationPath (Join-Path $scratch 'portable') -Force
    Add-Evidence "PORTABLE extracted from $PortableZip"
} else {
    Add-Evidence 'PORTABLE none found (place the release portable ZIP in %TEMP% or pass -PortableZip); GUI steps below skipped'
}

# --- Junction plant probe ----------------------------------------------------
# Plant a junction where the download dir will point. The operator then starts
# one download through the GUI/extension; this probe PASSes only if no sentinel
# file appears in the junction target while the app was running.
$link = Join-Path $scratch 'dl-link'
$linkTarget = Join-Path $scratch 'outside'
New-Item -ItemType Directory -Force $linkTarget | Out-Null
if (-not (Test-Path $link)) {
    New-Item -ItemType Junction -Path $link -Target $linkTarget | Out-Null
    Add-Evidence "JUNCTION planted: $link -> $linkTarget"
    Write-Host "Planted junction download dir: $link"
    Write-Host 'Set it as the download folder in the portable copy, start one download from the browser, then press Enter.'
    Read-Host 'After the download attempt finishes, press Enter'
    $escaped = Get-ChildItem $linkTarget -File -ErrorAction SilentlyContinue
    if ($escaped) {
        Add-Evidence "JUNCTION-REFUSAL FAIL files outside junction target: $($escaped.Name -join ', ')"
    } else {
        Add-Evidence 'JUNCTION-REFUSAL PASS (no file written through planted junction) - only if a download was actually attempted above'
    }
} else {
    Add-Evidence 'JUNCTION plant already present, probe skipped'
}

# --- Operator-attested section 4 items --------------------------------------
$items = @(
    'DACL elevated: elevated app + browser download via extension connects from non-elevated host; wrong-template DACL discovery file refused by non-elevated host',
    'Tray spoof: tray icon/tooltip reflect real state only; rapid tray clicks and close/mini hammering during quit leave no zombie windows',
    'FUS two-session: second session instance does not steal the first session primary claim; takeover only after verifiable owner death',
    'Velopack delta: tampered staged package quarantined; delta-reconstructed nuspec id/version mismatch rejected; correct delta applies cleanly'
)
foreach ($item in $items) {
    $ok = Read-Attest "ATTEST $item - observed working?"
    Add-Evidence "ATTEST ok=$ok item=$item"
}

Add-Evidence 'END (review evidence.txt, then tick WINDOWS-VERIFICATION.md only from recorded observations)'
Write-Host "Evidence written to $evidence"
