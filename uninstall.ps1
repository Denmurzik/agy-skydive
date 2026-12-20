<#
.SYNOPSIS
    Uninstalls Antigravity Skydive (`agy-skydive`) from Google Antigravity on Windows.

.DESCRIPTION
    Stops `agy-skydive-mcp` / `agy-skydive-hook` processes and removes:
      - %USERPROFILE%\.gemini\config\plugins\agy-skydive
      - %USERPROFILE%\.gemini\config\agents\skydive.md

    Works on both Windows PowerShell 5.1 and PowerShell 7+.
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:USERPROFILE '.gemini\config\plugins\agy-skydive'),
    [string]$AgentPath = (Join-Path $env:USERPROFILE '.gemini\config\agents\skydive.md')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Write-Step {
    param([string]$Message)
    Write-Host "[agy-skydive] $Message" -ForegroundColor Cyan
}

$names = @('agy-skydive-mcp', 'agy-skydive-hook')
$running = @(Get-Process -Name $names -ErrorAction SilentlyContinue)
if ($running.Count -gt 0) {
    Write-Step "Stopping running processes: $(($running | Select-Object -ExpandProperty Name -Unique) -join ', ')"
    foreach ($proc in $running) {
        Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
    }
    $deadline = (Get-Date).AddSeconds(3)
    while ((Get-Date) -lt $deadline) {
        if (-not (Get-Process -Name $names -ErrorAction SilentlyContinue)) {
            break
        }
        Start-Sleep -Milliseconds 150
    }
}

if (Test-Path -LiteralPath $InstallDir) {
    Write-Step "Removing plugin directory: $InstallDir"
    try {
        Remove-Item -LiteralPath $InstallDir -Recurse -Force
    } catch {
        Start-Sleep -Milliseconds 300
        Remove-Item -LiteralPath $InstallDir -Recurse -Force
    }
} else {
    Write-Step "Plugin directory not present: $InstallDir"
}

if (Test-Path -LiteralPath $AgentPath -PathType Leaf) {
    Write-Step "Removing agent profile: $AgentPath"
    Remove-Item -LiteralPath $AgentPath -Force
} else {
    Write-Step "Agent profile not present: $AgentPath"
}

Write-Host ''
Write-Host 'Antigravity Skydive uninstalled.' -ForegroundColor Green
