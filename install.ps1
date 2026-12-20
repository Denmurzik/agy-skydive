<#
.SYNOPSIS
    Installs Antigravity Skydive (`agy-skydive`) as a native Google Antigravity plugin on Windows.

.DESCRIPTION
    Supports three installation modes:
      - Default (one-liner): Downloads release binaries + SHA256SUMS.txt from GitHub Releases and verifies SHA-256.
      - -FromSource: Builds `cargo build --release` locally and installs the compiled binaries.
      - -LocalBinDir <path>: Copies prebuilt `agy-skydive-mcp.exe` and `agy-skydive-hook.exe` from a local directory.

    Works on both Windows PowerShell 5.1 and PowerShell 7+.

.EXAMPLE
    irm https://raw.githubusercontent.com/Denmurzik/agy-skydive/main/install.ps1 | iex

.EXAMPLE
    .\install.ps1 -FromSource

.EXAMPLE
    .\install.ps1 -LocalBinDir .\target\release
#>
[CmdletBinding()]
param(
    [switch]$FromSource,
    [string]$LocalBinDir,
    [string]$Repo = 'Denmurzik/agy-skydive',
    [string]$Ref = 'main',
    [string]$ReleaseBaseUrl,
    [string]$InstallDir = (Join-Path $env:USERPROFILE '.gemini\config\plugins\agy-skydive'),
    [string]$AgentsDir = (Join-Path $env:USERPROFILE '.gemini\config\agents')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

if ($FromSource -and $LocalBinDir) {
    throw 'Specify either -FromSource or -LocalBinDir, not both.'
}

if (-not $ReleaseBaseUrl) {
    $ReleaseBaseUrl = "https://github.com/$Repo/releases/latest/download"
}
$ReleaseBaseUrl = $ReleaseBaseUrl.TrimEnd('/')

$RequiredBinaries = @('agy-skydive-mcp.exe', 'agy-skydive-hook.exe')
$PluginItems = @(
    'plugin.json',
    'mcp_config.json',
    'hooks.json',
    'rules',
    'skills',
    'agents',
    'assets'
)

function Write-Step {
    param([string]$Message)
    Write-Host "[agy-skydive] $Message" -ForegroundColor Cyan
}

function Enable-Tls12 {
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    } catch {
        # Ignore on runtimes where TLS 1.2+ is enforced automatically.
    }
}

function Write-Utf8NoBom {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Content
    )
    $parent = Split-Path -Parent $Path
    if ($parent -and -not (Test-Path -LiteralPath $parent)) {
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
    }
    $encoding = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $Content, $encoding)
}

function Stop-SkydiveProcesses {
    $names = @('agy-skydive-mcp', 'agy-skydive-hook')
    $running = @(Get-Process -Name $names -ErrorAction SilentlyContinue)
    if ($running.Count -eq 0) {
        return
    }
    Write-Step "Stopping running processes: $(($running | Select-Object -ExpandProperty Name -Unique) -join ', ')"
    foreach ($proc in $running) {
        Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
    }
    $deadline = (Get-Date).AddSeconds(2)
    while ((Get-Date) -lt $deadline) {
        if (-not (Get-Process -Name $names -ErrorAction SilentlyContinue)) {
            break
        }
        Start-Sleep -Milliseconds 150
    }
}

function Remove-StaleBackups {
    param([string]$BinDir)
    if (-not (Test-Path -LiteralPath $BinDir)) {
        return
    }
    Get-ChildItem -LiteralPath $BinDir -Filter '*.old.*' -File -ErrorAction SilentlyContinue | ForEach-Object {
        Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue
    }
}

function Install-BinaryFile {
    param(
        [Parameter(Mandatory)][string]$Source,
        [Parameter(Mandatory)][string]$Destination
    )
    if (-not (Test-Path -LiteralPath $Source -PathType Leaf)) {
        throw "Binary not found: $Source"
    }
    $destDir = Split-Path -Parent $Destination
    if (-not (Test-Path -LiteralPath $destDir)) {
        New-Item -ItemType Directory -Path $destDir -Force | Out-Null
    }
    try {
        Copy-Item -LiteralPath $Source -Destination $Destination -Force
    } catch {
        if (-not (Test-Path -LiteralPath $Destination -PathType Leaf)) {
            throw
        }
        $backup = "$Destination.old.$(Get-Date -Format 'yyyyMMddHHmmssfff')"
        Write-Step "Target locked; live-replacing via rename -> $(Split-Path -Leaf $backup)"
        Move-Item -LiteralPath $Destination -Destination $backup -Force
        Copy-Item -LiteralPath $Source -Destination $Destination -Force
    }
}

