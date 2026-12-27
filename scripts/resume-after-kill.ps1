#Requires -Version 7.0
<#
.SYNOPSIS
  Resume-after-kill check for LeanGet (RUNBOOK 69.1 step 2): starts a slow-drip
  ranged download from a local Range-capable HTTP fixture, hard-kills the app
  mid-transfer, verifies the on-disk .leanget.meta is DPAPI-sealed (dpapi1:, no
  plaintext URL) and the .part is partial, relaunches, and verifies the row
  resumes to a byte-identical completion with no '(1)' duplicate file. Finally
  re-enters the same URL in the main window and verifies the duplicate guard
  creates no new file (prompt banner is in the screenshot).

  Isolation: fixture in %TEMP%\leanget-resumetest-<guid> with its own LOCALAPPDATA, so
  the per-user IPC discovery file never collides with an installed instance.
  Requires target\release\leanget.exe (cargo build --release) and python on PATH.
  Screenshots/server log stay in %TEMP%\leanget-resumetest-<guid>\shots for inspection.
#>
[CmdletBinding()]
param([int]$Port = 18742)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path $PSScriptRoot -Parent
$srcExe = Join-Path $repoRoot 'target\release\leanget.exe'
if (-not (Test-Path $srcExe)) { throw "release exe missing at $srcExe - run cargo build --release first" }
if (-not (Get-Command python -ErrorAction SilentlyContinue)) { throw 'python not found on PATH (needed for the Range fixture server)' }

$results = [System.Collections.Generic.List[string]]::new()
$failures = 0
function Check([string]$Name, [bool]$Ok, [string]$Detail = '') {
    $flag = if ($Ok) { 0 } else { 1 }
    $script:failures += $flag
    $tag = if ($Ok) { 'PASS' } else { 'FAIL' }
    $results.Add("[$tag] $Name $Detail")
    Write-Output "[$tag] $Name $Detail"
}

Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
namespace ResumeSpot {
public static class W {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll", SetLastError=true)] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern int GetSystemMetrics(int n);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, int data, UIntPtr extra);
  [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
  public struct RECT { public int Left, Top, Right, Bottom; }
  public static IntPtr TopMost = new IntPtr(-1);
}
}
'@

function Get-MainRect([int]$ProcId) {
    $list = New-Object System.Collections.ArrayList
    $cb = [ResumeSpot.W+EnumProc]{ param($h, $l)
        $p = 0
        [void][ResumeSpot.W]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -eq $ProcId) {
            $r = New-Object ResumeSpot.W+RECT
            [void][ResumeSpot.W]::GetWindowRect($h, [ref]$r)
            [void]$list.Add([pscustomobject]@{
                H = $h
                Visible = [ResumeSpot.W]::IsWindowVisible($h)
                L = $r.Left; T = $r.Top; R = $r.Right; B = $r.Bottom
                W = $r.Right - $r.Left; Hgt = $r.Bottom - $r.Top })
        }
        return $true
    }
    [void][ResumeSpot.W]::EnumWindows($cb, [IntPtr]::Zero)
    return @($list | Where-Object { $_.Visible -and $_.W -gt 300 -and $_.Hgt -gt 200 } | Select-Object -First 1)
}

function Place-Window($Rect) {
    [void][ResumeSpot.W]::SetWindowPos($Rect.H, [ResumeSpot.W]::TopMost, 80, 60, 1280, 860, 0x0040)
    [void][ResumeSpot.W]::SetForegroundWindow($Rect.H)
    Start-Sleep -Milliseconds 300
    $found = @(Get-MainRect $script:appId)
    return $found[0]
}

