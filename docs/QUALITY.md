# 质量基线：golden、迁移、确定性 fuzz、真实 libFuzzer、soak 与性能预算

一句话：**公开数据格式的规范输出被 golden fixture 逐字节冻结；v1 冻结基线对两个已升级到 v2 的家族（`RuntimeCheckpoint`/`SceneRuntimeSave`）仍然可读并自动升级；每个解析器都被固定种子的变异、真实 `cargo-fuzz`/libFuzzer 目标与 10k 实体/高丢包 soak 反复砸；性能预算只拦灾难性回归；版本迁移只有一个入口，未知/未来版本明确拒绝。**

实现与测试分布：

| 位置 | 内容 |
| --- | --- |
| `crates/trit-qa/src/migration.rs` | 12 个格式家族的识别、版本检查、文本/二进制迁移（v1 冻结基线；checkpoint / save 已升 v2，v1 → v2 自动升级） |
| `crates/trit-qa/src/bench.rs` | 8 个确定性基准工作负载、`BenchReport`、预算评估 |
| `crates/trit-qa/examples/quality_bench.rs` | 可复跑基准入口（`--enforce-budget` 超预算非零退出） |
| `crates/trit-qa/tests/fixtures/` | 14 个 golden fixture（11 个文本 + 3 个二进制/容器；含冻结的历史 v1 与当前 v2） |
| `crates/trit-qa/tests/common/mod.rs` | fixture 生成构建器（真实 API）+ RAII 临时目录 |
| `crates/trit-qa/tests/golden.rs` | golden 兼容基线（当前版本逐字节 + v1 历史容器迁移/加载） |
| `crates/trit-qa/tests/migration.rs` | 迁移、版本拒绝、容器校验、v1 → v2 与 v2 恒等 |
| `crates/trit-qa/tests/fuzz_properties.rs` | 确定性变异 fuzz + 随机生成器属性 |
| `crates/trit-qa/tests/bench_smoke.rs` | 基准结构、输出格式、预算逻辑冒烟 |
| `crates/trit-qa/tests/soak.rs` | 10k 实体场景/索引；最大 4096 实体复制快照 delta；31% 丢包 200 消息可靠 UDP soak |
| `crates/trit-netsvc/tests/fuzz_wire.rs` | 场景 wire 帧 + `TRITNCD1` 载荷确定性变异 fuzz |
| `crates/trit-netsvc/tests/{soak,scene_advanced,scene_udp_nat,headless_server}.rs` | 2 客户端重连/租约 soak；AOI/带宽/校验器/录制/命令预测/UDP；NAT 中继；无头服务端二进制 |
| `50-app/trit-cook-lssmj/tests/fuzz_bridge.rs` | cooked 图 / PNG / GLB / `TRITIMP1` 外部导入协议变异 fuzz |
| `fuzz/` | 真实 `cargo-fuzz`/libFuzzer 目标：`scene_text`、`anim_text`、`wire_frames`、`data_containers`、`assets_cook` + 种子语料 |
| `scripts/quality.ps1` | Windows 本地一键质量门（fmt / clippy / trit-qa tests+soak / netsvc soak / release bench） |
| `.github/workflows/ci.yml` | Linux + Windows + macOS + Quality（含真实 libFuzzer smoke）+ Lean |

`trit-qa` 的测试不硬编码盘符：临时文件只写 `std::env::temp_dir()` 下的唯一目录并 RAII 删除；`E:/cargo-target/trit-engine` 与 `D:/tmp` 只是 Windows 本地 `scripts/quality.ps1` 的默认值。

## 1. 格式家族与版本

`v1` 是**第一个冻结基线**：没有历史 `v0` 公共格式，代码与测试都不伪造旧格式。`RuntimeCheckpoint` 与 `SceneRuntimeSave` 现在是 **v2**（新增 `system_states` 与 `checkpoint_version` 字段），v1 仍然可读并由迁移升级到 v2；其余 10 个家族仍为 v1。

