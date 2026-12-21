#Requires -Version 7.0
<#
.SYNOPSIS
  UI spot-check driver for LeanGet (RUNBOOK 71.1 step 4 / 72): launches a portable
  copy against a local Range-capable HTTP fixture, then drives the real window with
  synthetic mouse/keyboard input and screenshots every stage: main list, ZIP picker,
  settings navigation, About/updates card, and the tray close/reopen cycle.

  Isolation: the fixture lives in %TEMP%\leanget-uitest-<guid> with its own LOCALAPPDATA, so
  the per-user IPC discovery file never collides with an installed LeanGet instance.
  Requires target\release\leanget.exe (cargo build --release) and python on PATH.
  Screenshots and the server log stay in %TEMP%\leanget-uitest-<guid>\shots for inspection.
#>
[CmdletBinding()]
param([int]$Port = 18741)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path $PSScriptRoot -Parent
$srcExe = Join-Path $repoRoot 'target\release\leanget.exe'
if (-not (Test-Path $srcExe)) { throw "release exe missing at $srcExe - run cargo build --release first" }
if (-not (Get-Command python -ErrorAction SilentlyContinue)) { throw 'python not found on PATH (needed for the Range fixture server)' }

$results = [System.Collections.Generic.List[string]]::new()
$failures = 0
function Check([string]$Name, [bool]$Ok, [string]$Detail = '') {
    $script:failures += $(if ($Ok) { 0 } else { 1 })
    $tag = if ($Ok) { 'PASS' } else { 'FAIL' }
    $results.Add("[$tag] $Name $Detail")
    Write-Output "[$tag] $Name $Detail"
}

Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
namespace UiSpot {
public static class W {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  // No GetWindowText import: the real signature needs a buffer and length.
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll", SetLastError=true)] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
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
    $cb = [UiSpot.W+EnumProc]{ param($h, $l)
        $p = 0
        [void][UiSpot.W]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -eq $ProcId) {
            $r = New-Object UiSpot.W+RECT
            [void][UiSpot.W]::GetWindowRect($h, [ref]$r)
            [void]$list.Add([pscustomobject]@{
                H = $h
                Visible = [UiSpot.W]::IsWindowVisible($h)
                L = $r.Left; T = $r.Top; R = $r.Right; B = $r.Bottom
                W = $r.Right - $r.Left; Hgt = $r.Bottom - $r.Top })
        }
        return $true
    }
    [void][UiSpot.W]::EnumWindows($cb, [IntPtr]::Zero)
    return @($list | Where-Object { $_.Visible -and $_.W -gt 300 -and $_.Hgt -gt 200 } | Select-Object -First 1)
}

function Place-Window($Rect) {
    [void][UiSpot.W]::SetWindowPos($Rect.H, [UiSpot.W]::TopMost, 80, 60, 1280, 860, 0x0040)
    [void][UiSpot.W]::SetForegroundWindow($Rect.H)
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
    [void][UiSpot.W]::SetForegroundWindow($hwnd)
    Start-Sleep -Milliseconds 150
    $fg = [UiSpot.W]::GetForegroundWindow()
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
    $vw = [UiSpot.W]::GetSystemMetrics(78); $vh = [UiSpot.W]::GetSystemMetrics(79)
    $xo = [UiSpot.W]::GetSystemMetrics(76); $yo = [UiSpot.W]::GetSystemMetrics(77)
    return @([int](($X - $xo) * 65535 / ($vw - 1)), [int](($Y - $yo) * 65535 / ($vh - 1)))
}

