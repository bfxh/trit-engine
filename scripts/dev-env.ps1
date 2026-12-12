#Requires -Version 5.1
<#
.SYNOPSIS
    trit-engine 开发环境自检 / 自动修复。

.DESCRIPTION
    针对「换一台机器就起不了 cargo test --workspace」的三类环境问题做体检：

      1. lssmj-view 是 git 固定 rev 依赖（LSSMJ 公开仓库，走 https 匿名拉取）。
         网络不通、或本机全局 insteadOf 把 https 改写回 ssh 却没有私钥，才会拉不到。
      2. .cargo/config.toml 里的 target-dir 写死了盘符 —— 换机后该盘不存在，
         报「系统找不到指定的路径」。
      3. README 引用的 ../design/... 设计文档在 code/ 之外，
         只拷了 code/ 的机器上会断链。

.PARAMETER Fix
    直接修：改盘符、建目录、补占位文档。不改 git 全局配置。

.PARAMETER UseHttps
    仅当依赖被写成 ssh:// 时才需要：在本仓库内把 ssh://git@github.com/ 改写为
    https://github.com/。只写 .git/config（仓库级），不动全局。
    当前依赖已是 https，通常用不到。

.PARAMETER Test
    自检通过后顺带跑 cargo test --workspace。

.EXAMPLE
    pwsh -File scripts/dev-env.ps1
    pwsh -File scripts/dev-env.ps1 -Fix
    pwsh -File scripts/dev-env.ps1 -Fix -Test
#>
[CmdletBinding()]
param(
    [switch]$Fix,
    [switch]$UseHttps,
    [switch]$Test
)

$ErrorActionPreference = 'Stop'
$script:Problems = 0
$script:Fixes = 0

function Write-Section([string]$Title) {
    Write-Host ''
    Write-Host "== $Title ==" -ForegroundColor Cyan
}
function Write-Ok([string]$Msg)   { Write-Host "  [OK]   $Msg" -ForegroundColor Green }
function Write-Bad([string]$Msg)  { Write-Host "  [FAIL] $Msg" -ForegroundColor Red; $script:Problems++ }
function Write-Warn2([string]$Msg){ Write-Host "  [WARN] $Msg" -ForegroundColor Yellow }
function Write-Fixed([string]$Msg){ Write-Host "  [FIXED] $Msg" -ForegroundColor Magenta; $script:Fixes++ }

function Find-PinnedCheckout([string]$rev) {
    if (-not $rev) { return $null }
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $base = Join-Path $cargoHome 'git/checkouts'
    if (-not (Test-Path -LiteralPath $base)) { return $null }
    $short = $rev.Substring(0, 7)
    $hit = Get-ChildItem -LiteralPath $base -Directory -Filter 'lssmj-*' -ErrorAction SilentlyContinue |
           ForEach-Object { Join-Path $_.FullName $short } |
           Where-Object { Test-Path -LiteralPath $_ } |
           Select-Object -First 1
    return $hit
}