| `FormatFamily` | header / magic | 编码 | 当前版本 | 当前 golden fixture |
| --- | --- | --- | --- | --- |
| `Scene` | `trit-scene` | 文本 | 1 | `scene_v1.scene` |
| `Prefab` | `trit-prefab` | 文本 | 1 | `prefab_v1.prefab` |
| `PrefabLibrary` | `trit-prefab-lib` | 文本 | 1 | `prefab_lib_v1.prefablib` |
| `ComponentSchema` | `trit-component-schema` | 文本 | 1 | `schema_v1.schema` |
| `SceneDiff` | `trit-scene-diff` | 文本 | 1 | `scene_diff_v1.diff` |
| `AnimClip` | `trit-anim-clip` | 文本 | 1 | `anim_clip_v1.anim` |
| `CookProject` | `trit-cook-project` | 文本 | 1 | `cook_project_v1.project` |
| `CookManifest` | `trit-cook-manifest` | 文本 | 1 | `cook_manifest_v1.manifest` |
| `CookBundle` | `trit-cook-bundle` | 文本 | 1 | `cook_bundle_v1.bundle` |
| `RuntimeCheckpoint` | `trit-scene-runtime-checkpoint` | 文本 | 2（v1 可读） | `runtime_checkpoint_v2.checkpoint`（历史：`runtime_checkpoint_v1.checkpoint`） |
| `SceneRuntimeSave` | `TRITRUNTIMESAVE` | 文本容器 | 2（v1 可读） | `runtime_save_v2.runtime.sav`（历史：`runtime_save_v1.runtime.sav`） |
| `SceneReplayRuntime` | `TRITSCENERTREPLAY` + `u32` LE | 二进制 | 1 | `runtime_replay_v1.bin` |

文本格式首行是 `<header> <version>`（LF 结尾，无 `\r`）；`SceneReplayRuntime` 是 17 字节 magic 后跟小端 `u32` 版本。`supported_families()` 返回 12 个家族；`current_version(family)` 对 `RuntimeCheckpoint`/`SceneRuntimeSave` 返回 `2`，其余返回 `1`；`max_bytes(family)` 返回各家族大小上限（取自各 crate 的公开常量）。

## 2. 迁移策略（`trit_qa::migration`）

- `detect(bytes) -> Option<DetectedFormat>` / `detect_format(bytes) -> Option<FormatVersion>`：只按精确 header/magic 识别。文本版本 token 必须是规范十进制 `u32`（纯数字、无前导零、无正负号、不溢出）；未知 header、截断、`\r`、多余 token、非 UTF-8 一律 `None`。**非当前版本的已知家族仍会返回**（例如 `trit-scene 2` → `Scene@2`、`trit-scene-runtime-checkpoint 1` → `RuntimeCheckpoint@1`），这样迁移才能报出精确错误。
- `migrate_text(text) -> Result<MigratedText, MigrationError>`（文本家族，含 `TRITRUNTIMESAVE` 文本容器）：
  1. 识别家族/版本；不认识的 header → `UnknownFormat`。
  2. 版本 > 当前 → `FutureVersion { family, found }`；其他不支持的版本（如 `0`）→ `UnsupportedVersion { family, found, supported }`。每个家族接受 `1..=current_version`。
  3. 升级：
     - `RuntimeCheckpoint` v1：`SceneRuntimeCheckpoint::from_text` 解析后用 `try_to_text_v2` 输出规范 v2 文本（即使没有 system states 也写 `system_states 0`）；v2：`from_text` 后用 `try_to_text` 规范化并保持 v2。
     - `SceneRuntimeSave` v1/v2：在内存中调用 `trit_save::migrate_runtime_save_container` 完整校验魔数、版本、body digest、payload digest、slot/generation 元数据、`checkpoint_version` 与内嵌 checkpoint，再重编码为规范 `TRITRUNTIMESAVE 2` 容器（v1 payload 升级为 v2 文本，digest 重算）；不触碰文件系统。
     - 其余家族：v1 是冻结基线，升级等价于规范化——用所属 crate 的公开严格解析器 `from_text` 解析，再用 `try_to_text` 输出规范文本；随后对规范输出再解析、再序列化一次，两次不一致报 `Parse`。
  4. 结果 `MigratedText { family, from_version, to_version, text, migrated }`；`migrated = from_version != to_version || canonical != 输入`。规范当前版本输入字节不变、`migrated=false`；`scene`/`prefab`/`prefab-lib`/`schema`/`scene-diff`/`anim-clip` 的严格解析器接受缺少末尾换行的完整文档，迁移会补回换行并返回 `migrated=true`。`cook-project`/`cook-manifest`/`cook-bundle`/`runtime-checkpoint` 连末尾换行都必须是规范形式，否则 `Parse`。
  5. 严格解析器拒绝的输入（CRLF、空行、损坏记录、半截文档、语义冲突等）一律 `Parse(String)`，迁移不会"顺手修好"；超过 `max_bytes(family)` → `TooLarge`。