function Assert-SafeWorkDir([string]$Path, [string]$LeafPattern) {
    # Recursive-delete containment: the work dir must resolve directly under %TEMP%
    # with the expected unique leaf pattern before anything may wipe it.
    $resolved = [IO.Path]::GetFullPath($Path).TrimEnd('\')
    $parent = (Split-Path $resolved -Parent).TrimEnd('\')
    $tempResolved = [IO.Path]::GetFullPath($env:TEMP).TrimEnd('\')
    $leaf = Split-Path $resolved -Leaf
    if ($parent -ne $tempResolved -or $leaf -notlike $LeafPattern) {
        throw "refusing recursive delete of '$resolved' (parent must be %TEMP% and leaf must match '$LeafPattern')"
    }
    # Defense in depth (same-user %TEMP% threat model; the unpredictable GUID leaf
    # is the primary barrier): a planted junction/symlink at the leaf would pass the
    # logical GetFullPath checks above — refuse to delete through a reparse point.
    if ((Test-Path -LiteralPath $resolved) -and ((Get-Item -LiteralPath $resolved -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "refusing recursive delete of '$resolved': leaf is a reparse point (junction/symlink)"
    }
}

function Assert-AppForeground($Rect) {
    # Foreground guard before synthetic input: bring the app window forward and
    # verify it really is the foreground window before any click/keystroke.
    $app.Refresh()
    $hwnd = [IntPtr]$app.MainWindowHandle
    if ($hwnd -eq [IntPtr]::Zero -and $Rect) { $hwnd = [IntPtr]$Rect.H }
    if ($hwnd -eq [IntPtr]::Zero) {
        Check 'app window foreground before synthetic input' $false 'MainWindowHandle is zero'
        throw 'app MainWindowHandle is zero - refusing synthetic input'
    }
    [void][ResumeSpot.W]::SetForegroundWindow($hwnd)
    Start-Sleep -Milliseconds 150
    $fg = [ResumeSpot.W]::GetForegroundWindow()
    $ok = $fg -eq $hwnd
    Check 'app window foreground before synthetic input' $ok "hwnd=$hwnd foreground=$fg"
    if (-not $ok) { throw 'LeanGet window is not the foreground window - refusing synthetic input' }
}

function Save-Shot([string]$Name, $Rect) {
    $path = Join-Path $script:shots $Name
    $w = $Rect.R - $Rect.L; $h = $Rect.B - $Rect.T
    $bmp = New-Object System.Drawing.Bitmap($w, $h)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen([System.Drawing.Point]::new($Rect.L, $Rect.T), [System.Drawing.Point]::new(0, 0), [System.Drawing.Size]::new($w, $h))
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
    return $path
}

function To-Abs($X, $Y) {
    $vw = [ResumeSpot.W]::GetSystemMetrics(78); $vh = [ResumeSpot.W]::GetSystemMetrics(79)
    $xo = [ResumeSpot.W]::GetSystemMetrics(76); $yo = [ResumeSpot.W]::GetSystemMetrics(77)
    return @([int](($X - $xo) * 65535 / ($vw - 1)), [int](($Y - $yo) * 65535 / ($vh - 1)))
}

function Click-Rel($Rect, [int]$X, [int]$Y) {
    $a = To-Abs ($Rect.L + $X) ($Rect.T + $Y)
    [ResumeSpot.W]::mouse_event(0x8001, $a[0], $a[1], 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 90
    [ResumeSpot.W]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80
    [ResumeSpot.W]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 120
}

function Press-Key([byte]$Vk) {
    [ResumeSpot.W]::keybd_event($Vk, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 60
    [ResumeSpot.W]::keybd_event($Vk, 0, 2, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 120
}

function Press-Chord([byte]$VkDown, [byte]$Vk) {
    [ResumeSpot.W]::keybd_event($VkDown, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 60
    Press-Key $Vk
    [ResumeSpot.W]::keybd_event($VkDown, 0, 2, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 120
}

function Wait-MainWindow([int]$ProcId, [int]$Tries = 80) {
    $found = @()
    for ($i = 0; $i -lt $Tries -and $found.Count -eq 0; $i++) {
        Start-Sleep -Milliseconds 250
        $found = @(Get-MainRect $ProcId)
    }
    if ($found.Count -eq 0) { return $null }
    return $found[0]
}

# ---- fixture ---------------------------------------------------------------
$work = Join-Path $env:TEMP "leanget-resumetest-$([guid]::NewGuid().ToString('N'))"
$serverFile = Join-Path $work 'drip-server.py'
# A crashed earlier run can leave fixture processes holding the exe/server port,
# so the kill scope covers previous runs of THIS script under %TEMP% (any GUID
# work dir), not only the current run's $work and never a same-named server
# elsewhere system-wide: python.exe must carry BOTH the %TEMP%\leanget-resumetest-
# prefix and the drip-server.py name in its command line, and leanget.exe must
# sit under that same prefix. Runs before the new server binds its fixed port.
$workPrefix = Join-Path $env:TEMP 'leanget-resumetest-'
Get-CimInstance Win32_Process | Where-Object { ($_.Name -eq 'leanget.exe' -and $_.ExecutablePath -and $_.ExecutablePath.StartsWith($workPrefix, [StringComparison]::OrdinalIgnoreCase)) -or ($_.Name -eq 'python.exe' -and $_.CommandLine -and $_.CommandLine.IndexOf($workPrefix, [StringComparison]::OrdinalIgnoreCase) -ge 0 -and $_.CommandLine.IndexOf('drip-server.py', [StringComparison]::OrdinalIgnoreCase) -ge 0) } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
Start-Sleep -Milliseconds 400
if (Test-Path $work) { Assert-SafeWorkDir $work 'leanget-resumetest-*'; Remove-Item $work -Recurse -Force }
$shots = Join-Path $work 'shots'; $dlDir = Join-Path $work 'downloads'
$serve = Join-Path $work 'serve'; $dataDir = Join-Path $work 'data'
New-Item -ItemType Directory -Force $shots, $dlDir, $serve, $dataDir | Out-Null

# 4 MiB deterministic payload, generated by python (fast, no pwsh byte loop).
$genPy = Join-Path $work 'gen.py'
Set-Content $genPy "import sys; data=bytes((i*31)%251 for i in range(4096)); open(sys.argv[1],'wb').write(data*1024)" -NoNewline
$payload = Join-Path $serve 'resume.bin'
& python $genPy $payload
if ($LASTEXITCODE -ne 0) { throw "payload generation failed ($LASTEXITCODE)" }
$total = (Get-Item $payload).Length

Copy-Item $srcExe $work -Force
Set-Content (Join-Path $work 'portable.flag') 'portable=1' -NoNewline
$cfgText = "download_dir = '$($dlDir -replace '\\', '/')'" + [char]10 + 'auto_extract_zip = false' + [char]10 + 'notify_on_complete = false' + [char]10
Set-Content (Join-Path $dataDir 'config.toml') $cfgText -NoNewline

# Slow-drip Range server: 8 KiB every 150 ms per request, unless fast.flag exists.
$serverPy = @'
import http.server, os, sys, time
ROOT=sys.argv[1]; PORT=int(sys.argv[2]); LOG=sys.argv[3]
FAST=os.path.join(ROOT,'fast.flag')
class H(http.server.BaseHTTPRequestHandler):
    protocol_version='HTTP/1.1'
    def log_message(self,*a): pass
    def _send(self, head_only):
        rel=self.path.lstrip('/').split('?')[0]
        path=os.path.join(ROOT, rel)
        if not os.path.isfile(path):
            self.send_response(404); self.send_header('Content-Length','0'); self.end_headers(); return
        data=open(path,'rb'); size=os.fstat(data.fileno()).st_size
        rng=self.headers.get('Range'); start,end,code=0,size-1,200
        if rng and rng.startswith('bytes='):
            spec=rng[6:].split(',')[0].strip(); a,b=spec.split('-',1)
            if a=='': start=max(0,size-int(b))
            else:
                start=int(a); end=int(b) if b else size-1
            end=min(end,size-1); code=206
        length=end-start+1
        self.send_response(code)
        self.send_header('Content-Type','application/octet-stream')
        self.send_header('Content-Length',str(length))
        self.send_header('Accept-Ranges','bytes')
        self.send_header('ETag','"resume1"')
        if code==206: self.send_header('Content-Range',f'bytes {start}-{end}/{size}')
        self.end_headers()
        open(LOG,'a').write(f'{self.command} {self.path} Range={rng} -> {code} {length}\n')
        if not head_only:
            data.seek(start); rem=length
            while rem>0:
                chunk=data.read(min(8192,rem))
                if not chunk: break
                self.wfile.write(chunk); rem-=len(chunk)
                if not os.path.exists(FAST): time.sleep(0.15)
        data.close()
    def do_GET(self): self._send(False)
    def do_HEAD(self): self._send(True)
http.server.ThreadingHTTPServer(('127.0.0.1',PORT),H).serve_forever()
'@
$serverFile = Join-Path $work 'drip-server.py'
Set-Content $serverFile $serverPy -NoNewline
$serverLog = Join-Path $work 'server.log'
$url = "http://127.0.0.1:$Port/resume.bin"

$oldLocalAppData = $env:LOCALAPPDATA
$env:LOCALAPPDATA = Join-Path $work 'localappdata'
New-Item -ItemType Directory -Force $env:LOCALAPPDATA | Out-Null
$oldClip = $null
try { $oldClip = Get-Clipboard -Raw -ErrorAction SilentlyContinue } catch { $oldClip = $null }
$server = $null; $app = $null; $script:appId = 0; $script:shots = $shots
try {
    $server = Start-Process python -ArgumentList $serverFile, $serve, $Port, $serverLog -PassThru -WindowStyle Hidden
    Start-Sleep -Seconds 1
    Check 'drip server starts' (-not $server.HasExited -and (Test-NetConnection 127.0.0.1 -Port $Port -InformationLevel Quiet -WarningAction SilentlyContinue))

    $exe = Join-Path $work 'leanget.exe'
    $app = Start-Process $exe -PassThru
    $script:appId = $app.Id
    $rect = Wait-MainWindow $app.Id
    Check 'main window appears (run 1)' ($null -ne $rect) "pid=$($app.Id)"
    if (-not $rect) { throw 'main window never appeared (run 1)' }
    $rect = Place-Window $rect

    $add = Start-Process $exe -ArgumentList $url -PassThru -Wait
    Check 'second instance forwards AddDownload (exit 0)' ($add.ExitCode -eq 0)

    # Poll until the periodic meta flush (5 s in ranged.rs) landed and data flows.
    $metaPath = Join-Path $dlDir 'resume.bin.leanget.meta'
    $partPath = Join-Path $dlDir 'resume.bin.leanget.part'
    # The .part is preallocated to the full length, so progress proof comes
    # from the meta segment records, not the part file size.
    $finalPath = Join-Path $dlDir 'resume.bin'
    $ready = $false; $partLen = 0; $metaDownloaded = 0
    for ($i = 0; $i -lt 240 -and -not $ready; $i++) {
        Start-Sleep -Milliseconds 250
        if ((Test-Path $metaPath) -and (Test-Path $partPath) -and -not (Test-Path $finalPath)) {
            $partLen = (Get-Item $partPath).Length
            try {
                $m = (Get-Content $metaPath -Raw) | ConvertFrom-Json
                $metaDownloaded = ($m.segments | Measure-Object -Property downloaded -Sum).Sum
            } catch { $metaDownloaded = 0 }
            if ($metaDownloaded -gt 262144) { $ready = $true }
        }
    }
    Check 'meta shows real progress mid-download' $ready "part=$partLen metaDownloaded=$metaDownloaded total=$total"
    if (-not $ready) { throw 'download never reached a killable mid-transfer state' }
    Save-Shot '01-mid-download.png' $rect | Out-Null
    Start-Sleep -Milliseconds 1500

    # Hard kill: no orderly quit, no final flush hooks run.
    Stop-Process -Id $app.Id -Force
    $app.WaitForExit(10000) | Out-Null
    $app.Refresh()
    Check 'process hard-killed mid-transfer' $app.HasExited

    $metaRaw = Get-Content $metaPath -Raw
    Check 'meta on disk is DPAPI-sealed (dpapi1:)' ($metaRaw -match 'dpapi1:')
    Check 'meta contains no plaintext URL' (($metaRaw -notmatch '127\.0\.0\.1') -and ($metaRaw -notmatch [regex]::Escape($url)))
    $partAfterKill = (Get-Item $partPath).Length
    Check 'part present, final absent after kill' (($partAfterKill -gt 0) -and -not (Test-Path $finalPath)) "part=$partAfterKill"
    $incomplete = $false
    try {
        $metaObj = $metaRaw | ConvertFrom-Json
        $incomplete = @($metaObj.segments | Where-Object { $_.downloaded -lt ($_.end - $_.start + 1) }).Count -gt 0
    } catch { $incomplete = $false }
    Check 'meta shows incomplete segment progress' $incomplete

    # Relaunch: row must resume; fast.flag stops the drip so completion is quick.
    $app = Start-Process $exe -PassThru
    $script:appId = $app.Id
    $rect = Wait-MainWindow $app.Id
    Check 'main window appears (run 2, after kill)' ($null -ne $rect) "pid=$($app.Id)"
    if (-not $rect) { throw 'main window never appeared (run 2)' }
    $rect = Place-Window $rect
    New-Item (Join-Path $serve 'fast.flag') -ItemType File -Force | Out-Null
    Save-Shot '02-after-relaunch.png' $rect | Out-Null
    # In-flight rows are restored as Paused on startup (engine.rs load path:
    # 'in-flight statuses must be restored as Paused'), so Resume is the
    # user action that continues from the sealed .part/.meta pair.
    Assert-AppForeground $rect
    Click-Rel $rect 1156 196
    Start-Sleep -Milliseconds 1200
    $rect = Place-Window $rect
    Save-Shot '02b-resume-clicked.png' $rect | Out-Null

    $finalFile = Join-Path $dlDir 'resume.bin'
    $complete = $false
    for ($i = 0; $i -lt 240 -and -not $complete; $i++) {
        Start-Sleep -Milliseconds 500
        $complete = (Test-Path $finalFile) -and ((Get-Item $finalFile).Length -eq $total) -and -not (Test-Path $partPath)
    }
    Check 'resumed download completes (part finalized)' $complete
    if ($complete) {
        $h1 = (Get-FileHash $finalFile -Algorithm SHA256).Hash
        $h2 = (Get-FileHash $payload -Algorithm SHA256).Hash
        Check 'resumed file is byte-identical to served payload' ($h1 -eq $h2)
    }
    $dupFiles = @(Get-ChildItem $dlDir -Filter '* (1)*')
    $resumeFiles = @(Get-ChildItem $dlDir -Filter 'resume.bin')
    Check 'no (1) duplicate file after resume' ($dupFiles.Count -eq 0 -and $resumeFiles.Count -eq 1) "dup=$($dupFiles.Count)"
    Check 'part/meta cleaned up after completion' ((-not (Test-Path $partPath)) -and (-not (Test-Path $metaPath)))
    Start-Sleep -Milliseconds 800
    Save-Shot '03-completed.png' $rect | Out-Null

    # Duplicate guard (GUI path): re-enter the completed URL in the main window.
    # Only type when the LeanGet window is verifiably in the foreground -
    # never send keystrokes to whatever happens to be behind it.
    $rect = Place-Window $rect
    if (-not $rect) { throw 'main window lost before duplicate stage - refusing to type' }
    Assert-AppForeground $rect
    Click-Rel $rect 400 72
    Set-Clipboard $url
    Press-Chord 0x11 0x56
    Start-Sleep -Milliseconds 400
    Click-Rel $rect 1200 72
    Start-Sleep -Seconds 3
    Save-Shot '04-duplicate-guard.png' $rect | Out-Null
    $app.Refresh()
    $dupFiles2 = @(Get-ChildItem $dlDir -Filter '* (1)*')
    $allFiles = @(Get-ChildItem $dlDir -File)
    Check 'duplicate guard: app alive, no new/(1) file' ((-not $app.HasExited) -and $dupFiles2.Count -eq 0 -and $allFiles.Count -eq 1) "files=$($allFiles.Count)"

    $shotFiles = Get-ChildItem $shots -Filter '*.png'
    Check 'screenshots captured for every stage' ($shotFiles.Count -ge 4) "count=$($shotFiles.Count)"
} catch {
    Check 'script completed without exception' $false $_.Exception.Message
} finally {
    if ($app) { Stop-Process -Id $app.Id -Force -ErrorAction SilentlyContinue }
    if ($server) { Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue }
    try { if ($null -ne $oldClip) { Set-Clipboard $oldClip } } catch { }
    $env:LOCALAPPDATA = $oldLocalAppData
}

Write-Output ''
$results | ForEach-Object { Write-Output $_ }
Write-Output "[INFO] screenshots: $shots"
Write-Output "[INFO] server log: $serverLog"
if ($failures -gt 0) { Write-Output "[FAIL] resume-after-kill: $failures check(s) failed"; exit 1 }
Write-Output '[PASS] resume-after-kill: all machine checks passed (duplicate-guard prompt needs screenshot inspection)'
exit 0
