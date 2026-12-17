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
    Invoke-QuietGate 'clippy' { cargo clippy --all-targets --message-format=short -- -D warnings }
    Invoke-QuietGate 'test' { cargo test --quiet }
    Invoke-QuietGate 'node-batch' { node extension\batch.test.js }
    Invoke-QuietGate 'node-sender' { node extension\sender.test.js }
    Invoke-QuietGate 'node-protocol' { node extension\protocol.test.js }
    Invoke-QuietGate 'node-eligibility' { node extension\eligibility.test.js }
    Invoke-QuietGate 'node-timeout' { node extension\timeout.test.js }
    Invoke-QuietGate 'node-router' { node extension\router.test.js }
    Invoke-QuietGate 'node-sign-release-feed' { node packaging\sign-release-feed.test.js }
    Invoke-QuietGate 'whitespace' {
        $wsMatches = git grep -nI -E '[[:blank:]]+$'
        $wsCode = $LASTEXITCODE
        if ($wsCode -eq 0) {
            $wsMatches | ForEach-Object { Write-Output "$_" }
            Write-Output 'whitespace: trailing whitespace found (above)'
            exit 9
        } elseif ($wsCode -ne 1) {
            exit $wsCode
        }
        $global:LASTEXITCODE = 0
    }
    Invoke-QuietGate 'release' { cargo build --release --message-format=short }
    Invoke-QuietGate 'smoke' {
        $smoke = Join-Path $env:TEMP 'leanget-smoke-verify'
        try {
            New-Item -ItemType Directory -Force $smoke | Out-Null
            Copy-Item target\release\leanget.exe $smoke -Force
            if (-not (Test-Path -LiteralPath "$smoke\leanget.exe")) {
                Write-Output 'smoke: release exe missing after copy'
                exit 9
            }
            Set-Content "$smoke\portable.flag" 'portable=1'
            $proc = Start-Process "$smoke\leanget.exe" -ArgumentList '--smoke-exit-ms', '1200' -Wait -PassThru
            if ($null -eq $proc.ExitCode -or $proc.ExitCode -ne 0) {
                Write-Output "smoke: portable leanget.exe exit $($proc.ExitCode), expected 0"
                exit $(if ($null -eq $proc.ExitCode) { 9 } else { $proc.ExitCode })
            }
            $global:LASTEXITCODE = 0
        } finally {
            Remove-Item -LiteralPath $smoke -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
} finally {
    Pop-Location
}

$elapsed = [math]::Round($sw.Elapsed.TotalSeconds, 1)
Write-Output "[PASS] verify ($($passedGates.Count) gates, ${elapsed}s): $($passedGates -join ', ')"