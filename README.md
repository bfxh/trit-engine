# TRIT Engine · Rust 游戏世界模拟引擎

**给定一组玩家输入，下一步世界会变成什么样？** TRIT Engine 负责推进时间、更新角色和物体的位置、处理碰撞，并保存可以回放的世界状态。可以只跑模拟，也可以把一帧的数据交给前端画出来。

[先跑示例](#先跑示例) · [找模块](#从输入到画面) · [存档与渲染](#渲染与存储) · [文档索引](docs/README.md) · [各版本实测](MILESTONES.md)

## 先跑示例

安装 Rust 1.101 或更高版本，在仓库根目录运行。下面两个例子都可以在终端里观察结果。

```bash
cargo run -p trit-headless
```

[坐标演示](crates/trit-headless/src/main.rs)建出行星、地表与飞船的坐标关系。留意 `preserved=true`：切换局部原点后，物体相对原点的数值变了，它在世界里的位置没动。

```bash
cargo run --release -p trit-game --example player_demo
```

[角色演示](crates/trit-game/examples/player_demo.rs)让一个方盒落地、撞墙、跳跃、上台阶和蹲下。关掉渲染后，观察角色逻辑是否还在继续。想做游戏控制器，从这个例子入手比通读所有模块更快。

## 从输入到画面

| 你想知道什么 | 看哪个模块 |
| --- | --- |
| 按键怎样变成这一帧的操作？ | `trit-input` 整理输入，`trit-game` 解释角色动作。 |
| 角色撞墙后停在哪里？ | `trit-sim` 计算运动和碰撞响应，`trit-world` 保存物体与区域状态。 |
| 暂停和关闭画面有什么区别？ | `trit-runtime` 控制帧循环。`Paused` 冻结世界；`Headless` 继续推进模拟，不提交画面。 |
| 前端能读到什么？ | `trit-view-adapter` 提供视图数据；前端不直接修改模拟结果。 |
| 退出后怎么恢复？ | `trit-store` 管理快照和变更日志。 |

### 坐标系、区域和时间

一艘飞船载着玩家绕行星飞行。**坐标系**回答“玩家站在船里的哪里”：相对船舱没动，不代表相对行星没动。**区域**回答“这片空间现在要模拟到什么程度”：玩家所在的船舱和远处区域可以采用不同的更新等级。

**Tick** 是世界推进一步，**帧**是前端组织一次显示。若模拟频率是 60 Hz，走 3 步就是 0.05 秒，和画面刷了几次无关。世界位置用整数毫米保存；画面先算物体相对相机的距离，再换成浮点米，避免把天文尺度的绝对坐标直接交给单精度计算。

## 渲染与存储

生产渲染由上层对接 [gpulib](https://github.com/bfxh/gpulib) 的原生 Vulkan（`ash`）路线。本仓不提供生产渲染器，不使用 OpenGL 或 wgpu 作为产品渲染后端。`trit-swrast` 只用来核对帧输出，LSSMJ 的资产导入也不负责画面呈现。具体分工见 [AGENTS.md](AGENTS.md) 和[依赖检查](scripts/check-render-boundary.ps1)。

**快照**保存某一刻的状态，**日志**按顺序记录变化。恢复时从快照开始，只需重放之后的记录。读写世界状态看 [trit-store](docs/STORAGE-M1.5.md)，查多区域回放性能看[复测方法](docs/MULTI-ZONE-BENCH.md)。需要通用数据库时按需依赖 [trit-db](https://github.com/bfxh/trit-db)，不复制它的源码。

## 按问题查细节

- 排查一帧为什么慢：[输入到显示的延迟](docs/LATENCY.md) · [怎么判断性能回退](docs/NOISE-STABILITY.md)
- 排查存档与并发问题：[快照格式](docs/SNAPSHOTS.md) · [区域写锁](docs/ZONE-LOCK.md) · [分块回收](docs/CAS-GC.md) · [冷存储](docs/COLD-DB.md)
- 检查高速物体是否穿墙：[独立扫描器 trit-scan](https://github.com/bfxh/trit-scan)，可在引擎外分析运动轨迹。
- 查布料、蒙皮、场景、网络和导入器的演进：[版本记录](MILESTONES.md) · [质量检查](docs/QUALITY.md)

## 演示中的关键结果

```text
Terra 世界位置                 149597870700000 mm（1 AU）
Terra.Surface 世界近似         (149595987940763, 6086448772, 0) mm
ship 点 (100,0,0)              -> zone:6 ship.cabin（同帧更深区域胜出）
origin rebase                  landing 世界坐标 before == after，preserved=true
相机相对渲染                   [9.819, 3.610, 0.500] m
3 ticks @ 60 Hz                0.050000 s
```

## 分层（谁可以知道谁）

框架是"只能向下依赖"，跨层只有一个数据结构（`SceneFrame`）。依赖图、每层职责、四条规定、状态机迁移表
都在 [`docs/LAYERS.md`](docs/LAYERS.md)，并有两条测试守着：`crates/trit-runtime/tests/layers.rs` 解析每个
`Cargo.toml` 比对允许的边，再扫源码禁止越层命名——渲染器里出现 `Sim`、求解器里出现 `SceneFrame`，构建就失败。

| 层 | crate | 一句话 |
| --- | --- | --- |
| L0 | `trit-kernel` · `trit-latency` · `trit-sched` | 坐标系、计时、平台（唯一 FFI） |
| L1 | `trit-spatial` · `trit-view-adapter` · `trit-input` | 几何与空间；快照与 backend 契约；输入帧与折叠 |
| L2 | `trit-sim` · `trit-world` | body 表、扫掠响应、动量交换；zone/静态体/每 tick 网格 |
| L3 | `trit-runtime` · `trit-game` · `trit-check` · `trit-store` | 帧循环与状态机（输入可从 backend 或调用方来，世界可由循环拥有）；玩家规则（预 tick 写速度）；场景体检；持久化 |
| L4 | `trit-swrast` | 把 `SceneFrame` 变成像素 |

状态机（M1.61）把"这一帧该不该发生"变成迁移表：`Boot → Running ⇄ Paused`、`Running ⇄ Headless`、
任意 → `Shutdown`（终态）。`Paused` 冻结世界且不提交（实测 **5 ns/帧**），`Headless` 照跑逻辑零提交，
非法迁移返回 `TransitionError` 而不是静默吞掉（§5.39、`--example state_demo`）。

## 内核不变量

1. **世界是整数毫米。** 权威位置不做 `f32` 累加；跨 1 AU、跨行星、跨星系都不丢精度。
2. **局部可以浮点。** 物理/动画在自己帧内用 `f64` 米，离开帧边界必须回到权威坐标。
3. **渲染是相机相对。** 先做 `i64` 减法，再转 `f32` 米；不是把世界坐标直接塞进 `f32`。
4. **重基不是移动世界。** `rebase_origin(delta)` 的 `delta` 在父帧坐标中；直接子帧补偿 `-R_frame⁻¹ · delta`，后代通过帧树自动保持世界位置。
5. **区域是模拟/权威范围。** 区域不是加载画面；`Active / Background / Dormant / Abstract` 是模拟等级，不是渲染开关。
6. **时间是 tick。** `WorldTime` 不读墙钟；同样 tick 序列得到同样时间。
7. **错误显式。** 帧/区域不存在、循环、溢出、非有限变换都返回 `KernelError`，不静默修正。

## 目录

```text
trit-engine/
├─ Cargo.toml
├─ .gitattributes         # 仓库换行唯一真源：LF，只有 *.ps1/*.bat 是 CRLF
├─ .editorconfig
├─ crates/
│  ├─ trit-kernel/        # 无渲染、无 IO 的纯内核
│  ├─ trit-store/         # Journal + 协调器 + 共享 reader + Snapshot v3 + CAS/GC + 冷层 catalog + 基准
│  ├─ trit-view-adapter/  # D-03 v0：引擎→视图契约适配器 + 晚锁存 + 旋转 warp + HashBackend golden case
│  ├─ trit-latency/       # 六段延迟 marker、环形缓冲、p50/p90/p99 报告与 PresentPolicy
│  ├─ trit-input/         # 设备输入层：InputFrame（含 held 键状态）/ QueueInput + Record/Replay（文本录制，可重放）
│  ├─ trit-runtime/       # 游戏帧循环：tick → 快照 → 晚锁存 → 提交 → 出报告；拥有多场景/关卡包/内建相机跟随（--example runtime_demo、collision_demo、spaces_demo、state_demo、input_demo、world_demo、world_health_demo）
│  ├─ trit-game/          # 玩家规则：预 tick 写速度、走/跑/蹲、台阶与坡道、落地查询（--example player_demo）
│  ├─ trit-swrast/        # 参考软件光栅化器 + 渲染线程：SceneFrame 进、真像素出（--example render_demo / render_thread_demo / camera_lag_demo / capsule_platform_demo）
│  ├─ trit-check/         # 只看位置的场景检查：十三项（含关卡几何、越界、相机与卡住）+ 多场景（--example health_demo / scene_demo / wall_demo / door_sweep_demo / platform_demo / stuck_demo / scene_set_demo）
│  ├─ trit-spatial/       # 零依赖几何与空间：Aabb/Grid/Frustum/Ray/sweep（--example spatial_demo / sweep_demo）
│  ├─ trit-sim/           # 动力学层：move_and_slide（可带碰撞层）/ Sim / 动量交换（--example swept_demo / push_demo / slide_demo）
│  ├─ trit-world/         # 世界：zone（场景）/ body / 静态体（盒或胶囊，可分层、可设滚动抓地、任意方向切向接触）/ 触发器 / 边界 / 平台（盒或胶囊，可设侧向摩擦与滚动抓地）/ 每 tick 重建的网格 / 形状感知扫掠 / 场景文本存档 v10 / 关卡包 manifest v2 与事务保存（--example scene_file_demo、level_pack_demo）
│  └─ trit-headless/      # 坐标/区域验收演示 + 回归测试
├─ lean/                  # Lean 4 模型与证明
├─ scripts/dev-env.ps1    # 环境自检/修复：盘符、target-dir、git 依赖、设计文档链
├─ docs/
│  ├─ README.md           # docs 索引：哪份文档回答什么问题
│  ├─ M0.md               # 验收记录、失败修复、边界
│  ├─ STORAGE-M1.5.md     # Journal / CommitCoordinator 总设计
│  ├─ ZONE-LOCK.md        # writer.lock + 共享 reader
│  ├─ SNAPSHOTS.md        # 文件快照格式（v1/v2 兼容 / v3 envelope）
│  ├─ CAS-GC.md           # CAS 分块、manifest、dry-run GC 与基准
│  ├─ COLD-DB.md          # 冷层 SQLite / DuckDB catalog 与 DB adapter 边界
│  ├─ LAYERS.md           # 分层：依赖图、每种 crate 的职责、状态机与两条守门测试
│  ├─ LATENCY.md          # 镜头延迟六段预算、marker 定义、M1.16–M1.82 落地与验收
│  ├─ NOISE-STABILITY.md  # 噪声稳定性：判断规则与领域映射（跨项目参考，非特性）
│  ├─ MULTI-ZONE-BENCH.md # 多 Zone / 1M 回放基准
│  ├─ journal-bench-raw.txt
│  ├─ commit-bench-raw.txt
│  ├─ cas-bench-raw.txt
│  └─ zone-replay-bench-raw.txt
└─ .github/workflows/ci.yml
```

## 环境自检（换机器先跑这个）

这台机器之外有三样东西是机器相关的，换机后 `cargo test --workspace` 常直接报错。一条命令体检并修复：

```powershell
pwsh -File scripts/dev-env.ps1        # 只体检
pwsh -File scripts/dev-env.ps1 -Fix   # 顺带修：盘符、目录、缺失文档
pwsh -File scripts/dev-env.ps1 -Fix -Test
```

它检查四件事：

| 检查 | 典型故障 | 处理 |
|---|---|---|
| `cargo` / `rustc` 版本 | 低于 `rust-version = 1.101` | `rustup update` |
| `.cargo/config.toml` 的 `target-dir` | 换机后 target-dir 指向的盘不存在，报「系统找不到指定的路径」 | `-Fix` 选一个剩余 > 10 GB 的盘改写并建目录 |
| `lssmj-view` 的 git 依赖 | 网络不通；或全局 `insteadOf` 把 https 改写成 ssh 而这台机器没配私钥 | 见下 |
| README 引用的 `../design/...` | 只拷了 `code/`，同级的 `design/` 没带上 | `-Fix` 从常见位置复制正本，找不到就建明确标注的占位 |

**lssmj-view 拉不到时：**

LSSMJ 是**公开仓库**，依赖走 `https://github.com/bfxh/LSSMJ.git`，匿名可拉 —— 不需要 SSH 私钥、host key 或 deploy key。所以拉不到基本只有两种原因：

1. 网络问题：`git ls-remote https://github.com/bfxh/LSSMJ.git HEAD` 是否通。
2. 本机全局配了 `url."git@github.com:".insteadOf = https://github.com/`，git 会把 https 地址改写成 ssh，于是变成要私钥。两种处理：配好 `~/.ssh` 私钥（`ssh -T git@github.com` 能返回 `Hi <user>!`），或临时用一个空全局配置跑一次：
   `$env:GIT_CONFIG_GLOBAL = <空文件路径>; cargo test --workspace`

**完全离线**（不改 `Cargo.toml`，也不需要网络）：

```powershell
cargo test --workspace --config 'paths=["E:/LSSMJ-input-tag/crates/lssmj-view"]'
```

`paths` 只在本次命令生效；`Cargo.toml` 里的 `rev = 9423e0a` 仍是唯一事实源，别换成路径或 tag。离线覆盖只有在本地检出内容等于该 rev 时才可信（本机的 `E:\LSSMJ-input-tag` 与 pin 并不一致，只适合临时排查）。

`.cargo/config.toml` 已固定 `[net] git-fetch-with-cli = true`，让 cargo 走系统 git，`~/.ssh/config`、`known_hosts`、凭据助手、`insteadOf` 才会生效。

## 运行

Windows PowerShell（在仓库根目录执行）：

```powershell
cargo test --workspace
cargo test --workspace --features trit-store/sqlite
cargo test -p trit-store --features duckdb --test cold_duckdb
# PostgreSQL 要真服务器；没服务器这 5 个测试只报 ignored（故意不假绿）
# 需要 PostgreSQL 的测试请先用自己的测试库配置 TRIT_PG_URL
cargo test -p trit-store --features postgres --test cold_postgres -- --ignored
cargo run  -p trit-store --features postgres,sqlite --release --example cold_pg_bench
cargo run  -p trit-game --release --example player_demo
cargo run  -p trit-headless
cargo run  -p trit-store --release --example journal_bench
cargo run  -p trit-store --release --example commit_bench
cargo run  -p trit-store --release --example cas_bench
cargo run  -p trit-store --release --example zone_replay_bench
```

> bundled DuckDB 会编译大量 C++ 源。16 GiB 内存的 Windows 机器请使用 `cargo test -j 2 ...`，并把 `TMP`/`TEMP` 指到有空间的 SSD；不要用默认 24 并发。

Lean：

```powershell
$env:Path = "C:\Users\<you>\.elan\bin;" + $env:Path
Push-Location .\lean
lake build
Pop-Location
```