- `migrate_binary(bytes) -> Result<MigratedBinary, MigrationError>`（只接受 `SceneRuntimeSave` 与 `SceneReplayRuntime`）：
  - `SceneReplayRuntime`：先查 header 版本（未来/未知版本在解码前拒绝），再用 `SceneRuntimeReplay::from_bytes` 全量解码，然后 `to_bytes()` 重新编码做规范比对。规范 v1 字节不变、`migrated=false`。
  - `SceneRuntimeSave`：`migrate_runtime_save_container` 校验并升级/规范化容器；`from_version` 必须与 header 检测一致，`to_version` 必须为 2。
  - 文本家族传给 `migrate_binary`、或二进制 replay 传给 `migrate_text` → `Parse`（版本检查先于入口检查）。
- `MigrationError`：`UnknownFormat`、`UnsupportedVersion { family, found, supported }`、`FutureVersion { family, found }`、`Parse(String)`、`Io(io::Error)`、`TooLarge`；实现 `Display` / `Error::source`。
- **未来加 v3**：把 `current_version(family)` 改为 3，在 `upgrade_text`（或 `migrate_binary`）加 `(family, 2)` 升级分支；golden fixtures 保留 `*_v2.*`，新增 `*_v3.*`，迁移测试同时覆盖 `v2 -> v3` 与 `v3 -> v3`。

## 3. Golden 兼容基线（`tests/golden.rs` + `tests/fixtures/`）

每个当前版本 fixture 都由 `tests/common/mod.rs` 的 `golden_*` 构建器经真实公开 API 生成，测试同时断言：

1. **脚手架可复现**：`builder 输出 == fixture`（字节相等）。
2. **规范稳定**：`from_text/from_bytes(fixture)` 再 `to_text/to_bytes` 与 fixture 逐字节相同。
3. **迁移一致**：`detect_format` 识别为 `family@current_version`，`migrate_*` 返回原字节且 `migrated=false`。

14 个 fixture 文件：