function Get-Sha256Map {
    param([Parameter(Mandatory)][string]$SumsPath)
    $map = @{}
    foreach ($rawLine in Get-Content -LiteralPath $SumsPath -Encoding UTF8) {
        $line = $rawLine.Trim()
        if (-not $line -or $line.StartsWith('#')) {
            continue
        }
        if ($line -match '^([0-9a-fA-F]{64})\s+\*?(.+)$') {
            $hash = $Matches[1].ToLowerInvariant()
            $fileName = Split-Path -Leaf ($Matches[2].Trim())
            $map[$fileName] = $hash
        }
    }
    return $map
}

function Assert-FileSha256 {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$ExpectedHash
    )
    $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $ExpectedHash.ToLowerInvariant()) {
        $leaf = Split-Path -Leaf $Path
        throw "SHA-256 verification failed for $leaf.`n  Expected: $ExpectedHash`n  Actual:   $actual"
    }
}

function Resolve-LocalPluginRoot {
    $candidates = @()
    if ($PSScriptRoot) {
        $candidates += $PSScriptRoot
    }
    $candidates += (Get-Location).Path
    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path -LiteralPath (Join-Path $candidate 'plugin.json') -PathType Leaf)) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }
    return $null
}

$tempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("agy-skydive-install-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tempRoot -Force | Out-Null

try {
    $pluginSourceRoot = $null
    if ($PSScriptRoot -and (Test-Path -LiteralPath (Join-Path $PSScriptRoot 'plugin.json') -PathType Leaf)) {
        $pluginSourceRoot = (Resolve-Path -LiteralPath $PSScriptRoot).Path
    }

    $binSourceDir = $null
    if ($LocalBinDir) {
        if (-not (Test-Path -LiteralPath $LocalBinDir -PathType Container)) {
            throw "LocalBinDir does not exist: $LocalBinDir"
        }
        $binSourceDir = (Resolve-Path -LiteralPath $LocalBinDir).Path
        foreach ($bin in $RequiredBinaries) {
            $candidate = Join-Path $binSourceDir $bin
            if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) {
                throw "Missing required binary in LocalBinDir: $candidate"
            }
        }
        Write-Step "Using local binaries from $binSourceDir"
    } elseif ($FromSource) {
        $repoRoot = Resolve-LocalPluginRoot
        if (-not $repoRoot -or -not (Test-Path -LiteralPath (Join-Path $repoRoot 'Cargo.toml') -PathType Leaf)) {
            throw 'Could not locate Cargo.toml. Run install.ps1 -FromSource from the agy-skydive repository root.'
        }
        $pluginSourceRoot = $repoRoot
        if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
            throw 'cargo was not found in PATH. Install Rust (https://rustup.rs) or omit -FromSource.'
        }
        Write-Step "Building release binaries from source in $repoRoot ..."
        Push-Location $repoRoot
        try {
            & cargo build --release
            if ($LASTEXITCODE -ne 0) {
                throw "cargo build --release failed with exit code $LASTEXITCODE"
            }
        } finally {
            Pop-Location
        }
        $binSourceDir = Join-Path $repoRoot 'target\release'
        foreach ($bin in $RequiredBinaries) {
            $candidate = Join-Path $binSourceDir $bin
            if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) {
                throw "Expected built binary not found: $candidate"
            }
        }
    } else {
        Enable-Tls12
        $dlBinDir = Join-Path $tempRoot 'bin'
        New-Item -ItemType Directory -Path $dlBinDir -Force | Out-Null

        $sumsUrl = "$ReleaseBaseUrl/SHA256SUMS.txt"
        $sumsPath = Join-Path $dlBinDir 'SHA256SUMS.txt'
        Write-Step "Downloading SHA256SUMS.txt from $sumsUrl ..."
        Invoke-WebRequest -Uri $sumsUrl -OutFile $sumsPath -UseBasicParsing
        $checksums = Get-Sha256Map -SumsPath $sumsPath

        foreach ($bin in $RequiredBinaries) {
            if (-not $checksums.ContainsKey($bin)) {
                throw "SHA256SUMS.txt does not contain an entry for $bin"
            }
            $binUrl = "$ReleaseBaseUrl/$bin"
            $binPath = Join-Path $dlBinDir $bin
            Write-Step "Downloading $bin ..."
            Invoke-WebRequest -Uri $binUrl -OutFile $binPath -UseBasicParsing
            Assert-FileSha256 -Path $binPath -ExpectedHash $checksums[$bin]
            Write-Step "Verified SHA-256 for $bin"
        }
        $binSourceDir = $dlBinDir
    }

    if (-not $pluginSourceRoot) {
        Enable-Tls12
        $archiveUrl = "https://github.com/$Repo/archive/refs/heads/$Ref.zip"
        $archivePath = Join-Path $tempRoot 'repo.zip'
        $extractDir = Join-Path $tempRoot 'src'
        Write-Step "Downloading plugin files from $archiveUrl ..."
        Invoke-WebRequest -Uri $archiveUrl -OutFile $archivePath -UseBasicParsing
        Expand-Archive -LiteralPath $archivePath -DestinationPath $extractDir -Force
        $extractedRoot = Get-ChildItem -LiteralPath $extractDir -Directory | Select-Object -First 1
        if (-not $extractedRoot -or -not (Test-Path -LiteralPath (Join-Path $extractedRoot.FullName 'plugin.json') -PathType Leaf)) {
            throw 'Downloaded archive did not contain plugin.json.'
        }
        $pluginSourceRoot = $extractedRoot.FullName
    }

    Stop-SkydiveProcesses

    $installBinDir = Join-Path $InstallDir 'bin'
    New-Item -ItemType Directory -Path $installBinDir -Force | Out-Null
    Remove-StaleBackups -BinDir $installBinDir

    Write-Step "Copying plugin bundle to $InstallDir ..."
    foreach ($item in $PluginItems) {
        $srcItem = Join-Path $pluginSourceRoot $item
        if (-not (Test-Path -LiteralPath $srcItem)) {
            throw "Missing required plugin item: $srcItem"
        }
        $destItem = Join-Path $InstallDir $item
        if (Test-Path -LiteralPath $srcItem -PathType Container) {
            if (Test-Path -LiteralPath $destItem) {
                Remove-Item -LiteralPath $destItem -Recurse -Force
            }
            Copy-Item -LiteralPath $srcItem -Destination $destItem -Recurse -Force
        } else {
            Copy-Item -LiteralPath $srcItem -Destination $destItem -Force
        }
    }

    foreach ($bin in $RequiredBinaries) {
        $srcBin = Join-Path $binSourceDir $bin
        $destBin = Join-Path $installBinDir $bin
        Install-BinaryFile -Source $srcBin -Destination $destBin
    }

    # Write absolute MCP binary path in installed mcp_config.json so it launches regardless of cwd.
    $installedMcpConfig = Join-Path $InstallDir 'mcp_config.json'
    $mcpJson = Get-Content -LiteralPath $installedMcpConfig -Raw -Encoding UTF8 | ConvertFrom-Json
    $mcpExePath = Join-Path $installBinDir 'agy-skydive-mcp.exe'
    $mcpJson.mcpServers.skydive.command = $mcpExePath
    $updatedMcpText = ($mcpJson | ConvertTo-Json -Depth 10) + "`n"
    Write-Utf8NoBom -Path $installedMcpConfig -Content $updatedMcpText

    # Install custom fast voice agent profile.
    if (-not (Test-Path -LiteralPath $AgentsDir)) {
        New-Item -ItemType Directory -Path $AgentsDir -Force | Out-Null
    }
    $agentSrc = Join-Path $pluginSourceRoot 'agents\skydive.md'
    $agentDest = Join-Path $AgentsDir 'skydive.md'
    Copy-Item -LiteralPath $agentSrc -Destination $agentDest -Force

    Write-Host ''
    Write-Host 'Antigravity Skydive installed successfully.' -ForegroundColor Green
    Write-Host "  Plugin: $InstallDir"
    Write-Host "  Agent:  $agentDest"
    Write-Host "  MCP:    $mcpExePath"
    Write-Host ''
    Write-Host 'Quick start:' -ForegroundColor Yellow
    Write-Host '  agy --agent skydive --model gemini-4-hydrogen-low --effort none --settings ''{"verbosity":"low"}'''
    Write-Host ''
    Write-Host 'Emergency stop during actions: Esc x2'
    Write-Host "Uninstall: irm https://raw.githubusercontent.com/$Repo/$Ref/uninstall.ps1 | iex"
} finally {
    if (Test-Path -LiteralPath $tempRoot) {
        Remove-Item -LiteralPath $tempRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}
