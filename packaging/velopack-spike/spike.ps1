<#
.SYNOPSIS
  Builds two Velopack spike releases (0.0.1, 0.0.2) and a Windows Sandbox config.
  Never run the resulting Setup.exe on the host machine: its hooks write real HKCU keys.
.NOTES
  Needs the .NET 8 SDK and vpk 1.2.161 (dotnet tool update -g vpk --version 1.2.161).
#>
[CmdletBinding()]
param(
    [string]$Vpk = (Join-Path $env:USERPROFILE '.dotnet\tools\vpk.exe'),
    [string]$PackId = 'LeanGet.Spike'
)
$ErrorActionPreference = 'Stop'
$spike = $PSScriptRoot
$repo = Resolve-Path (Join-Path $spike '..\..')
$out = Join-Path $spike 'out'
$target = Join-Path $spike 'target'

if (-not (Test-Path $Vpk)) { throw "vpk not found at $Vpk" }
$userDotnet = Join-Path $env:LOCALAPPDATA 'Microsoft\dotnet'
if (-not $env:DOTNET_ROOT -and (Test-Path (Join-Path $userDotnet 'dotnet.exe'))) { $env:DOTNET_ROOT = $userDotnet }
# vpk has no --version; its help header names the version.
Write-Host ("vpk: " + (& $Vpk -h 2>&1 | Select-Object -First 1))

if (Test-Path $out) { Remove-Item -Recurse -Force $out }
New-Item -ItemType Directory -Force $out | Out-Null

# Clean Windows (the Sandbox) has no VC++ runtime: without crt-static the exes fail with
# "VCRUNTIME140.dll not found" and every Velopack hook fails (spike run 1, 2026-11-29).
$env:RUSTFLAGS = '-C target-feature=+crt-static'
Push-Location $spike
try { cargo build --release --target-dir $target; if ($LASTEXITCODE) { throw 'spike build failed' } }
finally { Pop-Location }
Push-Location $repo
try { cargo build --release --bin leanget-host --target-dir $target; if ($LASTEXITCODE) { throw 'host build failed' } }
finally { Pop-Location }

$releases = Join-Path $out 'Releases'
foreach ($version in '0.0.1', '0.0.2') {
    $stage = Join-Path $out "stage-$version"
    New-Item -ItemType Directory -Force $stage | Out-Null
    Copy-Item (Join-Path $target 'release\velospike.exe') $stage
    Copy-Item (Join-Path $target 'release\leanget-host.exe') $stage
    Copy-Item -Recurse (Join-Path $repo 'extension') (Join-Path $stage 'extension')
    Remove-Item (Join-Path $stage 'extension\*.test.js') -ErrorAction SilentlyContinue
    & $Vpk pack --packId $PackId --packVersion $version --packDir $stage --mainExe velospike.exe `
        --packTitle 'LeanGet Spike' --outputDir $releases --noPortable
    if ($LASTEXITCODE) { throw "vpk pack $version failed" }
    # Each pack overwrites the setup; keep a copy per version (0.0.1 = install test).
    $setup = Get-ChildItem $releases -Filter '*Setup.exe' | Select-Object -First 1
    if (-not $setup) { throw "no Setup.exe after packing $version" }
    Copy-Item $setup.FullName (Join-Path $out "Setup-$version.exe")
}

Copy-Item (Join-Path $spike 'sandbox-test.ps1') $out
# Only writable mapping: the Sandbox writes its test reports here.
$results = Join-Path $spike 'results'
New-Item -ItemType Directory -Force $results | Out-Null

$wsb = @"
<Configuration>
  <Networking>Disable</Networking>
  <MappedFolders>
    <MappedFolder>
      <HostFolder>$out</HostFolder>
      <SandboxFolder>C:\spike</SandboxFolder>
      <ReadOnly>true</ReadOnly>
    </MappedFolder>
    <MappedFolder>
      <HostFolder>$results</HostFolder>
      <SandboxFolder>C:\results</SandboxFolder>
      <ReadOnly>false</ReadOnly>
    </MappedFolder>
  </MappedFolders>
</Configuration>
"@
Set-Content -Path (Join-Path $out 'spike.wsb') -Value $wsb -Encoding utf8

Get-ChildItem $releases | Format-Table Name, Length
Write-Host "Open $out\spike.wsb and follow packaging\velopack-spike\CHECKLIST.md."
