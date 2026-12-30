<#
.SYNOPSIS
  Configure Nous Research Hermes Agent (hermes / hermes-agent) to run inside gshell/gwshell sandboxes on Windows 11 + WSL2.

.DESCRIPTION
  Installs the harness-hermes plugin inside WSL (via wsl.exe --exec), syncs MCP servers
  into both WSL ~/.hermes/config.yaml and %USERPROFILE%\.hermes\config.yaml, generates
  gwshell-wrap-hermes.cmd and ghermes.cmd via gwshell.exe install-shims --harnesses hermes,
  and optionally installs transparent hermes.cmd / hermes-agent.cmd wrappers.
#>
param(
  [string]$Distro = "",
  [string]$InstallDir = "$env:LOCALAPPDATA\gwshell\bin",
  [switch]$NoShim,
  [switch]$SkipMcp,
  [switch]$Uninstall,
  [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Convert-WinPathToWsl {
  param([Parameter(Mandatory = $true)][string]$WinPath)
  $norm = [System.IO.Path]::GetFullPath($WinPath)
  if ($norm.Length -ge 2 -and $norm[1] -eq ':') {
    $drive = $norm.Substring(0, 1).ToLowerInvariant()
    $rest = ($norm.Substring(2) -replace '\\', '/')
    return "/mnt/$drive$rest"
  }
  return ($norm -replace '\\', '/')
}

$env:WSL_UTF8 = "1"
$wslArgs = @()
if ($Distro) {
  $wslArgs += @("--distribution", $Distro)
}

$GwshellExe = Join-Path $InstallDir "gwshell.exe"
$WinProfileWsl = Convert-WinPathToWsl $env:USERPROFILE
$WrapCmd = Join-Path $InstallDir "gwshell-wrap-hermes.cmd"
$GhermesCmd = Join-Path $InstallDir "ghermes.cmd"
$HermesShim = Join-Path $InstallDir "hermes.cmd"
$HermesAgentShim = Join-Path $InstallDir "hermes-agent.cmd"

if ($Uninstall) {
  if ($DryRun) {
    Write-Host "[INFO]  [dry-run] Would remove $HermesShim, $HermesAgentShim, $WrapCmd, $GhermesCmd"
    Write-Host "[INFO]  [dry-run] Would uninstall harness-hermes plugin inside WSL (--exec)"
    exit 0
  }
  foreach ($p in @($HermesShim, $HermesAgentShim, $WrapCmd, $GhermesCmd)) {
    if (Test-Path $p) {
      Remove-Item -Path $p -Force
      Write-Host "[OK]    Removed $p"
    }
  }
  if (Get-Command wsl.exe -ErrorAction SilentlyContinue) {
    & wsl.exe @wslArgs --exec /bin/bash -c 'gshell plugin uninstall harness-hermes'
    if ($LASTEXITCODE -ne 0) {
      Write-Warning "WSL uninstall of harness-hermes exited with code $LASTEXITCODE"
    }
  }
  Write-Host "[OK]    Windows Hermes gwshell integration uninstalled."
  exit 0
}

if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) {
  throw "wsl.exe not found. Install WSL2/WSL3 first with: wsl --install -d Ubuntu"
}

if ($DryRun) {
  Write-Host "[INFO]  [dry-run] Would ensure $env:USERPROFILE\.hermes\workspace exists"
  Write-Host "[INFO]  [dry-run] Would run inside WSL (--exec): gshell plugin install harness-hermes"
  if (-not $SkipMcp) {
    Write-Host "[INFO]  [dry-run] Would run inside WSL (--exec): GSHELL_WINDOWS_USERPROFILE_WSL=$WinProfileWsl gshell mcp sync --agents hermes"
  }
  Write-Host "[INFO]  [dry-run] Would run: $GwshellExe install-shims --dir $InstallDir --harnesses hermes"
  if (-not $NoShim) {
    Write-Host "[INFO]  [dry-run] Would install $HermesShim and $HermesAgentShim invoking gwshell.exe run --agent hermes --persist hermes-windows"
  }
  exit 0
}

$HermesWorkspace = Join-Path $env:USERPROFILE ".hermes\workspace"
New-Item -ItemType Directory -Force -Path $HermesWorkspace | Out-Null

if (-not (Test-Path $GwshellExe)) {
  throw "gwshell.exe not found at $GwshellExe. Run scripts\setup-windows.ps1 first."
}

& wsl.exe @wslArgs --exec /bin/bash -c 'set -euo pipefail; gshell plugin install harness-hermes'
if ($LASTEXITCODE -ne 0) {
  throw "WSL 'gshell plugin install harness-hermes' failed with exit code $LASTEXITCODE"
}

if (-not $SkipMcp) {
  & wsl.exe @wslArgs --exec /usr/bin/env "GSHELL_WINDOWS_USERPROFILE_WSL=$WinProfileWsl" gshell mcp sync --agents hermes
  if ($LASTEXITCODE -ne 0) {
    throw "WSL 'gshell mcp sync --agents hermes' failed with exit code $LASTEXITCODE"
  }
}

$wslEntryPath = (& wsl.exe @wslArgs --exec /bin/sh -c 'printf "%s/.local/bin/gwshell-wsl-entry" "$HOME"').Trim()
if ($LASTEXITCODE -ne 0 -or -not $wslEntryPath) {
  throw "failed to resolve absolute gwshell-wsl-entry path inside WSL"
}

$shimArgs = @("install-shims", "--dir", $InstallDir, "--gwshell-exe", $GwshellExe, "--wsl-entry", $wslEntryPath, "--harnesses", "hermes")
if ($Distro) { $shimArgs += @("--distro", $Distro) }
& $GwshellExe @shimArgs
if ($LASTEXITCODE -ne 0) {
  throw "gwshell install-shims --harnesses hermes failed with exit code $LASTEXITCODE"
}

if (-not $NoShim) {
  $distroArg = if ($Distro) { " --distro `"$Distro`"" } else { "" }
  $hermesLines = @(
    "@ECHO off",
    "setlocal",
    "if not defined GSHELL_HERMES_SESSION set `"GSHELL_HERMES_SESSION=hermes-windows`"",
    "`"%~dp0gwshell.exe`" run --agent hermes --persist `"%GSHELL_HERMES_SESSION%`"$distroArg -- %*",
    "exit /b %ERRORLEVEL%"
  )
  $hermesAgentLines = @(
    "@ECHO off",
    "setlocal",
    "if not defined GSHELL_HERMES_SESSION set `"GSHELL_HERMES_SESSION=hermes-windows`"",
    "`"%~dp0gwshell.exe`" run --agent hermes --persist `"%GSHELL_HERMES_SESSION%`"$distroArg -- --run-module run_agent %*",
    "exit /b %ERRORLEVEL%"
  )
  Set-Content -Path $HermesShim -Value (($hermesLines -join "`r`n") + "`r`n") -Encoding Ascii -NoNewline
  Set-Content -Path $HermesAgentShim -Value (($hermesAgentLines -join "`r`n") + "`r`n") -Encoding Ascii -NoNewline
  Write-Host "[OK]    Installed $HermesShim and $HermesAgentShim (persistent session: hermes-windows)"
}

Write-Host "[OK]    Hermes Agent is configured to run inside gwshell/gshell sandboxes on Windows."
