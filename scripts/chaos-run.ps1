# LeanGet Stateful Invariant-Based Chaos Test Runner (Windows)
# Strictly sequential, sandboxed (portable.flag + isolated LOCALAPPDATA/APPDATA/USERPROFILE),
# loopback-only, zero clipboard overwrites, ASCII-only for PS 5.1 & PS 7 compatibility.

[CmdletBinding()]
param(
    [int]$Seed = 42,
    [int]$Steps = 40,
    [string]$TargetDir = "target-chaos",
    [int]$WarmupSteps = 12,
    [int]$GraceSeconds = 12,
    [switch]$SkipBuild,
    [switch]$KeepSandbox
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path $PSScriptRoot -Parent
$MockScript = Join-Path $PSScriptRoot "chaos-mock-server.mjs"
$ResolvedTarget = if ([System.IO.Path]::IsPathRooted($TargetDir)) {
    $TargetDir
} else {
    Join-Path $RepoRoot $TargetDir
}

$Win32Source = @'
using System;
using System.Runtime.InteropServices;

public static class ChaosWin32 {
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct POINT {
        public int X;
        public int Y;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct INPUT {
        public uint type;
        public InputUnion U;
    }

    [StructLayout(LayoutKind.Explicit)]
    public struct InputUnion {
        [FieldOffset(0)] public MOUSEINPUT mi;
        [FieldOffset(0)] public KEYBDINPUT ki;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct MOUSEINPUT {
        public int dx;
        public int dy;
        public uint mouseData;
        public uint dwFlags;
        public uint time;
        public IntPtr dwExtraInfo;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct KEYBDINPUT {
        public ushort wVk;
        public ushort wScan;
        public uint dwFlags;
        public uint time;
        public IntPtr dwExtraInfo;
    }

    public const uint INPUT_MOUSE = 0;
    public const uint INPUT_KEYBOARD = 1;
    public const uint MOUSEEVENTF_MOVE = 0x0001;
    public const uint MOUSEEVENTF_LEFTDOWN = 0x0002;
    public const uint MOUSEEVENTF_LEFTUP = 0x0004;
    public const uint MOUSEEVENTF_RIGHTDOWN = 0x0008;
    public const uint MOUSEEVENTF_RIGHTUP = 0x0010;
    public const uint MOUSEEVENTF_WHEEL = 0x0800;
    public const uint MOUSEEVENTF_ABSOLUTE = 0x8000;
    public const uint KEYEVENTF_KEYUP = 0x0002;
    public const uint KEYEVENTF_UNICODE = 0x0004;
    public const uint WM_NULL = 0x0000;
    public const uint SMTO_ABORTIFHUNG = 0x0002;
    public const int SW_RESTORE = 9;
    public const int SM_CXSCREEN = 0;
    public const int SM_CYSCREEN = 1;

    [DllImport("user32.dll", SetLastError = true)]
    public static extern IntPtr SendMessageTimeoutW(
        IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam,
        uint fuFlags, uint uTimeout, out IntPtr lpdwResult);

    [DllImport("user32.dll")]
    public static extern IntPtr GetForegroundWindow();

    [DllImport("user32.dll")]
    public static extern bool SetForegroundWindow(IntPtr hWnd);

    [DllImport("user32.dll")]
    public static extern bool BringWindowToTop(IntPtr hWnd);

    [DllImport("user32.dll")]
    public static extern bool AttachThreadInput(uint idAttach, uint idAttachTo, bool fAttach);

    [DllImport("kernel32.dll")]
    public static extern uint GetCurrentThreadId();

    [DllImport("user32.dll")]
    public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);

    [DllImport("user32.dll")]
    public static extern bool GetClientRect(IntPtr hWnd, out RECT lpRect);

    [DllImport("user32.dll")]
    public static extern bool ClientToScreen(IntPtr hWnd, ref POINT lpPoint);

    [DllImport("user32.dll")]
    public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);

    [DllImport("user32.dll")]
    public static extern bool MoveWindow(IntPtr hWnd, int X, int Y, int nWidth, int nHeight, bool bRepaint);

    [DllImport("user32.dll")]
    public static extern bool IsWindow(IntPtr hWnd);

    [DllImport("user32.dll")]
    public static extern int GetSystemMetrics(int nIndex);

    [DllImport("user32.dll")]
    public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

    [DllImport("user32.dll", SetLastError = true)]
    public static extern uint SendInput(uint nInputs, INPUT[] pInputs, int cbSize);

    [DllImport("user32.dll")]
    public static extern uint GetDpiForWindow(IntPtr hwnd);

    [DllImport("user32.dll")]
    public static extern bool SetProcessDpiAwarenessContext(IntPtr value);

    public static void EnsurePerMonitorDpiAware() {
        try {
            // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = (DPI_AWARENESS_CONTEXT)-4
            SetProcessDpiAwarenessContext(new IntPtr(-4));
        } catch {}
    }

    public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    [DllImport("user32.dll")]
    public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);

    [DllImport("user32.dll")]
    public static extern bool IsWindowVisible(IntPtr hWnd);

    public static IntPtr FindMainWindowForPid(uint targetPid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((hWnd, lParam) => {
            if (!IsWindowVisible(hWnd)) return true;
            uint pid;
            GetWindowThreadProcessId(hWnd, out pid);
            if (pid != targetPid) return true;
            RECT r;
            if (!GetWindowRect(hWnd, out r)) return true;
            int w = r.Right - r.Left;
            int h = r.Bottom - r.Top;
            if (w >= 120 && h >= 30) {
                found = hWnd;
                return false;
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    public static bool ForceForeground(IntPtr hWnd) {
        if (hWnd == IntPtr.Zero || !IsWindow(hWnd)) return false;
        IntPtr fg = GetForegroundWindow();
        if (fg == hWnd) return true;
        uint dummy;
        uint fgThread = fg != IntPtr.Zero ? GetWindowThreadProcessId(fg, out dummy) : 0;
        uint curThread = GetCurrentThreadId();
        uint targetThread = GetWindowThreadProcessId(hWnd, out dummy);
        bool attachedFg = false;
        bool attachedTarget = false;
        try {
            if (fgThread != 0 && fgThread != curThread) {
                attachedFg = AttachThreadInput(curThread, fgThread, true);
            }
            if (targetThread != 0 && targetThread != curThread && targetThread != fgThread) {
                attachedTarget = AttachThreadInput(curThread, targetThread, true);
            }
            ShowWindow(hWnd, SW_RESTORE);
            BringWindowToTop(hWnd);
            SetForegroundWindow(hWnd);
        } finally {
            if (attachedTarget) AttachThreadInput(curThread, targetThread, false);
            if (attachedFg) AttachThreadInput(curThread, fgThread, false);
        }
        return GetForegroundWindow() == hWnd;
    }

    public static bool CheckAlive(IntPtr hWnd, uint timeoutMs) {
        if (hWnd == IntPtr.Zero || !IsWindow(hWnd)) return false;
        IntPtr res;
        IntPtr ok = SendMessageTimeoutW(hWnd, WM_NULL, IntPtr.Zero, IntPtr.Zero, SMTO_ABORTIFHUNG, timeoutMs, out res);
        return ok != IntPtr.Zero;
    }

    private static INPUT MouseAbs(int screenX, int screenY, uint flags, uint mouseData) {
        int sw = Math.Max(1, GetSystemMetrics(SM_CXSCREEN));
        int sh = Math.Max(1, GetSystemMetrics(SM_CYSCREEN));
        INPUT inp = new INPUT();
        inp.type = INPUT_MOUSE;
        inp.U.mi.dx = (int)Math.Round(screenX * 65535.0 / Math.Max(1, sw - 1));
        inp.U.mi.dy = (int)Math.Round(screenY * 65535.0 / Math.Max(1, sh - 1));
        inp.U.mi.mouseData = mouseData;
        inp.U.mi.dwFlags = flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_MOVE;
        return inp;
    }

    public static void MoveMouse(int screenX, int screenY) {
        INPUT[] arr = new INPUT[] { MouseAbs(screenX, screenY, 0, 0) };
        SendInput(1, arr, Marshal.SizeOf(typeof(INPUT)));
    }

    public static void ClickMouse(int screenX, int screenY, bool rightButton) {
        uint down = rightButton ? MOUSEEVENTF_RIGHTDOWN : MOUSEEVENTF_LEFTDOWN;
        uint up = rightButton ? MOUSEEVENTF_RIGHTUP : MOUSEEVENTF_LEFTUP;
        INPUT[] arr = new INPUT[] {
            MouseAbs(screenX, screenY, 0, 0),
            MouseAbs(screenX, screenY, down, 0),
            MouseAbs(screenX, screenY, up, 0)
        };
        SendInput((uint)arr.Length, arr, Marshal.SizeOf(typeof(INPUT)));
    }

    public static void WheelMouse(int screenX, int screenY, int delta) {
        INPUT[] arr = new INPUT[] {
            MouseAbs(screenX, screenY, 0, 0),
            MouseAbs(screenX, screenY, MOUSEEVENTF_WHEEL, unchecked((uint)delta))
        };
        SendInput((uint)arr.Length, arr, Marshal.SizeOf(typeof(INPUT)));
    }

    public static void SendKey(ushort vk) {
        INPUT down = new INPUT();
        down.type = INPUT_KEYBOARD;
        down.U.ki.wVk = vk;
        INPUT up = new INPUT();
        up.type = INPUT_KEYBOARD;
        up.U.ki.wVk = vk;
        up.U.ki.dwFlags = KEYEVENTF_KEYUP;
        INPUT[] arr = new INPUT[] { down, up };
        SendInput(2, arr, Marshal.SizeOf(typeof(INPUT)));
    }

    public static void SendChord(ushort modifierVk, ushort keyVk) {
        INPUT mDown = new INPUT { type = INPUT_KEYBOARD };
        mDown.U.ki.wVk = modifierVk;
        INPUT kDown = new INPUT { type = INPUT_KEYBOARD };
        kDown.U.ki.wVk = keyVk;
        INPUT kUp = new INPUT { type = INPUT_KEYBOARD };
        kUp.U.ki.wVk = keyVk;
        kUp.U.ki.dwFlags = KEYEVENTF_KEYUP;
        INPUT mUp = new INPUT { type = INPUT_KEYBOARD };
        mUp.U.ki.wVk = modifierVk;
        mUp.U.ki.dwFlags = KEYEVENTF_KEYUP;
        INPUT[] arr = new INPUT[] { mDown, kDown, kUp, mUp };
        SendInput(4, arr, Marshal.SizeOf(typeof(INPUT)));
    }

    public static void SendUnicodeText(string text) {
        foreach (char ch in text) {
            INPUT down = new INPUT { type = INPUT_KEYBOARD };
            down.U.ki.wScan = ch;
            down.U.ki.dwFlags = KEYEVENTF_UNICODE;
            INPUT up = new INPUT { type = INPUT_KEYBOARD };
            up.U.ki.wScan = ch;
            up.U.ki.dwFlags = KEYEVENTF_UNICODE | KEYEVENTF_KEYUP;
            INPUT[] arr = new INPUT[] { down, up };
            SendInput(2, arr, Marshal.SizeOf(typeof(INPUT)));
        }
    }
}
'@

if (-not ("ChaosWin32" -as [type])) {
    Add-Type -TypeDefinition $Win32Source -Language CSharp
}
[ChaosWin32]::EnsurePerMonitorDpiAware()

function Reset-AttributesAndRemove {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) { return }
    Get-ChildItem -LiteralPath $Path -Recurse -Force -ErrorAction SilentlyContinue | ForEach-Object {
        try {
            $attrs = $_.Attributes
            if (($attrs -band [System.IO.FileAttributes]::ReadOnly) -ne 0) {
                $_.Attributes = $attrs -bxor [System.IO.FileAttributes]::ReadOnly
            }
        } catch {}
    }
    try {
        $rootItem = Get-Item -LiteralPath $Path -Force -ErrorAction Stop
        if (($rootItem.Attributes -band [System.IO.FileAttributes]::ReadOnly) -ne 0) {
            $rootItem.Attributes = $rootItem.Attributes -bxor [System.IO.FileAttributes]::ReadOnly
        }
    } catch {}
    Remove-Item -LiteralPath $Path -Recurse -Force -ErrorAction SilentlyContinue
}

function Read-ChaosState {
    param([string]$StateFile)
    if (-not (Test-Path -LiteralPath $StateFile)) { return $null }
    for ($i = 0; $i -lt 5; $i++) {
        try {
            $raw = [System.IO.File]::ReadAllText($StateFile, [System.Text.UTF8Encoding]::new($false))
            if ([string]::IsNullOrWhiteSpace($raw)) {
                Start-Sleep -Milliseconds 15
                continue
            }
            return ($raw | ConvertFrom-Json)
        } catch {
            Start-Sleep -Milliseconds 20
        }
    }
    return $null
}

function Wait-ChaosState {
    param(
        [string]$StateFile,
        [int]$TimeoutMs = 3000,
        [scriptblock]$Predicate
    )
    $deadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMs)
    while ([DateTime]::UtcNow -lt $deadline) {
        $s = Read-ChaosState -StateFile $StateFile
        if ($null -ne $s -and (& $Predicate $s)) {
            return $s
        }
        Start-Sleep -Milliseconds 40
    }
    return (Read-ChaosState -StateFile $StateFile)
}

function Send-SandboxNativeMessage {
    param(
        [string]$HostExe,
        [string]$LocalAppData,
        [string]$AppData,
        [string]$UserProfile,
        [hashtable]$Payload
    )
    $psi = [System.Diagnostics.ProcessStartInfo]::new($HostExe)
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.Environment["LOCALAPPDATA"] = $LocalAppData
    $psi.Environment["APPDATA"] = $AppData
    $psi.Environment["USERPROFILE"] = $UserProfile

    $proc = [System.Diagnostics.Process]::Start($psi)
    try {
        $json = ($Payload | ConvertTo-Json -Compress -Depth 6)
        $bytes = [System.Text.UTF8Encoding]::new($false).GetBytes($json)
        $lenBytes = [System.BitConverter]::GetBytes([uint32]$bytes.Length)
        $stdin = $proc.StandardInput.BaseStream
        $stdin.Write($lenBytes, 0, 4)
        $stdin.Write($bytes, 0, $bytes.Length)
        $stdin.Flush()
        $stdin.Close()

        $stdout = $proc.StandardOutput.BaseStream
        $hdr = New-Object byte[] 4
        $read = 0
        while ($read -lt 4) {
            $n = $stdout.Read($hdr, $read, 4 - $read)
            if ($n -le 0) { break }
            $read += $n
        }
        if ($read -eq 4) {
            $respLen = [System.BitConverter]::ToUInt32($hdr, 0)
            if ($respLen -gt 0 -and $respLen -lt 1048576) {
                $respBuf = New-Object byte[] $respLen
                $got = 0
                while ($got -lt $respLen) {
                    $n = $stdout.Read($respBuf, $got, $respLen - $got)
                    if ($n -le 0) { break }
                    $got += $n
                }
                $respText = [System.Text.UTF8Encoding]::new($false).GetString($respBuf, 0, $got)
                return ($respText | ConvertFrom-Json)
            }
        }
        return $null
    } finally {
        if (-not $proc.HasExited) {
            try { $proc.WaitForExit(3000) | Out-Null } catch {}
        }
        if (-not $proc.HasExited) {
            try { $proc.Kill() } catch {}
        }
        $proc.Dispose()
    }
}

function Get-ClientPoint {
    param(
        [IntPtr]$Hwnd,
        [int]$LogicalX,
        [int]$LogicalY
    )
    $dpi = [ChaosWin32]::GetDpiForWindow($Hwnd)
    if ($dpi -eq 0) { $dpi = 96 }
    $scale = $dpi / 96.0
    $pt = New-Object ChaosWin32+POINT
    $pt.X = [int][Math]::Round($LogicalX * $scale)
    $pt.Y = [int][Math]::Round($LogicalY * $scale)
    [ChaosWin32]::ClientToScreen($Hwnd, [ref]$pt) | Out-Null
    return $pt
}

function Get-ClientLogicalSize {
    param([IntPtr]$Hwnd)
    $rect = New-Object ChaosWin32+RECT
    [ChaosWin32]::GetClientRect($Hwnd, [ref]$rect) | Out-Null
    $dpi = [ChaosWin32]::GetDpiForWindow($Hwnd)
    if ($dpi -eq 0) { $dpi = 96 }
    $scale = $dpi / 96.0
    return @{
        W = [int][Math]::Round(($rect.Right - $rect.Left) / $scale)
        H = [int][Math]::Round(($rect.Bottom - $rect.Top) / $scale)
    }
}

function Set-WindowLogicalSize {
    param(
        [IntPtr]$Hwnd,
        [int]$LogicalW,
        [int]$LogicalH
    )
    $dpi = [ChaosWin32]::GetDpiForWindow($Hwnd)
    if ($dpi -eq 0) { $dpi = 96 }
    $scale = $dpi / 96.0
    $sw = [ChaosWin32]::GetSystemMetrics([ChaosWin32]::SM_CXSCREEN)
    $sh = [ChaosWin32]::GetSystemMetrics([ChaosWin32]::SM_CYSCREEN)
    $pw = [Math]::Min([int][Math]::Round($LogicalW * $scale), [Math]::Max(640, $sw - 40))
    $ph = [Math]::Min([int][Math]::Round($LogicalH * $scale), [Math]::Max(400, $sh - 80))
    $wr = New-Object ChaosWin32+RECT
    [ChaosWin32]::GetWindowRect($Hwnd, [ref]$wr) | Out-Null
    $nx = 40
    $ny = 40
    [ChaosWin32]::MoveWindow($Hwnd, $nx, $ny, $pw, $ph, $true) | Out-Null
}

function Ensure-Foreground {
    param(
        [uint32]$TargetPid,
        [switch]$AllowRestore
    )
    $hwnd = [ChaosWin32]::FindMainWindowForPid($TargetPid)
    if ($hwnd -eq [IntPtr]::Zero) {
        return [IntPtr]::Zero
    }
    $fg = [ChaosWin32]::GetForegroundWindow()
    if ($fg -eq $hwnd) {
        return $hwnd
    }
    if ($AllowRestore) {
        for ($r = 0; $r -lt 3; $r++) {
            if ([ChaosWin32]::ForceForeground($hwnd)) {
                return $hwnd
            }
            Start-Sleep -Milliseconds 120
        }
    }
    return [IntPtr]::Zero
}

function Get-StateDiff {
    param($Before, $After)
    if ($null -eq $Before -or $null -eq $After) { return @{} }
    $fields = @(
        "mode", "show_settings", "context_menu_id", "zip_preview_open",
        "show_speed_menu", "duplicate_prompt_open", "status_filter",
        "search_text", "url_input_len", "focus_inside_modal",
        "focused_control_id", "download_scroll_y", "settings_nav",
        "item_count", "active_count", "running_tasks", "has_error",
        "blocked_tabu_count", "diag_panic_count"
    )
    $diff = @{}
    foreach ($f in $fields) {
        $bv = $Before.$f
        $av = $After.$f
        if ("$bv" -ne "$av") {
            $diff[$f] = @{ before = $bv; after = $av }
        }
    }
    return $diff
}

function Write-Trace {
    param(
        [string]$TraceFile,
        [hashtable]$Entry
    )
    $line = ($Entry | ConvertTo-Json -Compress -Depth 8)
    [System.IO.File]::AppendAllText($TraceFile, $line + "`n", [System.Text.UTF8Encoding]::new($false))
}

function Test-WhitelistedFailure {
    param(
        $FailedRow,
        [string[]]$WhitelistUrls
    )
    foreach ($w in $WhitelistUrls) {
        if ($FailedRow.url -eq $w) {
            return $true
        }
    }
    return $false
}

function Format-TomlPath {
    param([string]$Path)
    return ($Path -replace '\\', '\\')
}

# Build step (into isolated target-dir)
if (-not $SkipBuild) {
    Write-Output "[chaos] building leanget & leanget-host into $ResolvedTarget (--features chaos-hook)"
    Push-Location $RepoRoot
    try {
        cargo build --release --target-dir $ResolvedTarget --features chaos-hook --bins
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }
}

$ExeSrc = Join-Path $ResolvedTarget "release\leanget.exe"
$HostSrc = Join-Path $ResolvedTarget "release\leanget-host.exe"
if (-not (Test-Path -LiteralPath $ExeSrc)) {
    throw "Missing chaos binary: $ExeSrc"
}
if (-not (Test-Path -LiteralPath $HostSrc)) {
    throw "Missing chaos host binary: $HostSrc"
}

$SandboxRoot = Join-Path $env:TEMP ("leanget-chaos\seed-" + $Seed)
Reset-AttributesAndRemove -Path $SandboxRoot

$DataDir = Join-Path $SandboxRoot "data"
$LocalAppData = Join-Path $SandboxRoot "localappdata"
$AppData = Join-Path $SandboxRoot "appdata"
$UserProfile = Join-Path $SandboxRoot "userprofile"
$DownloadDir = Join-Path $SandboxRoot "downloads"
$ReadOnlyDir = Join-Path $SandboxRoot "downloads-ro"
$StateFile = Join-Path $SandboxRoot "chaos-state.json"
$TraceFile = Join-Path $SandboxRoot "chaos-trace.jsonl"
$LogFile = Join-Path $DataDir "leanget.log"
$ExeDst = Join-Path $SandboxRoot "leanget.exe"
$HostDst = Join-Path $SandboxRoot "leanget-host.exe"

foreach ($d in @($SandboxRoot, $DataDir, $LocalAppData, $AppData, $UserProfile, $DownloadDir, $ReadOnlyDir)) {
    New-Item -ItemType Directory -Force -Path $d | Out-Null
}

Copy-Item -LiteralPath $ExeSrc -Destination $ExeDst -Force
Copy-Item -LiteralPath $HostSrc -Destination $HostDst -Force
[System.IO.File]::WriteAllText((Join-Path $SandboxRoot "portable.flag"), "portable=1`n", [System.Text.UTF8Encoding]::new($false))

# Mark ReadOnly probe directory (always reset before cleanup).
$roItem = Get-Item -LiteralPath $ReadOnlyDir -Force
$roItem.Attributes = $roItem.Attributes -bor [System.IO.FileAttributes]::ReadOnly

$ConfigToml = @"
download_dir = "$(Format-TomlPath $DownloadDir)"
global_speed_limit_bps = 0
max_concurrent_downloads = 4
segments_per_download = 4
theme = "Dark"
close_behavior = "Quit"
last_visible_mode = "Full"
start_with_windows = false
start_minimized_to_tray = false
notify_on_complete = false
clipboard_monitor = false
auto_extract_zip = true
recycle_archive_after_extract = false
write_zone_identifier = true

[main_window_size]
width = 920
height = 640
"@
[System.IO.File]::WriteAllText((Join-Path $DataDir "config.toml"), $ConfigToml, [System.Text.UTF8Encoding]::new($false))

# Start mock loopback HTTP server
$MockPsi = [System.Diagnostics.ProcessStartInfo]::new("node")
$MockPsi.Arguments = "`"$MockScript`""
$MockPsi.UseShellExecute = $false
$MockPsi.CreateNoWindow = $true
$MockPsi.RedirectStandardOutput = $true
$MockPsi.RedirectStandardError = $true
$MockProc = [System.Diagnostics.Process]::Start($MockPsi)

$MockInfo = $null
$AppProc = $null
$Failed = $false
$FailureReason = ""
$WarmupSample = $null
$StartSample = $null
$EndSample = $null
$Rng = [System.Random]::new($Seed)
$WhitelistUrls = @()

try {
    $readyLine = $MockProc.StandardOutput.ReadLine()
    if ([string]::IsNullOrWhiteSpace($readyLine)) {
        throw "Mock server did not emit readiness JSON"
    }
    $MockInfo = $readyLine | ConvertFrom-Json
    $Corpus = $MockInfo.corpus
    $BaseUrl = $MockInfo.baseUrl
    $WhitelistUrls = @(
        $Corpus.corruptZip,
        $Corpus.corruptTarGz,
        $Corpus.auth403,
        $Corpus.readonly,
        # Documented intended behavior (src/core/task/tests.rs:578-584):
        # initial HEAD/GET probe surfaces 429/503 as Failed; ranged segment
        # 429/503 retry/backoff is exercised separately via $Corpus.ranged429.
        $Corpus.backoff429,
        $Corpus.backoff503
    )
    Write-Output "[chaos] seed=$Seed steps=$Steps mock=$BaseUrl sandbox=$SandboxRoot"

    # Start sandboxed LeanGet process with isolated environment variables
    $AppPsi = [System.Diagnostics.ProcessStartInfo]::new($ExeDst)
    $AppPsi.WorkingDirectory = $SandboxRoot
    $AppPsi.UseShellExecute = $false
    $AppPsi.Environment["LOCALAPPDATA"] = $LocalAppData
    $AppPsi.Environment["APPDATA"] = $AppData
    $AppPsi.Environment["USERPROFILE"] = $UserProfile
    $AppPsi.Environment["LEANGET_CHAOS_STATE_FILE"] = $StateFile

    $AppProc = [System.Diagnostics.Process]::Start($AppPsi)
    $TargetPid = [uint32]$AppProc.Id

    $InitState = Wait-ChaosState -StateFile $StateFile -TimeoutMs 10000 -Predicate { param($s) $s.mode -eq "Full" }
    if ($null -eq $InitState) {
        throw "LeanGet did not publish initial chaos state within 10s"
    }
    $hwnd = Ensure-Foreground -TargetPid $TargetPid -AllowRestore
    if ($hwnd -eq [IntPtr]::Zero) {
        throw "Could not acquire LeanGet foreground window"
    }
    # Anchor top-left so bottom-right Windows Toast balloons ("Neue Benachrichtigung")
    # never overlap LeanGet's Settings / Speed menu footer buttons.
    Set-WindowLogicalSize -Hwnd $hwnd -LogicalW 920 -LogicalH 600
    Start-Sleep -Milliseconds 120

    $AppProc.Refresh()
    $StartSample = @{
        Handles = $AppProc.HandleCount
        WorkingSet64 = $AppProc.WorkingSet64
        PrivateMemorySize64 = $AppProc.PrivateMemorySize64
    }

    # Key codes
    $VK_TAB = 0x09
    $VK_RETURN = 0x0D
    $VK_SHIFT = 0x10
    $VK_CONTROL = 0x11
    $VK_ESCAPE = 0x1B
    $VK_BACK = 0x08
    $VK_A = 0x41
    $VK_F = 0x46
    $VK_Z = 0x5A

    $ResizePresets = @(
        @{ W = 920; H = 600 },
        @{ W = 760; H = 500 },
        @{ W = 1000; H = 620 },
        @{ W = 680; H = 440 }
    )

    $HostileHits = 0
    $NormalHits = 0
    $OpenedZipPreview = $false
    $ZipAttempts = 0
    $ZipSeen = 0
    $CtxSeen = 0
    $MiniSeen = 0
    $SettingsSeen = 0

    for ($step = 1; $step -le $Steps; $step++) {
        if ($AppProc.HasExited) {
            throw "I4 FAIL: LeanGet exited prematurely at step $step (exit=$($AppProc.ExitCode))"
        }

        $pre = Read-ChaosState -StateFile $StateFile
        $hwnd = Ensure-Foreground -TargetPid $TargetPid -AllowRestore
        if ($hwnd -eq [IntPtr]::Zero) {
            $fgNow = [ChaosWin32]::GetForegroundWindow()
            $fgPid = [uint32]0
            [void][ChaosWin32]::GetWindowThreadProcessId($fgNow, [ref]$fgPid)
            $fgProc = try { (Get-Process -Id $fgPid -ErrorAction Stop).ProcessName } catch { "unknown" }
            throw "Foreground guard aborted at step ${step}: LeanGet lost foreground focus (fgPid=$fgPid fgProc=$fgProc hwnd=$fgNow)"
        }

        # I1: Pre-step liveness check
        if (-not [ChaosWin32]::CheckAlive($hwnd, 5000)) {
            throw "I1 FAIL: SendMessageTimeoutW(WM_NULL) timed out before step $step"
        }

        $size = Get-ClientLogicalSize -Hwnd $hwnd
        $w = [Math]::Max(640, $size.W)
        $h = [Math]::Max(400, $size.H)

        # If currently in MiniView, return cleanly to FullView via mini-expand button (top-right area)
        $actionName = ""
        $isHostile = $false
        $expectModalCheck = $false
        $sentTabInModal = $false
        $intentionalModalClose = $false
        $intentionalCtrlF = $false

        if ($pre.mode -eq "Mini") {
            $actionName = "mini_return_full"
            $NormalHits++
            # Mini-View right-side button row: expand is 2nd icon from the right (~w-44, y=22).
            $pt = Get-ClientPoint -Hwnd $hwnd -LogicalX ($w - 44) -LogicalY 22
            [ChaosWin32]::ClickMouse($pt.X, $pt.Y, $false)
            $returned = Wait-ChaosState -StateFile $StateFile -TimeoutMs 2500 -Predicate { param($s) $s.mode -eq "Full" }
            if ($null -eq $returned -or $returned.mode -ne "Full") {
                # Fallback through isolated sandbox native host (never touches real pipe)
                Send-SandboxNativeMessage -HostExe $HostDst -LocalAppData $LocalAppData -AppData $AppData -UserProfile $UserProfile -Payload @{ cmd = "show_main" } | Out-Null
                Wait-ChaosState -StateFile $StateFile -TimeoutMs 2500 -Predicate { param($s) $s.mode -eq "Full" } | Out-Null
            }
            Start-Sleep -Milliseconds 150
            $restoredHwnd = [ChaosWin32]::FindMainWindowForPid($TargetPid)
            if ($restoredHwnd -ne [IntPtr]::Zero) {
                Set-WindowLogicalSize -Hwnd $restoredHwnd -LogicalW 920 -LogicalH 600
            }
        } else {
            # Weighted ~65% Normal / ~35% Hostile
            $roll = $Rng.Next(100)

            # Warm up with a couple of downloads first so rows exist for context menu & ZIP modal.
            if ($step -eq 1) {
                $actionName = "seed_add_sample_zip"
                $NormalHits++
                Send-SandboxNativeMessage -HostExe $HostDst -LocalAppData $LocalAppData -AppData $AppData -UserProfile $UserProfile -Payload @{ cmd = "add_download"; url = $Corpus.sampleZip } | Out-Null
            } elseif ($step -eq 2) {
                $actionName = "seed_add_medium"
                $NormalHits++
                Send-SandboxNativeMessage -HostExe $HostDst -LocalAppData $LocalAppData -AppData $AppData -UserProfile $UserProfile -Payload @{ cmd = "add_download"; url = $Corpus.medium } | Out-Null
            } elseif ($step -ge 5 -and (-not $OpenedZipPreview) -and $ZipAttempts -lt 6 -and (-not $pre.overlay_strict_modal_open)) {
                # Deliberately exercise the strict Remote-ZIP picker modal using explicit
                # flt-All + search + Tab + ctx-inspect-zip confirmation (retries if earlier
                # steps changed filter/mode/menu or cleared sample.zip).
                $actionName = "open_zip_preview"
                $NormalHits++
                $ZipAttempts++
                $intentionalCtrlF = $true

                if ($pre.show_settings -or $pre.show_speed_menu) {
                    [ChaosWin32]::SendKey($VK_ESCAPE)
                    Wait-ChaosState -StateFile $StateFile -TimeoutMs 1000 -Predicate {
                        param($s) (-not $s.show_settings) -and (-not $s.show_speed_menu)
                    } | Out-Null
                    $pre = Read-ChaosState -StateFile $StateFile
                }

                # Ensure sample.zip exists (a random click might have triggered Clear completed)
                $hasSampleZip = $false
                if ($null -ne $pre -and $null -ne $pre.rows) {
                    foreach ($row in $pre.rows) {
                        if ($row.url -like "*sample.zip*") {
                            $hasSampleZip = $true
                            break
                        }
                    }
                }
                if (-not $hasSampleZip) {
                    Send-SandboxNativeMessage -HostExe $HostDst -LocalAppData $LocalAppData -AppData $AppData -UserProfile $UserProfile -Payload @{ cmd = "add_download"; url = $Corpus.sampleZip } | Out-Null
                    Wait-ChaosState -StateFile $StateFile -TimeoutMs 2500 -Predicate {
                        param($s)
                        if ($null -eq $s.rows) { return $false }
                        foreach ($r in $s.rows) {
                            if ($r.url -like "*sample.zip*") { return $true }
                        }
                        return $false
                    } | Out-Null
                }

                # Explicitly select flt-All before searching
                $fltPt = Get-ClientPoint -Hwnd $hwnd -LogicalX 42 -LogicalY 68
                [ChaosWin32]::ClickMouse($fltPt.X, $fltPt.Y, $false)
                Wait-ChaosState -StateFile $StateFile -TimeoutMs 1000 -Predicate { param($s) $s.status_filter -eq "All" } | Out-Null

                # Focus search and narrow to sample.zip
                [ChaosWin32]::SendChord($VK_CONTROL, $VK_F)
                Start-Sleep -Milliseconds 50
                [ChaosWin32]::SendChord($VK_CONTROL, $VK_A)
                [ChaosWin32]::SendKey($VK_BACK)
                [ChaosWin32]::SendUnicodeText("sample.zip")
                Wait-ChaosState -StateFile $StateFile -TimeoutMs 1200 -Predicate { param($s) $s.search_text -eq "sample.zip" } | Out-Null
                Start-Sleep -Milliseconds 80

                # Right-click row 0 (probe heights to handle 0, 1, or 2 inline banners)
                $ctxState = $null
                $hitRy = -1
                foreach ($ry in @(135, 165, 195)) {
                    $pt = Get-ClientPoint -Hwnd $hwnd -LogicalX 180 -LogicalY $ry
                    [ChaosWin32]::ClickMouse($pt.X, $pt.Y, $true)
                    $ctxState = Wait-ChaosState -StateFile $StateFile -TimeoutMs 650 -Predicate { param($s) $null -ne $s.context_menu_id }
                    if ($null -ne $ctxState -and $null -ne $ctxState.context_menu_id) { $hitRy = $ry; break }
                }
                if ($null -ne $ctxState -and $null -ne $ctxState.context_menu_id) {
                    $prevFocus = $ctxState.focused_control_id
                    $zipIdx = -1
                    if ($prevFocus -eq "ctx-inspect-zip") {
                        $zipIdx = 0
                    } else {
                        for ($t = 0; $t -lt 8; $t++) {
                            [ChaosWin32]::SendKey($VK_TAB)
                            $st = Wait-ChaosState -StateFile $StateFile -TimeoutMs 350 -Predicate {
                                param($s) $s.focused_control_id -ne $prevFocus
                            }
                            if ($null -eq $st) { $st = Read-ChaosState -StateFile $StateFile }
                            if ($null -ne $st) { $prevFocus = $st.focused_control_id }
                            if ($null -ne $st -and $st.focused_control_id -eq "ctx-inspect-zip") {
                                $zipIdx = $t + 1
                                break
                            }
                        }
                    }
                    if ($zipIdx -ge 0) {
                        # Activate ctx-inspect-zip via keyboard Enter (regression guard for
                        # GPUI KeyDown->focus-change->KeyUp leak on zip-close-btn).
                        [ChaosWin32]::SendKey($VK_RETURN)
                        $zipSt = Wait-ChaosState -StateFile $StateFile -TimeoutMs 2500 -Predicate { param($s) $s.zip_preview_open -eq $true }
                        if ($null -ne $zipSt -and $zipSt.zip_preview_open) {
                            $OpenedZipPreview = $true
                        }
                    }
                    if (-not $OpenedZipPreview) {
                        [ChaosWin32]::SendKey($VK_ESCAPE)
                    }
                }
            } elseif ($pre.overlay_strict_modal_open -and $roll -lt 35) {
                # Hostile modal harassment while strict modal (zip_preview or context_menu) is open
                $isHostile = $true
                $HostileHits++
                $expectModalCheck = $true
                if ($roll -lt 18) {
                    $actionName = "modal_harass_mouse"
                    $bg1 = Get-ClientPoint -Hwnd $hwnd -LogicalX 120 -LogicalY 72
                    $bg2 = Get-ClientPoint -Hwnd $hwnd -LogicalX 260 -LogicalY 72
                    $bg3 = Get-ClientPoint -Hwnd $hwnd -LogicalX ($w - 140) -LogicalY ($h - 22)
                    [ChaosWin32]::MoveMouse($bg1.X, $bg1.Y)
                    Start-Sleep -Milliseconds 25
                    [ChaosWin32]::MoveMouse($bg2.X, $bg2.Y)
                    Start-Sleep -Milliseconds 25
                    [ChaosWin32]::WheelMouse($bg2.X, $bg2.Y, -240)
                    Start-Sleep -Milliseconds 25
                    [ChaosWin32]::MoveMouse($bg3.X, $bg3.Y)
                } else {
                    $actionName = "modal_harass_keys"
                    $sentTabInModal = $true
                    [ChaosWin32]::SendKey($VK_TAB)
                    Start-Sleep -Milliseconds 30
                    [ChaosWin32]::SendChord($VK_SHIFT, $VK_TAB)
                    Start-Sleep -Milliseconds 30
                    [ChaosWin32]::SendUnicodeText("x")
                }
            } elseif ($pre.overlay_strict_modal_open) {
                $actionName = "modal_esc_close"
                $NormalHits++
                $intentionalModalClose = $true
                [ChaosWin32]::SendKey($VK_ESCAPE)
            } elseif ($roll -lt 65) {
                # NORMAL (~65%)
                $NormalHits++
                $pick = $Rng.Next(10)
                switch ($pick) {
                    0 {
                        $actionName = "ipc_add_ok"
                        $urls = @($Corpus.small, $Corpus.medium, $Corpus.dup, $Corpus.empty, $Corpus.ranged429, $Corpus.flakyRange, $Corpus.unicodeLong)
                        $u = $urls[$Rng.Next($urls.Count)]
                        Send-SandboxNativeMessage -HostExe $HostDst -LocalAppData $LocalAppData -AppData $AppData -UserProfile $UserProfile -Payload @{ cmd = "add_download"; url = $u } | Out-Null
                    }
                    1 {
                        $actionName = "ipc_add_whitelisted_hostile"
                        $hurls = @($Corpus.corruptZip, $Corpus.corruptTarGz, $Corpus.auth403, $Corpus.backoff429, $Corpus.backoff503)
                        $hu = $hurls[$Rng.Next($hurls.Count)]
                        if ($Rng.Next(4) -eq 0) {
                            Send-SandboxNativeMessage -HostExe $HostDst -LocalAppData $LocalAppData -AppData $AppData -UserProfile $UserProfile -Payload @{ cmd = "add_download"; url = $Corpus.readonly; target_dir = $ReadOnlyDir } | Out-Null
                        } else {
                            Send-SandboxNativeMessage -HostExe $HostDst -LocalAppData $LocalAppData -AppData $AppData -UserProfile $UserProfile -Payload @{ cmd = "add_download"; url = $hu } | Out-Null
                        }
                    }
                    2 {
                        $actionName = "type_url_submit"
                        if ($pre.show_settings) {
                            [ChaosWin32]::SendKey($VK_ESCAPE)
                            Start-Sleep -Milliseconds 60
                        }
                        $pt = Get-ClientPoint -Hwnd $hwnd -LogicalX 180 -LogicalY 28
                        [ChaosWin32]::ClickMouse($pt.X, $pt.Y, $false)
                        Start-Sleep -Milliseconds 40
                        [ChaosWin32]::SendChord($VK_CONTROL, $VK_A)
                        [ChaosWin32]::SendKey($VK_BACK)
                        [ChaosWin32]::SendUnicodeText($Corpus.small)
                        Start-Sleep -Milliseconds 30
                        [ChaosWin32]::SendKey($VK_RETURN)
                    }
                    3 {
                        $actionName = "filter_cycle"
                        if (-not $pre.show_settings) {
                            $fx = @(42, 92, 148, 200, 250)[$Rng.Next(5)]
                            $pt = Get-ClientPoint -Hwnd $hwnd -LogicalX $fx -LogicalY 68
                            [ChaosWin32]::ClickMouse($pt.X, $pt.Y, $false)
                        } else {
                            [ChaosWin32]::SendKey($VK_ESCAPE)
                        }
                    }
                    4 {
                        $actionName = "search_type_clear"
                        $intentionalCtrlF = $true
                        [ChaosWin32]::SendChord($VK_CONTROL, $VK_F)
                        Start-Sleep -Milliseconds 40
                        [ChaosWin32]::SendChord($VK_CONTROL, $VK_A)
                        [ChaosWin32]::SendKey($VK_BACK)
                        if ($Rng.Next(2) -eq 0) {
                            $terms = @("bin", "zip", "small", "zzz-none")
                            [ChaosWin32]::SendUnicodeText($terms[$Rng.Next($terms.Count)])
                        }
                    }
                    5 {
                        $actionName = "row_context_menu_open"
                        if (-not $pre.show_settings -and $pre.item_count -gt 0) {
                            # Right-click first row center-left (y=165 hits row 0 both with and without inline banners).
                            $pt = Get-ClientPoint -Hwnd $hwnd -LogicalX 180 -LogicalY 165
                            [ChaosWin32]::ClickMouse($pt.X, $pt.Y, $true)
                        }
                    }
                    6 {
                        $actionName = "speed_menu_toggle"
                        if (-not $pre.show_settings) {
                            $pt = Get-ClientPoint -Hwnd $hwnd -LogicalX ($w - 220) -LogicalY ($h - 20)
                            [ChaosWin32]::ClickMouse($pt.X, $pt.Y, $false)
                        }
                    }
                    7 {
                        $actionName = "settings_toggle"
                        if ($pre.show_settings) {
                            $ny = @(100, 134, 168, 202, 236, 270)[$Rng.Next(6)]
                            $pt = Get-ClientPoint -Hwnd $hwnd -LogicalX 88 -LogicalY $ny
                            [ChaosWin32]::ClickMouse($pt.X, $pt.Y, $false)
                            Start-Sleep -Milliseconds 60
                            if ($Rng.Next(2) -eq 0) {
                                [ChaosWin32]::SendKey($VK_ESCAPE)
                            }
                        } else {
                            $pt = Get-ClientPoint -Hwnd $hwnd -LogicalX ($w - 46) -LogicalY ($h - 20)
                            [ChaosWin32]::ClickMouse($pt.X, $pt.Y, $false)
                        }
                    }
                    8 {
                        $actionName = "mode_toggle_mini"
                        Send-SandboxNativeMessage -HostExe $HostDst -LocalAppData $LocalAppData -AppData $AppData -UserProfile $UserProfile -Payload @{ cmd = "show_mini" } | Out-Null
                        Wait-ChaosState -StateFile $StateFile -TimeoutMs 2500 -Predicate { param($s) $s.mode -eq "Mini" } | Out-Null
                    }
                    default {
                        $actionName = "window_resize"
                        $rp = $ResizePresets[$Rng.Next($ResizePresets.Count)]
                        Set-WindowLogicalSize -Hwnd $hwnd -LogicalW $rp.W -LogicalH $rp.H
                    }
                }
            } else {
                # HOSTILE (~35%)
                $isHostile = $true
                $HostileHits++
                $hpick = $Rng.Next(6)
                switch ($hpick) {
                    0 {
                        $actionName = "midflight_esc"
                        [ChaosWin32]::SendKey($VK_ESCAPE)
                    }
                    1 {
                        $actionName = "midflight_resize"
                        $rp1 = $ResizePresets[$Rng.Next($ResizePresets.Count)]
                        $rp2 = $ResizePresets[$Rng.Next($ResizePresets.Count)]
                        Set-WindowLogicalSize -Hwnd $hwnd -LogicalW $rp1.W -LogicalH $rp1.H
                        Start-Sleep -Milliseconds 40
                        Set-WindowLogicalSize -Hwnd $hwnd -LogicalW $rp2.W -LogicalH $rp2.H
                    }
                    2 {
                        $actionName = "midflight_settings_ctrl_f"
                        $intentionalCtrlF = $true
                        if (-not $pre.show_settings) {
                            $pt = Get-ClientPoint -Hwnd $hwnd -LogicalX ($w - 46) -LogicalY ($h - 20)
                            [ChaosWin32]::ClickMouse($pt.X, $pt.Y, $false)
                            Start-Sleep -Milliseconds 60
                        }
                        [ChaosWin32]::SendChord($VK_CONTROL, $VK_F)
                    }
                    3 {
                        $actionName = "midflight_mode_toggle"
                        Send-SandboxNativeMessage -HostExe $HostDst -LocalAppData $LocalAppData -AppData $AppData -UserProfile $UserProfile -Payload @{ cmd = "show_mini" } | Out-Null
                        Start-Sleep -Milliseconds 180
                        Send-SandboxNativeMessage -HostExe $HostDst -LocalAppData $LocalAppData -AppData $AppData -UserProfile $UserProfile -Payload @{ cmd = "show_main" } | Out-Null
                        Wait-ChaosState -StateFile $StateFile -TimeoutMs 2500 -Predicate { param($s) $s.mode -eq "Full" } | Out-Null
                        $restoredHwnd = [ChaosWin32]::FindMainWindowForPid($TargetPid)
                        if ($restoredHwnd -ne [IntPtr]::Zero) {
                            Set-WindowLogicalSize -Hwnd $restoredHwnd -LogicalW 920 -LogicalH 600
                        }
                    }
                    4 {
                        $actionName = "spam_clicks"
                        $sx = @(42, 92, 148, ($w - 220))[$Rng.Next(4)]
                        $sy = if ($sx -gt ($w - 300)) { $h - 20 } else { 68 }
                        $pt = Get-ClientPoint -Hwnd $hwnd -LogicalX $sx -LogicalY $sy
                        for ($c = 0; $c -lt 3; $c++) {
                            [ChaosWin32]::ClickMouse($pt.X, $pt.Y, $false)
                            Start-Sleep -Milliseconds 20
                        }
                    }
                    default {
                        $actionName = "harass_wheel_and_tabs"
                        $pt = Get-ClientPoint -Hwnd $hwnd -LogicalX 260 -LogicalY 200
                        [ChaosWin32]::WheelMouse($pt.X, $pt.Y, -360)
                        Start-Sleep -Milliseconds 25
                        [ChaosWin32]::SendKey($VK_TAB)
                        Start-Sleep -Milliseconds 25
                        [ChaosWin32]::SendChord($VK_SHIFT, $VK_TAB)
                        Start-Sleep -Milliseconds 25
                        [ChaosWin32]::WheelMouse($pt.X, $pt.Y, 360)
                    }
                }
            }
        }

        Start-Sleep -Milliseconds 120

        # Refresh post-state and hwnd (mode toggles replace the HWND!)
        $post = Read-ChaosState -StateFile $StateFile
        $hwndPost = [ChaosWin32]::FindMainWindowForPid($TargetPid)

        # I1: Post-step liveness check
        if ($AppProc.HasExited) {
            throw "I4 FAIL: LeanGet crashed at step $step ($actionName), exit=$($AppProc.ExitCode)"
        }
        if (-not [ChaosWin32]::CheckAlive($hwndPost, 5000)) {
            throw "I1 FAIL: SendMessageTimeoutW(WM_NULL) hung after step $step ($actionName)"
        }

        # I2: Modal Isolation (Capability Matrix)
        $i2Ok = $true
        $i2Msg = ""
        if ($null -ne $pre -and $null -ne $post) {
            if ($expectModalCheck -and $pre.overlay_strict_modal_open -and $post.overlay_strict_modal_open) {
                if ($pre.status_filter -ne $post.status_filter) {
                    $i2Ok = $false; $i2Msg = "status_filter mutated under strict modal"
                } elseif ($pre.search_text -ne $post.search_text) {
                    $i2Ok = $false; $i2Msg = "search_text mutated under strict modal"
                } elseif ("$($pre.download_scroll_y)" -ne "$($post.download_scroll_y)") {
                    $i2Ok = $false; $i2Msg = "download_scroll_y mutated under strict modal"
                } elseif ($sentTabInModal -and $post.focus_inside_modal -eq $false) {
                    $i2Ok = $false; $i2Msg = "Tab/Shift+Tab escaped strict modal focus trap"
                }
            } elseif ($pre.show_settings -and $post.show_settings -and (-not $intentionalCtrlF)) {
                if ($pre.status_filter -ne $post.status_filter) {
                    $i2Ok = $false; $i2Msg = "status_filter mutated while Settings open"
                } elseif ($pre.search_text -ne $post.search_text) {
                    $i2Ok = $false; $i2Msg = "search_text mutated while Settings open"
                } elseif ($pre.context_menu_id -ne $post.context_menu_id -or $pre.zip_preview_open -ne $post.zip_preview_open) {
                    $i2Ok = $false; $i2Msg = "main overlay opened while Settings open"
                }
            }
        }

        # I3: Check unexpected failures immediately
        $i3Ok = $true
        $i3Msg = ""
        if ($null -ne $post -and $null -ne $post.failed_items) {
            foreach ($fi in $post.failed_items) {
                if (-not (Test-WhitelistedFailure -FailedRow $fi -WhitelistUrls $WhitelistUrls)) {
                    $i3Ok = $false
                    $i3Msg = "unexpected failed row id=$($fi.id) url=$($fi.url) err=$($fi.error)"
                    break
                }
            }
        }

        # I4: Panics check
        $i4Ok = $true
        $i4Msg = ""
        if ($null -ne $post -and $post.diag_panic_count -gt 0) {
            $i4Ok = $false
            $i4Msg = "diag_panic_count=$($post.diag_panic_count)"
        }

        $AppProc.Refresh()
        $memSample = @{
            handles = $AppProc.HandleCount
            ws = $AppProc.WorkingSet64
            priv = $AppProc.PrivateMemorySize64
        }
        if ($step -eq $WarmupSteps) {
            $WarmupSample = @{
                Handles = $AppProc.HandleCount
                WorkingSet64 = $AppProc.WorkingSet64
                PrivateMemorySize64 = $AppProc.PrivateMemorySize64
            }
        }
        if ($step -eq $WarmupSteps -or ($step % 50 -eq 0)) {
            $postItems = if ($post) { $post.item_count } else { -1 }
            $postRunning = if ($post) { $post.running_tasks } else { -1 }
            Write-Output ("[SOAK-STEP] step={0} hdl={1} ws={2}MB priv={3}MB items={4} running={5}" -f `
                $step, $AppProc.HandleCount,
                [Math]::Round($AppProc.WorkingSet64 / 1MB, 1),
                [Math]::Round($AppProc.PrivateMemorySize64 / 1MB, 1),
                $postItems, $postRunning)
        }

        # Track overlay coverage seen across steps
        if ($null -ne $post) {
            if ($post.zip_preview_open -and (-not ($pre -and $pre.zip_preview_open))) { $ZipSeen++ }
            if ($null -ne $post.context_menu_id -and (-not ($pre -and $null -ne $pre.context_menu_id))) { $CtxSeen++ }
            if ($post.mode -eq "Mini" -and (-not ($pre -and $pre.mode -eq "Mini"))) { $MiniSeen++ }
            if ($post.show_settings -and (-not ($pre -and $pre.show_settings))) { $SettingsSeen++ }
        }

        Write-Trace -TraceFile $TraceFile -Entry @{
            step = $step
            seed = $Seed
            action = $actionName
            hostile = $isHostile
            pre_seq = if ($pre) { $pre.seq } else { $null }
            post_seq = if ($post) { $post.seq } else { $null }
            diff = (Get-StateDiff -Before $pre -After $post)
            i1 = $true
            i2 = $i2Ok
            i3 = $i3Ok
            i4 = $i4Ok
            mem = $memSample
        }

        if (-not $i2Ok) { throw "I2 FAIL at step $step ($actionName): $i2Msg" }
        if (-not $i3Ok) { throw "I3 FAIL at step $step ($actionName): $i3Msg" }
        if (-not $i4Ok) { throw "I4 FAIL at step $step ($actionName): $i4Msg" }
    }

    # Ensure we end in Full view for graceful shutdown inspection
    $preEnd = Read-ChaosState -StateFile $StateFile
    if ($null -ne $preEnd -and $preEnd.mode -eq "Mini") {
        Send-SandboxNativeMessage -HostExe $HostDst -LocalAppData $LocalAppData -AppData $AppData -UserProfile $UserProfile -Payload @{ cmd = "show_main" } | Out-Null
        Wait-ChaosState -StateFile $StateFile -TimeoutMs 2500 -Predicate { param($s) $s.mode -eq "Full" } | Out-Null
    }

    # I3: Grace-window drain for active / finalizing tasks
    $graceDeadline = [DateTime]::UtcNow.AddSeconds($GraceSeconds)
    $finalState = Read-ChaosState -StateFile $StateFile
    while ([DateTime]::UtcNow -lt $graceDeadline) {
        $finalState = Read-ChaosState -StateFile $StateFile
        if ($null -ne $finalState -and $finalState.running_tasks -eq 0 -and $finalState.status_counts.finalizing -eq 0) {
            break
        }
        Start-Sleep -Milliseconds 250
    }

    # Final I3 check (unexpected failures or stuck finalizing/workers)
    if ($null -ne $finalState) {
        if ($null -ne $finalState.failed_items) {
            foreach ($fi in $finalState.failed_items) {
                if (-not (Test-WhitelistedFailure -FailedRow $fi -WhitelistUrls $WhitelistUrls)) {
                    throw "I3 FAIL (final): unexpected failed row id=$($fi.id) url=$($fi.url) err=$($fi.error)"
                }
            }
        }
        if ($finalState.status_counts.finalizing -gt 0) {
            throw "I3 FAIL (final): $($finalState.status_counts.finalizing) row(s) stuck in Finalizing after ${GraceSeconds}s grace window"
        }
    }

    # I4: Check log file for panic markers
    if (Test-Path -LiteralPath $LogFile) {
        $panicLines = @(Select-String -LiteralPath $LogFile -Pattern "panic \[" -ErrorAction SilentlyContinue)
        if ($panicLines.Count -gt 0) {
            throw "I4 FAIL: found $($panicLines.Count) panic line(s) in leanget.log: $($panicLines[0].Line)"
        }
    }

    $AppProc.Refresh()
    $EndSample = @{
        Handles = $AppProc.HandleCount
        WorkingSet64 = $AppProc.WorkingSet64
        PrivateMemorySize64 = $AppProc.PrivateMemorySize64
    }

    # Clean exit via WM_CLOSE (close_behavior = "quit")
    $hwndClose = [ChaosWin32]::FindMainWindowForPid($TargetPid)
    if ($hwndClose -ne [IntPtr]::Zero) {
        $null = $AppProc.CloseMainWindow()
        if (-not $AppProc.WaitForExit(10000)) {
            $AppProc.Kill()
            throw "I1/I4 FAIL: LeanGet did not exit cleanly within 10s after CloseMainWindow"
        }
    }

    $wsDeltaMB = if ($WarmupSample) { [Math]::Round(($EndSample.WorkingSet64 - $WarmupSample.WorkingSet64) / 1MB, 2) } else { 0 }
    $hdlDelta = if ($WarmupSample) { $EndSample.Handles - $WarmupSample.Handles } else { 0 }
    $tabuBlocked = if ($finalState) { $finalState.blocked_tabu_count } else { 0 }
    Write-Output "[PASS] seed=$Seed steps=$Steps normal=$NormalHits hostile=$HostileHits items=$($finalState.item_count) failed_wl=$($finalState.status_counts.failed) running_end=$($finalState.running_tasks) tabu_blocked=$tabuBlocked cov=(zip=$ZipSeen,ctx=$CtxSeen,mini=$MiniSeen,settings=$SettingsSeen)"
    Write-Output ("[SOAK] start=(hdl={0}, ws={1}MB) warmup=(hdl={2}, ws={3}MB) end=(hdl={4}, ws={5}MB) delta_post_warmup=(hdl={6}, ws={7}MB)" -f `
        $StartSample.Handles, [Math]::Round($StartSample.WorkingSet64 / 1MB, 1),
        $(if ($WarmupSample) { $WarmupSample.Handles } else { -1 }),
        $(if ($WarmupSample) { [Math]::Round($WarmupSample.WorkingSet64 / 1MB, 1) } else { -1 }),
        $EndSample.Handles, [Math]::Round($EndSample.WorkingSet64 / 1MB, 1),
        $hdlDelta, $wsDeltaMB)
} catch {
    $Failed = $true
    $FailureReason = $_.Exception.Message
    Write-Output "[FAIL] seed=$Seed reason=$FailureReason"
    Write-Output "[REPRO] pwsh -File scripts\chaos-run.ps1 -Seed $Seed -Steps $Steps -SkipBuild"
    Write-Output "[PRESERVED] $SandboxRoot"
} finally {
    if ($null -ne $AppProc -and -not $AppProc.HasExited) {
        try { $AppProc.Kill() } catch {}
    }
    if ($null -ne $AppProc) { $AppProc.Dispose() }

    if ($null -ne $MockProc -and -not $MockProc.HasExited) {
        if ($null -ne $MockInfo) {
            try { Invoke-WebRequest -Uri "http://127.0.0.1:$($MockInfo.port)/__shutdown" -TimeoutSec 2 -ErrorAction SilentlyContinue | Out-Null } catch {}
        }
        try { $MockProc.WaitForExit(2000) | Out-Null } catch {}
        if (-not $MockProc.HasExited) {
            try { $MockProc.Kill() } catch {}
        }
    }
    if ($null -ne $MockProc) { $MockProc.Dispose() }

    if (-not $Failed -and -not $KeepSandbox) {
        Reset-AttributesAndRemove -Path $SandboxRoot
    }
}

if ($Failed) { exit 1 }
exit 0