| fixture | 覆盖内容 | 额外兼容检查 |
| --- | --- | --- |
| `scene_v1.scene` (1332 B) | 5 实体、深度 3 的层级、`name`/`transform`/`visible`、全部 8 种 `ComponentValue`、中文与转义 | 作为 `scene_diff_v1.diff` 的 base，以及 editor/merge 兼容测试输入 |
| `prefab_v1.prefab` (602 B) | 从 golden scene 捕获的 `player` 子树（2 实体） | `Prefab::instantiate` 到新场景 |
| `prefab_lib_v1.prefablib` (973 B) | 两个预制体（`crate_small`、`player rig 玩家`） | `PrefabLibrary::nest` 嵌套 |
| `schema_v1.schema` (645 B) | 3 个内置 schema + 6 种自定义 kind、边界/默认值/`required` | `validate_scene`（允许/不允许未知组件） |
| `scene_diff_v1.diff` (1779 B) | base 内嵌 scene；全部 `SceneOp` | `apply_patch` 精确得到目标 scene；冲突报 `DiffConflict` |
| `anim_clip_v1.anim` (978 B) | 全部 keyframe 值类型、6 种插值、中文与 markers | `validate`、首尾 `evaluate` 采样 |
| `cook_project_v1.project` (786 B) | 3 个资产（乱序输入、GUID 排序）、settings、deps、labels | `to_database` 与 `topological_order` |
| `cook_manifest_v1.manifest` (1004 B) | 3 条目、依赖链、单/多 artifact、版本 2 importer | 依赖闭包查询 |
| `cook_bundle_v1.bundle` (1177 B) | `GUID_C` 闭包（3 条目、4 blob、`total 2075`） | `bundle(&[GUID_C])` 重建相等 |
| `runtime_checkpoint_v1.checkpoint` (1073 B) | 冻结的历史 v1 checkpoint（无 `system_states`） | `from_text` 解析、`to_text` 字节不变；`migrate_text` 升级到 v2；恢复进同 fixed_dt runtime |
| `runtime_checkpoint_v2.checkpoint` (1089 B) | 当前版本：v2 文本（含 `system_states 0`） | 解析 → `to_text`/`to_text_v2` 字节不变；恢复后 `try_to_text_v2` 还原；`migrate_text` 恒等 |
| `runtime_replay_v1.bin` (1230 B) | `golden_runtime()` 继续录制 4 帧的 `TRITSCENERTREPLAY` v1 | `from_bytes → to_bytes` 字节相同；`play` 进同构 runtime `is_clean()` |
| `runtime_save_v1.runtime.sav` (1311 B) | 冻结的历史 `TRITRUNTIMESAVE 1` 容器（v1 payload） | `SceneRuntimeSaveLibrary` 从 slot 布局 `load_generation`/`load_into` 恢复；迁移到 v2 字节等于 `runtime_save_v2`；篡改 payload 报 `Corrupt` |
| `runtime_save_v2.runtime.sav` (1348 B) | 当前 `TRITRUNTIMESAVE 2` 容器（v2 payload、`checkpoint_version 2`） | 恒等迁移（text/binary）；`load_generation` 得到 v2 checkpoint；`load_into` 后 `try_to_text_v2` 一致 |

`TEXT_FIXTURES` / `BINARY_FIXTURES` 各家族一条当前版本 fixture（用于 fuzz/迁移表）；历史 v1 checkpoint/save 通过 `RUNTIME_CHECKPOINT_V1` / `RUNTIME_SAVE_V1` 单独保留测试。

### 如何更新 golden

```text
TRIT_QA_BLESS=1 cargo test -p trit-qa --test golden -- --ignored bless_golden_fixtures
```

- 只在**有意变更规范输出/格式**时 bless，并同时提升 `current_version` + 加迁移分支 + 更新本文档；`runtime_save_v1.runtime.sav` 是冻结的历史容器，bless 不会重写它。
- 更新后重新跑全量测试与迁移测试；若只是重构导致 fixture 变化而无格式变更，说明规范输出漂移了，应回退实现而不是 bless。
- 新增家族时：加 `FormatFamily` 变体、`FormatFamily::ALL`、`header()`/`name()`/`current_version`/`max_bytes`、`canonicalize_text` 分支、fixture 与 `common::golden_*` 构建器、`TEXT_FIXTURES`/`BINARY_FIXTURES`，并更新本文件表格。
- Windows 本地 bless 时显式指定构建盘：`CARGO_TARGET_DIR=E:/cargo-target/trit-engine`、`TMP=D:/tmp`、`TEMP=D:/tmp`、`CARGO_INCREMENTAL=0`。