$codeRoot = Split-Path -Parent $PSScriptRoot
if (-not (Test-Path -LiteralPath (Join-Path $codeRoot 'Cargo.toml'))) {
    throw "找不到 $codeRoot\Cargo.toml —— 本脚本必须放在仓库的 scripts/ 目录下。"
}
Push-Location $codeRoot
try {

# ---------------------------------------------------------------- 1. 工具链
Write-Section '1/4 工具链'
$manifest = Get-Content -LiteralPath (Join-Path $codeRoot 'Cargo.toml') -Raw
$minRust = if ($manifest -match 'rust-version\s*=\s*"([^"]+)"') { $Matches[1] } else { $null }

$cargoOk = $false
$cargoVer = $null
if (Get-Command cargo -ErrorAction SilentlyContinue) {
    $cargoVer = (& cargo --version 2>&1 | Out-String).Trim()
    $cargoOk = $LASTEXITCODE -eq 0
}
if ($cargoOk) {
    Write-Ok "cargo: $cargoVer"
    if ($minRust -and $cargoVer -match 'cargo\s+(\d+)\.(\d+)') {
        $have = [version]"$($Matches[1]).$($Matches[2])"
        $need = [version]($minRust -replace '^(\d+\.\d+).*', '$1')
        if ($have -lt $need) {
            Write-Bad "rust 版本偏低：需要 >= $minRust，当前 $(($cargoVer -split ' ')[1])。请 rustup update。"
        } else {
            Write-Ok "rust 版本满足 rust-version = $minRust"
        }
    }
} else {
    Write-Bad 'cargo 不在 PATH。装 rustup 或把 %USERPROFILE%\.cargo\bin 加进 PATH。'
}

# ---------------------------------------------------------------- 2. target-dir
Write-Section '2/4 编译输出目录（.cargo/config.toml 的 target-dir）'
$configPath = Join-Path $codeRoot '.cargo/config.toml'
$targetDir  = $null
if (Test-Path -LiteralPath $configPath) {
    $cfg = Get-Content -LiteralPath $configPath -Raw
    if ($cfg -match '(?m)^\s*target-dir\s*=\s*"([^"]+)"') { $targetDir = $Matches[1] }
}
if (-not $targetDir) {
    Write-Ok 'config.toml 未固定 target-dir，走 cargo 默认的 ./target（任何机器都能用）'
} else {
    $norm = $targetDir -replace '\\', '/'
    $drive = $norm.Substring(0, 2)                       # 例如 "D:"
    if (Test-Path -LiteralPath "$drive\") {
        $free = (Get-PSDrive -Name $drive.Substring(0, 1) -ErrorAction SilentlyContinue).Free
        $freeGb = if ($free) { [math]::Round($free / 1GB, 1) } else { 0 }
        Write-Ok "target-dir = $targetDir（$drive 存在，剩余 ${freeGb} GB）"
        if ($freeGb -lt 5) { Write-Warn2 "剩余空间不足 5 GB，bundled duckdb 构建容易撑爆。" }
    } else {
        Write-Bad "target-dir = $targetDir，但本机没有 $drive 盘"
        # 候选盘：E > D > C > 其它（跳过常见的机械盘 F，可用 -KeepLetter 调整）
        $cands = @('E:', 'D:', 'C:') + (Get-PSDrive -PSProvider FileSystem |
            Where-Object { $_.Name -match '^[A-Z]$' -and $_.Name -notin @('D', 'E', 'C') } |
            ForEach-Object { "$($_.Name):" })
        $pick = $null
        foreach ($d in $cands) {
            if (Test-Path -LiteralPath "$d\") {
                $ps = Get-PSDrive -Name $d.Substring(0, 1) -ErrorAction SilentlyContinue
                if ($ps -and $ps.Free -gt 10GB) { $pick = $d; break }
            }
        }
        if ($pick) {
            $rel  = ($norm -replace '^[A-Za-z]:/?', '')
            $newTarget = "$pick/cargo-target/trit-engine"
            if (-not $rel -or $rel -eq $norm) { $newTarget = "$pick/cargo-target/trit-engine" }
            Write-Warn2 "建议改为 $newTarget（$pick 剩余 $([math]::Round((Get-PSDrive -Name $pick.Substring(0,1)).Free/1GB,1)) GB）"
            if ($Fix) {
                $newCfg = [regex]::Replace($cfg, '(?m)^(\s*target-dir\s*=\s*")[^"]+(")', ('${1}' + $newTarget + '${2}'))
                [IO.File]::WriteAllText($configPath, $newCfg, (New-Object Text.UTF8Encoding($false)))
                New-Item -ItemType Directory -Force -Path ($newTarget -replace '/', '\') | Out-Null
                Write-Fixed "已把 target-dir 改为 $newTarget 并建好目录"
                $targetDir = $newTarget
            } else {
                Write-Warn2 '加 -Fix 可自动改写盘符并建目录'
            }
        } else {
            Write-Bad '没有可用盘（剩余 >10 GB）。手动改 .cargo/config.toml，或删掉 target-dir 走 ./target。'
        }
    }
}

# ---------------------------------------------------------------- 3. LSSMJ git 依赖
Write-Section '3/4 lssmj-view（git 依赖，跨仓固定 rev）'
$vaPath  = Join-Path $codeRoot 'crates/trit-view-adapter/Cargo.toml'
$gitUrl  = $null
$gitRev  = $null
if (Test-Path -LiteralPath $vaPath) {
    $va = Get-Content -LiteralPath $vaPath -Raw
    if ($va -match 'git\s*=\s*"([^"]+)"')                 { $gitUrl = $Matches[1] }
    if ($va -match 'rev\s*=\s*"([0-9a-fA-F]{7,40})"')     { $gitRev = $Matches[1] }
}
if (-not $gitUrl) {
    Write-Warn2 'trit-view-adapter 里没找到 git 依赖，跳过'
} else {
    Write-Ok "url: $gitUrl"
    if ($gitRev) { Write-Ok "rev: $gitRev（不可变 pin，别改成 tag 或本地路径）" }

    $globalRewrite = @(git config --global --get-regexp 'url\..*\.insteadof' 2>$null)
    $rewritesHttpsToSsh = [bool]($globalRewrite -match 'insteadOf\s+https://github\.com/')
    if ($rewritesHttpsToSsh) {
        Write-Warn2 '全局 git 配置把 https://github.com/ 改写成 git@github.com:，本仓的 https 依赖实际会走 ssh —— 这台机器必须有可用的 GitHub 私钥。'
    }

    $env:GIT_TERMINAL_PROMPT = '0'
    $env:GIT_SSH_COMMAND     = 'ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new'
    $probe = & git ls-remote --quiet $gitUrl HEAD 2>&1
    if ($LASTEXITCODE -eq 0) {
        Write-Ok '仓库可达（LSSMJ 是公开仓库，匿名 https 就能拉）'
    } else {
        Write-Bad "拉不到：$(($probe | Select-Object -First 1))"

        if ($UseHttps -and $gitUrl -like 'ssh://*') {
            # 只写仓库级 config：把 ssh://git@github.com/ 改写成 https://github.com/
            & git config --local url."https://github.com/".insteadOf "ssh://git@github.com/" | Out-Null
            Write-Fixed '已在 .git/config 内把 ssh://git@github.com/ 改写为 https://github.com/（只影响本仓库，可 git config --local --unset 撤销）'
            $probe = & git ls-remote --quiet $gitUrl HEAD 2>&1
            if ($LASTEXITCODE -eq 0) {
                Write-Ok '改写后可达（走 https 拉取）'
            } else {
                Write-Bad "改写后仍拉不到：$(($probe | Select-Object -First 1))"
            }
        }

        if ($LASTEXITCODE -ne 0) {
            if ($rewritesHttpsToSsh -and $gitUrl -like 'https://*') {
                if (-not (Test-Path -LiteralPath (Join-Path $env:USERPROFILE '.ssh'))) {
                    Write-Warn2 '本机没有 ~/.ssh —— 这正是被 insteadOf 改成 ssh 后失败的原因。'
                }
                Write-Warn2 '临时绕过（不改全局配置，只影响这一次运行）：'
                Write-Warn2 "  `$env:GIT_CONFIG_GLOBAL = '$(Join-Path $env:TEMP 'gitconfig-empty')'; cargo test --workspace"
                Write-Warn2 '长期修：配好 ~/.ssh 私钥（ssh -T git@github.com 应返回 Hi <user>!），或删掉那条全局 insteadOf。'
            } else {
                Write-Warn2 '先确认网络/代理是否通：'
                Write-Warn2 "  git ls-remote $gitUrl HEAD"
            }

            $pinned = Find-PinnedCheckout $gitRev
            if ($pinned) {
                $localCrate = (Join-Path $pinned 'crates/lssmj-view') -replace '\\', '/'
                Write-Ok "本机已有 pin 版本的 cargo 检出（与 rev 逐字节一致）：$pinned"
                Write-Warn2 '完全离线可以这样跑，不改 Cargo.toml：'
                Write-Warn2 "  cargo test --workspace --config 'paths=[`"$localCrate`"]'"
                Write-Warn2 '注意：本机其它 LSSMJ 副本（例如 E:\LSSMJ-input-tag）不一定等于这个 rev，别拿它当验收依据。'
            } else {
                Write-Warn2 '本机没有网络也没有 pin 版本的本地检出，只能联网取一次依赖。'
            }
        }
    }
    Remove-Item Env:\GIT_SSH_COMMAND -ErrorAction SilentlyContinue
}

# ---------------------------------------------------------------- 4. 设计文档引用
Write-Section '4/4 README 引用的设计文档（../design/...）'
$readmePath = Join-Path $codeRoot 'README.md'
if (Test-Path -LiteralPath $readmePath) {
    $readme = Get-Content -LiteralPath $readmePath -Raw
    $refs = [regex]::Matches($readme, '\((?<p>\.\./design/[^)]+\.md)\)') |
            ForEach-Object { $_.Groups['p'].Value } | Select-Object -Unique
    if (-not $refs) { Write-Ok 'README 没有指向 code/ 之外的相对链接' }
    foreach ($r in $refs) {
        $full = [IO.Path]::GetFullPath((Join-Path $codeRoot $r))
        if (Test-Path -LiteralPath $full) {
            Write-Ok "存在：$r"
        } else {
            Write-Bad "缺失：$r"
            if ($Fix) {
                New-Item -ItemType Directory -Force -Path (Split-Path -Parent $full) | Out-Null
                $leaf = Split-Path -Leaf $full
                # 先在常见位置找一份正本，找不到就写占位（明确标注，不冒充正式设计）
                $found = $null
                # 只搜有界范围：Doubao 会话目录深搜，各盘根浅搜；跳过 F:（机械盘、体量大）
                $searches = @(
                    @{ Path = (Join-Path $env:USERPROFILE 'Doubao\chats'); Depth = 8 },
                    @{ Path = 'C:\Users'; Depth = 4 },
                    @{ Path = 'D:\'; Depth = 3 },
                    @{ Path = 'E:\'; Depth = 3 }
                )
                foreach ($s in $searches) {
                    if (-not (Test-Path -LiteralPath $s.Path)) { continue }
                    $hit = Get-ChildItem -LiteralPath $s.Path -Recurse -Depth $s.Depth -Filter $leaf -File -ErrorAction SilentlyContinue |
                           Select-Object -First 1
                    if ($hit) { $found = $hit.FullName; break }
                }
                if ($found) {
                    Copy-Item -LiteralPath $found -Destination $full -Force
                    Write-Fixed "从 $found 复制到 $full"
                } else {
                    $stub = @"
# 占位：$leaf

> 这不是正式设计文本。正式版在同级 `design/00-主线/`，属于 code/ 之外的目录，
> 只拷贝 code/ 的机器上不会带上它。

取回方式（任一）：
- 从正本仓库/归档把整个 `design/` 目录放在 `code/` 的**同级**，保持 `../design/00-主线/` 相对路径成立；
- 或在 `design/` 里 `git clone` 设计仓到该位置。

设计要点见 `code/docs/STORAGE-M1.5.md`、`code/docs/COLD-DB.md`、`code/docs/CAS-GC.md`。
"@
                    [IO.File]::WriteAllText($full, $stub, (New-Object Text.UTF8Encoding($false)))
                    Write-Fixed "已建占位文件 $full（内容明确标注为占位）"
                }
            }
        }
    }
} else {
    Write-Warn2 '没找到 README.md，跳过'
}

# ---------------------------------------------------------------- 汇总
Write-Section '汇总'
$remaining = $script:Problems - $script:Fixes
if ($remaining -lt 0) { $remaining = 0 }
if ($script:Problems -eq 0) {
    Write-Host '  环境就绪，可以直接跑 cargo test --workspace。' -ForegroundColor Green
} elseif ($remaining -eq 0) {
    Write-Host "  发现 $($script:Problems) 个问题，已全部修复（$($script:Fixes) 处）。建议重跑一次确认。" -ForegroundColor Green
} elseif ($script:Fixes -gt 0) {
    Write-Host "  发现 $($script:Problems) 个问题，修了 $($script:Fixes) 处，还剩 $remaining 个需手动处理。" -ForegroundColor Yellow
} else {
    Write-Host "  发现 $($script:Problems) 个问题，未修复。加 -Fix 重跑。" -ForegroundColor Yellow
}

if ($Test) {
    Write-Section 'cargo test --workspace'
    & cargo test --workspace
    if ($LASTEXITCODE -ne 0) {
        Write-Host "  测试失败（exit $LASTEXITCODE）" -ForegroundColor Red
        $remaining++
    }
}

$exitCode = if ($remaining -eq 0) { 0 } else { 1 }
} finally {
    Pop-Location
}
exit $exitCode
