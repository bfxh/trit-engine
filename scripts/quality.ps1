#Requires -Version 5.1
<#
.SYNOPSIS
    trit-qa quality gate: fmt, clippy, tests (golden + migration + fuzz + soak), network soak and release benchmark budgets.

.DESCRIPTION
    Runs the local quality baseline for crates/trit-qa and the scene network soak:

      1. cargo fmt --all -- --check
      2. cargo clippy -p trit-qa --all-targets -- -D warnings
      3. cargo test -p trit-qa
      4. cargo test -p trit-netsvc --test soak
      5. cargo run -p trit-qa --release --example quality_bench -- --enforce-budget

    Real cargo-fuzz/libFuzzer targets live in fuzz/ and run on Linux/WSL2 or in
    the CI quality job (see docs/QUALITY.md §4.3); Windows deterministic fuzz and
    soak suites cover the same parsers/protocols locally.

    Every cargo command runs with CARGO_INCREMENTAL=0, CARGO_TARGET_DIR=<TargetDir>,
    TMP=<TempDir>, TEMP=<TempDir> and -j <Jobs> (default 1). With the default
    TargetDir (E:/cargo-target/trit-engine) and TempDir (D:/tmp) nothing large is
    ever written to the C: drive. --offline is passed by default (the workspace
    builds from Cargo.lock and the local registry/git cache); use -Online to let
    cargo access the network.

    The script stops at the first failing step and exits with cargo's exit code.
    It is compatible with Windows PowerShell 5.1 and PowerShell 7.

.PARAMETER TargetDir
    Cargo target directory. Defaults to $env:CARGO_TARGET_DIR when set,
    otherwise E:/cargo-target/trit-engine.

.PARAMETER TempDir
    Directory used for TMP and TEMP (tests, migration staging, temp files).
    Defaults to $env:TMP when set, otherwise D:/tmp.

.PARAMETER Jobs
    Parallel cargo jobs. Default 1.

.PARAMETER BudgetScale
    Multiplier passed to quality_bench --budget-scale (default 1.0). CI uses 2
    to absorb shared-runner jitter.

.PARAMETER SkipFmt
    Skip the cargo fmt check.

.PARAMETER SkipClippy
    Skip cargo clippy for trit-qa.

.PARAMETER SkipTests
    Skip cargo test -p trit-qa.

.PARAMETER SkipBench
    Skip the release benchmark and its budget enforcement (quick mode).

.PARAMETER Online
    Do not pass --offline to cargo.

.EXAMPLE
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/quality.ps1

.EXAMPLE
    pwsh -File scripts/quality.ps1 -SkipBench

.EXAMPLE
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/quality.ps1 -TargetDir E:/cargo-target/trit-engine -TempDir D:/tmp -BudgetScale 2
#>
[CmdletBinding()]
param(
    [string]$TargetDir = '',
    [string]$TempDir = '',
    [int]$Jobs = 1,
    [double]$BudgetScale = 1.0,
    [switch]$SkipFmt,
    [switch]$SkipClippy,
    [switch]$SkipTests,
    [switch]$SkipBench,
    [switch]$Online
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

if ([string]::IsNullOrWhiteSpace($TargetDir)) {
    if (-not [string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
        $TargetDir = $env:CARGO_TARGET_DIR
    }
    else {
        $TargetDir = 'E:/cargo-target/trit-engine'
    }
}
if ([string]::IsNullOrWhiteSpace($TempDir)) {
    if (-not [string]::IsNullOrWhiteSpace($env:TMP)) {
        $TempDir = $env:TMP
    }
    else {
        $TempDir = 'D:/tmp'
    }
}
if ($Jobs -lt 1) {
    Write-Host "[quality] FAIL: -Jobs must be >= 1, got $Jobs" -ForegroundColor Red
    exit 2
}
if (-not ($BudgetScale -gt 0)) {
    Write-Host "[quality] FAIL: -BudgetScale must be > 0, got $BudgetScale" -ForegroundColor Red
    exit 2
}

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Write-Host '[quality] FAIL: cargo was not found on PATH' -ForegroundColor Red
    exit 1
}

$CargoArgs = @()
if (-not $Online) {
    $CargoArgs += '--offline'
}
$CargoArgs += @('-j', "$Jobs")

$env:CARGO_INCREMENTAL = '0'
$env:CARGO_TARGET_DIR = $TargetDir
$env:TMP = $TempDir
$env:TEMP = $TempDir

New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null
New-Item -ItemType Directory -Force -Path $TempDir | Out-Null

function Invoke-Step {
    param(
        [string]$Name,
        [string[]]$Arguments
    )
    Write-Host ''
    Write-Host "== $Name ==" -ForegroundColor Cyan
    Write-Host ("  cargo " + ($Arguments -join ' ')) -ForegroundColor DarkGray
    & cargo @Arguments
    if ($LASTEXITCODE -ne 0) {
        Write-Host "[quality] FAIL step '$Name' exited with code $LASTEXITCODE" -ForegroundColor Red
        exit $LASTEXITCODE
    }
    Write-Host "[quality] OK $Name" -ForegroundColor Green
}

Push-Location $RepoRoot
try {
    Write-Host "[quality] repo       : $RepoRoot"
    Write-Host "[quality] target dir : $TargetDir"
    Write-Host "[quality] temp dir   : $TempDir"
    Write-Host "[quality] offline    : $(-not $Online)"
    Write-Host "[quality] jobs       : $Jobs"

    if (-not $SkipFmt) {
        Invoke-Step -Name 'fmt (workspace)' -Arguments @('fmt', '--all', '--', '--check')
    }
    else {
        Write-Host '[quality] SKIP fmt' -ForegroundColor Yellow
    }

    if (-not $SkipClippy) {
        Invoke-Step -Name 'clippy (trit-qa)' -Arguments (@('clippy', '-p', 'trit-qa', '--all-targets') + $CargoArgs + @('--', '-D', 'warnings'))
    }
    else {
        Write-Host '[quality] SKIP clippy' -ForegroundColor Yellow
    }

    if (-not $SkipTests) {
        Invoke-Step -Name 'tests (trit-qa: golden + migration + fuzz + soak + bench smoke)' -Arguments (@('test', '-p', 'trit-qa') + $CargoArgs)
        Invoke-Step -Name 'soak (trit-netsvc: two clients + reconnect + leases)' -Arguments (@('test', '-p', 'trit-netsvc', '--test', 'soak') + $CargoArgs)
    }
    else {
        Write-Host '[quality] SKIP tests' -ForegroundColor Yellow
    }

    if (-not $SkipBench) {
        $ScaleText = $BudgetScale.ToString([System.Globalization.CultureInfo]::InvariantCulture)
        Invoke-Step -Name 'bench (trit-qa release, enforced budget)' -Arguments (@('run', '-p', 'trit-qa', '--release', '--example', 'quality_bench') + $CargoArgs + @('--', '--enforce-budget', '--budget-scale', $ScaleText))
    }
    else {
        Write-Host '[quality] SKIP bench' -ForegroundColor Yellow
    }
}
finally {
    Pop-Location
}

Write-Host ''
Write-Host '[quality] all selected steps passed' -ForegroundColor Green
exit 0