## 4. Fuzz、属性测试与 soak

### 4.1 确定性变异与属性测试（`crates/trit-qa/tests/fuzz_properties.rs`）

随机源是 `trit_replay::DeterministicRng`（SplitMix64），固定 seed，跨平台逐位可复现；不引入 `rand`。

| 测试 | 迭代 | 断言 |
| --- | --- | --- |
| `text_parsers_survive_deterministic_mutations` | 10 当前文本 fixture × 240 变异 = 2400 | 不 panic；`Ok` 时规范输出可再次解析且字节稳定 |
| `every_scene_prefix_and_appended_garbage_is_rejected` | scene 全部前缀 | 只有完整文档/缺末尾换行可接受；中段截断/尾随垃圾/双换行拒绝 |
| `random_scene_roundtrip_diff_and_index_invariants` | 60 组 | 文本 roundtrip、diff+patch 等于目标、自 diff 空、`SceneIndex` 与线性扫描一致 |
| `random_animation_clips_validate_and_roundtrip` | 120 | 干净 clip 往返相等；破坏 clip 被拒绝 |
| `random_cook_manifests_and_bundles_roundtrip` | 60 | manifest/bundle 文本往返相等与闭包正确 |
| `random_runtime_checkpoints_roundtrip_and_restore` | 30 | checkpoint 文本往返、恢复后字节相同、fixed_dt 不匹配原子拒绝 |
| `replay_decoder_survives_random_truncation_and_flips` | 300 变异 | `SceneRuntimeReplay::from_bytes` 全部拒绝、不 panic |
| `runtime_save_container_survives_mutations` | 24 变异 | `migrate_binary` 拒绝；空库 `load`/`load_generation` 报 `NotFound` |
| `extreme_text_and_unicode_inputs_do_not_panic` | — | 深层嵌套、溢出数字、NaN/inf、BOM/控制字符/emoji/CJK 不 panic |

### 4.2 场景服务确定性帧 fuzz（`crates/trit-netsvc/tests/fuzz_wire.rs`）

SplitMix64 驱动 4000 次变异（位翻转/截断/删除/插入/替换/追加），种子为合法的 8 种 `ClientMessage`、7 种 `ServerMessage`、`TRITNCD1` full/delta；`decode_client_message`/`decode_server_message`/`decode_encoded` 对任何字节不 panic，接受时必须能规范重编码并再次解码出同一值。

### 4.3 真实 `cargo-fuzz` / libFuzzer 目标（`fuzz/`）

`fuzz/Cargo.toml` 是独立 workspace（根 `Cargo.toml` `exclude = ["fuzz"]`），依赖 `libfuzzer-sys = "=0.4.13"`；目标在 `fuzz/fuzz_targets/`，种子语料在 `fuzz/corpus/<target>/`：

| target | 覆盖 | 核心断言 |
| --- | --- | --- |
| `scene_text` | `Scene`/`Prefab`/`PrefabLibrary` 文本 | 接受即规范输出可再解析且相等 |
| `anim_text` | `AnimationClip`/`AnimationStateMachine`/`AnimationGraph`/`IkMetadata` | 接受即 round-trip 相等；graph 可 `instantiate` |
| `wire_frames` | `TRITNCD1` full/delta + `TRSC` client/server 帧 | 接受即规范重编码可再解码且相等；delta apply/基线错误不 panic |
| `data_containers` | `SceneRuntimeReplay`、`SceneNetReplay`、`SceneRuntimeCheckpoint`、`migrate_text/binary` | 规范 round-trip；迁移幂等（第二次 `migrated=false`） |
| `assets_cook` | `ProjectConfig`/`CookManifest`/`CookBundle`/`ComponentRegistry` 文本、5 个内置 importer 任意源字节 | 接受即 round-trip；导入输出通过 `validate_import_output` |

