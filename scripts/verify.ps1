#Requires -Version 7.0
<#
.SYNOPSIS
  Quiet-on-pass verification runner for LeanGet.
#>
[CmdletBinding()]
param(
    [switch]$Clippy,
    [switch]$VerboseOutput,
    [int]$MaxErrorLines = 30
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
    Invoke-QuietGate 'check' { cargo check --message-format=short }
    if ($Clippy) {
        Invoke-QuietGate 'clippy' { cargo clippy --message-format=short }
    }
    Invoke-QuietGate 'test' { cargo test --quiet }
} finally {
    Pop-Location
}

$elapsed = [math]::Round($sw.Elapsed.TotalSeconds, 1)
Write-Output "[PASS] verify ($($passedGates.Count) gates, ${elapsed}s): $($passedGates -join ', ')"