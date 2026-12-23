#Requires -Version 7.0
<#
.SYNOPSIS
  Quiet-on-pass verification runner for LeanGet.
#>
[CmdletBinding()]
param(
    [switch]$VerboseOutput,
    [ValidateRange(1, 300)][int]$MaxErrorLines = 30
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = Split-Path $PSScriptRoot -Parent
$sw = [System.Diagnostics.Stopwatch]::StartNew()
$passedGates = [System.Collections.Generic.List[string]]::new()

function Invoke-QuietGate {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][scriptblock]$Action
    )

    $global:LASTEXITCODE = 0
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $raw = & $Action 2>&1
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prevEap
    }

    $lines = @($raw | ForEach-Object { $_.ToString() })

    if ($code -ne 0) {
        # Print the captured output BEFORE the fail-fast exit so the failure reason
        # is never discarded (previously lost on the exit-9 whitespace/smoke paths).
        Write-Output "[FAIL] $Name (exit $code)"
        $nonEmpty = @($lines | Where-Object { $_.Trim().Length -gt 0 })
        if ($nonEmpty.Count -gt $MaxErrorLines) {
            $skipped = $nonEmpty.Count - $MaxErrorLines
            Write-Output "... ($skipped earlier lines omitted)"
            $nonEmpty = $nonEmpty[($nonEmpty.Count - $MaxErrorLines)..($nonEmpty.Count - 1)]
        }
        foreach ($line in $nonEmpty) {
            Write-Output $line
        }
        exit $code
    }

    if ($VerboseOutput) {
        Write-Output "=== $Name ==="
        foreach ($line in $lines) {
            Write-Output $line
        }
    }

    $passedGates.Add($Name)
}