运行（Linux / WSL；Windows GNU 工具链缺少 libFuzzer C++ 运行时所需 clang/MSVC，本地 Windows 用确定性 fuzz + soak 覆盖，CI 的 `quality` job 在 Ubuntu 上跑真实 libFuzzer）：

```text
cargo fuzz run scene_text -- -runs=1000
cargo fuzz run anim_text -- -runs=1000
cargo fuzz run wire_frames -- -runs=1000
cargo fuzz run data_containers -- -runs=1000
cargo fuzz run assets_cook -- -runs=1000
```

本轮本地在 WSL2（Linux x86_64，nightly 1.102 + ASan，`CARGO_TARGET_DIR=E:/cargo-target/trit-fuzz-wsl`）上 5 个目标各 `-runs=500` 全部通过、无 crash；`fuzz/corpus/` 中保留 golden 种子。

### 4.4 Soak 与规模

| 测试 | 内容 | 断言 |
| --- | --- | --- |
| `trit-qa/tests/soak.rs::ten_thousand_entity_scene_index_and_world_transforms` | 10 000 实体、10 棵 1000 节点树、`mover`/`visible`/`name`、`SceneIndex`、1% 变换修改 | 索引计数/根/后代与线性语义一致；层级世界变换正确；重建索引一致 |
| `trit-qa/tests/soak.rs::max_size_snapshot_delta_roundtrip` | 4096 实体（`MAX_SNAPSHOT_ENTITIES`）full + 1% 修改/5 删除的 delta | delta 远小于 full（< 1/10）、编码/解码/apply 等于目标；超限插入被拒绝 |
| `trit-qa/tests/soak.rs::reliable_udp_soak_delivers_200_messages_under_31_percent_loss` | 200 × 300 B 可靠消息；每 5/7 个数据报丢弃（约 31% 丢包）+ 5 ms 延迟 + 抖动；虚拟时间 | 200 条按序完整交付；重传 ≥ 30；最终 in-flight 归零 |
| `trit-netsvc/tests/soak.rs::two_clients_soak_with_reconnect_and_leases` | 2 客户端 × 80 tick、周期输入、Alice 断线（lease 保留）→ Bob 继续 → Alice 租约内重连 | 权威 tick=80、无错误、快照 delta/full、续租同 client/session、资源槽各归其主 |
| `trit-netsvc/tests/scene_advanced.rs` | AOI 进入/滞回/退出/清焦点；带宽节流；校验器链；录制回放；组件命令预测回滚；`JoinResume` 租约重连增量基线恢复；UDP 直连（含 suspend/resume 回退） | 全部通过 |
| `trit-netsvc/tests/scene_udp_nat.rs` | 真实 `RelayServer` 中继上的可靠 UDP 握手/输入/Ack/快照 | 全部通过 |
| `trit-netsvc/tests/headless_server.rs` | 两个 `trit-netserver` 进程并发（配置文件 + CLI 覆盖）、真实 TLS 客户端、shutdown-file 与 max-ticks 优雅退出、日志/JSON 指标隔离 | 全部通过 |
| `50-app/trit-cook-lssmj/tests/fuzz_bridge.rs` | cooked `TRITIMG1`、PNG/GLB importer、`TRITIMP1` 请求/响应变异 | 不 panic；接受即规范/可验证 |

## 5. 基准与性能预算

`crates/trit-qa/src/bench.rs` 定义 8 个工作负载（`WORKLOADS`），`examples/quality_bench.rs` 负责命令行与预算执行。设置阶段不计时；计时循环前先做一次正确性自检；循环结果混入校验和并经过 `std::hint::black_box`。

