<#
.SYNOPSIS
  Bootstrap gvisor-windows-sandbox (gwshell) on Windows 11 (x86/amd64 and arm64).

.DESCRIPTION
  Detects the native Windows host architecture (including ARM64 hosts running
  under WoW64/x64 emulation), verifies WSL2 or WSL3 readiness, runs
  scripts/setup-wsl-backend.sh inside the chosen distro, builds/installs
  gwshell.exe for the matching MSVC target, installs .cmd shims, and optionally
  wires Windows Orca IDE's profile-state.db.
#>
param(
  [string]$Distro = "",
  [string]$InstallDir = "$env:LOCALAPPDATA\gwshell\bin",
  [string]$Profile = "penguintech",
  [switch]$WithWine,
  [switch]$SkipOrca,
  [switch]$SkipOrcaPlugin,
  [switch]$ForceOrca,
  [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Resolve-WinHostTarget {
  $archRaw = if ($env:PROCESSOR_ARCHITEW6432) {
    $env:PROCESSOR_ARCHITEW6432
  } elseif ($env:PROCESSOR_ARCHITECTURE) {
    $env:PROCESSOR_ARCHITECTURE
  } else {
    [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
  }
  switch ($archRaw.ToUpperInvariant()) {
    "AMD64" { return "x86_64-pc-windows-msvc" }
    "X64"   { return "x86_64-pc-windows-msvc" }
    "ARM64" { return "aarch64-pc-windows-msvc" }
    default { throw "Unsupported Windows architecture: $archRaw (expected AMD64 or ARM64)" }
  }
}

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$Target = Resolve-WinHostTarget
Write-Host "[INFO]  Detected Windows Rust target: $Target"

if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) {
  throw "wsl.exe not found. Install WSL2/WSL3 first with: wsl --install -d Ubuntu"
}

$env:WSL_UTF8 = "1"
$wslArgs = @()
if ($Distro) {
  $wslArgs += @("--distribution", $Distro)
}

$wslScript = "/mnt/" + $RepoRoot.Substring(0, 1).ToLowerInvariant() + ($RepoRoot.Substring(2) -replace '\\', '/') + "/scripts/setup-wsl-backend.sh"
$backendArgs = @("--profile", $Profile)
if ($WithWine) { $backendArgs += "--with-wine" }
if ($DryRun) { $backendArgs += "--dry-run" }

if ($DryRun) {
  Write-Host "[INFO]  [dry-run] Would run inside WSL (--exec): /bin/bash '$wslScript' $($backendArgs -join ' ')"
  Write-Host "[INFO]  [dry-run] Would build gwshell.exe for $Target and install into $InstallDir"
  Write-Host "[INFO]  [dry-run] Would install gwshell-wincred.ps1 into $InstallDir"
  Write-Host "[INFO]  [dry-run] Would install gwshell-wrap-{claude,codex,agy,opencode}.cmd into $InstallDir"
  if (-not $SkipOrca) {
    Write-Host "[INFO]  [dry-run] Would wire Windows Orca IDE via scripts/setup-orca-windows.py"
  }
  if (-not $SkipOrcaPlugin) {
    Write-Host "[INFO]  [dry-run] Would install Orca plugin via scripts/setup-orca-plugin.ps1 -SkipIfNotRunning"
  }
  exit 0
}

& wsl.exe @wslArgs --exec /bin/bash $wslScript @backendArgs
if ($LASTEXITCODE -ne 0) {
  throw "setup-wsl-backend.sh failed with exit code $LASTEXITCODE"
}

$wslEntryPath = (& wsl.exe @wslArgs --exec /bin/sh -c 'printf "%s/.local/bin/gwshell-wsl-entry" "$HOME"').Trim()
if ($LASTEXITCODE -ne 0 -or -not $wslEntryPath) {
  throw "failed to resolve absolute gwshell-wsl-entry path inside WSL"
}

Push-Location $RepoRoot
try {
  cargo build --release -p gwshell --target $Target
  if ($LASTEXITCODE -ne 0) {
    throw "cargo build failed for target $Target"
  }
} finally {
  Pop-Location
}

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$BuiltExe = Join-Path $RepoRoot "target\$Target\release\gwshell.exe"
$DstExe = Join-Path $InstallDir "gwshell.exe"
$TmpExe = Join-Path $InstallDir ("gwshell.exe.tmp." + $PID)
Copy-Item -Path $BuiltExe -Destination $TmpExe -Force
Move-Item -Path $TmpExe -Destination $DstExe -Force

$WinCredSrc = Join-Path $RepoRoot "scripts\gwshell-wincred.ps1"
$WinCredDst = Join-Path $InstallDir "gwshell-wincred.ps1"
$WinCredTmp = Join-Path $InstallDir ("gwshell-wincred.ps1.tmp." + $PID)
Copy-Item -Path $WinCredSrc -Destination $WinCredTmp -Force
Move-Item -Path $WinCredTmp -Destination $WinCredDst -Force

$shimArgs = @("install-shims", "--dir", $InstallDir, "--gwshell-exe", $DstExe, "--wsl-entry", $wslEntryPath)
if ($Distro) { $shimArgs += @("--distro", $Distro) }
& $DstExe @shimArgs
if ($LASTEXITCODE -ne 0) {
  throw "gwshell install-shims failed with exit code $LASTEXITCODE"
}

if (-not $SkipOrca) {
  $orcaPy = Join-Path $RepoRoot "scripts\setup-orca-windows.py"
  $pyArgs = @($orcaPy, "--install-dir", $InstallDir, "--skip-if-running")
  if ($ForceOrca) { $pyArgs += "--force" }
  & python3 @pyArgs
  if ($LASTEXITCODE -ne 0) {
    throw "setup-orca-windows.py failed with exit code $LASTEXITCODE"
  }
}

if (-not $SkipOrcaPlugin) {
  $pluginPs1 = Join-Path $RepoRoot "scripts\setup-orca-plugin.ps1"
  try {
    & $pluginPs1 -SkipIfNotRunning
  } catch {
    Write-Warning "Orca plugin install failed; gwshell setup itself is complete. Retry with: .\scripts\setup-orca-plugin.ps1"
  }
}

Write-Host "[OK]    gwshell Windows bootstrap complete ($Target -> $InstallDir)"
