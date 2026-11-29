<#
.SYNOPSIS
  Runs one CHECKLIST.md phase INSIDE Windows Sandbox and writes C:\results\<phase>.txt.
  Never run on the host: it installs the spike and writes real HKCU keys.
  Written for Windows PowerShell 5.1 (the only shell inside the Sandbox).
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File C:\spike\sandbox-test.ps1 install
#>
param([Parameter(Mandatory)][ValidateSet('install', 'edge', 'update', 'uninstall', 'state')][string]$Phase)
$ErrorActionPreference = 'Continue'
if ($env:USERNAME -ne 'WDAGUtilityAccount') { throw 'Sandbox only (user is not WDAGUtilityAccount).' }

$app = Join-Path $env:LOCALAPPDATA 'LeanGet.Spike'
$log = Join-Path $env:TEMP 'velospike.log'
$out = "C:\results\$Phase.txt"
$hostName = 'dev.rolarocka.leanget'
$keys = @(
    "HKCU:\Software\Google\Chrome\NativeMessagingHosts\$hostName",
    "HKCU:\Software\Microsoft\Edge\NativeMessagingHosts\$hostName",
    "HKCU:\Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\$hostName"
)

function Get-State {
    "== app dir: $app exists=$(Test-Path $app)"
    if (Test-Path $app) { Get-ChildItem $app | ForEach-Object { "   $($_.Name)" } }
    "== current\: " + ((Get-ChildItem (Join-Path $app 'current') -ErrorAction SilentlyContinue).Name -join ', ')
    foreach ($k in $keys) {
        $v = (Get-ItemProperty $k -ErrorAction SilentlyContinue).'(default)'
        if (-not $v) { $v = '<missing>' }
        "== $k -> $v"
    }
    $json = Join-Path $env:APPDATA 'LeanGet\leanget-host.json'
    "== manifest exists=$(Test-Path $json)"
    if (Test-Path $json) { Get-Content $json -Raw }
    "== uninstall keys:"
    Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall' -ErrorAction SilentlyContinue |
        Where-Object { $_.PSChildName -like '*Spike*' } |
        ForEach-Object { $p = Get-ItemProperty $_.PSPath; "   $($_.PSChildName): $($p.DisplayName) $($p.DisplayVersion) | $($p.UninstallString)" }
    "== start menu: " + ((Get-ChildItem "$env:APPDATA\Microsoft\Windows\Start Menu\Programs" -Filter '*Spike*' -Recurse -ErrorAction SilentlyContinue).Name -join ', ')
    "== velospike.log:"
    if (Test-Path $log) { Get-Content $log } else { '<no log>' }
}

$lines = @("phase $Phase at $(Get-Date -Format s)")
switch ($Phase) {
    'install' {
        # WaitForExit, not -Wait: -Wait also waits for the app (and Notepad) that Setup launches.
        $p = Start-Process 'C:\spike\Setup-0.0.1.exe' -PassThru
        $p.WaitForExit()
        $lines += "setup exit $($p.ExitCode)"
        Start-Sleep -Seconds 8
    }
    'edge' {
        # Unpacked load from current\extension, then read what Edge recorded for the extension.
        Get-Process msedge -ErrorAction SilentlyContinue | Stop-Process -Force
        Start-Sleep -Seconds 2
        $ext = Join-Path $app 'current\extension'
        $edge = "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe"
        if (-not (Test-Path $edge)) { $edge = "$env:ProgramFiles\Microsoft\Edge\Application\msedge.exe" }
        Start-Process $edge -ArgumentList "--no-first-run", "--load-extension=`"$ext`"", "edge://extensions"
        Start-Sleep -Seconds 20
        $prefDir = Join-Path $env:LOCALAPPDATA 'Microsoft\Edge\User Data\Default'
        foreach ($name in 'Secure Preferences', 'Preferences') {
            $f = Join-Path $prefDir $name
            if (-not (Test-Path $f)) { $lines += "== $name missing"; continue }
            $json = Get-Content $f -Raw | ConvertFrom-Json
            $entry = $json.extensions.settings.'dkkgnfiiopeaacamdenhhjpgglpgohfc'
            if ($entry) {
                $lines += "== ${name}: extension present, path=$($entry.path), location=$($entry.location), state=$($entry.state), disable_reasons=$($entry.disable_reasons -join ',')"
            } else { $lines += "== ${name}: extension id not found" }
        }
    }
    'update' {
        Start-Process (Join-Path $app 'current\velospike.exe') -ArgumentList '--update-from', 'C:\spike\Releases'
        Start-Sleep -Seconds 25
    }
    'uninstall' {
        $u = Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall' |
            Where-Object { $_.PSChildName -like '*Spike*' } | Select-Object -First 1
        $cmd = (Get-ItemProperty $u.PSPath).UninstallString
        $lines += "uninstall string: $cmd"
        $p = Start-Process cmd.exe -ArgumentList '/c', $cmd -PassThru
        $p.WaitForExit()
        $lines += "uninstall exit $($p.ExitCode)"
        Start-Sleep -Seconds 8
    }
}
$lines += Get-State
$lines | Set-Content $out -Encoding utf8
Get-Process notepad -ErrorAction SilentlyContinue | Stop-Process
"wrote $out"