Push-Location $root
try {
    foreach ($tool in 'cargo', 'node', 'git') {
        if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) {
            Write-Output "[FAIL] $tool (not found in PATH)"
            exit 1
        }
    }
    Invoke-QuietGate 'fmt' { cargo fmt --check }
    Invoke-QuietGate 'clippy' { cargo clippy --locked --all-targets --message-format=short -- -D warnings }
    Invoke-QuietGate 'test' { cargo test --locked --quiet }
    # Dynamic enumeration (same pattern as ci.yml / release.yml): a newly added
    # extension test must become a gate automatically, and an empty enumeration
    # must fail loudly instead of silently skipping every node gate.
    $extTests = @(Get-ChildItem 'extension\*.test.js')
    if ($extTests.Count -eq 0) {
        throw 'no extension tests found under extension\*.test.js (enumeration is empty)'
    }
    foreach ($extTest in $extTests) {
        $gateName = 'node-' + ($extTest.Name -replace '\.test\.js$', '')
        Invoke-QuietGate $gateName { node $extTest.FullName }
    }
    Invoke-QuietGate 'node-sign-release-feed' { node packaging\sign-release-feed.test.js }
    Invoke-QuietGate 'node-gen-third-party-licenses' { node packaging\gen-third-party-licenses.test.js }
    # NOTE: gate actions must signal failure via $global:LASTEXITCODE, never via
    # `exit` — an `exit` inside the action would terminate this script before
    # Invoke-QuietGate can print the captured $raw output (diag-loss, exit-9 paths).
    Invoke-QuietGate 'whitespace' {
        $wsMatches = git grep -nI -E '[[:blank:]]+$'
        $wsCode = $LASTEXITCODE
        if ($wsCode -eq 0) {
            $wsMatches | ForEach-Object { Write-Output "$_" }
            Write-Output 'whitespace: trailing whitespace found (above)'
            $global:LASTEXITCODE = 9
        } elseif ($wsCode -ne 1) {
            $global:LASTEXITCODE = $wsCode
        } else {
            $global:LASTEXITCODE = 0
        }
    }
    Invoke-QuietGate 'public-hygiene' {
        $forbidden = '^(TODO|HANDOFF.*|STATE)\.md$|^docs/(TODO|PC_TODO.*)\.md$|\.local\.md$|^docs/archive/|^\.agents/|^externalreview\.md$|^\.env(\.|$)'
        $badPaths = @(git ls-files | Where-Object { $_ -match $forbidden })
        if ($LASTEXITCODE -ne 0) {
            $global:LASTEXITCODE = $LASTEXITCODE
        } elseif ($badPaths.Count -gt 0) {
            $badPaths | ForEach-Object { Write-Output $_ }
            Write-Output 'public-hygiene: forbidden private/internal file tracked in git (above)'
            $global:LASTEXITCODE = 9
        } else {
            $secretMatches = git grep -nI -E 'BEGIN [A-Z ]*PRIVATE KEY|ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AKIA[0-9A-Z]{16}'
            $secretCode = $LASTEXITCODE
            if ($secretCode -eq 0) {
                $secretMatches | ForEach-Object { Write-Output $_ }
                Write-Output 'public-hygiene: potential secret material found (above)'
                $global:LASTEXITCODE = 9
            } elseif ($secretCode -ne 1) {
                $global:LASTEXITCODE = $secretCode
            } else {
                $global:LASTEXITCODE = 0
            }
        }
    }
    Invoke-QuietGate 'release' { cargo build --locked --release --message-format=short }
    Invoke-QuietGate 'smoke' {
        $smoke = Join-Path $env:TEMP "leanget-smoke-verify-$([guid]::NewGuid().ToString('N'))"
        try {
            New-Item -ItemType Directory -Force $smoke | Out-Null
            Copy-Item target\release\leanget.exe $smoke -Force
            if (-not (Test-Path -LiteralPath "$smoke\leanget.exe")) {
                Write-Output 'smoke: release exe missing after copy'
                $global:LASTEXITCODE = 9
            } else {
                Set-Content "$smoke\portable.flag" 'portable=1'
                $proc = Start-Process "$smoke\leanget.exe" -ArgumentList '--smoke-exit-ms', '1200' -Wait -PassThru
                if ($null -eq $proc.ExitCode -or $proc.ExitCode -ne 0) {
                    Write-Output "smoke: portable leanget.exe exit $($proc.ExitCode), expected 0"
                    $global:LASTEXITCODE = $(if ($null -eq $proc.ExitCode) { 9 } else { $proc.ExitCode })
                } else {
                    $global:LASTEXITCODE = 0
                }
            }
        } finally {
            # Recursive-delete containment: only ever wipe the unique smoke folder
            # created above, directly under %TEMP% with the expected leaf pattern.
            $smokeResolved = [IO.Path]::GetFullPath($smoke).TrimEnd('\')
            $smokeParent = (Split-Path $smokeResolved -Parent).TrimEnd('\')
            $tempResolved = [IO.Path]::GetFullPath($env:TEMP).TrimEnd('\')
            if ($smokeParent -ne $tempResolved -or (Split-Path $smokeResolved -Leaf) -notlike 'leanget-smoke-verify-*') {
                throw "smoke: refusing recursive delete of '$smokeResolved' (parent must be %TEMP% and leaf must match 'leanget-smoke-verify-*')"
            }
            # Defense in depth (same-user %TEMP% threat model; the unpredictable GUID
            # leaf is the primary barrier): refuse to delete through a reparse point.
            if ((Test-Path -LiteralPath $smokeResolved) -and ((Get-Item -LiteralPath $smokeResolved -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                throw "smoke: refusing recursive delete of '$smokeResolved': leaf is a reparse point (junction/symlink)"
            }
            Remove-Item -LiteralPath $smoke -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
} finally {
    Pop-Location
}

$elapsed = [math]::Round($sw.Elapsed.TotalSeconds, 1)
Write-Output "[PASS] verify ($($passedGates.Count) gates, ${elapsed}s): $($passedGates -join ', ')"