| `name` | 基础迭代 | 单次操作 | 基础预算 (ms) |
| --- | --- | --- | --- |
| `scene_roundtrip` | 8 | 2000 实体（4 组件、3 叉浅层级）`Scene::to_text` + `from_text` | 10 000 |
| `anim_sample` | 10 000 | 64 轨 clip（16 实体 × 4 属性）`AnimationClip::evaluate` | 10 000 |
| `runtime_step` | 5 000 | 32 个 mover、2 个系统、1 个 repeating 计时器的 `SceneRuntime::step` | 10 000 |
| `runtime_checkpoint` | 100 | `checkpoint` + `try_to_text` + `SceneRuntimeCheckpoint::from_text`（32 实体） | 10 000 |
| `cook_manifest_roundtrip` | 1 000 | 100 条目 manifest `to_text` + `from_text` | 15 000 |
| `asset_json_import` | 1 000 | 内置 `json` importer 导入嵌套样例 | 5 000 |
| `netcode_delta` | 200 | 1000 实体快照 1% 修改：`compute_delta` + `encode_delta` + `decode_encoded` + `apply`（含 1 实体删除/1 新增） | 10 000 |
| `reliable_udp_loss` | 100 | 24 × 200 B 可靠消息，虚拟链路 25% 丢包 + 20 ms 延迟，含重传/拥塞控制 | 10 000 |

输出（stdout，一行一个工作负载，字段顺序固定）：

```text
bench name=<name> iters=<n> elapsed_ms=<ms> ns_per_op=<ns> budget_ms=<ms> within_budget=<true|false>
```

运行方式：

```text
cargo run -p trit-qa --release --example quality_bench --
cargo run -p trit-qa --release --example quality_bench -- --enforce-budget
cargo run -p trit-qa --release --example quality_bench -- --enforce-budget --budget-scale 2
```

- 不带 `--enforce-budget` 时只报告，退出码 0；带 `--enforce-budget` 时任一工作负载 `elapsed_ms > budget_ms` 打印错误并以 1 退出；参数错误以 2 退出。
- `--budget-scale <factor>` 乘所有预算；`--iterations-scale <factor>` 乘所有迭代数（非正/非有限值回退 1.0，迭代数至少 1）。
- **预算定位**：灾难性回归护栏，不是微基准门槛；8 个工作负载基础预算合计 80 s。CI 共享 runner 抖动大，`quality` job 使用 `--budget-scale 2`。
- `tests/bench_smoke.rs` 用 `run_benchmarks(0.004, 1000.0)` 在 debug 下快速跑通 8 个工作负载，并精确断言工作负载名/顺序/基础迭代数/预算、输出行格式与 `within_budget` 边界。

## 6. 本地质量脚本（`scripts/quality.ps1`）

Windows PowerShell 5.1 / PowerShell 7 兼容（纯 ASCII）。默认读取 `$env:CARGO_TARGET_DIR`，否则 `E:/cargo-target/trit-engine`；临时目录默认 `$env:TMP`，否则 `D:/tmp`。脚本对每条 cargo 显式设置 `CARGO_INCREMENTAL=0`、`CARGO_TARGET_DIR`、`TMP`、`TEMP`，并追加 `--offline -j 1`（`-Online` 可关掉 `--offline`，`-Jobs N` 可改并行度），不会在 C 盘留下构建产物或临时文件。

```powershell
# 完整质量门（fmt -> clippy -> trit-qa tests+soak -> netsvc soak -> release bench --enforce-budget）
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/quality.ps1

# 快速模式：跳过 release 基准
pwsh -File scripts/quality.ps1 -SkipBench

# 子集 / 覆盖目录 / 放宽预算
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/quality.ps1 `
    -TargetDir E:/cargo-target/trit-engine -TempDir D:/tmp -BudgetScale 2 -SkipTests
