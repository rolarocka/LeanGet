#Requires -Version 7.0
<#
.SYNOPSIS
  Local reproducible benchmark harness for LeanGet (Phase 3.1).
.DESCRIPTION
  Measures:
    1. Cold/warm startup latency of portable leanget.exe (--smoke-exit-ms 1200 minus 1200 ms).
    2. Multi-segment download throughput (MiB/s) and CPU cost (CPU-seconds per GiB)
       against a local Range-capable Node.js HTTP server in an isolated temp profile.
    3. Optional CompetitorGuide mode with exact steps to benchmark IDM, FDM, Motrix,
       and Velopack installation time against the same local payload.
#>
[CmdletBinding()]
param(
    [ValidateSet('All', 'Startup', 'Download', 'CompetitorGuide')]
    [string]$Mode = 'All',
    [ValidateRange(16, 4096)]
    [int]$SizeMiB = 256,
    [ValidateRange(1, 10)]
    [int]$StartupRuns = 3,
    [ValidateRange(1, 10)]
    [int]$DownloadRuns = 1,
    [ValidateRange(1, 8)]
    [int]$Segments = 4,
    [string]$ExePath = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = Split-Path $PSScriptRoot -Parent
if ([string]::IsNullOrWhiteSpace($ExePath)) {
    $ExePath = Join-Path $root 'target\release\leanget.exe'
}

function Get-Median([double[]]$Values) {
    if ($Values.Count -eq 0) { return 0.0 }
    $sorted = @($Values | Sort-Object)
    $mid = [int][math]::Floor($sorted.Count / 2)
    if ($sorted.Count % 2 -eq 1) {
        return [double]$sorted[$mid]
    }
    return ([double]$sorted[$mid - 1] + [double]$sorted[$mid]) / 2.0
}

function Show-CompetitorGuide {
    param([int]$PayloadMiB)
    Write-Output ''
    Write-Output '=== Competitor & Velopack Benchmark Protocol (Phase 3.2 / 3.4) ==='
    Write-Output '1. Start a local Range-capable server (or use this script with -SizeMiB 512):'
    Write-Output "   Payload size recommended for competitor comparison: $PayloadMiB MiB (or 512/1024 MiB)."
    Write-Output '2. Measure CPU-seconds per GiB for any Windows process while downloading:'
    Write-Output '   $p = Get-Process <name>; $t0 = $p.TotalProcessorTime; $sw = [Diagnostics.Stopwatch]::StartNew()'
    Write-Output '   # ... trigger download of http://127.0.0.1:<port>/bench.bin ...'
    Write-Output '   $sw.Stop(); $cpu = ($p.TotalProcessorTime - $t0).TotalSeconds'
    Write-Output '   $cpuPerGiB = $cpu / ($SizeMiB / 1024.0)'
    Write-Output '3. Measure Velopack installer time (in a clean Windows Sandbox):'
    Write-Output '   Measure-Command { Start-Process .\LeanGetSetup.exe -ArgumentList "--silent" -Wait }'
    Write-Output '4. Record median of >= 3 runs per tool (IDM, FDM, Motrix, LeanGet) on the same machine/power plan.'
}

if ($Mode -eq 'CompetitorGuide') {
    Show-CompetitorGuide -PayloadMiB $SizeMiB
    exit 0
}

if (-not (Test-Path -LiteralPath $ExePath)) {
    throw "Release executable not found at '$ExePath'. Run 'cargo build --release' first."
}
if (-not (Get-Command node -ErrorAction SilentlyContinue)) {
    throw 'node is required in PATH for the local Range HTTP server.'
}
if ($DownloadRuns -eq 1 -and $Mode -in @('All', 'Download')) {
    Write-Warning 'DownloadRuns=1: the download summary is a median-of-1 (a single run) and can swing wildly; pass -DownloadRuns 3 or more for a stable median.'
}

$benchRoot = Join-Path $env:TEMP ("leanget-bench-" + [guid]::NewGuid().ToString('N'))
$serverProc = $null
$appProc = $null
$prevLocalAppData = $env:LOCALAPPDATA

try {
    New-Item -ItemType Directory -Force $benchRoot | Out-Null
    $appDir = Join-Path $benchRoot 'app'
    $dataDir = Join-Path $appDir 'data'
    $dlDir = Join-Path $benchRoot 'downloads'
    $localApp = Join-Path $benchRoot 'localappdata'
    New-Item -ItemType Directory -Force $appDir, $dataDir, $dlDir, $localApp | Out-Null

    Copy-Item -LiteralPath $ExePath -Destination (Join-Path $appDir 'leanget.exe') -Force
    Set-Content -LiteralPath (Join-Path $appDir 'portable.flag') -Value 'portable=1' -Encoding UTF8

    $benchExe = Join-Path $appDir 'leanget.exe'
    $dlDirToml = $dlDir.Replace('\', '\\')
    $configToml = @"
download_dir = "$dlDirToml"
default_segments = $Segments
auto_start = true
clipboard_sniffer = false
write_zone_identifier = false
"@
    Set-Content -LiteralPath (Join-Path $dataDir 'config.toml') -Value $configToml -Encoding UTF8

    $env:LOCALAPPDATA = $localApp

    if ($Mode -in @('All', 'Startup')) {
        $smokeDelayMs = 1200
        $startupSamples = [System.Collections.Generic.List[double]]::new()
        for ($i = 1; $i -le $StartupRuns; $i++) {
            $sw = [System.Diagnostics.Stopwatch]::StartNew()
            $p = Start-Process -FilePath $benchExe -ArgumentList '--smoke-exit-ms', "$smokeDelayMs" -Wait -PassThru
            $sw.Stop()
            if ($p.ExitCode -ne 0) {
                throw "Startup run $i exited with code $($p.ExitCode)"
            }
            $netMs = [math]::Max(0.0, $sw.Elapsed.TotalMilliseconds - $smokeDelayMs)
            $startupSamples.Add($netMs)
            Write-Output ("[Startup {0}/{1}] wall={2:N1} ms (net overhead ~{3:N1} ms)" -f $i, $StartupRuns, $sw.Elapsed.TotalMilliseconds, $netMs)
        }
        if ($StartupRuns -ge 3 -and $startupSamples.Count -ge 3) {
            # Discard the first (cold) sample from the median: it measures one-time
            # OS/loader warm-up, not steady-state startup latency.
            $medianSamples = @($startupSamples | Select-Object -Skip 1)
            $medStartup = Get-Median $medianSamples
            Write-Output '[Startup] discarded first sample from the median (warm-up run)'
            Write-Output ("[Summary Startup] median_net={0:N1} ms over {1} run(s) (first of {2} sample(s) discarded)" -f $medStartup, ($StartupRuns - 1), $StartupRuns)
        } else {
            $medStartup = Get-Median $startupSamples.ToArray()
            Write-Output ("[Summary Startup] median_net={0:N1} ms over {1} run(s)" -f $medStartup, $StartupRuns)
        }
    }

    if ($Mode -in @('All', 'Download')) {
        $totalBytes = [int64]$SizeMiB * 1024L * 1024L
        $serverJs = Join-Path $benchRoot 'range-server.js'
        $portFile = Join-Path $benchRoot 'server.port'
        $jsBody = @'
const http = require('http');
const fs = require('fs');
const totalBytes = Number(process.argv[2]);
const portFile = process.argv[3];
const chunk = Buffer.alloc(65536, 0x5A);

const server = http.createServer((req, res) => {
  if (req.url !== '/bench.bin') {
    res.writeHead(404);
    res.end();
    return;
  }
  const range = req.headers.range;
  let start = 0;
  let end = totalBytes - 1;
  let status = 200;
  if (range) {
    const m = /^bytes=(\d+)-(\d*)$/.exec(range);
    if (m) {
      start = Number(m[1]);
      if (m[2]) end = Math.min(totalBytes - 1, Number(m[2]));
      status = 206;
    }
  }
  const len = end - start + 1;
  const headers = {
    'Content-Type': 'application/octet-stream',
    'Content-Length': String(len),
    'Accept-Ranges': 'bytes',
    'ETag': '"bench-v1"'
  };
  if (status === 206) {
    headers['Content-Range'] = `bytes ${start}-${end}/${totalBytes}`;
  }
  res.writeHead(status, headers);
  if (req.method === 'HEAD') {
    res.end();
    return;
  }
  let remaining = len;
  function pump() {
    while (remaining > 0) {
      const slice = remaining >= chunk.length ? chunk : chunk.subarray(0, remaining);
      remaining -= slice.length;
      if (!res.write(slice)) {
        res.once('drain', pump);
        return;
      }
    }
    res.end();
  }
  pump();
});

server.listen(0, '127.0.0.1', () => {
  fs.writeFileSync(portFile, String(server.address().port), 'utf8');
});
'@
        Set-Content -LiteralPath $serverJs -Value $jsBody -Encoding UTF8
        $serverProc = Start-Process -FilePath 'node' -ArgumentList $serverJs, "$totalBytes", $portFile -PassThru -WindowStyle Hidden

        $deadline = [DateTime]::UtcNow.AddSeconds(10)
        while (-not (Test-Path -LiteralPath $portFile) -and [DateTime]::UtcNow -lt $deadline) {
            Start-Sleep -Milliseconds 50
        }
        if (-not (Test-Path -LiteralPath $portFile)) {
            throw 'Local Range HTTP server failed to report its listening port.'
        }
        $port = (Get-Content -LiteralPath $portFile -Raw).Trim()
        $url = "http://127.0.0.1:$port/bench.bin"

        $cpuPerGiBSamples = [System.Collections.Generic.List[double]]::new()
        $throughputSamples = [System.Collections.Generic.List[double]]::new()

        for ($r = 1; $r -le $DownloadRuns; $r++) {
            Get-ChildItem -LiteralPath $dlDir -Force | Remove-Item -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath (Join-Path $localApp 'LeanGet\ipc-pipe') -Force -ErrorAction SilentlyContinue

            $appProc = Start-Process -FilePath $benchExe -ArgumentList '--tray' -PassThru
            $pipeFile = Join-Path $localApp 'LeanGet\ipc-pipe'
            $pipeDeadline = [DateTime]::UtcNow.AddSeconds(15)
            while (-not (Test-Path -LiteralPath $pipeFile) -and [DateTime]::UtcNow -lt $pipeDeadline) {
                Start-Sleep -Milliseconds 50
            }
            if (-not (Test-Path -LiteralPath $pipeFile)) {
                throw 'LeanGet portable instance did not create ipc-pipe within 15 s.'
            }
            Start-Sleep -Milliseconds 300

            $appProc.Refresh()
            $cpuStart = $appProc.TotalProcessorTime.TotalSeconds
            $dlSw = [System.Diagnostics.Stopwatch]::StartNew()

            $fwd = Start-Process -FilePath $benchExe -ArgumentList $url -Wait -PassThru
            if ($fwd.ExitCode -ne 0) {
                throw "URL forwarder exited with code $($fwd.ExitCode)"
            }

            $targetFile = Join-Path $dlDir 'bench.bin'
            $partFile = Join-Path $dlDir 'bench.bin.leanget.part'
            $dlDeadline = [DateTime]::UtcNow.AddSeconds(120)
            $done = $false
            while ([DateTime]::UtcNow -lt $dlDeadline) {
                if ((Test-Path -LiteralPath $targetFile) -and -not (Test-Path -LiteralPath $partFile)) {
                    $fi = Get-Item -LiteralPath $targetFile
                    if ($fi.Length -eq $totalBytes) {
                        $done = $true
                        break
                    }
                }
                Start-Sleep -Milliseconds 100
            }
            $dlSw.Stop()
            if (-not $done) {
                throw "Download $r did not finish within 120 s."
            }

            $appProc.Refresh()
            $cpuDelta = [math]::Max(0.0, $appProc.TotalProcessorTime.TotalSeconds - $cpuStart)
            $gib = $SizeMiB / 1024.0
            $cpuPerGiB = $cpuDelta / $gib
            $mibPerSec = $SizeMiB / $dlSw.Elapsed.TotalSeconds

            $cpuPerGiBSamples.Add($cpuPerGiB)
            $throughputSamples.Add($mibPerSec)
            Write-Output ("[Download {0}/{1}] size={2} MiB, seg={3}, wall={4:N2} s, speed={5:N1} MiB/s, cpu={6:N3} s ({7:N3} CPU-s/GiB)" -f $r, $DownloadRuns, $SizeMiB, $Segments, $dlSw.Elapsed.TotalSeconds, $mibPerSec, $cpuDelta, $cpuPerGiB)

            if ($null -ne $appProc -and -not $appProc.HasExited) {
                Stop-Process -Id $appProc.Id -Force -ErrorAction SilentlyContinue
                $appProc.WaitForExit(3000) | Out-Null
            }
            $appProc = $null
        }

        $medCpu = Get-Median $cpuPerGiBSamples.ToArray()
        $medSpeed = Get-Median $throughputSamples.ToArray()
        Write-Output ("[Summary Download] median_speed={0:N1} MiB/s, median_cpu={1:N3} CPU-s/GiB over {2} run(s)" -f $medSpeed, $medCpu, $DownloadRuns)
    }

    if ($Mode -eq 'All') {
        Show-CompetitorGuide -PayloadMiB $SizeMiB
    }
} finally {
    $env:LOCALAPPDATA = $prevLocalAppData
    if ($null -ne $appProc -and -not $appProc.HasExited) {
        Stop-Process -Id $appProc.Id -Force -ErrorAction SilentlyContinue
    }
    if ($null -ne $serverProc -and -not $serverProc.HasExited) {
        Stop-Process -Id $serverProc.Id -Force -ErrorAction SilentlyContinue
    }
    Remove-Item -LiteralPath $benchRoot -Recurse -Force -ErrorAction SilentlyContinue
}
