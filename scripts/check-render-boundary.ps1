#Requires -Version 5.1
<#
.SYNOPSIS
    Rendering / GPU backend boundary check for trit-engine (AGENTS.md, 2026-12-25).

.DESCRIPTION
    Machine-checked part of the rules in AGENTS.md §2:

      1. No OpenGL anywhere in the repo (glow / glutin / egui_glow / gles / khronos-egl).
      2. wgpu is not a product render path: no wgpu* crate in any manifest or Cargo.lock,
         and no "gles" / "glow" / "wgpu" feature requested in any manifest.
      3. The authority layer (trit-kernel, trit-sim, trit-physics, trit-world, trit-scene)
         does not depend on any graphics / windowing API crate (wgpu*, ash, vulkano,
         glow, glutin, egui*, winit, raw-window-handle, gpu-allocator, naga, ...).

    Rules that need a human review (trit-swrast must stay a reference rasterizer,
    weather physics parameters must stay plain data) are out of scope here; they are
    marked "人工判定" in AGENTS.md §3.

    Scans every Cargo.toml outside target/ (workspace root, crates/*, fuzz/) and the
    root Cargo.lock. Prints each violation and exits 1 when any is found, 0 when clean,
    2 on usage error. Compatible with Windows PowerShell 5.1 and PowerShell 7.

.PARAMETER RepoRoot
    Repository root to check. Defaults to the parent directory of this script.

.EXAMPLE
    pwsh -File scripts/check-render-boundary.ps1
#>
[CmdletBinding()]
param(
    [string]$RepoRoot = ''
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

if ([string]::IsNullOrWhiteSpace($RepoRoot)) {
    $RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
}
if (-not (Test-Path -LiteralPath $RepoRoot -PathType Container)) {
    Write-Host "[render-boundary] FAIL: repo root not found: $RepoRoot" -ForegroundColor Red
    exit 2
}

# Glob families banned in every manifest and in Cargo.lock (clauses 1 and 2).
$BannedDepPatterns = @(
    '^wgpu(-[a-z0-9]+)*$',
    '^glow$',
    '^glutin(-[a-z0-9]+)*$',
    '^egui_glow$',
    '^egui-wgpu$',
    '^gles([0-9]+)?$',
    '^khronos-egl$'
)
# Feature names that would pull GL / wgpu backends in through the back door.
$BannedFeaturePatterns = @(
    '^gles([0-9]+)?$',
    '^glow$',
    '^wgpu([a-z0-9_-]*)$'
)
# Extra crates the authority layer must never depend on (clause 3).
$AuthorityCrates = @(
    'trit-kernel',
    'trit-sim',
    'trit-physics',
    'trit-world',
    'trit-scene'
)
$AuthorityBannedPatterns = $BannedDepPatterns + @(
    '^ash$',
    '^vulkano(-[a-z0-9]+)*$',
    '^vk-sys$',
    '^egui(-[a-z0-9]+)*$',
    '^winit$',
    '^raw-window-handle$',
    '^gpu-allocator$',
    '^naga$',
    '^spirv([a-z0-9_-]*)$',
    '^d3d12$'
)

function Test-MatchAny {
    param([string]$Name, [string[]]$Patterns)
    foreach ($p in $Patterns) {
        if ($Name -match $p) { return $true }
    }
    return $false
}

# Extract dependency names from a Cargo.toml:
#   - key = ... lines inside [*dependencies] sections (including [workspace.dependencies])
#   - [*dependencies.NAME] section headers
#   - package = "NAME" renames always count under NAME
function Get-ManifestDependencies {
    param([string]$Path)
    $deps = New-Object System.Collections.Generic.List[string]
    $inDeps = $false
    foreach ($rawLine in Get-Content -LiteralPath $Path -Encoding UTF8) {
        $line = $rawLine.Trim()
        if ($line.Length -eq 0 -or $line.StartsWith('#')) { continue }
        if ($line.StartsWith('[')) {
            $inDeps = $false
            if ($line -match '^\[[^\]]*dependencies\.([A-Za-z0-9_-]+)(\.[^\]]*)?\]') {
                $deps.Add($Matches[1])
            }
            if ($line -match 'dependencies\]$') { $inDeps = $true }
            continue
        }
        if ($inDeps -and $line -match '^([A-Za-z0-9_-]+)\s*=') {
            $deps.Add($Matches[1])
        }
        if ($line -match '^package\s*=\s*"([A-Za-z0-9_-]+)"') {
            $deps.Add($Matches[1])
        }
    }
    return $deps
}

# Extract quoted feature names from a manifest (features = [...] and [features] keys).
function Get-ManifestFeatures {
    param([string]$Path)
    $features = New-Object System.Collections.Generic.List[string]
    $inFeatures = $false
    foreach ($rawLine in Get-Content -LiteralPath $Path -Encoding UTF8) {
        $line = $rawLine.Trim()
        if ($line.StartsWith('[')) {
            $inFeatures = ($line -match '^\[features\]$')
            continue
        }
        if ($line.StartsWith('#') -or $line.Length -eq 0) { continue }
        if ($line -match 'features\s*=\s*\[([^\]]*)\]') {
            foreach ($m in [regex]::Matches($Matches[1], '"([^"]+)"')) {
                $features.Add($m.Groups[1].Value)
            }
        }
        elseif ($inFeatures -and $line -match '^"([^"]+)"\s*=') {
            $features.Add($Matches[1])
        }
    }
    return $features
}

$violations = New-Object System.Collections.Generic.List[string]

$manifests = New-Object System.Collections.Generic.List[string]
$rootManifest = Join-Path $RepoRoot 'Cargo.toml'
if (Test-Path -LiteralPath $rootManifest) { $manifests.Add($rootManifest) }
$cratesDir = Join-Path $RepoRoot 'crates'
if (Test-Path -LiteralPath $cratesDir) {
    foreach ($f in Get-ChildItem -LiteralPath $cratesDir -Recurse -Filter Cargo.toml -File) {
        if ($f.FullName -match '[\\/]target[\\/]') { continue }
        $manifests.Add($f.FullName)
    }
}
$fuzzManifest = Join-Path $RepoRoot 'fuzz/Cargo.toml'
if (Test-Path -LiteralPath $fuzzManifest) { $manifests.Add($fuzzManifest) }

foreach ($manifest in $manifests) {
    $rel = $manifest.Substring($RepoRoot.Length).TrimStart('\', '/')
    $crateName = ''
    if ($manifest -ne $rootManifest) {
        $crateName = Split-Path -Leaf (Split-Path -Parent $manifest)
    }

    $deps = Get-ManifestDependencies -Path $manifest
    $forbidden = @()
    foreach ($d in $deps) {
        if (Test-MatchAny -Name $d -Patterns $BannedDepPatterns) { $forbidden += $d }
        elseif ($AuthorityCrates -contains $crateName -and (Test-MatchAny -Name $d -Patterns $AuthorityBannedPatterns)) {
            $violations.Add("${rel}: authority crate '$crateName' depends on graphics/API crate '$d'")
        }
    }
    foreach ($d in ($forbidden | Select-Object -Unique)) {
        $violations.Add("${rel}: forbidden OpenGL/wgpu dependency '$d'")
    }

    foreach ($feat in Get-ManifestFeatures -Path $manifest) {
        $short = ($feat -split '/')[-1]
        if (Test-MatchAny -Name $short -Patterns $BannedFeaturePatterns) {
            $violations.Add("${rel}: forbidden OpenGL/wgpu feature '$feat'")
        }
    }
}

$lockPath = Join-Path $RepoRoot 'Cargo.lock'
if (Test-Path -LiteralPath $lockPath) {
    foreach ($line in Get-Content -LiteralPath $lockPath -Encoding UTF8) {
        if ($line -match '^name = "([^"]+)"$') {
            $pkg = $Matches[1]
            if (Test-MatchAny -Name $pkg -Patterns $BannedDepPatterns) {
                $violations.Add("Cargo.lock: forbidden OpenGL/wgpu package '$pkg'")
            }
        }
    }
}
else {
    Write-Host '[render-boundary] note: Cargo.lock not found, skipping lockfile scan' -ForegroundColor Yellow
}

if ($violations.Count -gt 0) {
    Write-Host "[render-boundary] FAIL: $($violations.Count) violation(s) of AGENTS.md §2:" -ForegroundColor Red
    foreach ($v in $violations) { Write-Host "  - $v" -ForegroundColor Red }
    exit 1
}

Write-Host "[render-boundary] OK: scanned $($manifests.Count) manifests + Cargo.lock; no OpenGL/wgpu dependencies, authority layer stays graphics-free" -ForegroundColor Green
exit 0