```

| 步骤 | 命令 | 跳过参数 |
| --- | --- | --- |
| 1 | `cargo fmt --all -- --check` | `-SkipFmt` |
| 2 | `cargo clippy -p trit-qa --all-targets --offline -j 1 -- -D warnings` | `-SkipClippy` |
| 3 | `cargo test -p trit-qa --offline -j 1`（golden + 迁移 + fuzz + soak + bench 冒烟） | `-SkipTests` |
| 4 | `cargo test -p trit-netsvc --test soak --offline -j 1`（2 客户端重连/租约 soak） | `-SkipTests` |
| 5 | `cargo run -p trit-qa --release --example quality_bench --offline -j 1 -- --enforce-budget --budget-scale 1.0` | `-SkipBench` |

任一步骤失败立即停止、打印失败步骤名与 cargo 退出码并以同一退出码退出；全部通过打印 `[quality] all selected steps passed` 并返回 0。真实 `cargo-fuzz` 目标在 WSL2/Linux 上运行（见 §4.3），Windows 本机由确定性 fuzz/soak 覆盖同一批解析器与协议。

## 7. CI 矩阵（`.github/workflows/ci.yml`）

| job | runner | 内容 |
| --- | --- | --- |
| `rust`（Linux · kernel + headless + storage + engine） | `ubuntu-latest` | `fmt`、`clippy --workspace --all-targets -D warnings`、`test --workspace`、software CRC、SQLite 冷层；先单独跑 `cargo test -p trit-qa` |
| `quality`（Quality · golden + fuzz + soak + libFuzzer + budget） | `ubuntu-latest` | `fmt`、`clippy -p trit-qa --all-targets -D warnings`、`cargo test -p trit-qa`、`cargo run -p trit-qa --release --example quality_bench -- --enforce-budget --budget-scale 2`、安装 nightly + rust-src + `cargo-fuzz` 后运行 5 个 libFuzzer 目标各 `-runs=1000` |
| `windows`（Windows · 换行与整数算术的第二双眼睛） | `windows-latest` | `fmt` + `cargo test --workspace`（含 trit-qa golden/fuzz/迁移/soak、netsvc 帧 fuzz/soak/无头服务端测试） |
| `macos`（macOS · 跨平台 golden 与工作区测试） | `macos-latest` | `fmt` + `cargo test --workspace`（engine workspace 不依赖 lssmj；trit-qa 只用 std + 内部 crate） |
| `lean`（Lean model） | `ubuntu-latest` | 原样保留 |

跨平台约定：

- golden 文本 fixture 一律 LF；`.gitattributes` 的 `* text=auto eol=lf` 保证 checkout 出来是 LF。`runtime_replay_v1.bin` 含 NUL 被 git 识别为二进制；`.runtime.sav` 是纯文本容器按 LF 归一。
- 所有 CI job 用 `CARGO_TARGET_DIR: target` 覆盖仓库 `.cargo/config.toml` 的 Windows 盘符路径。
- trit-qa 的临时文件只落在 `std::env::temp_dir()`；`trit-netsvc` 的二进制/soak 测试临时文件使用 `D:/tmp` RAII 目录（Windows 本地）或 `std::env::temp_dir()`（其它平台）。

## 8. 修改检查清单

- **改规范输出/格式**：提升 `current_version` + 加迁移分支 + bless 当前 fixture + 保留历史 v1 fixture + 更新 §1/§3 表格与迁移测试；不允许只 bless 不提版本。
- **加解析器/新家族**：纳入 `TEXT_FIXTURES`/`BINARY_FIXTURES`、`fuzz_properties.rs` 变异测试，并评估是否新增 `fuzz/fuzz_targets/*` 目标与种子。
- **改基准工作负载/预算**：同步 `WORKLOADS`、`tests/bench_smoke.rs` 的精确断言与 §5 表格；预算保持"灾难性回归护栏"定位。
- **改 CI/脚本**：保持 `scripts/quality.ps1` 的纯 ASCII 与跨 PowerShell 版本兼容；CI 预算用 `--budget-scale 2`；libFuzzer smoke 在 Ubuntu `quality` job 的 nightly 工具链下运行。
