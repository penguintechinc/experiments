<#
.SYNOPSIS
  Validate and install the cross-platform gVisor Sandboxes Orca plugin on Windows 11.

.DESCRIPTION
  Looks up the Orca CLI (ORCA_CLI_COMMAND, Windows CLI shim, local install bin,
  orca-ide, or orca on PATH), verifies Orca is running and reachable, validates
  gshell/integrations/orca-plugin, and installs it. Never auto-approves:
  when Orca exits 3 requesting manual approval, prints Orca's output and exits 0.
#>
param(
  [string]$PluginDir = "",
  [switch]$SkipIfNotRunning,
  [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Find-OrcaCli {
  if ($env:ORCA_CLI_COMMAND) {
    if (Test-Path -LiteralPath $env:ORCA_CLI_COMMAND -PathType Leaf) {
      return $env:ORCA_CLI_COMMAND
    }
    Write-Warning "ORCA_CLI_COMMAND is set but not found: $env:ORCA_CLI_COMMAND"
  }
  $candidates = @()
  if ($env:APPDATA) {
    $candidates += (Join-Path $env:APPDATA "Orca\windows-orca-cli-shim\orca.cmd")
  }
  if ($env:LOCALAPPDATA) {
    $candidates += (Join-Path $env:LOCALAPPDATA "Programs\Orca\resources\bin\orca.cmd")
  }
  foreach ($c in $candidates) {
    if (Test-Path -LiteralPath $c -PathType Leaf) {
      return $c
    }
  }
  foreach ($name in @("orca-ide", "orca")) {
    $cmd = Get-Command $name -ErrorAction SilentlyContinue
    if ($cmd -and $cmd.Source) {
      return $cmd.Source
    }
  }
  return $null
}

function Get-OrcaState([string]$CliPath) {
  try {
    $raw = (& $CliPath status --json 2>$null | Out-String).Trim()
    if (-not $raw) { return "unknown" }
    $data = $raw | ConvertFrom-Json
    $appRunning = $data.result.app.running -eq $true
    $reachable = $data.result.runtime.reachable -eq $true
    if (-not $appRunning) { return "app-closed" }
    if (-not $reachable) { return "runtime-unreachable" }
    return "running"
  } catch {
    return "unknown"
  }
}

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
if (-not $PluginDir) {
  $PluginDir = Join-Path (Split-Path $RepoRoot -Parent) "gshell\integrations\orca-plugin"
}

$ManifestPath = Join-Path $PluginDir "orca-plugin.json"
if (-not (Test-Path -LiteralPath $ManifestPath -PathType Leaf)) {
  if ($SkipIfNotRunning) {
    Write-Host "[INFO]  Orca plugin: plugin not present, skipped (no orca-plugin.json in $PluginDir)"
    exit 0
  }
  throw "setup-orca-plugin.ps1: no orca-plugin.json in $PluginDir"
}

$Cli = Find-OrcaCli
if (-not $Cli) {
  if ($SkipIfNotRunning) {
    Write-Host "[INFO]  Orca plugin install skipped: Orca CLI not found."
    Write-Host "[INFO]  Finish later with: .\scripts\setup-orca-plugin.ps1"
    exit 0
  }
  throw "setup-orca-plugin.ps1: Orca CLI not found (set ORCA_CLI_COMMAND or install the Orca CLI shim)"
}

$State = Get-OrcaState $Cli
if ($State -ne "running") {
  $Reason = switch ($State) {
    "app-closed"          { "Orca is not running" }
    "runtime-unreachable" { "Orca is running but its runtime is not reachable" }
    default               { "could not read Orca status from $Cli" }
  }
  if ($SkipIfNotRunning) {
    Write-Host "[INFO]  Orca plugin install skipped: $Reason."
    Write-Host "[INFO]  Start Orca IDE, then finish with: .\scripts\setup-orca-plugin.ps1"
    exit 0
  }
  throw "setup-orca-plugin.ps1: $Reason. Start Orca IDE and run: .\scripts\setup-orca-plugin.ps1"
}

if ($DryRun) {
  Write-Host "[INFO]  [dry-run] Would run: $Cli plugin validate $PluginDir"
  Write-Host "[INFO]  [dry-run] Would run: $Cli plugin install $PluginDir"
  Write-Host "[INFO]  [dry-run] Install needs manual approval on first use; this script never approves."
  exit 0
}

Write-Host "[INFO]  Validating Orca plugin: $PluginDir"
& $Cli plugin validate $PluginDir
if ($LASTEXITCODE -ne 0) {
  throw "setup-orca-plugin.ps1: plugin validate failed (exit $LASTEXITCODE)"
}

Write-Host "[INFO]  Installing Orca plugin: $PluginDir"
& $Cli plugin install $PluginDir
$InstallCode = $LASTEXITCODE
if ($InstallCode -eq 0) {
  Write-Host "[OK]    Orca plugin installed from $PluginDir"
  exit 0
}
if ($InstallCode -eq 3) {
  Write-Warning "Orca needs your approval before it loads this plugin (output above)."
  Write-Host "[INFO]  Review the output above and run the approval command yourself. This script never approves plugins."
  exit 0
}
throw "setup-orca-plugin.ps1: plugin install failed (exit $InstallCode)"