function Click-Rel($Rect, [int]$X, [int]$Y, [bool]$Right = $false) {
    $a = To-Abs ($Rect.L + $X) ($Rect.T + $Y)
    [UiSpot.W]::mouse_event(0x8001, $a[0], $a[1], 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 90
    if ($Right) {
        [UiSpot.W]::mouse_event(0x0008, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80
        [UiSpot.W]::mouse_event(0x0010, 0, 0, 0, [UIntPtr]::Zero)
    } else {
        [UiSpot.W]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80
        [UiSpot.W]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
    }
    Start-Sleep -Milliseconds 120
}

function Wheel-Rel($Rect, [int]$X, [int]$Y, [int]$Delta) {
    $a = To-Abs ($Rect.L + $X) ($Rect.T + $Y)
    [UiSpot.W]::mouse_event(0x8001, $a[0], $a[1], 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 90
    [UiSpot.W]::mouse_event(0x0800, 0, 0, $Delta, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 120
}

function Press-Key([byte]$Vk) {
    [UiSpot.W]::keybd_event($Vk, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 60
    [UiSpot.W]::keybd_event($Vk, 0, 2, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 120
}

# ---- fixture ---------------------------------------------------------------
$work = Join-Path $env:TEMP "leanget-uitest-$([guid]::NewGuid().ToString('N'))"
$serverFile = Join-Path $work 'range-server.py'
# A crashed earlier run can leave fixture processes holding the exe/server port,
# so the kill scope covers previous runs of THIS script under %TEMP% (any GUID
# work dir), not only the current run's $work and never a same-named server
# elsewhere system-wide: python.exe must carry BOTH the %TEMP%\leanget-uitest-
# prefix and the range-server.py name in its command line, and leanget.exe must
# sit under that same prefix. Runs before the new server binds its fixed port.
$workPrefix = Join-Path $env:TEMP 'leanget-uitest-'
Get-CimInstance Win32_Process | Where-Object { ($_.Name -eq 'leanget.exe' -and $_.ExecutablePath -and $_.ExecutablePath.StartsWith($workPrefix, [StringComparison]::OrdinalIgnoreCase)) -or ($_.Name -eq 'python.exe' -and $_.CommandLine -and $_.CommandLine.IndexOf($workPrefix, [StringComparison]::OrdinalIgnoreCase) -ge 0 -and $_.CommandLine.IndexOf('range-server.py', [StringComparison]::OrdinalIgnoreCase) -ge 0) } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
Start-Sleep -Milliseconds 400
if (Test-Path $work) { Assert-SafeWorkDir $work 'leanget-uitest-*'; Remove-Item $work -Recurse -Force }
$shots = Join-Path $work 'shots'; $dlDir = Join-Path $work 'downloads'
$serve = Join-Path $work 'serve'; $dataDir = Join-Path $work 'data'
New-Item -ItemType Directory -Force $shots, $dlDir, $serve, $dataDir | Out-Null

$stage = Join-Path $work 'zipstage\sub\deep'
New-Item -ItemType Directory -Force $stage | Out-Null
Set-Content (Join-Path $work 'zipstage\alpha.txt') 'alpha-entry-content-0123456789'
Set-Content (Join-Path $work 'zipstage\sub\beta.txt') 'beta-entry-content-0123456789'
$bytes = New-Object byte[] 65536
for ($i = 0; $i -lt $bytes.Length; $i++) { $bytes[$i] = ($i * 31) % 251 }
[IO.File]::WriteAllBytes((Join-Path $stage 'gamma.bin'), $bytes)
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zipPath = Join-Path $serve 'uitest.zip'
[IO.Compression.ZipFile]::CreateFromDirectory((Join-Path $work 'zipstage'), $zipPath)

Copy-Item $srcExe $work -Force
Set-Content (Join-Path $work 'portable.flag') 'portable=1' -NoNewline
$cfgText = "download_dir = '$($dlDir -replace '\\', '/')'" + [char]10 + 'auto_extract_zip = false' + [char]10 + 'notify_on_complete = false' + [char]10
Set-Content (Join-Path $dataDir 'config.toml') $cfgText -NoNewline

$serverPy = @'
import http.server, os, sys
ROOT=sys.argv[1]; PORT=int(sys.argv[2]); LOG=sys.argv[3]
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
        self.send_header('ETag','"uitest1"')
        if code==206: self.send_header('Content-Range',f'bytes {start}-{end}/{size}')
        self.end_headers()
        open(LOG,'a').write(f'{self.command} {self.path} Range={rng} -> {code} {length}\n')
        if not head_only:
            data.seek(start); rem=length
            while rem>0:
                chunk=data.read(min(65536,rem))
                if not chunk: break
                self.wfile.write(chunk); rem-=len(chunk)
        data.close()
    def do_GET(self): self._send(False)
    def do_HEAD(self): self._send(True)
http.server.ThreadingHTTPServer(('127.0.0.1',PORT),H).serve_forever()
'@
$serverFile = Join-Path $work 'range-server.py'
Set-Content $serverFile $serverPy -NoNewline
$serverLog = Join-Path $work 'server.log'

$oldLocalAppData = $env:LOCALAPPDATA
$env:LOCALAPPDATA = Join-Path $work 'localappdata'
New-Item -ItemType Directory -Force $env:LOCALAPPDATA | Out-Null
$server = $null; $app = $null; $script:appId = 0
try {
    $server = Start-Process python -ArgumentList $serverFile, $serve, $Port, $serverLog -PassThru -WindowStyle Hidden
    Start-Sleep -Seconds 1
    Check 'range server starts' (-not $server.HasExited -and (Test-NetConnection 127.0.0.1 -Port $Port -InformationLevel Quiet -WarningAction SilentlyContinue))

    $exe = Join-Path $work 'leanget.exe'
    $app = Start-Process $exe -PassThru
    $script:appId = $app.Id
    $rect = $null
    for ($i = 0; $i -lt 60 -and -not $rect; $i++) {
        Start-Sleep -Milliseconds 250
        $found = @(Get-MainRect $app.Id)
        $rect = $found[0]
    }
    Check 'main window appears' ($null -ne $rect) "pid=$($app.Id)"
    if (-not $rect) { throw 'main window never appeared' }
    $rect = Place-Window $rect
    Start-Sleep -Milliseconds 900
    Save-Shot '01-main-empty.png' $rect | Out-Null

    # ---- download via the real second-instance IPC seam --------------------
    $add = Start-Process $exe -ArgumentList "http://127.0.0.1:$Port/uitest.zip" -PassThru -Wait
    Check 'second instance forwards AddDownload (exit 0)' ($add.ExitCode -eq 0)
    $dlFile = Join-Path $dlDir 'uitest.zip'
    $done = $false
    for ($i = 0; $i -lt 60 -and -not $done; $i++) {
        Start-Sleep -Milliseconds 500
        $done = (Test-Path $dlFile) -and ((Get-Item $dlFile).Length -eq (Get-Item $zipPath).Length)
    }
    Check 'download completes byte-identical' $done
    if ($done) {
        $h1 = (Get-FileHash $dlFile -Algorithm SHA256).Hash
        $h2 = (Get-FileHash $zipPath -Algorithm SHA256).Hash
        Check 'downloaded file hash matches served zip' ($h1 -eq $h2)
    }
    Start-Sleep -Milliseconds 700
    Save-Shot '02-list-row.png' $rect | Out-Null

    # ---- ZIP picker ---------------------------------------------------------
    Assert-AppForeground $rect
    Click-Rel $rect 400 260 $true
    Start-Sleep -Milliseconds 900
    Save-Shot '03-context-menu.png' $rect | Out-Null
    Click-Rel $rect 500 420
    $rangeOk = $false
    for ($i = 0; $i -lt 40 -and -not $rangeOk; $i++) {
        Start-Sleep -Milliseconds 250
        $rangeOk = (Test-Path $serverLog) -and ((Get-Content $serverLog -Raw) -match 'Range=bytes=-\d+ -> 206')
    }
    Check 'Inspect ZIP issues suffix-range fetch (206)' $rangeOk
    Start-Sleep -Milliseconds 900
    Save-Shot '04-zip-picker.png' $rect | Out-Null
    Click-Rel $rect 1004 157
    Start-Sleep -Milliseconds 800
    Save-Shot '05-picker-closed.png' $rect | Out-Null
    Check 'app alive after picker close' (-not $app.HasExited)

    # ---- settings nav + About ----------------------------------------------
    Assert-AppForeground $rect
    Click-Rel $rect 1200 826
    Start-Sleep -Milliseconds 1000
    Save-Shot '06-settings-top.png' $rect | Out-Null
    Click-Rel $rect 85 190
    Start-Sleep -Milliseconds 900
    Save-Shot '07-nav-appearance.png' $rect | Out-Null
    Click-Rel $rect 80 415
    Start-Sleep -Milliseconds 1300
    Save-Shot '08-nav-about.png' $rect | Out-Null
    Click-Rel $rect 1150 790
    Start-Sleep -Seconds 8
    Save-Shot '09-update-result.png' $rect | Out-Null
    Check 'app alive after update check' (-not $app.HasExited)
    Assert-AppForeground $rect
    Press-Key 0x09; Press-Key 0x09; Press-Key 0x09
    Start-Sleep -Milliseconds 500
    Save-Shot '10-settings-tabfocus.png' $rect | Out-Null
    Click-Rel $rect 90 144
    Start-Sleep -Milliseconds 1100
    Save-Shot '11-nav-downloads-top.png' $rect | Out-Null
    Click-Rel $rect 1218 80
    Start-Sleep -Milliseconds 900
    Save-Shot '12-back-main.png' $rect | Out-Null

    # ---- tray close/reopen cycle (close_behavior=minimize_to_tray) ---------
    for ($cycle = 1; $cycle -le 2; $cycle++) {
        [void][UiSpot.W]::PostMessage($rect.H, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)  # WM_CLOSE
        Start-Sleep -Milliseconds 1800
        $app.Refresh()
        $gone = @(Get-MainRect $app.Id).Count -eq 0
        Check "cycle $cycle`: window gone after close, process alive" ($gone -and -not $app.HasExited)
        $again = Start-Process $exe -PassThru -Wait
        Check "cycle $cycle`: second instance ShowMain exits 0" ($again.ExitCode -eq 0)
        $rect2 = $null
        for ($i = 0; $i -lt 40 -and -not $rect2; $i++) {
            Start-Sleep -Milliseconds 250
            $found = @(Get-MainRect $app.Id)
            $rect2 = $found[0]
        }
        Check "cycle $cycle`: main window reopened from tray" ($null -ne $rect2)
        if ($rect2) { $rect = Place-Window $rect2; Save-Shot "1$($cycle + 2)-tray-reopen$cycle.png" $rect | Out-Null }
    }

    $shotFiles = Get-ChildItem $shots -Filter '*.png'
    Check 'screenshots captured for every stage' ($shotFiles.Count -ge 12) "count=$($shotFiles.Count)"
} catch {
    Check 'script completed without exception' $false $_.Exception.Message
} finally {
    if ($app) { Stop-Process -Id $app.Id -Force -ErrorAction SilentlyContinue }
    if ($server) { Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue }
    $env:LOCALAPPDATA = $oldLocalAppData
}

Write-Output ''
$results | ForEach-Object { Write-Output $_ }
Write-Output "[INFO] screenshots: $shots"
Write-Output "[INFO] server log: $serverLog"
if ($failures -gt 0) { Write-Output "[FAIL] ui-spotcheck: $failures check(s) failed"; exit 1 }
Write-Output '[PASS] ui-spotcheck: all machine checks passed (visual stages need screenshot inspection)'
exit 0
