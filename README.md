# TRIT Engine · M0 + M1.125

> **渲染与 GPU 后端铁律（2026-12-25 用户 / BDFL 拍板，压倒下文旧的 LSSMJ wgpu 表述）**：
> - 生产 GPU 渲染与计算底座统一走 **`bfxh/gpulib` 原生 Vulkan（`ash`）**：计算 `gpulib-vulkan` + 原生 Vulkan 图形/swapchain/egui 渲染扩展 `gpulib-vk-gfx`（在 `gpulib` 仓自造，见 `docs/NATIVE-VULKAN-GFX.md`）。
> - **全面禁止 OpenGL**（游戏引擎、渲染引擎、编辑器整个进程、游戏窗口均禁 OpenGL / `wgpu/gles`），**并废止 2026-12-01 D-01 的「wgpu 30 → wgpu(GL) → CPU 三级降级」**（禁用 wgpu 作产品渲染路线）。
> - 本仓仍只负责权威世界、物理、场景与 `trit-view-adapter` 纯数据视图契约适配；**不实现生产 GPU 渲染器**。下文凡写「渲染归 LSSMJ」处，其中 wgpu 执行器含义已作废（LSSMJ 现仅保留纯数据契约与渲染参数层），新 GPU 执行器建在 `gpulib` 原生 Vulkan 上。
> - `trit-swrast` 只是验证 `Runtime` 帧循环输出像素的 CPU 参考光栅（只画天空/棋盘/立方体），**严禁当作产品画质/天气渲染后端在其上扩展**。智能体规则另见本仓 [`AGENTS.md`](AGENTS.md)。

> 远端：[`bfxh/trit-engine`](https://github.com/bfxh/trit-engine)

## 仓库边界

- 通用数据库在 [`bfxh/trit-db`](https://github.com/bfxh/trit-db)，独立仓；本仓不 vendor、不复制数据库源码。
- `crates/trit-store` 是引擎热存储（Journal / Snapshot / CAS / Zone GC），不是通用数据库；它依赖 `trit-kernel`，留在本仓。
- 需要通用 DB 时，用 git dependency 接 `trit-db`；不要把 DB 源码塞进引擎仓。

## 非物理基础功能

这一组补齐已有输入、场景、资源和运行循环的基础接口，不修改物理求解器，也不在引擎内另建前端。

| 能力 | 入口 |
| --- | --- |
| 持键、按下/释放边沿、失焦清理 | `trit_input::InputState`、`QueueInput::reset`、`Runtime::reset_input` |
| 多键动作、数字轴、重绑定与移除 | `trit_input::ActionMap` |
| 包资产 ID/名称查询、受限路径、限量原始字节读取 | `PackMeta` / `LevelPack` 的 `resolve_asset*` / `read_asset*` |
| 共享资源缓存、重载失败保留旧数据、卸载 | `trit_runtime::ResourceCache` |
| 场景装卸、活动场景切换、状态迁移通知 | `Runtime::drain_events` / `RuntimeEvent` |
| 单次/重复 tick 计时器、取消、暂停冻结 | `Runtime::schedule_timer` / `cancel_timer` |
| 会话检查点 | `Runtime::checkpoint` / `restore_checkpoint`、`RuntimeCheckpoint::save` / `load` |

计时器只统计实际完成的模拟步，不统计零步帧、暂停时间或被丢弃的追帧积压；通知队列有界，丢失数由 `dropped_notifications` 披露。输入边沿来自完整持键快照，快照之间已经按下又释放的短按不在该接口中重建。

资源缓存只管理不可变的原始字节；资产导入、解码、GPU 资源和界面仍归 LSSMJ。卸载释放缓存的引用，不会使消费者持有的字节失效。资产与场景解析会拒绝规范路径落在包目录之外的符号链接；这不承诺防御不可信写者并发替换目录。会话恢复需要已经初始化的相同 FrameGraph 和资产表，设备输入与延迟历史不跨会话恢复；暂停/关闭会清掉运行时内部待消费输入，后端已有的输入队列由设备驱动负责失焦清理。检查点先写同目录临时文件再替换；Windows 目标文件被占用时保留旧文件并返回错误。

无物理演示：`cargo run -p trit-runtime --example foundation_demo --offline`。

## 扩展基础模块（v0.1）

这五个 crate 在非物理基础上补齐脚本/模组宿主、权威多人网络、自动场景流式调度、音频逻辑和编辑器文档核心。它们不修改求解器；产品 GPU 渲染走 **`gpulib` 原生 Vulkan 执行器**（LSSMJ 仅保留纯数据契约/参数层，旧「渲染归 LSSMJ wgpu」口径已按 2026-12-25 铁律作废）；音频设备归属不变。

| crate | 已实现 | 入口与边界 |
| --- | --- | --- |
| `trit-mod` | 受限 `mod.toml`、ID/SemVer/API 校验、依赖/冲突/环检查、能力 allowlist、稳定加载顺序、server/client 清单比对；确定性字节码脚本、持久变量、预算和命令队列 | `ModHost::load`、`Script::compile`、`ModHost::tick`；脚本只能通过命令间接影响世界，不提供 WASM/native 加载器或密码学签名 |
| `trit-link` | 服务器权威会话与 tick、速度意图校验/限幅、序号窗口、每 client 最新命令、完整快照、Ack、回环 TCP 帧传输 | `AuthoritativeServer`、`Replica`、`encode`/`decode`、`FrameChannel`；只有 TCP 帧与显式驱动逻辑，无 UDP、预测/回滚、加密认证或自动服务器线程 |
| `trit-stream` | 距离滞回、优先级/距离/key 确定性排序、容量驱逐、每帧加载/卸载预算、坏场景失败隔离、外部场景保护 | `SceneStreamer::pump`、`StreamRegion`、`StreamConfig`；同步内存级调度，同世界帧毫米坐标，不解析第二个场景格式 |
| `trit-audio` | 不可变 PCM `Clip`、8/16-bit WAV 解码、线性重采样、常量功率 pan、循环、暂停/seek、SFX/Music 总线、master 和削波统计 | `Mixer::render`、`Clip::from_wav`；只产出交错 `f32` PCM，不打开设备、不做设备线程或 FFI |
| `trit-editor` | 单场景编辑命令（生成/传送/速度/资产/删除/静态体）、事务、撤销/重做、选中校正、脏状态、原子保存、资源上限校验 | `EditorDocument::execute` / `undo` / `save`；无 GUI、无物理合理性检查，历史保存完整场景文本且不设上限 |

模组脚本集成测试通过命令队列驱动真实 `World`；权威服务器直接拥有并推进真实 `World`，客户端 `Replica` 只消费快照；场景流式调度只装卸自己持有的 `SceneId`；编辑器不暴露可变 `World` 绕过历史。五个模块均无新增第三方依赖，使用现有事件/快照/场景文本基础。

### 运行与确定性扩展（v0.2）

| crate | 已实现 | 入口与边界 |
| --- | --- | --- |
| `trit-jobs` | 有界 worker 线程池、多生产者提交、任务取消、超时等待、panic 隔离、优雅关闭 | `JobSystem::submit`、`JobHandle::try_take` / `wait_timeout` / `cancel`；协作取消不能抢占已运行任务 |
| `trit-replay` | 可回放世界命令（含 `trit_mod::Command` 转换）、固定步录制/回放、每帧稳定世界摘要、差异定位、版本化二进制文件、原子保存、SplitMix64 可复现 RNG | `ReplayRecorder::step`、`Replay::play` / `play_with`、`DeterministicRng`；摘要与校验为非加密 FNV，只覆盖场景文本可序列化状态 |
| `trit-save` | 多槽存档元数据、只增代文件、严格校验、损坏最高代自动回退上一有效代、存档列表/删除/轮换、直接恢复到 `Runtime` | `SaveLibrary::save` / `load` / `load_into` / `list`；FNV 仅检损坏，代轮换有并发写者时按最大代数约束，不做加密 |
| `trit-stream`（异步） | 在同步滞回调度之外新增 `AsyncSceneLoader`：后台读取并解析场景、限量字节、可取消、`max_attach` 预算、失败隔离，帧循环 poll 后附加到 `Runtime` | `AsyncSceneLoader::request` / `poll` / `cancel`；只附加成功 `World`，运行中任务取消为协作式，不替代同步 `SceneStreamer` 的区域策略 |

示例命令：`cargo test -p trit-jobs -p trit-replay -p trit-save -p trit-stream --offline`。回放不会自动捕获帧输入，需要调用方按固定步提交命令；存档损坏回退是读取时行为，不会自动删除坏代；后台任务和异步加载不会强杀正在运行的闭包或线程。没有新增第三方依赖。

### 安全、网络与预测扩展（v0.3）

| crate | 已实现 | 入口与边界 |
| --- | --- | --- |
| `trit-wasm` | 基于 `wasmi 2.0.6` 的真实 `.wasm` 解释执行；严格 `trit` 导入白名单、导出的 `memory`、`on_load`/`on_tick` ABI；每 hook 燃料、线性内存/表上限、命令/信号上限，任意错误后清空并永久禁用实例 | `WasmSandbox::load`/`instantiate`、`WasmInstance::on_load`/`on_tick`；无 WASI、系统调用、外部导入、线程/多模块链接或宿主 IO |
| `trit-secure` | `rustls 0.23.49` + `ring` 的阻塞 TLS 1.2/1.3 传输，强制根证书和主机名验证；TLS 上 HMAC-SHA256 双向挑战认证（随机 256-bit nonce、恒定时间校验），认证完成才收发 link 消息 | `SecureServer::bind`/`accept`、`SecureConnector::connect`、`SecureConnection::send_message`/`recv_message`；无跳过证书校验接口、mTLS、用户数据库/密钥轮换/速率限制或异步服务循环 |
| `trit-nat` | 严格 STUN Binding 编解码与 IPv4/IPv6 XOR-MAPPED-ADDRESS 探测；UDP 固定长度 token 认证打洞、请求自动应答、坏包忽略、整体超时 | `discover_mapped`、`PunchSocket`、`PunchToken`；不含 TURN/relay、UPnP/PCP、ICE 状态机；对称 NAT 仍可能需要外部中继 |
| `trit-predict` | 客户端本地玩家速度预测、按真实权威服务器整数积分逐位对齐、按 `last_seq` 清理/重放 pending 输入、快照校正、视觉偏移半衰平滑 | `Predictor::predict`、`on_snapshot`、`decay_correction`；只预测本地玩家自由平移，不预测碰撞/平台/远端玩家，无回滚其他实体 |

这些模块使用了验证过的第三方基础库（`wasmi`、`rustls`、`ring`、`hmac`、`sha2`、`rustls-pemfile`、`getrandom`）；WASM 测试用 `wat`，TLS 测试用 `rcgen`，均在离线缓存与锁文件内。物理求解器、GUI 和真实音频设备未改动。**安全边界**：`trit-wasm` 是受限命令执行沙箱，不是进程沙箱；摘要/FNV 校验仍不具备抗篡改能力；预测器不替代权威服务器。

### 线上安全基础（v0.4）

| 能力 | 入口与语义 |
| --- | --- |
| mTLS | `SecureServer::bind_mtls*` / `bind_mtls_with_auth` 强制客户端证书链验证（CA 根由调用方显式给出，无跳过/可选模式）；`SecureConnector::with_client_identity` 提供客户端证书；`peer_cert_sha256` 暴露已验证叶子 SHA-256 |
| 密码认证 | `PasswordStore` 使用 Argon2id PHC 哈希（默认 m=19456KiB,t=2,p=1，随机盐），`set_password`/`set_hash`；未知用户也做 dummy 验证；`PasswordCredentials` 仅经 TLS 传输并 `zeroize`，`connect_password`/`ServerAuth::PskOrPassword` 支持单独或混合认证 |
| 限流 | `RateLimitConfig`/`RateLimiter` 按 IP 与用户名分别计失败窗口、指数退避锁定、桶容量有界；在 `accept` TLS 前检查 IP、收到用户名后且在 Argon2id 前检查 IP+用户，失败记录、成功清除，超限返回 `SecureError::RateLimited` |
| PSK 轮换 | `AuthStore::rotate_psk` 保留旧 key 作为 previous 宽限期；`PskKeyId` 单调不复用，每用户最多 `MAX_PSK_KEYS_PER_USER=4` 把；`retire_psk` 只能退役旧 key；客户端 `AuthCredentials::new_with_key_id`；`SecureServer::rotate_psk`/`retire_psk` 热替换未来连接快照，协议 v3 MAC 绑定方法/名称/nonce/实际 key id |
| 密码/TLS 热轮换 | `SecureServer::set_password`/`remove_password` 在锁外算哈希、原子替换；`rotate_tls_identity` 重建并校验新证书/私钥后替换，保留当前 mTLS 要求；`rotate_client_roots` 仅用于 mTLS 并保留服务器身份；失败不改旧配置，已建立连接继续可用 |
| NAT 中继兜底 | `RelayServer`/`RelaySocket` 以 128-bit `RelayToken` 建应用级 UDP 中继（每 token 最多两端点、空闲过期、第三端点不可抢占、不转发未注册/畸形包）；`PunchFallback` 先尝试直连，失败次数耗尽后自动 `RelaySocket::register` 返回 `RelayReady` |

示例命令：`cargo test -p trit-secure -p trit-nat --offline`。`trit-secure` 的密码认证安全性基于“强制 TLS 服务器证书校验 + 每连接 fresh nonce + Argon2id”，不提供明文降级；`PasswordStore::with_policy`/`PasswordHasherConfig` 允许测试用低成本参数，文档明确生产应使用默认安全参数；没有外部用户数据库、CRL/OCSP、全局限流或异步服务循环。`trit-nat` 中继是非标准 TURN 的明文 UDP 应用中继（无认证/加密/多 relay 故障转移），敏感数据应由上层 TLS 承载；NAT 仍不保证对称 NAT 下直连，通过中继兜底。

示例命令：`cargo test -p trit-audio -p trit-mod -p trit-link -p trit-stream -p trit-editor --offline`。脚本/MOD 沙箱、真实线上权威服务（认证、加密、NAT、预测、水平扩展）和 LSSMJ 的 GUI/音频/输入设备仍需各自的正本实现，不能把本轮基础设施当作它们已完成。

### 通用场景层与四模块通用接入（v0.5）

本轮新增零依赖的通用场景层，并把编辑器、流式、回放、存档增量接到通用 `Scene` 数据上。**旧的 `World` 路径全部保留**：`EditorDocument`、`SceneStreamer` / `AsyncSceneLoader`、`ReplayCommand` / `ReplayRecorder` / `Replay` 与 `TRITREPLAY`、`SaveLibrary` 与 `TRITSAVE 1` 未删除、未改行为或格式，新旧接口可在同一工程共存。

| crate | 通用场景能力 | 入口与边界 |
| --- | --- | --- |
| `trit-scene` | 稳定非零不复用 `EntityId`、排序命名组件与类型化 `ComponentValue`、`Transform` 层级整数变换（Q30 四元数/Q16 缩放、环与深度检查、i128 溢出报错）、`Prefab` 捕获/实例化、`Scene::compose` 组合、有界生命周期事件、版本化确定性文本 `trit-scene 1` / `trit-prefab 1` | `Scene::{spawn,try_spawn,spawn_named,despawn,set_parent,set_component,set_transform,world_transform,compose,to_text,from_text}`、`Prefab::{capture,instantiate_at}`；零依赖，不提及 body/物理 World、帧循环、渲染或视图契约；不含通用反射/脚本组件注册/嵌套 Prefab |
| `trit-editor`（通用） | `SceneDocument`：实体生成/删除/父级/变换/名称/可见性/组件/预制体实例化命令、整场原子回滚、撤销重做、事务、选中校正、脏状态、原子保存与打开 | `SceneDocument::{new,open,save,apply,apply_labeled,undo,redo,begin_transaction,commit_transaction,rollback_transaction,capture_prefab}`、`SceneEditCommand`、`SceneCommandReport`、`SceneDocumentSummary`；`EditorDocument` 原样保留；无 GUI |
| `trit-stream`（通用） | `GenericSceneStreamer`：按与旧流式相同的半径滞回、priority/距离/key 排名、容量驱逐、装卸预算和失败隔离，把场景文件解析为 `Scene` 后 `compose` 进宿主，卸载按映射根 `despawn`；`GenericAsyncSceneLoader` 后台有界读取/解析并预算附加、协作取消 | `GenericSceneStreamer::{new,pump,roots,mapping,unload_all,retry}`、`GenericAsyncSceneLoader::{new,request,poll,cancel}`；旧 `SceneStreamer`/`AsyncSceneLoader` 原样保留；只附加到宿主根，不修改宿主原有实体 |
| `trit-replay`（通用） | `SceneReplayCommand`（含 `InstantiatePrefab`/`Signal`）原子应用、`SceneReplayRecorder::{step,step_with}` 整场备份回滚、`SceneReplay::{play,play_with}` 分歧报告、`digest_scene` 128-bit FNV 摘要、独立 `TRITSCENEREPLAY` v1 二进制与原子文件 | `apply_scene_command`、`SceneReplayRecorder`、`SceneReplay`、`SceneReplayCommand`、`SceneReplayError`；旧 World 回放与 `TRITREPLAY` 原样保留；`Scene` 无物理 tick，时间推进通过 `advance(&mut Scene,u64)` 钩子且由调用方保证确定性；摘要/校验非加密 |
| `trit-save`（通用） | `SceneSaveLibrary`：多槽多代通用场景存档、严格校验、损坏最高代自动回退上一有效代、列表/删除/轮换、`load_into` | `SceneSaveLibrary::{new,save,load,load_generation,load_into,list,delete_slot}`、`SceneSaveMeta`、`LoadedSceneSave`；独立 `TRITSCENESAVE 1` 与 `.scene.sav` 文件，与旧 `SaveLibrary` 的 `.sav` 可在同一 root/slot 共存；FNV 仅检损坏，不加密 |

示例命令：`cargo test -p trit-scene -p trit-editor -p trit-stream -p trit-replay -p trit-save --offline`。通用场景层限制：每种实体最多 65536、组件名 64B、值嵌套 32、层级深度 64、文本 16MiB；`Scene::spawn()` 在耗尽时 panic，可失败场景用 `try_spawn()`；`Scene::to_text()` 无失败返回，受限场景用 `try_to_text()`。四模块均为增量 API，没有用通用实现替换或删除旧 `World` 路径。

### 通用场景运行与资产管线扩展（v0.6）

本轮不涉及 demo，继续补齐引擎本体：确定性资产烘焙管线、通用场景关键帧动画与混合、通用场景固定步系统运行时。三个 crate 均为 std-only 新增能力，不修改旧 `World`/物理/渲染路径。

| crate | 已实现 | 入口与边界 |
| --- | --- | --- |
| `trit-cook` | 稳定 128-bit `AssetGuid`（UUID 文本规范/严格解析）、安全相对 `AssetPath`、`AssetDatabase` 依赖记录/拓扑排序（未知依赖/环检测/反向依赖）、`ImporterRegistry` 与 importer 输出校验、内容寻址 `CookCache`（原子写/校验读/GC）、`CookManifest` 确定性严格文本、依赖传播的增量 `cook`（复用未变资产/源或 settings 或 importer version 或依赖变化触发重烘/坏产物自愈）、`CookBundle` 传递依赖闭包、`detect_changes` 热重载变更集 | `AssetGuid`、`AssetDatabase`、`Importer`/`ImporterRegistry`、`CookCache::{put,get,gc}`、`CookManifest::{to_text,from_text,save,load,bundle}`、`cook`/`cook_with_options`、`detect_changes*`；不解码图片/glTF、不认场景格式、不依赖 LSSMJ/物理/帧循环；FNV-1a 128 仅做完整性与变更检测（非加密），并发写者只保证完整文件可见，不防恶意并发替换 |
| `trit-anim` | `AnimationClip` 整数纳秒关键帧：typed `Translation`/`Rotation`/`Scale` 与命名组件轨道、`Step`/线性/平方缓动/`SmoothStep`、Q30 最短弧 slerp、i64/Vec3i/Scale 溢出安全插值与 scale>0、float 有限校验、`LoopMode::{Once,Loop,PingPong}`、`apply_pose`/`apply_sample`（同一实体多 TRS 轨道合并保留未涉及分量、缺失实体跳过并报告、失败整体回滚）、`AnimationPlayer`（播放/停止/暂停/恢复/seek/Q16 time scale、marker 跨循环/回绕精确触发）、交叉淡入淡出混合、`trit-anim-clip 1` 确定性文本与原子保存/加载 | `AnimationClip::{new,evaluate,sample,apply_sample,to_text,from_text,save,load}`、`apply_pose`、`AnimationPlayer::{add_clip,play,advance,apply,...}`、`LoopMode`、`PlayOptions`；不依赖帧循环/渲染/物理，不实现骨骼蒙皮（GLB 骨骼动画仍归 LSSMJ）；scale 钳制最小 1，混合中 Int/Text/Bool 按中途切换，`stop(fade_ns)` 立即停止 |
| `trit-scene-runtime` | 固定步 `SceneRuntime`：`First/PreUpdate/Update/PostUpdate/Last` 阶段、同阶段 `Order` before/after 拓扑排序（Kahn + 注册序 tie-break、未知/跨阶段/环报错）、`System` trait 与持久状态、`SystemContext`（time/scene/resources/events）、单步整体原子回滚（scene 含事件/next_id、resources、events、time 全恢复并报告失败阶段/系统）、`advance` 固定步累加器与 `max_steps` spiral guard/余数保留；`SceneQuery`（with/without/roots_only/parent/visible_only/name_equals 升序查询）；`Resources` 校验命名资源；有界 `Events` 丢最旧计数；`Timer` once/repeating/pause/reset 多次完成计数 | `SceneRuntime::{new,step,advance,scene,schedule,resources,...}`、`Schedule::{add_system,order,ordered_systems}`、`Stage`、`Order`、`System`/`SystemContext`、`SceneQuery`、`Resources`、`Events`、`Timer`；不依赖 World/物理求解器/帧契约/渲染器；系统内部状态不在失败回滚范围、`visible_only` 默认为 false、事件队列独立于 `Scene` 生命周期事件 |

示例命令：`CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=E:/cargo-target/trit-engine TMP=D:/tmp TEMP=D:/tmp cargo test -p trit-cook -p trit-anim -p trit-scene-runtime --offline`。Windows 本地 C 盘空间紧张时务必显式把 `CARGO_TARGET_DIR`/`TMP`/`TEMP` 指到 E:/D:，不要在 C 盘编译。

### 运行时补全与资产管线落地（v0.7）

本轮把通用场景运行时和资产管线真正接通：运行时支持检查点、定时器集合、延迟命令、组件变更检测、并行系统、事件订阅，并接入存档/回放；资产侧提供实际 importer、项目配置、cook CLI、GUID 运行时资产库、场景资产引用校验、bundle 与热重载。旧 World/物理/渲染路径与旧格式、旧测试全部保留。

| crate / 模块 | 已实现 | 入口与边界 |
| --- | --- | --- |
| `trit-scene-runtime`（扩展） | `Timers` 命名计时器集合（每步系统前按名排序自动 tick、回滚恢复）；`SceneRuntimeCheckpoint` 确定性文本 `trit-scene-runtime-checkpoint 1` 捕获 Scene/Resources/Events（含订阅与序号）/Timers/SimTime/accumulator/dropped_steps + `SceneRuntime::{checkpoint,restore_checkpoint}`（fixed_dt 不匹配拒绝、失败原子、schedule/系统私有状态不保存）；`Commands` 延迟缓冲（`PendingEntity`/`CommandTarget`、spawn/prefab/despawn/组件/变换/父级/名称/可见性，FIFO 按执行单元 flush，失败整步回滚）；`SceneChanges`/`ComponentChange` 组件增删改与实体生灭/重挂差异（`ctx.changes` 上一步、`runtime.changes()/take_changes()`、确定性截断计数）；`ParallelSystem`/`ParallelContext`/`ParallelOutput`（连续并行系统同组 `thread::scope` 并发、只读快照、按计划序合并事件与命令、与顺序系统共享 before/after 约束和整步回滚）；`Events::{subscribe,unsubscribe,poll_events,missed_events}` 序号游标订阅 | `SceneRuntimeCheckpoint`、`Timers`、`Commands`、`SceneChanges`、`ParallelSystem`、`EventFilter`/`SubscriptionId`；checkpoint 只含数据状态，不含 schedule/系统内部状态；并行系统只读场景/资源/计时器并返回命令/事件，同组互不可见修改 |
| `trit-save`（运行时） | `SceneRuntimeSaveLibrary`：`TRITRUNTIMESAVE 1` + `.runtime.sav` 独立容器（FNV-1a 64 body 校验 + FNV-1a 128 payload 摘要），多槽多代、剪枝、损坏最高代回退、元数据与 checkpoint 交叉复核、`load_into` 恢复运行时（fixed_dt 不匹配等失败保持目标不变） | `SceneRuntimeSaveLibrary::{save,save_checkpoint,load,load_generation,load_into,list,delete_slot}`、`SceneRuntimeSaveMeta`、`LoadedSceneRuntimeSave`；与旧 `.sav`/`.scene.sav` 可在同一 root/slot 共存；校验非加密 |
| `trit-replay`（运行时） | `digest_scene_runtime`（checkpoint 规范文本 128-bit FNV）；`SceneRuntimeReplayRecorder::{new,step,step_with,finish}` 记录每次固定步后的运行时摘要；`SceneRuntimeReplay::{play,play_with}` 恢复初始 checkpoint、逐帧 `step` 并比较摘要，失败/分歧报告帧号、期望/实际摘要与错误；独立二进制 `TRITSCENERTREPLAY` v1（strict 解码、原子保存/限大小加载） | `SceneRuntimeReplayRecorder`、`SceneRuntimeReplay`、`RuntimeReplayError`、`RuntimeReplayReport`；不保存 schedule/系统私有状态，回放需相同系统代码与初始系统状态；不自动捕获外部改动，可用 `step_with`/`play_with` 确定性注入 |
| `trit-assets`（新） | 实际内置 importers：`text`（UTF-8+换行规范化）、`json`（严格解析/去重 key/规范排序输出）、`level`（`trit-scene 1` 与 `trit-world 11`（兼容 1–10 旧版读取）自动识别+规范文本）、`anim-clip`（`trit-anim-clip 1` 校验规范化）、`material-manifest`（材质清单 JSON schema/引用/范围校验）；`ProjectConfig` `trit-cook-project 1`（根/manifest/cache 相对项目文件解析、asset/setting/dep/label 规范行、严格解析与原子保存）；`RuntimeAssetLibrary`（按 GUID 校验全部 artifact 并对 `asset_id` 建立数字映射、`reload` 原子替换）；`RuntimeHotReload`（manifest 文件指纹轮询、失败保留旧库并记录 last_error、恢复重新加载）；`validate_scene_assets`（可配置组件名，支持数字 id / GUID 文本，分类报告问题）；`write_bundle_file`/`verify_bundle`/`verify_manifest_cache`；CLI 二进制 **`trit-cook`**：`cook`、`check [--fail-on-change]`、`bundle --out`、`verify`、`validate-scene [--component]`、`help` | `builtin_registry`、`ProjectConfig`、`RuntimeAssetLibrary`、`RuntimeHotReload`、`validate_scene_assets`、`SceneAssetRules`、`write_bundle_file`、`trit_assets::cli::run`、`trit-cook` bin；不解码 PNG/GLB（由 LSSMJ 适配）、不依赖运行时调度器/渲染/物理；JSON 数字保留已校验词法 token，未知材质清单字段拒绝 |
| LSSMJ importer 适配（50-app `trit-cook-lssmj`） | 实现 `trit_cook::Importer`：`PngImporter`（name `image.png` v1，`ImageAsset::from_png` 严格解码，输出 `rgba8` 自描述 cooked 图 `TRITIMG1`+width/height LE+RGBA8 与 `meta`）与 `GlbImporter`（name `model.glb` v1，`ModelAsset::from_glb` 严格解析，输出 `glb` 原字节与 `meta` 顶点/索引/三角形/蒙皮/关节/动画时长）；`register_lssmj_importers`/`lssmj_registry` 原子注册 | `50-app/trit-cook-lssmj`、`PngImporter`、`GlbImporter`、`encode_cooked_image`/`decode_cooked_image`；只接受二进制 GLB 与 settings `format=glb`（其它 key/value 拒绝）；不解码外部 buffer `.gltf`；依赖 LSSMJ 独立 worktree，不塞进引擎核心 |

示例命令（Windows 上务必显式把 target/TMP 指到非 C 盘）：
`CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=E:/cargo-target/trit-engine TMP=D:/tmp TEMP=D:/tmp cargo test -p trit-scene-runtime -p trit-assets -p trit-save -p trit-replay --offline`
与 `cargo run -p trit-assets --bin trit-cook -- --help`（同样带 target/TMP 环境）。运行时 checkpoint 最大 32 MiB；运行时回放文件最大 64 MiB、最多 250000 帧；`--fail-on-change`/`validate-scene` 有问题时 CLI 退出码 1，用法错误 2。

### 场景/动画深化、网络服务化、编辑器工具链与质量基线（v0.8）

| 方向 | crate / 文件 | 已实现 | 入口与边界 |
| --- | --- | --- | --- |
| 场景深化 | `trit-scene` | 嵌套预制体 `Prefab::embed`/`compose`/`embed_with_map`（展平合并、重编号映射、深度/上限/override 校验、失败原子）；`PrefabLibrary`（命名集合、`build_nested`/`nest`/`embed_into`/`add_nested`/`instantiate`、`trit-prefab-lib 1` 严格确定文本与原子 save/load）；`ComponentSchema`/`ComponentRegistry`（Bool/Int/Float/Text/Vec3i/Transform/Any 范围校验、默认值/required、内置 `name/visible/transform`、`validate_scene(allow_unknown)`、`trit-component-schema 1`）；`diff_scenes`/`SceneDiff`/`SceneOp`/`apply_patch`（`trit-scene-diff 1`、base 文本冲突检测、dry-run 后原子提交、应用后规范文本逐字节等价且不产生事件）；`SceneIndex::build`（按组件/名称/根/父子/计数的不可变确定性索引） | `Prefab::{embed,compose,embed_with_map}`、`PrefabLibrary`、`ComponentRegistry::with_builtins`、`Scene::{diff,apply_patch}`、`SceneIndex`；嵌套预制体在组合/保存时展平（不是运行时引用图）；索引是快照，不随场景自动更新 |
| 动画深化 | `trit-anim` | `AnimationStateMachine`（Bool/Float 参数、Trigger、ExitTime/参数比较条件、All/Any 逻辑、State/Any 过渡、注册顺序确定评估、单 tick 一次过渡、交叉淡入、apply）；`BlendTree::{Clip,Blend,Blend1D}` + `AnimationLayerStack`（多层权重/速度/参数混合、采样/apply 原子、零权重跳过）；`AnimationEventRouter`（marker→命名事件绑定、通配 clip/指定 clip、注册顺序路由、`route_advance`） | `AnimationStateMachine`、`BlendTree`、`AnimationLayerStack`、`AnimationEventRouter`、`AnimEventBinding`；Blend2D 未实现（文档写明）；不依赖运行时/渲染，事件通过 `AnimationEvent` 交调用方转发 |
| 网络编码层 | `trit-netcode` | `ReplicationSnapshot`/`SnapshotDelta`/`compute_delta`/`apply` + 自包含二进制（magic `TRITNCD1`、LEB128/zigzag、全 ComponentValue tag、严格上限/尾随/非有限 float/乱序拒绝）；`SnapshotHistory::encode_for`（按 ack baseline 选 delta，否则 full）；`ReliableConnection` 可靠 UDP（62 字节头 `TRITRUD1`、分片/乱序重组/按消息顺序交付/ACK+ack_bits、Karn RTT、RTO 退避、慢启动/拥塞避免/AIMD/3 dup-ACK 快速重传、in-flight 窗口、max retransmits 失败态）；`RollbackPredictor`/`Predictable`/`EntityKinematicState`（局部预测、权威 ack 后重放未确认输入、mispredicted 报告、失败原子） | `ReplicationSnapshot`、`encode_full`/`encode_delta`/`decode_encoded`、`SnapshotHistory`、`ReliableConnection::{send,poll_transmit,on_datagram,tick}`、`RollbackPredictor::{predict,on_authoritative}`、`EntityKinematicState`；可靠层不创建 socket/线程（调用方通过 UDP/NAT 发送 `poll_transmit` 包），不加密；回滚是通用 `Predictable` 状态（非物理求解器） |
| 权威网络服务 | `trit-netsvc` | `ServerService`（真实 TCP+TLS accept 线程 + 每连接 worker，`AuthoritativeServer` 权威 tick，`poll/step_once/run`，`ServiceReport/ServiceStats`，`max_connections`/背压/坏帧隔离）；会话租约（按 `trit-secure` 认证 `peer_identity` 键，`lease_ticks` 内保留 ClientId/session/body，租约内同身份 Join 接管并重发原 Welcome，过期 `leave`，`lease_ticks=0` 立即离开）；`ClientService`（PSK/Password 认证、Hello/Join/Welcome、Snapshot/Ack、`Replica` + `Predictor` 预测/校正、`send_input`、`reconnect`、可选 auto-reconnect、状态机）；NAT UDP 通道 `establish_udp_channel`（`PunchFallback` 先直连后 relay，返回 `UdpChannel` 收发） | `ServerService::{new,new_with_world,poll,step_once,run,shutdown,lease,stats}`、`ClientService::{connect,poll,send_input,reconnect,disconnect}`、`ClientAuth`、`NatUdpConfig`/`establish_udp_channel`；租约重连依赖 security 认证身份（同名显示名不能接管）；NAT UDP 通道是明文不可靠数据助手（敏感数据需上层加密），不含 ICE/TURN 标准；不修改 link/secure/nat/predict 原有格式 |
| 编辑器工具链 | `trit-editor` | `SceneWorkspace`（按名多场景文档、增删改名/active、按名路由 apply/undo/redo/事务/选中/捕获预制体、save/save_as/save_all、dirty/summary、上限 64）；新命令 `SpawnRich`/`SetComponents`/`RemoveComponents`/`ComposeScene`/`CapturePrefab` 与新 outcome；三路合并 `merge_scenes(base,ours,theirs,MergePreference)`（组件/父级/存在性冲突、`ParentCycle` 修复、Ours/Theirs/Unresolved、next_id/子顺序确定、稳定冲突列表）；`scan_scene_asset_refs`/`SceneWorkspace::asset_references`/`locate_asset_refs`（默认组件 `render.asset/asset/texture/model`，数字/文本匹配）；无界面 CLI 二进制度 `trit-editor`：`validate`（scene/prefab/world 自动识别批量）、`convert`（批量规范输出保护输入）、`diff`、`merge [--prefer]`、`refs [--component] [--asset]`、`help` | `SceneWorkspace`、`merge_scenes`/`MergePreference`/`MergeConflict`、`AssetRefRules`/`scan_scene_asset_refs`、`trit_editor::cli::run`、`crates/trit-editor/src/bin/trit-editor.rs`；无 GUI；合并不自动写冲突文件（CLI 无 prefer 冲突退出码 1） |
| 质量与生产化 | `trit-qa`、`scripts/quality.ps1`、`docs/QUALITY.md`、`.github/workflows/ci.yml` | `trit-qa::migration`（12 个 `FormatFamily` 检测、`migrate_text` 规范化、`migrate_binary` 完整解码验证 replay/save 容器、Future/Unsupported 版本拒绝、v1 冻结基线）；12 个 canonical golden fixtures（scene/prefab/prefab-lib/schema/diff/anim clip/cook project/manifest/bundle/runtime checkpoint/runtime replay/runtime save），golden 测试含语义兼容与 `TRIT_QA_BLESS=1` bless；确定性 fuzz/属性测试（10 文本家族×240 变异、随机 Scene/AnimClip/Manifest/Bundle/Checkpoint 属性、错误字节鲁棒性）；6 项基准（`examples/quality_bench.rs`，release 约 0.5s 全部预算内，`--enforce-budget`）；`scripts/quality.ps1`（显式 E:/D: 目标，fmt/clippy/test/release bench）；CI 增加 Linux quality step、独立 `quality` job 与 macOS job（保留原 Linux/Windows/Lean） | `trit_qa::migration::{detect,migrate_text,migrate_binary}`、`trit-qa` tests/fixtures、`trit_qa::bench::run_benchmarks`、`scripts/quality.ps1`、`docs/QUALITY.md`；v1 是首个冻结格式（没有伪造历史 v0），版本迁移框架为未来 v2 留入口；benchmark 预算宽松且不用于正确性判定；CI macOS 未本地执行（本地验证 YAML/脚本） |

示例命令（Windows 上务必显式 target/TMP 到 E:/D:，不要 C 盘编译）：
`CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=E:/cargo-target/trit-engine TMP=D:/tmp TEMP=D:/tmp cargo test -p trit-scene -p trit-anim -p trit-editor -p trit-netcode -p trit-netsvc -p trit-qa --offline`
与 `powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/quality.ps1`。本轮不涉及物理求解器、真实音频设备或 demo。

### 通用场景网络服务与 LSSMJ 资产运行链路（v0.9）

| 方向 | 位置 | 已实现 | 入口与边界 |
| --- | --- | --- | --- |
| 通用场景权威网络服务 | `trit-netsvc`（新增 `scene_*` 模块） | `SceneServerService`（接受已配置 `SecureServer` + 权威 `SceneRuntime`，accept/worker 线程 + 有界队列，`poll/step_once/run`，`tick_interval_ns` 与 runtime fixed_dt 独立可配；`ReplicationFilter::{all,only,without}` 生成 `ReplicationSnapshot`，每 tick `SnapshotHistory::encode_for` 按各客户端 ack 发全量/增量 `TRITNCD1` 快照；`SceneInputHandler` 通用输入回调 + `ResourceInputHandler` + `KinematicInputHandler`；`SceneClientId`/`SceneSessionToken` + secure `peer_identity` 租约、断线重连恢复同 client/session、`lease_ticks=0` 立即失效、在线同身份接管；输入 seq 严格递增/重复旧 seq 拒绝/handler 失败回 CommandAck 不推进 seq；backpressure/坏帧只影响该连接）与 `SceneClientService`（PSK/Password TLS 连接、Join/Welcome、镜像 `ReplicationSnapshot`、全量/增量应用与 base 缺失 `RequestFull`、Ack、`CommandAck/Reject`、显式/自动重连、`replicated()`/`entity_components()`）；独立 `TRSC` 帧经中性 link `Snapshot` 信封承载于 `SecureConnection`（因 secure 公开 API 只收发 link Message；3 处常量校验 link Limits，文档写明）；通用实体预测/回滚：`ScenePredictionConfig` + `RollbackPredictor<EntityKinematicState>`，`predict_velocity` 本地推进、快照 `acked_input_seq` 触发 `on_authoritative` 重放 pending、`predicted/visual/correction`、mispredicted 校正；`KinematicInputHandler` 以相同 `EntityKinematicState::advance` 在服务端应用 | `SceneServerService::{new,step_once,poll,run,shutdown,leases,stats}`、`SceneClientService::{connect,poll,send_input,predict_velocity,reconnect,disconnect,replicated}`、`ReplicationFilter`、`SceneInputHandler`、`ResourceInputHandler`、`KinematicInputHandler`、`ScenePredictionConfig`、`SceneNetError`；旧 `ServerService`/`ClientService`（World）完全保留；TLS 承载，不含加密 UDP 数据面整合（可靠 UDP/拥塞控制仍在 `trit-netcode::ReliableConnection`，通过 NAT `UdpChannel` 组合）；租约过期不自动 despawn runtime 实体；不触碰物理求解器/真实音频 |
| LSSMJ 资产运行链路 | `50-app/trit-cook-lssmj` | `PngImporter` 可选 settings `texture_id`（产物 label `texture_id` 规范十进制）与 `GlbImporter` 可选 settings `model_id`（产物 `model_id`），无设置时旧产物不变；`build_lssmj_assets(&RuntimeAssetLibrary)` / `LssmjAssetLoader::{load_from_paths,load_from_runtime}`：`rgba8`（`TRITIMG1`）→ `ImageAsset::new_rgba` → `TextureLibrary`，`glb` → `ModelAsset::from_glb` → `ModelLibrary`，`manifest` → `AssetManifest::from_json` → `MaterialLibrary` + `bind_model` + `AssetLibrary::validate`；严格错误 `LssmjLoadError`（缺失/重复 numeric id、缺纹理/模型、坏 cooked 图/GLB/manifest、容量）；`LssmjAssetHotReload::{new,poll,reload_now}` 包装 `RuntimeHotReload`，重建 LSSMJ 库成功才原子替换、失败保留旧库并记录 `last_error` | `build_lssmj_assets`、`LssmjAssetLoader`、`LssmjRuntimeAssets`、`LssmjAssetHotReload`、`LssmjReloadReport`、`PNG_TEXTURE_ID_LABEL`/`GLB_MODEL_ID_LABEL`；仅 50-app 适配 crate，不在引擎核心依赖 LSSMJ；cooked 纹理/模型必须带 `texture_id`/`model_id` 且材质清单声明的纹理/模型都必须已 cook；运行时热重载层 `RuntimeHotReload` 可能已接收新 manifest 而 LSSMJ 重建失败时旧 LSSMJ `AssetLibrary` 保持不变（`reload_now`/下次变化可重试）；不改 trit-window/demo 与 LSSMJ 源码 |

### 收尾、数据面、LSSMJ 资产桥与质量生产化（v1.0）

| 方向 | 位置 | 已实现 | 入口与边界 |
| --- | --- | --- | --- |
| 场景网络数据面与独立服务端 | `trit-netsvc`（`scene_udp`/`scene_aoi`/`scene_bandwidth`/`scene_validator`/`scene_command`、`src/bin/trit-netserver.rs`） | 可靠 UDP 数据面：`SceneServerConfig::udp` / `SceneClientConfig::udp`（直连与 NAT 中继两种 `SceneUdp*Config`），TLS `UdpOffer`/`UdpAccept` 后双方 `ReliableConnection` 发送 24 字节 `TRITUDP1` 握手，`Input`/`Ack`/`Snapshot`/`CommandAck`/`Reject` 走可靠 UDP（分片/ACK/RTO/拥塞控制），`UdpDisable`/`RequestFull`/`Leave` 留 TLS；`fallback_to_tls` 与 `suspend_udp`/`resume_udp` 回退/恢复，NAT 中继非阻塞 `UdpChannel::try_recv`；`SceneClientService::{udp_stats,udp_active,udp_offered,suspend_udp,resume_udp}`；AOI：`SceneAoiConfig`（半径/滞回/最近实体上限、`set_client_focus`，清焦点强制全量快照）；带宽预算：`SceneBandwidthBudget` token bucket（超出则跳过本 tick、保留 ack 基线，统计 throttled/bytes）；输入校验：`SceneInputValidator`/`VelocityLimitValidator`/`InputRateValidator`/`ValidatorChain`（拒绝 `PolicyRejected`、不调 handler、不推进 seq）；录制：`recording` / `start_recording` / `take_recording` 导出 `SceneNetReplay`（可 `to_bytes`/`play`）；通用组件命令预测：`SceneComponentPredictionConfig` + `predict_command`（`Set/Remove/Upsert`，`SceneComponentState` 回滚重放、mispredicted 报告）；`trit-netserver` 无头二进制：`--config` key=value + CLI 覆盖、`--bind`/`--udp-bind`、`--cert/--key`、`--psk user:64hex`、`--password user:pass`、租约/tick/连接上限/`--without` 过滤、`--log-file`、`--metrics-file`（JSON，周期/退出时）、`--shutdown-file`/`--max-ticks`/`--run-ms` 优雅退出、`--instance` 多实例 | `SceneServerConfig::{aoi,bandwidth,recording,udp}`、`SceneClientService::{predict_command,command_predictor,...}`、`SceneUdpClientConfig`/`SceneUdpServerConfig`、`trit-netserver`；UDP 可靠层不加密（NAT 通道明文，敏感流量继续走 TLS）；租约过期不自动 despawn 实体；旧 `ServerService`/`ClientService` 与 v0.9 行为保留 |
| LSSMJ 资产桥闭环 | `50-app/trit-cook-lssmj`（`cooked_runtime.rs`/`cooked_image.rs`/`refs.rs`/`external_importer.rs`） | `CookedAssetRuntime`：`RuntimeAssetLibrary` → 原子切换 `apply_to_backend`/`poll_and_apply` 到 `SceneWgpuBackend`，GUID 引用计数 acquire/release/evict、按 GUID 变更报告与泄漏检查；`LssmjRuntimeAssets` GUID 索引（`asset_info`/`texture_id_guid`/`model_id_guid`/`material_guid`/依赖闭包）；场景引用校验 `validate_scene_asset_refs`、`resolve_scene_asset_value`、`scene_refs_for_guid`（`render.asset`/`asset` 等组件数字或 GUID 文本 ↔ 材质/模型/纹理，优先级 material→texture→model）；`TRITIMG1` cooked 图编解码；`trit-cook-lssmj-importer`（`TRITIMP1` 外部 importer 协议）并把 PNG/GLB importer 接入 `trit-assets` 的外部 importer CLI/`watch` | `CookedAssetRuntime::{load,switch_to,poll_and_apply,apply_to_backend,acquire,release,...}`、`validate_scene_asset_refs`、`scene_refs_for_guid`、`encode/decode_cooked_image`、`register_lssmj_external_importers`、`trit-cook --external-importer image.png=...`；仍仅在 50-app 适配层依赖 LSSMJ；不触碰物理求解器/真实音频设备 |
| 场景/动画/编辑器深化 | `trit-scene`、`trit-anim`、`trit-editor` | `trit-scene`：运行时嵌套预制体引用与 override 传播、场景事件订阅/索引扩展（`prefab_runtime`/`events`/`index`）；`trit-anim`：`Blend2D`、根运动（`extract/sample/apply_root_motion`、累加器）、IK 元数据（`IkChain`/`IkMetadata`、场景/层级校验、`trit-anim-ik 1`）、状态机文本快照（`trit-anim-sm 1`，含完整 player/crossfade 状态）、统一动画图（`AnimationGraph`/`RunningAnimationGraph`、树/状态机层、参数传播、`trit-anim-graph 1`）；`trit-editor`：schema 强制（`SceneDocument`+`SchemaPolicy`+`SceneWorkspace`）、预制体库命令 `apply_library_prefab`/`load_prefabs`/`save_prefabs`、命令脚本（`trit-editor-script 1` 解析/执行/事务/失败整体回滚）、cooked 资产引用跳转、统一 `SceneDiff`/`apply_scene_patch`/`merge_scenes_via_patch` 与 CLI 批量/脚本入口 | `PrefabInstance` 运行时嵌套引用、`AnimationGraph::{to_text,from_text,instantiate}`、`RunningAnimationGraph::{advance,sample,apply}`、`IkMetadata::{validate_scene_hierarchy,to_text,from_text}`、`AnimationStateMachine::{to_text,from_text}`、`SceneDocument::{set_registry,open_with_registry,...}`、`parse_script`/`apply_script`；不实现 IK 求解器、不替换旧格式；嵌套预制体保存仍展平，运行时引用为增量能力 |
| 内容/运行时其它缺口 | `trit-config`、`trit-l10n`、`trit-input`、`trit-audio`、`trit-mod`、`trit-wasm`、`trit-stream`、`trit-save`/`trit-replay` | 新增 `trit-config`（CVar 注册表、类型/范围校验、控制台命令/变量、文本持久化）；新增 `trit-l10n`（Locale 解析/规范化、消息表与 plural/参数插值、回退链、目录、严格文本）；`trit-input` 新增 `ActionMap` 键位绑定持久化（`trit-input-bindings 1`、CRLF/记录顺序规范化、冲突报告、原子 save/load）；`trit-audio` 新增 `SceneAudio`/`spatialize`/`AudioListener`/`SpatialParams`/`AudioEvent`（毫米空间距离衰减+声像、事件队列上限 256、每事件/全局配音限额与优先级抢占、监听者/声源移动更新、一次性 voice 自动清理，仍纯逻辑无设备）；`trit-mod`/`trit-wasm` 增加通用场景宿主/桥（scene host、沙箱内查询/命令）；`trit-stream` 增加 `GenericSceneStreamer` 与 `GenericAsyncSceneLoader`（通用 Scene 读写/合成/容量/预算/取消，旧 Runtime 路径保留）；`trit-save`/`trit-replay` 支持 checkpoint v2（`system_states`）与网络回放 `SceneNetReplay`/`NetInput`/录制器/二进制编解码 | `trit_config::{ConfigRegistry,Console,...}`、`trit_l10n::{Locale,MessageTable,Catalog,...}`、`ActionMap::{to_text,from_text,save,load}`、`SceneAudio::{post_event,flush_events,render,update_listener,move_voice}`、`GenericAsyncSceneLoader`、`SceneNetReplay`；旧 World 路径/格式/测试全部保留；物理求解器、真实音频设备、GUI 编辑器仍未做 |
| 质量与生产化 | `trit-qa`、`crates/trit-netsvc/tests/*`、`fuzz/`、`scripts/quality.ps1`、`docs/QUALITY.md`、`.github/workflows/ci.yml` | golden/migration 对齐 v2（历史 v1 checkpoint/save 仍加载并可升级，新增 `runtime_checkpoint_v2`/`runtime_save_v2` fixtures，共 14 个）；确定性 fuzz/属性扩展；新增 `trit-qa/tests/soak.rs`（10k 实体场景/索引、4096 实体最大快照 delta、31% 丢包 200 消息可靠 UDP soak）与 `bench` 两个新工作负载（`netcode_delta`、`reliable_udp_loss`，共 8 项）；trit-netsvc 新增 `fuzz_wire`（4k 变异）、`scene_advanced`（AOI/带宽/校验器/录制/命令预测/`JoinResume` 增量基线恢复/UDP 回退恢复）、`scene_udp_nat`（真实 RelayServer 中继）、`headless_server`（双实例进程 + 配置文件/日志/JSON 指标/优雅退出）、`soak`（2 客户端 80 tick + 租约重连）；50-app `trit-cook-lssmj/tests/fuzz_bridge.rs`（cooked 图/PNG/GLB/TRITIMP1 变异）；`fuzz/` 真实 cargo-fuzz/libFuzzer 目标 5 个（`scene_text`/`anim_text`/`wire_frames`/`data_containers`/`assets_cook`）及种子语料；`scripts/quality.ps1` 增加 netsvc soak；CI `quality` job 增加 nightly+cargo-fuzz 真实 fuzz smoke | `trit-qa` tests/fixtures、`tests/soak.rs`、`fuzz/fuzz_targets/*`、`cargo fuzz run <target> -- -runs=N`、`scripts/quality.ps1`、`docs/QUALITY.md`；真实 libFuzzer 在 Linux/WSL2/CI 运行（Windows GNU 工具链缺 libFuzzer C++ 运行时所需 clang/MSVC）；benchmark 预算宽松只拦灾难性回归；macOS CI 仍为配置级（未本地执行） |

示例命令（Windows 务必把 target/TMP 显式指到 E:/D:，不要 C 盘编译）：

```text
CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=E:/cargo-target/trit-engine TMP=D:/tmp TEMP=D:/tmp cargo test --workspace --offline -j 1
CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=E:/cargo-target/trit-engine TMP=D:/tmp TEMP=D:/tmp cargo test -p trit-netsvc -p trit-qa -p trit-audio --offline -j 1
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/quality.ps1
```

真实 fuzz（WSL2/Linux）：`cargo fuzz run scene_text -- -runs=1000` 等 5 个目标；50-app：`CARGO_TARGET_DIR=E:/cargo-target/trit-window cargo test --workspace --offline`。本轮仍不涉及物理求解器、真实音频设备、GUI 编辑器或新 demo 细节。

### 全引擎补全：3D 刚体物理、真实音频设备、IK 求解器与 AI 桥（v1.1）

本轮把此前明确留空的引擎核心能力一次性补齐：真实 3D 刚体物理求解器、真实音频输出设备、IK 求解器和编辑器 AI 桥。新增 crate 均为零第三方依赖（`trit-audio-device` 直接用原始 COM FFI 调 WASAPI）。

| 方向 | 位置 | 已实现 | 入口与边界 |
| --- | --- | --- | --- |
| 3D 刚体物理 | `crates/trit-physics`（新，零依赖） | 形状 `Shape::Sphere / Box{half_extents}（有向 OBB） / Capsule{radius, half_height}`；`PhysicsWorld`（重力、`SolverConfig`、`step`、`contacts`、`kinetic_energy`、`step_index`）与 `BodyDesc`/`RigidBody`（Fixed/Dynamic、质量、主轴惯量张量、恢复系数、摩擦、线/角阻尼、重力倍率、力/力矩/冲量累积、`velocity_at`）；窄相位六种配对全覆盖（球-球、球-盒 OBB、球-胶囊、胶囊-胶囊、盒-胶囊、盒-盒 SAT 15 轴 + 参考面裁剪 ≤4 接触点 / 边-边最近点）；半隐式欧拉 + 顺序冲量（累积法向冲量、双切线库仑摩擦、阈值恢复、预计算恢复偏置）+ 精确四元数积分 + 分裂冲量位置修正（不向速度注入能量）；接触按 body 索引升序生成、逐迭代固定顺序，逐位确定性 | `PhysicsWorld::{new,earth,add_body,add_dynamic,add_fixed,step,contacts,kinetic_energy}`、`BodyDesc::{dynamic,fixed,at,with_rotation,with_linear_velocity,with_angular_velocity,with_mass,with_restitution,with_friction,with_damping,with_gravity_scale}`、`Quat::{from_axis_angle,from_euler_xyz,rotate}`、`meters_to_mm`/`mm_to_meters`；示例 `cargo run -p trit-physics --example physics_demo --offline`；边界：无关节/约束、无 CCD(TOI)、无软体/布料/流体/破碎、无休眠岛、无多线程求解；单位米/千克/秒，`step` 将 dt 夹到 0.1s（大间隔由调用方子步）；不替换旧 `trit-world` 整数毫米求解器，两者并存 |
| 真实音频输出设备 | `crates/trit-audio-device`（新，零第三方依赖） | Windows 原始 COM FFI 实现 WASAPI 共享模式事件驱动渲染流：`CoCreateInstance(MMDeviceEnumerator)` → 默认渲染端点 → `IAudioClient::Initialize(EVENTCALLBACK|NOPERSIST, 200ms)` → `SetEventHandle` → `GetService(IAudioRenderClient)`，独立 MTA 线程按设备 buffer 拉取 `fill(&mut [f32], sample_rate, channels)` 回调并写回；解析 `WAVEFORMATEX`/`WAVEFORMATEXTENSIBLE` 混音格式（f32 32-bit、PCM 16/32-bit、任意声道数，超 2 声道补零/单声道折叠）；`encode_device_samples` 钳制并编码；`WavSink` 把同一回调离线写成 32-bit float WAV；`StreamResampler` 流式线性重采样/声道映射；`DeviceStream` Drop/`stop` 发停止标志并 join（等待事件 50ms 超时）；非 Windows 返回 `DeviceError::Unsupported` | `DeviceStream::{open_default,info,stop}`、`DeviceInfo`/`SampleFormat`/`DeviceError`、`WavSink::{new,render,to_wav,pcm_bytes,frames}`、`StreamResampler::new/process`、`backend_available`；`#[ignore]` 的 `opens_default_output_when_available` 在带端点机器上手动运行通过（实测 48000 Hz / 2ch / F32 / 32-bit / buffer=9600 frames）；不伪造无声设备，无端点时显式报错，50-app 游戏窗口遇错静默回退并记录日志 |
| IK 求解器 | `crates/trit-anim/src/ik.rs`（扩展） | 在既有 `IkMetadata`/`IkChain` 校验之上新增纯 FABRIK 求解器：`solve_ik_chain(chain, positions_mm, target_mm, pole_mm)` 精确保持各段骨长，不可达目标沿根→目标方向拉直（iterations=0），极向量把中间关节绕根→效应器轴旋转到极方向所在的弯曲平面（保持长度与端点），`weight` 在解与输入姿态间线性混合，`tolerance_mm` 判定 `reached`，非有限值/数量不匹配/非法链路返回 `AnimError::InvalidIk`；`solve_ik_chain_scene(scene, chain, target_mm)` 从 `Scene` 读取关节/极实体世界坐标（层级局部变换自动累加） | `IkSolution{joint_positions_mm,iterations,error_mm,reached}`、`solve_ik_chain`、`solve_ik_chain_scene`；`tests/ik_solver.rs` 6 项测试（可达性/骨长、不可达拉伸、极向量翻转弯曲平面、权重混合与 0 权重、坏输入、Scene 包装）；仅求解关节位置，不写回场景旋转（调用方据位置差求旋转），不做角度限制/碰撞规避/多链同时求解 |
| AI 桥（MCP） | `50-app/trit-window/src/bin/trit-gui.rs`（新 bin） | `trit-gui mcp [--root <dir>]`：JSON-RPC 2.0 over stdio 的 Model Context Protocol 服务（`initialize`/`notifications/initialized`/`ping`/`tools/list`/`tools/call`/`resources/list`/`prompts/list`，未知方法 -32601、解析错误 -32700）；`trit-gui call <tool> [json-args]` 单次 CLI；`tools` 输出工具清单。19 个工具直接复用 `AnimationSequence`：`timeline.state/sample/load/save/reset_default/set_playhead/select_clip/add_transform_key/add_camera_key/set_key_interp/set_fade_curve/move_clip/trim_clip/ripple_trim/roll_cut/slip_clip/split_at_playhead/duplicate_clip/delete_clip`（严格参数校验、`isError` 错误内容、原子保存到 `assets/animations/studio_sequence.motion.json`） | `trit-gui`、`tests::mcp_initialize_list_and_timeline_tools_roundtrip`；只操作时间线文档（不驱动 GUI 窗口/截图）；与编辑器和 `trit-window` 共享同一份 `AnimationSequence` 语义与 `trit-animation 1` 契约 |

**游戏窗口真实音频接入（50-app）**：`DeviceAudio`（`src/device_audio.rs`）在 `App::new` 打开默认输出端点，独立线程内维护 `trit_audio::Mixer`（`DeviceState`）：场景/联机模式循环播放 `sentinel_hum`，`collect/pulse/win/lose` 事件映射为一次性提示音；随游戏 `playing` 状态静音/恢复（暂停即停 loop），World 模式关闭 loop，Scene 模式开启；`DeviceClip` 来自 `slice_audio::device_clips()`。无音频端点时记录 `audio output device unavailable` 并保持原有纯 PCM `SliceAudio` 统计逻辑。实测日志：`audio output device opened: 48000 Hz 2 ch F32 32-bit buffer=9600 frames`，游戏窗口 101 帧正常退出。

**验证与层约束**：`cargo test --workspace --offline -j 1` 全工作区通过（EXIT=0，289 个测试套件共 **2372** 项通过，含真实 WASAPI 端点 `--ignored` 不计入默认运行）；`trit-physics` 13 项测试 + 1 项 doctest 通过（`physics_demo` 输出 6 bodies 稳定）；`trit-audio-device` 3 项测试 + 1 项 doctest 通过 + 1 项真实端点测试 `--ignored` 通过；`trit-anim` 新增 `ik_solver` 6 项 + 原 `ik` 4 项通过；`trit-runtime --test layers` 2 项通过（`ALLOWED` 补入 `trit-physics`、`trit-audio-device`、`trit-media`，并同步 `docs/LAYERS.md`）；50-app `scripts/check.ps1` 全门禁通过（fmt + clippy + **181** 项测试 + 120 帧窗口验收 `final_hash=97c8cb34067bb358`，新增 `device_audio` 2 项与 `trit-gui` 1 项），宿主 120 帧验收 `final_hash=2466dbeb28092987 viewport_embedded=true`。Windows 上 `cargo fmt --all` 在路径依赖较多时会超出 rustfmt 命令行长度限制，`50-app/scripts/check.ps1` 已改为 `cargo fmt -p trit-window -p trit-cook-lssmj -- --check`；引擎侧请用 `cargo fmt -p <crate>` 或 `cargo fmt --all`（Windows 下若报 os error 206 同样按 crate 运行）。

### 视频解码：`trit-video`（v1.2，2026-12-20）

本轮补齐无头视频导入与解码能力（`crates/trit-video`，不依赖引擎其它 crate，渲染无关）：

| 能力 | 实现 |
| --- | --- |
| 容器/编码嗅探 | `DecodedVideo::decode(&[u8])` / `decode_file(&Path)` 按魔数识别：`GIF87a/89a`、`APNG`（PNG 签名 + `acTL`）、`RIFF AVI `、`YUV4MPEG2`；静态 PNG 明确返回 `Unsupported` |
| GIF | `gif 0.14`（关闭默认 feature）+ `weezl`，RGBA 输出、逐帧合成透明像素、Disposal `Any/Keep/Background/Previous`、帧延迟 10ms 单位、`NETSCAPE2.0/ANIMEXTS1.0` 判定循环 |
| APNG | `png 0.18` `next_frame`/`next_frame_info`：解析 `acTL`/`fcTL` 子帧矩形与偏移，自行完成 `DisposeOp::None/Background/Previous` 与 `BlendOp::Source/Over` Alpha 合成，`num_plays` 判定循环；支持 IDAT 非动画默认帧跳过 |
| MJPEG AVI | 自研 RIFF 解析：`hdrl/avih`、`strl/strh+strf`、`movi` 视频块 `##dc/##db`（含 `LIST rec` 递归），按流索引筛选；`MJPG/JPEG/dmb1/AVDJ` 帧由 `jpeg-decoder 0.3.2`（`default-features=false`，零依赖）解码为 RGB24/L8/L16→RGBA |
| 未压缩 AVI | `BI_RGB` 24/32-bit，`strf` 正高度 bottom-up / 负高度 top-down，24-bit 行 4 字节对齐 |
| Y4M | 头解析 `W/H/F/C`，支持 `C420/C420jpeg/C420mpeg2/C420paldv/C422/C444/Cmono`，BT.601 limited-range 转 RGBA |
| 时间与随机访问 | 每帧 `duration_s` + 累计起点 `frame_starts()`；`frame_index_at(time)` 二分并夹取首尾；`frame_at/sample_rgba`；`thumbnail_fit(max_w,max_h)` 保比例缩略图与 `thumbnail_fill(w,h)` 居中裁剪缩略图 |
| 资源上限 | `MAX_VIDEO_INPUT_BYTES=64MiB`、`MAX_VIDEO_DIMENSION=1920`、`MAX_VIDEO_FRAMES=480`、`MAX_VIDEO_FRAME_BYTES=16MiB`、`MAX_VIDEO_DECODED_BYTES=192MiB`；超限返回 `VideoError::TooLarge`，空/未知/截断返回 `Empty/Unsupported/Invalid` |

- **验证**：`trit-video` 3 项单测（空/未知输入、维度/帧数上限、时间采样与缩略图确定性）+ 6 项集成测试（真实 GIF/APNG/MJPEG AVI/Y4M 固定样本解码、静态 PNG 与截断/坏 JPEG 拒绝、手工构造 raw RGB24 AVI bottom-up/top-down 像素校验）；clippy `-D warnings` 通过；`trit-runtime --test layers` `ALLOWED` 补入 `("trit-video", &[])` 并通过；全工作区 `cargo test --workspace --offline -j 1` 通过（**292** 个测试套件共 **2381** 项通过，较 v1.1 +9 项）。
- **50-app 接入**：`trit-window` 新增 `video_lib`（扫描 `<assets>/videos`、导入/解码/缩略图缓存、内置程序化 Y4M 演示片段兜底），时间线新增 `video` 轨道/剪辑（`TrackKind::Video`/`ClipKind::Video`，与 skeleton/audio 相同的 `source_in_s` 裁剪/波纹/滚动/滑移/滑动/分割/源偏移/严格 JSON 语义，胶片缩略图随源偏移滚动）、`+视频` 按钮、拖放视频文件导入、展馆 `视频馆`（预览舞台 + 可点击胶片条 + 播放/暂停/逐帧/循环 + 进度/编解码元数据 + 一键加入时间线）；`trit-gui` 新增 `timeline.add_video_clip`（24 个工具）；随仓附带 `assets/videos/{orbit.gif,pulse_grid.apng,sentinel_scan.avi,tech_demo.y4m}` 真实素材。仍不做：H.264/HEVC/AV1/VP9 等授权/复杂编码器、MP4/MKV/WebM 容器、音视频同步解码与硬件加速；AVI 仅 MJPEG/未压缩 RGB，不解析音轨。

### 自动绑骨与本地神经蒙皮：`trit-rig`（第 132 轮，2026-12-28）

新增第 42 个 workspace crate `crates/trit-rig`，纯 Rust 零依赖、`#![forbid(unsafe_code)]`、`#![deny(missing_docs)]`，对齐引擎整数毫米 / Q16 权重约定，不碰求解器、场景/回放格式与渲染。

| 模块 | 实现 |
| --- | --- |
| `voxel.rs` | 按最长包围盒轴分辨率（`8..=48`，上限 1,500,000 体素）体素化；点到三角形距离标表面；边界 6 邻域洪泛区分内部；封闭体用 `surface ∪ interior`，薄壳/开放网格自动回退表面域；26 邻域整数代价 Dijkstra |
| `skeleton.rs` | 无模板测地中线骨架：最厚种子 → 迭代选离树最远站点（最多 12）→ 树内最短路连接 → 度 2 链收缩为骨 → 最高度分支 BFS 定根；`max_joints` 通过反复裁剪最短叶骨严格满足；关节命名 `joint_0..` |
| `skin.rs` | Geodesic Voxel Binding 教师权重（逆距离/逆距离平方混合）、Jacobi Laplacian 平滑（默认 2 轮）、最多 4 影响、Q16 总和 65535；`skin_mesh` 可对既有骨架单独绑权重 |
| `neural.rs` | 端侧 `LocalSkinNet`：`(2*bones+3) -> hidden(默认 8) -> bones` tanh MLP，输入每骨两档测地指数特征 + 归一化 xyz；xorshift 确定性初始化、纯 Rust SGD + weight decay（默认 24 epochs / lr 0.08）蒸馏教师概率；`forward`/`predict`/`train`/`softmax` |
| 公开 API | `auto_rig(&Mesh, &AutoRigOptions) -> Result<AutoRigResult, RigError>`、`AutoRigOptions`、`AutoRigResult`、`AutoRigReport`、`SkinOptions`、`SkinWeights`、`Skeleton`/`Joint`/`Bone`、`LocalSkinNet`、`Mesh`、`RigError` |

**实测**：`examples/auto_rig_demo.rs` 的 930 顶点 / 1856 三角形 T 形封闭网格在 `voxel_resolution=24` 下得到体素 `[23,24,8]`（cell 65 mm、surface 980 / interior 96 / solid 1076）、10 关节 / 9 骨；神经细化 24 epochs 蒸馏 loss `0.03486 -> 0.00417`（-88%）；debug 单次 `auto_rig` 约 161.8 ms（含两次体素化，release 未测）。`tests/auto_rig.rs` 9 项集成测试通过（`cargo test -p trit-rig --offline`，0.18s）；`cargo clippy -p trit-rig --all-targets -- -D warnings` 0 warning；`cargo fmt -p trit-rig` 已执行；分层测试登记 `("trit-rig", &[])`。

**边界与后续**：骨架为几何启发式，无左右/人体语义、对称性、模板或关节限制；站点预算上限 12 小于 `MAX_JOINTS=32`；`auto_rig` 为诊断体素化一次、`skin_mesh` 内部再体素化一次；没有场景/资产序列化，也尚未接入 `trit-anim` / 导入器 / 编辑器；无 GPU 批处理或跨资产预训练权重。调研与路线见当前工作目录 `01-自动绑骨与蒙皮调研与方案.md`。

### 神经布料入仓与 `trit-rig` 蒙皮接入：`nedo-trit`（第 133 轮，2026-12-28）

把原先位于 `C:\Users\lbx13\tmp\nedo-trit` 的纯 Rust NeDO 神经布料工程复制进引擎 workspace，成为第 43 个成员 `crates/nedo-trit`（package `nedo-trit`，edition 2024），只依赖 `trit-rig`，不再依赖旧仓 `C:\Users\lbx13\trit\crates\trit-core`。

| 项 | 实现 |
| --- | --- |
| 三值线格式内置 | 新增 `src/pack.rs`：`Ternary` + 5-trit/byte `pack` / `unpack_canonical`（`False=0/Unknown=1/True=2`，低位优先，非法字节 `>=243` 与高位非零 padding 均报错），替代外部 `trit-core` 依赖；带独立单测 |
| `SkinnedBody` 消费 `trit-rig` | `rollout_bodies.rs` 的 `SkinnedBody` 改为每顶点 4 影响 `[usize;4]` + `[f32;4]`；`auto_rig` 把米制顶点 ×1000 转成 `trit_rig::Mesh`，调 `trit_rig::auto_rig`（`voxel_resolution=20`、`max_joints=bone_count.clamp(2,32)`、默认测地教师 + 本地神经细化），把骨架关节/父级、`skeleton.bones()` 的 `child_joint` 映射回 LBS 关节索引，Q16 权重 /65535 转 f32；`trit-rig` 拒绝退化网格时才回退旧的按轴均匀绑骨 |
| 兼容性 | `tube_x` 保留将关节重排到管轴中心线的演示修正；`pose` 校验父关节必须先于子关节；`rollout_extra` 的 LBS 蒙皮测试改为按 `body.joints.len()` 动态构造旋转（拓扑骨架对直管只收缩为 2 端点关节） |
| 验证 | `cargo test -p nedo-trit --offline`：**21 passed / 0 failed**（0.06s，原 19 项 + `pack` 单测 + `SkinnedBody` 消费 `trit-rig` 单测）；`cargo clippy -p nedo-trit --all-targets -- -D warnings` 通过；`cargo fmt -p nedo-trit` 已执行；`trit-runtime --test layers` 2 passed（`("nedo-trit", &["trit-rig"])`）；`scripts/check-render-boundary.ps1` 扫描 45 manifests OK |

**仍未做**：`nedo-trit` 还是独立二进制/库形态，没有接入 `trit-scene` / 场景文本 / 回放格式，也不能被编辑器或 `trit-runtime` 直接调度；LBS 仍是线性混合（非双四元数）；原 `C:\Users\lbx13\tmp\nedo-trit` 副本保留未删，后续以 workspace 版本为准。

### 神经布料场景/回放接入、DQS 与长骨细分（第 134 轮，2026-12-28）

| 项 | 实现 |
| --- | --- |
| `trit-cloth` 适配 crate | 新增第 44 个 workspace 成员 `crates/trit-cloth`（依赖 `trit-scene` / `trit-scene-runtime` / `trit-replay` / `nedo-trit`）：`ClothSpec` 映射为 `cloth` 组件、`cloth.positions`（mm `Vec3i` 列表）、可选 `cloth.pins` 与一次性 `cloth.impulse`；`spawn_cloth` / `read_cloth_positions` / `pins_component` / `impulse_component` |
| 场景运行时与回放 | `ClothSystem` 实现 `System`，`step_scene` 先全量校验再步进（失败不改场景/状态），`save_state` / `load_state` 把浮点状态与历史写入 `SceneRuntime` 检查点；`add_cloth_system(runtime, ...)` 注册到 `Update` 阶段；`record_cloth_replay` / `play_cloth_replay` 复用 `SceneReplayRecorder` / `SceneReplay::play_with`，可用 `SetComponent` 命令改 `cloth.pins` 或注入 `cloth.impulse`，回放 digest 逐帧一致 |
| `nedo-trit` 库接口 | `main.rs` 拆为薄 CLI + `lib.rs` / `api.rs`：公开 `ClothOptions`、`ClothSim`（`new`/`set_pins`/`apply_velocity_impulse`/`step`/`snapshot_text`/`restore_snapshot_text`）、`grid_cloth_mesh` / `grid_pin_row`；`Network` 可 `from_ntp_bytes`/`from_ntp_file` 加载 NTP v1，也可 `zero()` / `gradient_descent(gain)` 生成确定性解析负梯度优化器（无 NTP 时场景/回放可直接跑） |
| DQS 蒙皮 | `SkinnedBody::pose` 从 LBS 改为双四元数蒙皮：逐骨刚性变换转单位对偶四元数，按 4 影响做反极性混合后归一化应用到顶点；170° 扭转下共权重线段长度保持刚性（旧 LBS 会塌缩到约 8.7%） |
| 长骨细分 | `Skeleton::subdivide_long_bones(min_joints)` 在父先子序下反复把最长骨在中点插入新关节并重命名；新增 `auto_rig_with_min_joints(mesh, options, min_joints)`，`auto_rig` 仍等价于 `min_joints=2`；`SkinnedBody::auto_rig` 以 `min_joints=max_joints=bone_count.clamp(2,32)` 调它，直管拓扑不再只剩 2 个端点关节 |

**验证**：`cargo test -p trit-rig --offline` **10 passed**；`cargo test -p nedo-trit --offline` **24 passed**（新增 DQS、snapshot 往返/拒绝、`tube_x >=3` 关节断言）；`cargo test -p trit-cloth --offline` **4 passed**（场景文本往返等价、`SceneRuntime` 步进与检查点恢复逐位一致、含 pin/impulse 命令的回放二进制往返与 digest 一致、非法输入不改场景）；三个 crate `cargo clippy --all-targets -- -D warnings` 通过；`cargo fmt` 已执行；`trit-runtime --test layers` 2 passed（`ALLOWED` 加入 `("trit-cloth", &["trit-scene","trit-scene-runtime","trit-replay","nedo-trit"])`）。

**边界**：接入的是通用场景栈（`trit-scene` / `trit-scene-runtime` / `trit-replay`），`trit-runtime::Runtime` 的整数 `WorldSet` 尚未直接持有布料；游戏循环可在固定步 `simulate` 回调中推进独立的 `SceneRuntime`。场景文本中的 `cloth.positions` 是 mm 量化观测/存档输出，浮点权威状态与求解历史保存在 `ClothSystem` 检查点中；当前只支持 `res × res` 方形网格与 `j == 0` 钉住行，尚未接入三角网格资产导入、体碰撞/SDF 与 tet 可变形体。

### 布料接入 `Runtime`、任意三角网格与 SDF 碰撞体（第 135 轮，2026-12-28）

| 项 | 实现 |
| --- | --- |
| `Runtime` 直接拥有布料 | `Runtime` 新增 `cloth: BTreeMap<SceneId, RuntimeCloth>`；`attach_cloth` / `attach_cloth_with` / `remove_cloth` / `cloth_ids` / `cloth_scene(_mut)` / `cloth_system(_mut)`；owned 固定步在 `WorldSet::tick` 之后按 `SceneId` 升序步进所有布料层，失败返回 `RuntimeError::Cloth`；`remove_scene` / `with_scenes` 清理布料 |
| 运行时检查点 v2 | `RuntimeCheckpoint` 头升级为 `TRIT_RUNTIME_CHECKPOINT 2`（仍接受 v1 无布料旧检查点），尾部 `#trit-runtime-cloth` 段按字节长度保存每个布料层的场景文本与 `ClothSystem::state_text()`；校验阶段先解析场景并验证求解器状态，恢复保留已有 `ClothSystem` 的网络、逐位续跑 |
| 任意三角网格 | `trit-cloth` 新增 `cloth.mesh`（`vertices` + `faces`）、`cloth.pin_indices`、`spawn_cloth_mesh` / `pin_indices_component`；上限 512 顶点 / 1024 三角形，`spawn_cloth_mesh` 先经求解器校验再改场景；`ClothSystem` 状态格式升级 `trit-cloth-system 2`（保存 mesh 拓扑，仍读 v1 网格状态） |
| 静态 SDF 碰撞体 | `nedo-trit::api` 新增 `ClothCollider`（`Sphere` / `Box` / `Capsule` / `Torus`）与 `ClothSim::set_colliders`；`trit-cloth` 新增 `cloth.colliders` 组件（mm），严格校验字段/正值并每步应用，空列表清除碰撞体 |

**验证**：`cargo test -p nedo-trit -p trit-cloth -p trit-runtime --offline`：`nedo-trit` **25 passed**、`trit-cloth` **8 passed**（2 unit + 6 integration）、`trit-runtime` **109 passed**（含 `runtime_cloth` 2 项、`checkpoint` 14 项、`layers` 2 项）；三 crate `cargo clippy --all-targets --offline -- -D warnings` 与 `cargo fmt` 通过；`check-render-boundary.ps1` 扫描 46 manifests OK。

**边界**：布料仍通过 `Runtime` 自有的独立 `trit_scene::Scene` 存储，不塞进 `WorldSet` 的整数物理 body 表；每个 runtime 固定步只调用一次 `step_scene`（`ClothSpec::dt_ns` 应与固定步一致，不自动子步）；碰撞体是静态 SDF，不跟随 `World` 刚体；尚未接 OBJ 网格碰撞体、tet 可变形体、多层 stitches/attachment 组件化或布料网格渲染实例；全仓 `cargo test --workspace` 与 Lean 本轮未跑。

### 布料多速率子步与 Runtime 世界刚体碰撞耦合（第 136 轮，2026-12-28）

| 项 | 实现 |
| --- | --- |
| 多速率子步 | `trit-cloth::ClothSystem` 新增 `step_scene_elapsed` / `step_scene_elapsed_with_colliders`：按每个 `ClothSpec::dt_ns` 累计 `elapsed_ns`、执行整数子步并保留余数（`MAX_CLOTH_SUBSTEPS = 64`，超限或非法额外碰撞体在任何状态/场景修改前拒绝）；`System::run` 改用 `ctx.time.delta_ns`，`SceneRuntime` 与回放按固定步/帧 `dt_ns` 自动子步；系统状态升级 `trit-cloth-system 3`（新增可选 `pending <entity> <ns>` 行，仍解析 v2/v1） |
| 外部 SDF 碰撞体 | `nedo_trit::api::ClothCollider::validate` 改公开（供 `trit-cloth` 在改状态前校验）；`step_scene_elapsed_with_colliders` 每子步把额外碰撞体追加到场景 `cloth.colliders` 之后，不写入场景组件或求解器快照；`trit_cloth` 重导出 `ClothCollider` 与 `MAX_CLOTH_SUBSTEPS` |
| Runtime 世界耦合 | `trit-runtime` 新增公开 `cloth_world_colliders(&World)`：按 zone/body 再 zone/static 顺序把 `Body` / `StaticBody` 转为 `Sphere` / `Capsule` / `Box` 解析 SDF（竖直胶囊拆段、零半高退化球、盒用 `broad_aabb` 包络含旋转盒、退化尺寸跳过）；owned 固定步在 `WorldSet::tick` 后按 `Step.dt_ns` 自动子步所有布料层，并把对应场景世界派生的碰撞体作为额外 SDF 追加；`RuntimeCheckpoint` v2 格式不变，`#trit-runtime-cloth` 段随 `state_text` 保存/恢复 pending 余数 |

**验证**：`cargo test -p nedo-trit -p trit-cloth -p trit-runtime --offline`：`nedo-trit` **25 passed**、`trit-cloth` **12 passed**（5 unit + 7 integration）、`trit-runtime` **111 passed**（40 unit + 71 integration，其中 `runtime_cloth` 5 项、`checkpoint` 13 项、`layers` 2 项）；三 crate `cargo clippy --all-targets --offline -- -D warnings` 与 `cargo fmt -- --check` 通过；VM 无 `pwsh`，用等价 Bash 扫描 46 manifests + Cargo.lock 无 OpenGL/wgpu 禁用依赖。

**边界**：布料耦合是单向的（世界刚体/静态体影响布料，布料不回推世界刚体），没有每层开关；旋转盒用 `broad_aabb` 轴对齐包络近似而不是精确 OBB SDF；布料仍不进入 `WorldSet` 整数 body 表，非 owned `frame_with_dt` 路径不步进布料；尚未接 OBJ 网格碰撞体、tet 可变形体、多层 stitches/attachment 组件化或布料渲染实例；全仓 `cargo test --workspace` 与 Lean 本轮未跑。

### OBB 与 OBJ/网格布料碰撞体（第 137 轮，2026-12-28）

| 项 | 实现 |
| --- | --- |
| 精确 OBB SDF | `nedo-trit::api::ClothCollider` 新增 `Obb { center, half, orientation_q30 }`；Q30 四元数转 3 条世界轴，查询在盒局部系做最近点/内外法线再旋回世界；`validate` 拒绝非正半长与零/异常四元数 |
| 网格 / OBJ 碰撞体 | `ClothCollider` 新增 `Mesh { vertices, faces }`（上限 512 顶点 / 1024 三角形）与 `ClothCollider::from_obj(&str)`；OBJ 通过 `parse_obj_checked` 严格解析（非有限坐标、空几何、越界面索引报错）；`ClothSim::set_colliders` 可混合解析体、OBB 与网格，网格沿用最近三角形 + 闭合奇偶内外判定 |
| 场景组件 | `trit-cloth` 的 `cloth.colliders` 新增 `obb`（`center_mm`/`half_mm`/`orientation_q30`）与 `mesh`（`vertices_mm`/`faces`）元素，严格校验字段、数量与索引范围 |
| Runtime 精确旋转盒 | `trit-runtime::cloth_world_colliders` 对单位朝向盒仍返回 `Box`，对带有效 `orientation_q30` 的旋转盒返回精确 `Obb`（保留 body 朝向），朝向无效才回退 `broad_aabb` 包络；静态盒仍为 `Box` |

**验证**：`cargo test -p nedo-trit -p trit-cloth -p trit-runtime --offline`：`nedo-trit` **27 passed**、`trit-cloth` **14 passed**（6 unit + 8 integration）、`trit-runtime` **112 passed**（40 unit + 72 integration，其中 `runtime_cloth` 6 项）；三 crate `cargo clippy --all-targets --offline -- -D warnings` 与 `cargo fmt -- --check` 通过；VM 无 `pwsh`，用等价 Bash 扫描 46 manifests + `Cargo.lock` 无 OpenGL/wgpu 等禁用依赖。

**边界**：布料耦合仍是单向的（世界刚体/静态体影响布料，布料不回推），没有每层开关；布料仍不进入 `WorldSet` 整数 body 表，非 owned `frame_with_dt` 路径不步进布料；网格/OBJ 碰撞体仅提供文本入口（文件读取由调用方负责），开放网格沿用面法向符号；tet 可变形体、多层 stitches/attachment 场景组件化与布料渲染实例尚未接入；全仓 `cargo test --workspace` 与 Lean 本轮未跑。

### 多层缝线/附着组件化与非 owned 帧布料步进（第 138 轮，2026-12-28）

| 项 | 实现 |
| --- | --- |
| 求解器约束 API | `nedo-trit::api::ClothSim` 新增 `set_stitches(&[[usize; 3]], &[f32], f32)` 与 `set_attachments(&[usize], &[[f32; 3]], f32)`；严格校验索引范围/三点互异/比例 `0..=1`/目标有限/顶点不重复/非空正刚度，空切片清除并置刚度 0；约束是求解器配置，不写入 `snapshot_text` |
| 场景组件 | `trit-cloth` 新增 `cloth.stitches`（`{ stiffness, items: [{ indices, ratio }] }`，上限 1024）与 `cloth.attachments`（`{ stiffness, items: [{ vertex, target_mm }] }`，上限 512）；严格 map 字段校验、mm→m，任何状态修改前完成解析；每步从场景重新应用，组件缺失即清空约束，场景文本往返 / 检查点恢复后约束仍生效，回放 `SetComponent` 可记录 |
| 非 owned 帧推进布料 | `trit-runtime` 的 `advance_with` / `advance_with_dt` 改返回 `Result<LogicOutcome, RuntimeError>`；`advance_world` 在 variable 模式或 fixed 模式每个实际执行的固定步里，于 `simulate` 之后步进已挂载布料层（含从当前 `WorldSet` 快照派生的碰撞体），错误经 `RuntimeError::Cloth` 上报且失败步不修改布料场景；owned 路径因提前 `mem::take(self.cloth)` 不会二次步进 |

**验证**：`cargo test -p nedo-trit -p trit-cloth -p trit-runtime --offline`：`nedo-trit` **28 passed**、`trit-cloth` **16 passed**（7 unit + 9 integration）、`trit-runtime` **113 passed**（40 unit + 73 integration，其中 `runtime_cloth` 7 项）；四 crate `cargo clippy --all-targets --offline -- -D warnings` 与 `cargo fmt -- --check` 通过；`cargo test --workspace --no-fail-fast --offline` 共 2715 通过、3 失败（失败均在本轮未改动的 crate：`trit-assets` 硬编码 `D:/tmp` 路径在 Linux 被当成相对路径、`trit-netsvc` 慢消费者超时测试、`trit-physics` 12 层叠柱稳定性测试），目标三 crate 与 `trit-swrast` 全通过；VM 用等价 Bash 扫描 46 manifests + `Cargo.lock` 无 OpenGL/wgpu 禁用依赖。

**边界**：布料耦合仍是单向的（世界刚体/静态体影响布料，布料不回推世界刚体）；布料仍不进入 `WorldSet` 整数 body 表；`cloth.stitches` 只在单个实体布料网格内部约束（多层缝合需组合断开网格 + stitch），`cloth.attachments` 仅静态世界坐标目标，尚未暴露动态/表面绑定目标；非 owned 路径只步进布料，不 tick `WorldSet` 场景；tet 可变形体场景组件与布料渲染实例仍未接入。

### 第 139 轮：tet 组件、布料渲染实例、双向耦合、代理 body、跨实体缝线与表面绑定（2026-12-28）

| 项 | 实现 |
| --- | --- |
| tet 可变形体 | `nedo-trit::api::ClothSim::new_tet` 复用 tet 网格构建（密度 1000 kg/m³、`mu`/`lam` 由 NeDO 参数换算），新增 `velocities` / `vertex_masses` / `faces`（tet 返回边界三角形）/ `is_tet` 与 `validate_tet_topology`（有限坐标、索引范围/重复、正体积、顶点被至少一个 tet 使用）；`trit-cloth` 新增 `cloth.tet` 组件（`vertices` + `tets`，上限 1024 个 tet）与 `spawn_cloth_tet`，与 `cloth.mesh` 同时出现即拒绝；系统状态升 `trit-cloth-system 4`（写 `sim ... tet ...`、`v` / `t` 行，仍读 v1–v3） |
| 布料渲染实例 | `trit-runtime::cloth_render_instances(layer, asset, frame)` 按每个三角面生成一个定向薄盒 `InstanceSpec`（id 带 bit62 布料标记、最长边为 x、法向 1 mm 厚度、Q30 朝向）；`Runtime::owned_instances` 在静态体后追加当前场景布料实例；`trit-swrast::project_box` 读取实例旋转并把局部角点旋到世界后再投影，旋转盒与布料补丁按真实朝向光栅化 |
| 双向耦合 | `Runtime::step_cloth_layers` 每层在布料步前从当前 `World` 取刚体（`mass > 0`）构造精确 OBB / 胶囊接触并计算布料顶点对刚体的法向 + Coulomb 摩擦反作用冲量（有效质量含顶点质量与 body 逆质量，按接触偏移施加力矩），布料步成功后经 `apply_body_impulse_at_point` / `apply_body_angular_impulse` 施加回世界刚体；owned 与非 owned 固定步路径共用该入口，检查点恢复后续跑逐位一致 |
| 布料进入整数 body 表 | `trit-world` 新增不序列化的派生 body 表项 API（`spawn_derived_box` / `update_derived_box` / `despawn_derived` / `is_derived_body`）；`trit-runtime` 每步为每个布料实体同步一个 `id = (1<<63) | entity`、mass 0、layer `0x8000`、mask 0、asset `1<<63` 的整数 AABB 代理到对应 `World` 的首个 zone；`clear_cloth_proxies` 在移除布料层/场景时清理；场景文本、关卡包与检查点世界段跳过派生 body，渲染实例、世界碰撞体推导和双向耦合都显式忽略代理 |
| 跨实体缝线 | `trit-cloth` 新增 `cloth.stitch_links`（`{ stiffness: (0,1], items: [{ vertex, target_entity, target_pair: [j,k], ratio }] }`，上限 512）；每步末尾按逆质量加权把 owner 顶点投影到目标实体边的 `x_j + (x_k - x_j) * ratio`，两侧位置都按质量分配修正，并写回 `cloth.positions`；目标实体/顶点校验在任何状态修改前完成 |
| 表面绑定 attachment | `trit-cloth` 新增 `cloth.surface_attachments`（`{ stiffness, items: [{ vertex, zone, body, offset_mm }] }`，上限 512），不能与静态 `cloth.attachments` 同实体混用；`nedo-trit::api::ClothSim::project_vertex_positions` 提供步后位置投影；`trit-runtime` 每步按目标 `World` 刚体的当前中心和 Q30 朝向把局部偏移旋到世界坐标，经 `ClothSystem::step_scene_elapsed_with_colliders_and_attachments` 传入 `ClothAttachmentOverride`；表面绑定随检查点确定性重放 |

**验证**：`nedo-trit` 29 passed；`trit-cloth` 19 passed（7 unit + 12 integration）；`trit-world`、`trit-swrast` 全通过；`trit-runtime` 116 passed（41 unit + 75 integration，`runtime_cloth` 9 项）；五 crate `cargo clippy --all-targets --offline -- -D warnings` 与 `cargo fmt --all -- --check` 通过；新增测试覆盖 tet 校验/下落/快照、tet 场景组件与检查点、旋转盒投影与布料补丁实例、双向冲量推刚体及检查点逐位重放、移动刚体表面绑定与重放、跨实体缝线双向拉动与场景文本往返、派生 body 进表但不进场景文本、代理不进渲染列表。

**边界**：布料仍由 `ClothSystem` 浮点求解，`World` 中的代理只是每步刷新的整数 AABB 派生表项（mass 0、不参与刚体求解与碰撞，不序列化）；双向耦合是每步一次的法向/摩擦冲量预测而非连续接触流形，冲量经整数化后极小值可能被 `World` 截断且没有每层开关；布料渲染按三角面薄盒输出，不是带 UV/索引的完整网格实例；跨实体缝线是步后位置级投影、不改速度、无断裂；表面绑定是刚体局部点跟随而非可变形三角形重心绑定；旋转盒/静态耦合仍不进入 `trit-world` 场景 v20 与回放 v10；全 workspace 结果以当轮测试记录为准。

## 分支、标签与换行

- 主线只有 `main`：一个里程碑一次提交，直接落主干（125 次提交、零长期分支）。要并行实验就开
  `exp/<名字>`，落地即删，不留合并僵尸。
- 里程碑打轻量标签 `m1.<x>`（如 `m1.60`），指向那次落地的提交。标签的含义是"这一版跑过全量
  测试"，不是"对外发布"。
- 换行由 `.gitattributes` 决定：仓库内 LF，只有 `*.ps1` / `*.bat` 是 CRLF，`*.ppm` / `*.png`
  按二进制。加这条之前的代价是每个补丁都要在 Windows 上重新拼 CRLF，`git apply` 才不报
  context 不匹配。
- 生成物不进仓：`threaded.ppm` 已从索引移除（输出路径可用 `TRIT_THREAD_OUT` 改），`target/`、
  `lean/.lake` 在 `.gitignore` 里。`docs/*-raw.txt` 是文档数字的原始证据，保留。

TRIT 不是“另一个 UE5”。目标品类是 **连续宇宙 + 工程沙盒 + 标准化模组**：同一颗行星从轨道可看、可穿大气、可落地，飞船内部、行星表面和太空不切场景；建造、电力、物流、损伤和持久化由规则层定义，而不是写死在渲染器里。

M0 只做这件事的**地基**：把“坐标、帧、区域、时间”做成可测试、可验证、可被后续前端/服务器/模组依赖的内核。它不是渲染器，也不是物理引擎；渲染与前端由 LSSMJ 层提供。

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

## M0 已实现

- `trit-kernel`：`Vec3Mm`（i64 毫米）、`Quat`、`FrameTransform`、`FrameGraph`、`WorldPos`、`ZoneGraph`、`WorldTime`、统一错误。
- 分层帧：`Universe → StarSystem → Planet → Surface → LandingZone → LocalGrid → Part`。
- 权威世界坐标：`i64` 毫米；局部物理可用 `f64` 米；渲染用 `f32` 相机相对向量。
- 原点重基：移动帧原点属于**表示变换**，不改变世界；直接子帧反向补偿，后代自动跟随。
- 嵌套区域：同一帧内最深区域优先；同深度取体积更小；再按 `ZoneId` 稳定排序。
- 无头演示：1 AU 外解析世界坐标、区域命中、区域迁移、重基、相机相对渲染、固定 tick。
- Lean 模型：整数平移结合律、零元、逆元；区域树深度严格递增。
- Rust 单测 29 个 + 演示回归测试 1 个；`fmt`、`clippy -D warnings`、`cargo test` 全绿。

## M1.5 已实现（存储地基）

- `crates/trit-store`：`JournalStore` / `SnapshotStore` 契约，不依赖任何数据库 crate。
- `MemoryJournal`：测试、回放、无盘服务器；`MemorySnapshotStore`：快照契约的内存占位。
- `SegmentJournal`：按 Zone 分目录、append-only、LSN 单调、CRC32、段轮转、重开回放、torn tail 截断；完整记录 CRC 错误是硬错误。
- `SyncPolicy` 显式区分 `Buffered` 与 `Data`（每批一次 `sync_data` 的组提交边界），不把 fsync 偷塞进每条 append。
- release 基准与崩溃边界见 [`docs/STORAGE-M1.5.md`](docs/STORAGE-M1.5.md)，原始输出见 [`docs/journal-bench-raw.txt`](docs/journal-bench-raw.txt)。
- 结论：热写先按 Zone 分片 + 批量 `Buffered`；fsync 不能同步塞进 60Hz tick，M1.6 用独立 `CommitCoordinator` 与 `durable_lsn` 水位解决。

## M1.6 已实现（CommitCoordinator）

- `crates/trit-store/src/commit.rs`：writer + syncer 双线程；writer 只写 `Buffered`，syncer 做组提交。
- `CommitCoordinator::append_batch(&[&[u8]])`：tick/Zone actor 只入队拿连续 LSN，不阻塞在 fsync 上。
- `durable_lsn()`：单调耐久水位；`flush()`：显式等待此前所有 append 落盘。
- syncer 按 `max_batch_records` 阈值 + `max_delay` 定时轮询；`sync_once` 先捕获 target LSN 再 fsync，避免把 fsync 期间的新数据误标为 durable。
- 协调器集成测试当前 11 个；默认 `CommitOptions` 为 4096 条 / 8 ms / 队列 1024 / 单批 8 MiB。
- release 基准：单条 append 88k–119k rec/s（p50 2.8–3.4 µs）；1000 条/批 745k–1.10M rec/s（p50 335–417 µs/批）；1,000 条/tick 的 p50 远低于 16.7 ms 预算。
- 设计与基准见 [`docs/STORAGE-M1.5.md`](docs/STORAGE-M1.5.md)，原始输出见 [`docs/commit-bench-raw.txt`](docs/commit-bench-raw.txt)。

## M1.7 已实现（Zone lock + 文件 Snapshot）

- `ZoneLock`：`SegmentJournal::open` 自动拿 `<root>/zone-<id>/writer.lock`；第二个 writer 返回 `ZoneLocked`，不是文档约定。OS 文件锁，进程退出自动释放。
- `JournalReader`：共享锁 reader，可在 writer 不活着时在线 `replay` / `latest_lsn`，多个 reader 并存；writer 和 reader 不能同时进入。
- `FileSnapshotStore`：`<root>/snapshots/zone-<id>/<id:020>.snap`，v3 64 B `TRSP` header + `durable_lsn` + segment manifest（含 prefix CRC）+ CRC32；`.tmp → sync_data → rename`，拒绝坏 CRC/trailing bytes；v1/v2 只读兼容。
- 快照默认 1 GiB 上限；`with_limit` 可调；id 全局递增，`list` 按 id 升序。
- 当前 15 个 Journal / lock / reader / GC 集成测试、5 个文件 Snapshot 集成测试、11 个协调器集成测试。
- 设计见 [`docs/ZONE-LOCK.md`](docs/ZONE-LOCK.md) 与 [`docs/SNAPSHOTS.md`](docs/SNAPSHOTS.md)。注意：`FileSnapshotStore` 仍是 id 寻址；内容寻址在独立的 `CasSnapshotStore` 层。

## M1.8 已实现（Snapshot manifest + CAS/GC）

- `SnapshotMeta { durable_lsn, segments: Vec<SegmentSpan> }`：v3 snapshot 现在 pin 住 journal 位置、段范围和段前缀 CRC。
- `JournalReader::snapshot_meta(durable_lsn)`：只读扫描当前段，生成 `first_lsn / last_lsn / file_len` manifest；`validate_snapshot_meta` 对照磁盘。
- `FileSnapshotStore::put_with_meta` / `get_with_meta`：写入/读出完整 envelope；`put` 仍可用，等价于空 meta 的 v2。
- 只读路径不再截断 torn tail：`JournalReader::latest_lsn` 遇到坏尾部返回 `InvalidRecord`，文件长度不变。
- 新增 `file_snapshot_manifest_roundtrip`、`journal_reader_builds_and_validates_snapshot_manifest`、`read_only_latest_lsn_never_truncates_torn_tail` 等测试。

## M1.8c 已实现（CAS 分块 + GC）

- `CasSnapshotStore`：`<root>/cas/chunks/<hash前2>/<sha256>.chunk` + `<root>/cas/manifests/zone-<id>/<id:020>.snapman`；同内容 chunk 去重，读取时逐块校验 SHA-256。
- manifest 记录 `durable_lsn`、journal segment spans、有序 chunk 列表；CRC 覆盖 header + body。
- `gc_zone(zone, retain)` 删除旧 manifest + 无引用 chunk；`gc_unreferenced_chunks` 先校验所有 manifest，坏 manifest 会中止 GC。
- `SegmentJournal::gc_sealed_until(durable_lsn)` 删除已封存且被 durable snapshot 覆盖的段；当前段永远保留。
- 无外部 hash 依赖：`src/hash.rs` 内置 SHA-256，NIST 向量测试通过。
- 新增 `tests/cas.rs` 5 个测试和 `gc_removes_sealed_segments_covered_by_durable_lsn`；设计见 [`docs/CAS-GC.md`](docs/CAS-GC.md)。

## M1.9 已实现（在线快照 / GC 编排 / prefix hash / metrics）

- `CommitCoordinator::snapshot_meta()`：writer 仍持有独占锁时，由 writer 线程生成一致的 `durable_lsn + journal manifest`；不需要停写，也不需要第二个 reader。
- `CommitCoordinator::gc_sealed_until(durable_lsn)`：writer 活着时回收已封存段；当前段永远保留。
- `SegmentSpan` 增加 `prefix_crc32`：`FileSnapshotStore` v3 / `CasSnapshotStore` manifest v2 写入并校验段文件前缀 CRC；段被截断到记录边界后重写会被拒绝。v2/v1 仍可读。
- `CasSnapshotStore::gc_plan_zone` / `plan_unreferenced_chunks`：GC dry-run；`apply_zone_plan` 只执行计划内删除；`chunk_reference_counts` 显式给引用计数。
- `CommitMetrics`：批次、记录、字节、sync 次数/耗时、队列命令深度、syncer 存活状态；`CommitOptions::max_batch_bytes` 限制单批字节预算；`fail_sync_at` 注入 syncer 失败。
- CAS/GC release 基准：4 MiB × 8 snapshots、64 KiB chunk、retain=2；put 90–109 ms/snapshot，get 21–24 ms/snapshot，GC plan 11–16 ms，apply 2.5–3.7 ms。原始输出见 [`docs/cas-bench-raw.txt`](docs/cas-bench-raw.txt)。
- 当时全 workspace 88 个默认测试；`fmt`、`clippy -D warnings`、`cargo test` 全绿。冷层 SQLite catalog 走可选 `sqlite` feature，另加 3 个测试（`cargo test -p trit-store --features sqlite --test cold`），共 91；默认热层构建仍不依赖任何 DB crate。PostgreSQL 当时未接；DuckDB 在 M1.14 接入。

## M1.9c 已实现（冷层 SQLite catalog）

- `ColdCatalog` 契约：`record_snapshot` / `list_snapshots` / `record_journal_gc`，只做 catalog/analytics，不在 tick 热路径调用。
- `SqliteColdCatalog`（`--features sqlite`）：`snapshots` + `journal_gc` 两张表，WAL + `synchronous=NORMAL`；按 `durable_lsn DESC` 查询；2 个测试覆盖写入、重开、空 backend 拒绝。
- PostgreSQL 于 M1.20 接同一语义（`--features postgres`，需真服务器）；DuckDB 在 M1.14 接入。

## M1.10 已实现（跨层 GC 编排 + 冷层异步队列）

- `plan_zone_gc` / `apply_zone_gc`：一次生成 snapshot manifest/chunk 与 journal 段的联合计划；没有快照时不删日志，当前段永远拒绝。
- `plan_online_zone_gc` / `apply_online_zone_gc`：writer 存活时生成并精确执行同一套联合计划；`CommitCoordinator::gc_plan_sealed_until` + `gc_apply_plan` 让 journal GC 不再要求停写。
- `SegmentJournal::apply_gc_plan(plan, covered_through)`：精确执行 journal 计划，执行前再次确认段已封存且不高于快照水位。
- `ColdCatalogQueue`：tick 侧非阻塞入队，满队列返回 `Full`；独立 worker 写 SQLite/catalog，`flush()` 上浮错误，`metrics()` 给出 enqueued/written/failed/dropped/pending。
- 测试：默认 85 个，SQLite feature 88 个（M1.10 收尾时）；`fmt`、`clippy`、`cargo test` 全绿。
- 设计见 [`docs/CAS-GC.md`](docs/CAS-GC.md) 与 [`docs/COLD-DB.md`](docs/COLD-DB.md)。

## M1.11 已实现（GC 触发策略 + 后台调度）

- `JournalUsage` + `CommitCoordinator::journal_usage()`：writer 线程内统计段数、总字节、已封存字节、当前段字节。
- `GcSchedulePolicy`：`interval`、快照数水位、journal 字节水位、最小回收量、`apply` 干跑开关；`GcScheduler::poll` 前台限速执行。
- `GcSchedulerHandle::spawn`：后台线程版本，CAS 走 `Arc<Mutex<_>>`；`stop()`、`metrics()`、`last_report()`、`last_error()` 可观测。
- 测试：3 个 `tests/gc_scheduler.rs`；默认总数 88，SQLite feature 91。

## M1.12 已实现（冷层批量事务 + 队列攒批）

- `ColdBatch`：一次提交多个 `ColdSnapshot` / `ColdJournalGc`；`ColdCatalog::record_batch` 默认顺序执行，SQLite 后端改为单事务、先校验再写入。
- `SqliteColdCatalog::record_batch`：快照 `INSERT OR REPLACE` 与 journal GC 追加在同一事务中；任意一条非法记录在开启事务前拒绝，批内不会留下半写记录。
- `ColdQueueOptions { capacity, max_batch_records, max_delay }`；`ColdCatalogQueue::spawn_with_options` 按记录数或时间阈值攒批，`flush`/关闭时强制落批。
- `ColdCatalogQueue::spawn` 保持原语义（batch=1，立即写），现有调用方不需要迁移。
- 测试：默认总数 90，SQLite feature 95（新增批事务、批前校验、队列攒批与定时落批测试）。

## M1.14 已实现（DuckDB 冷层 catalog）

- `DuckdbColdCatalog`（`--features duckdb`）：`snapshots` + `journal_gc` 两张表；单条写入 `INSERT OR REPLACE`，批量写入走 DuckDB 事务，批前先校验整批 `backend`，任意一条非法记录不会留下半写状态。
- `list_snapshots` 按 `durable_lsn DESC, snapshot_id DESC` 返回；同时提供 `snapshot_count()` / `journal_gc_count()`，方便验收和运维核对。
- `ColdCatalogQueue` 可以直接承载 DuckDB catalog：tick 侧只入队，worker 线程批量写；默认热层构建仍然零 DB 依赖。
- 5 个 `tests/cold_duckdb.rs` 测试：重开持久化、批量写入、批前拒绝空 backend、单条拒绝空 backend、通过队列离线程写入。
- Windows 本机验收：DuckDB feature 5/5；默认 workspace 91/91；SQLite workspace 96/96；默认、SQLite、DuckDB clippy 与 `fmt --check` 全通过。
- 构建注意：`libduckdb-sys` 的 bundled C++ 构建启用 `cc` parallel，cargo 默认会按逻辑核数起 `cc1plus`。16 GiB 机器必须用 `-j 2` 并把 `TMP/TEMP` 指到目标盘，否则会内存暴涨甚至整机重启。

## M1.20 已实现（PostgreSQL 冷层 catalog）

- `PostgresColdCatalog`（`--features postgres`，`postgres` 0.19 同步客户端 + `NoTls`）：与 SQLite / DuckDB 同一 `ColdCatalog` 语义、同一 schema；单条写入 `ON CONFLICT ... DO UPDATE`，`record_batch` 走一个事务，批前校验整批 `backend`。
- 两处 PostgreSQL 特有的坑已经写进代码：建表要 `pg_advisory_xact_lock` 包事务（`CREATE TABLE IF NOT EXISTS` 并发建同名表会撞 `pg_type_typname_nsp_index`，5 个线程同时 `connect()` 就复现了）；`u64` id 超过 `BIGINT` 时返回 `ColdError::Invalid` 而不是静默截断。
- `db_error` 把 `postgres::Error` 的 source 链摊平——不然服务器端错误只剩一句 `db error`，约束名和表名全丢。
- 5 个 `tests/cold_postgres.rs` 测试全部 `#[ignore]`：没服务器时报 `ignored` 而不是假绿，`TRIT_PG_URL` 配错直接 panic。已在 Ubuntu 22.04 + PostgreSQL 14.25 上 `--test-threads=8` 真跑 5/5 通过。
- `examples/cold_pg_bench.rs` 同轮对照 PostgreSQL 与 SQLite：单条 3 654 vs 26 420 rows/s，500 条批 7 501 vs 249 884 rows/s，读 top-100 1.28 vs 0.25 ms（loopback、2 vCPU 容器，只作同机对比）。数字与解读见 [`docs/COLD-DB.md`](docs/COLD-DB.md) §4.1。

## M1.13 已实现（多 Zone / 1M 回放基准）

- 新增 `examples/zone_replay_bench.rs`：8 个 Zone 各自一个 `CommitCoordinator` 并行写 125,000 条，合计 1,000,000 条；停写后 8 个 `JournalReader` 并行回放并校验 Zone / LSN。
- 新增 `tests/multi_zone.rs`：两个 Zone 独立 LSN、独立记录、共享 reader 同时回放，证明 journal 不会串 Zone。
- 本机 release 采样：写入 919.225 ms（1,087,872.7 rec/s，132.8 MiB/s）；回放 71.070 ms（14,070,654.4 rec/s，1,717.6 MiB/s）；每 Zone LSN 1..=125000，1M 条全部校验通过。
- 回放在同一台机器刚写完后执行，页缓存可能参与；这是热缓存上限，不是 Linux NVMe 冷盘恢复时间。详见 [`docs/MULTI-ZONE-BENCH.md`](docs/MULTI-ZONE-BENCH.md) 与 [`docs/zone-replay-bench-raw.txt`](docs/zone-replay-bench-raw.txt)。
- 测试：默认总数 91，SQLite feature 96。

## D-03 v0 视图契约适配器

- 新 crate `trit-view-adapter`：把 `trit-kernel` 的 `WorldPos` 转成相机相对 `InstanceView`，输出 `ViewSnapshot` / `SceneFrame`。
- `ViewBackend` trait + `HashBackend` 假后端，用于 golden case：同一 `SceneFrame` 两次提交 hash 一致、命中表一致。
- 5 个测试：相机相对位置（含帧合成）、frame id 递增 + alpha 插值、确定性 + 命中表、非法 alpha 拒绝、`drain_input` 一次取空。
- LSSMJ 侧已接 v0 无头后端：`lssmj-view-cpu`（像素参考）+ `lssmj-view-wgpu`（wgpu 30 离屏回读）；同一 `SceneFrame` 的 `pixels_hash`/`hits` 已对齐，tag `lssmj-view-backend-v0.1.0`。`lssmj-surface` 显示面 v0（surface/swapchain/resize/present + winit 示例）已接，tag `lssmj-surface-v0.1.0`；`lssmj-input` 输入路由 v0 已接 `push_input`/`drain_input`，tag `lssmj-input-v0.1.0`；本适配器暂不依赖显示面，只通过 `ViewBackend::drain_input` 消费输入批次。
- **归属**：LSSMJ 正本 `crates/lssmj-view`（v0 类型 + `ViewBackend` + 4 个测试，零依赖）已发布 tag `lssmj-view-v0.1.0`（release commit `9423e0a`）；本 crate 通过 git 固定 rev `9423e0a` 依赖并 `pub use` 其类型，不再有第二份定义。LSSMJ 是公开仓库，依赖走 https 匿名拉取，CI 与本机都不需要 deploy key；`.cargo/config.toml` 固定 `[net] git-fetch-with-cli = true` 以保证 git 配置生效。

## M1.15–M1.17b 已实现（镜头延迟链）

- `crates/trit-check`（M1.50，M1.52 扩到七项，M1.53 加多场景，M1.76 接入关卡几何、九项，M1.77 第十项，M1.78 层过滤，M1.79 第十一项越界，M1.81 相机、M1.82 卡住）：场景健康检查，整数毫米——`check(&bodies, Some(&camera), &CheckConfig)` 返回 `Report`（可 `is_clean`/`summary`，`possible_pairs`/`tested_pairs` 分开），`Health` 跨帧累计。十三项：`interpenetration` / `static-overlap` / `sunk` / `floating` / `tunneling`（预筛）/ `teleport` / `camera-low` / `pass-through`（sweep 实证）/ `static-pass-through` / `static-sweep`（世界桥接，编辑历史）/ `out-of-bounds`（越界，边界不是几何）/ `camera-inside`（眼睛在墙里）/ `stuck`（世界桥接，连续无进展的移动意图）。宽相位按 `grid_min_bodies`（768，M1.65 实测校准；原 24 与自身数据矛盾）切网格或双循环；仅轴对齐。M1.53 加 `scene::{Scene, World}`：多个场景同时加载（`origin_mm` 搬坐标、`add` 按 `space` 覆盖、`remove` 保留 id 记忆）、静态场景走缓存只重查 dirty 的，新增 `ghost-overlap` / `duplicate-id` / `scene-hop` 三类只有多场景才存在的判定（前两个 error，hop 是 info 且会丢掉跨坐标系的旧位置，避免误报 teleport）；依赖 `trit-spatial`，不再是零依赖；M1.56 起 `pass-through` 在真 tick 里被验证“加了响应就为 0”（§5.28、§5.30、§5.31、§5.34）。M1.64 起它还能直接吃循环拥有的世界：`check_world(&world, camera, &config)` 把 zone 当 `space`、把世界体翻成检查体，七项判定一行未改；`Runtime` 仍然不依赖它，帧后那次调用属于调用方（§5.42）。M1.65 改的是体检自己的形状与门槛：`Checker` 复用体表、`observe_next` 一帧查一个 zone（`z` 个回合覆盖全世界，缺陷最迟一个循环内被看到），并把宽相位门槛从 24 校准到 768——24–512 体的场景原来在网格路径上多付 2–41 倍，131 体全量体检 395 → 14.2 µs，4/8 zone 看门狗再省 6.6×/24×（§5.43）。M1.66 让"干净"不再有歧义：`Gate` 每 tick 把几何与求解器自己的计数对上，分 `clean`（本来就没重叠）/ `resolved`（求解器推开的）/ `residual`（推了还在叠）/ `unexplained`（叠着却一次没推），后两类直接判失败——10 个初生即互叠的体序列 `r23 r11 r5 r3 R R C C…`，关掉分离立刻变 `unexplained`。同一轮把解算器从逐对施力改成 Jacobi（整轮累积后一次施加）、默认轮数 2 → 16：逐对施力在 10 体堆上会卡在 4 mm 永不收敛，Jacobi 4 tick 内归零；队列步末残差在 passes 2/4/8/16 下是 25/6/1/0 mm，无重叠时每步只付一次宽相位（128 体 122 vs 119 µs，噪声）。`pushed_mm` 同时改成总去穿透毫米——原来只算墙夹持，10 体堆会报 `pushed = 10, pushed_mm = 0`（§5.44）。M1.67 收掉 Gate 的入口歧义：`observe(&World)` 自己从世界读最后一 tick 的账本和 tick 号，调用方不再能递错；两次观察之间漏掉的 tick 记 `skipped`，`is_ok` 要求它为 0（没看全每一 tick 的闸门不能宣布通过）；`Residual` / `Unexplained` 带上 `zone`，可以说出最深的重叠在哪个区。`judge(&World, &WorldStats)` 保留给刚 tick 完的循环，是不防呆的逃生口（§5.45）。M1.68 把账本按区拆开：`trit-world` 新增 `ZoneSolve` / `zone_solve(zone)`，`Gate::judge(&World)` 逐 zone check、用本区的 `pushed` 判四态，`zones()` / `dirty_zones()` 给出每一区一份判定，整体取最坏的区——一个区推了不再能替另一个区的重叠记账（`judge` 也因此不再收 `WorldStats`）。同时把 8×16（133 体）的 Gate 从 12.97 µs 降到 **4.73 µs**：逐区宽相位不再生成跨区对，37 体的形状也从 1.58 → 0.96 µs（§5.46）。M1.69 把三种入口收成一个开关：`Inspector` + `InspectionMode { Audit, Rotate, Gate }`，每帧一次 `frame(&World, camera)` 返回借用的 `FrameInspection`；切进 gate 会重置它的 tick 历史，因为别的模式里过去的帧不是 tick。三种模式仍不等价（全量 / 一区一轮 / 每 tick 逐区账本），门面只负责选，不混合证据（§5.47）。M1.70 给世界加触发器：`Trigger { id, zone, aabb }` 是非实心体积，`World::tick` 在重建网格后按 zone 查询、与上一 tick 的 inside 集合求差，只报 `Enter` / `Exit`（`trigger_bodies` 是当前集合），顺序按 trigger 创建序、body id 升序；不碰求解器、不加依赖，`Runtime` 不知道它存在（§5.48）。M1.71 给求解器加接触观察：`with_contacts(true)` 时每个 space 在步末把 mover box 放大后重建网格、查静态网格，再用 `Aabb::contact` 做窄相位，产出 `Contact { space, body, other: Body/Static, depth_mm, axis }`；默认关，开着也不能改变 body 落点（开/关两世界逐 body 比对通过）。它只报“步末还贴着”的 pair，不是 Enter/Exit 边沿，也没有接触点/冲量（§5.49）。M1.72 把快照变成边沿：`ContactPhase::{Begin, Stay, End}` + `ContactEvent`，world 保留上一 tick 的 pair 表，按 `(space, body, other)` 归并；`End` 用最后一次看到的 depth/axis，关闭 contacts 会清历史、重开从 `Begin` 开始（§5.50）。M1.73 给世界加空间查询：`overlaps(zone, aabb)` 同时查 body 网格与 zone 自己的静态网格，`raycast(zone, &Ray, max_t)` 两边各走 DDA 取近者，`t` 相同算 body；顺手修了 `Grid::raycast` 起点在包围盒外直接返回 `None`、以及 `despawn` 后网格仍留着死 body 两个真 bug（§5.51）。M1.74 给静态体稳定 id 与删除：`add_static -> u64`（世界级、从 1 开始、不复用）、`remove_static`，sim 的 `StaticBox` 在接触里翻译成 id，`ContactOther::Static` / `HitTarget::Static` / `ZoneOverlap.statics` 都不再是插入下标；删门后查询立刻消失，贴着的墙删掉下一 tick 报 `End`（§5.52）。M1.75 让静态体在保留 id 的前提下移动：`move_static(zone, id, aabb)` 当场重建查询网格、求解器下一步换盒子；门滑走时同一 id 报 `End`，滑回来报 `Begin`。这是 teleport 不是 kinematic，不带平台速度（§5.53）。M1.76 让体检第一次看见关卡几何：七项判定原来只认识 body，最典型的穿模——道具长在墙里、高速体落到墙的另一侧——旧报告是 `clean`，因为输入里根本没有几何。新 `StaticBody { id, space, aabb }` 保留三轴半长（不折成立方体，否则 100 mm 的门查不出站在门里的箱子），新增 `static-overlap` / `static-pass-through` 两项（不并进 `interpenetration`：窄相位不同、墙不会让开、读旧判定的人不该以为墙也查了）；入口拆成 `check_with(bodies, statics, …)` 与语义不变的 `check`，世界侧 `statics_of` / `check_world` / `Checker` / `Gate` 逐 zone 带几何，`Gate` 把“在墙里且一次没推”判成 `unexplained`；多场景 `Scene::statics` 让几何随关卡装卸。128 body × 32 盒子 6.4 → 7.6 µs（+1.3 µs，best-of-5），默认测试 411 / SQLite 416（§5.54）。M1.77 把 M1.75 留下的缺口变成一条检测：滑门穿过玩家。`move_static` 是瞬移，两端都不重叠，逐帧检查与 `Gate` 都判干净；只有编辑同时握着新旧盒子，所以历史留在世界——`StaticSweep { zone, geometry, body, travelled_mm }` 在 `move_static` 里记录（盒子走 `sweep_toi`，胶囊在 M1.104 起走相对帧距离求根），`static_sweeps()` 与 `contact_events` 同节拍（tick 顶部取走，只活一 tick）；体检端第 10 项 `Kind::StaticSweep` 只能由世界桥接产生（`check_with` 没有旧盒子），`check_world` / `Checker` 用 `Report::record` 折进同一份报告，`Gate` 当时有意不覆盖（扫过可以零重叠收尾；M1.102 起改为计入穿越）。门跳到 800 时 body 站 400–600：报“走 300 mm 后首次接触”；同一移动停在 body 身上则是 0 条 sweep、1 条 `static-overlap`（§5.55）。M1.78 补碰撞层：规则 `(a.layer & b.mask) != 0 && (b.layer & a.mask) != 0` 写在 `trit_sim::interacts`，求解器（滑动/扫掠/推挤/接触）与体检（body-body/swept/body-static）用同一个判断；`Slider::slide_filtered`、`spawn_filtered`/`add_static_filtered`/`set_*_filter`、`overlaps_filtered`/`raycast_filtered` 一层层往上开口，`move_static` 与平台重建盒子时保留原层，默认 `1 / u16::MAX` 让旧世界逐位不变（§5.56）。M1.79 加第 11 项 `out-of-bounds`：`World::set_bounds` 只存 `zone -> Aabb`，`tick` 完全不读——边界不阻挡、不施力，越界要玩法层自己接；`check_bounded` 比盒子与边界，`amount_mm` 是最大越界距离，`Gate` 单独给 `OutOfBounds` 一态，优先级高于重叠四态（§5.57）。M1.80 把 `move_static` 的 teleport 补成 kinematic：`add_platform(zone, aabb, velocity_mm_s, layer, mask)`，`tick` 先按 `v·dt` 移动、按旧盒子找“底面贴顶面 2 mm 内、footprint 重叠、层上互动”的乘客并平移，再用 `place_body` 写进求解器（只改位置不改速度，`prev_center_mm` 仍是搬运前位置），乘客不记 sweep、非乘客照记；demo 里 100 ms / 1 m/s 电梯把乘客从 40 抬到 140、sweep 0，穿过悬空体时首次接触 160 mm、体检报 `static-sweep`（§5.58）。M1.81 加第 12 项 `camera-inside`：眼是一个点，落在同 space 的静态几何内部就报，`amount_mm` 是到最近面的距离；贴面不算，跨 space 不判（§5.59）。M1.82 加第 13 项 `stuck`：`Mover::blocked_ticks` 在每个 step 里判“`asked != 0` 且实际位移 ≤ 1 mm”，世界把计数复制到 `Body::stuck_ticks` 并由 `stuck_bodies(min)` 查询，体检只通过世界桥接折进报告（单帧没有历史），`CheckConfig::stuck_ticks` 默认 30；同一轮修掉贴面起始 `t = 0` 被当作“无碰撞”从而可以穿墙的真 bug（§5.60）。 M1.83 让逐区裁决自带求解账：`ZoneGate` 携带 `solve: ZoneSolve`（`pushed` / `pushed_mm`）与 `Gate::worst_zone()` / `gate.zone(id)`，8 个场景并排时“哪一区、推了多少”不必回问已经 tick 过的世界；同一轮定位并修掉 `record_replay` 在 Windows CI 的偶发失败——`Replay::poll` 把多帧折成一份报告会改变 f32 舍入，新增 `Replay::poll_one` 一次只交一帧，断言改为对原始 yaw 目标逐位相等（§5.61）。 M1.84 让世界拥有多个场景：`WorldSet` 一次 tick 推进每个场景、`SetStats` 汇总 bodies / grid rebuilds / solver 计数；`Gate::observe_set` / `judge_set` 一次判完整个 set，`SceneGate` 每场景一行（worst verdict、dirty zones、pushed / pushed_mm），`ZoneGate` 增加 `scene`，`worst_at()` 返回 `(scene, zone)`；`Checker::observe_set` 一次全量审计、每场景一份报告（zone id 跨场景重复，合并即别名）。八场景 demo 里 scene 5 残留、其余 resolved，整体裁决点名 scene 5（§5.62）。 M1.85 把场景集接进帧循环：`Runtime` 拥有 `WorldSet`，一次 step 所有场景各 tick 一次，渲染只画 `active_scene`；`with_world` 仍是单场景（scene 0），新增 `with_scenes` / `attach_scene` / `set_active_scene`，关渲染走 `advance_owned_dt` 时 8 个场景照常推进、backend 零提交（§5.63）。M1.86 给场景装上句柄：`attach_scene` 返回不复用的 `SceneId`，`remove_scene(id)` 删掉后其余句柄仍然有效（索引会移位，句柄不会），每个场景记住自己的相机位置、切回来时恢复，删掉 active 场景由同槽位的下一个接管；`WorldSet::remove` 不重置 tick 钟，被删的世界保留自己的历史（§5.64）。M1.87 把看门狗推进多场景：`Checker::observe_next_set` 每次只审一个 `(scene, zone)`，`s·z` 次覆盖整个 set，空场景不消耗回合，`last_audit()` 说出这一次审的是谁；八场景 demo 第 6 回合点名 scene 5（§5.65）。M1.88 让场景能存档与装卸：`World::to_scene_text` / `from_scene_text` 用确定性的 `trit-world 1` 文本保存 body（含 id、上一位置、速度、质量、层）、静态体、平台、触发器、边界和下一批 id；`WorldSet::to_scenes_text` 保存多场景与集合 tick；触发器加载时重算 inside，不会凭空报 `Enter`；`Runtime::attach_scene_file` / `save_scenes_file` 把文件接进帧循环，八场景 48 体 4 135 字节往返后 10 tick 逐 body 相同（§5.66；M1.88 的 v1 计数，v2 加 `zone` 记录后是 4 191 字节）。M1.89 把关卡收成包，并给场景格式一条升级路径：目录里的 `level.manifest`（`trit-pack 1`）记录场景文件顺序与外部资源引用，场景文件仍是可单独加载的世界文本；世界格式升到 `trit-world 2`，用 `zone` 记录保住没有 body 的空场景，旧的 `trit-world 1` 照样能读、下次保存自动写成 v2；`Runtime::with_level_pack` 把包里的场景直接交给帧循环。三场景 demo 的 manifest 147 字节，缺资源检查 1 → 0，载入后再跑 10 tick 逐 body 相同（§5.67）。M1.90 把"想走"补成一条规则：`Runtime::frame_owned_dt_with` 在世界 tick 前给 gameplay 一个写速度的钩子，`trit-game::PlayerController` 用普通 AABB 走路、受重力、单边沿跳跃，落地靠脚下 2 mm 的层过滤查询而不是求解器回写标志；同一帧可以驱动两个场景的两个玩家，关渲染后玩家照走、相机照跟、提交数不变（§5.68）。M1.91 把玩家从"能走"推进成"有状态"：`PlayerMotion { Idle, Walk, Run, Crouch, Air }`、跑/蹲两档速度、站立 300×900×300 与蹲伏 300×500×300 mm 的脚底保高换高、以及 300 mm 自动上台；`add_stair_ramp` 把一段斜坡拆成不超过 `rise_mm` 的轴对齐台阶，玩家用同一套 step-up 走上去——AABB 求解器没有斜面，台阶就是斜面的合法表达（§5.69）。M1.92 把"按住"变成输入层的一等值：`InputFrame.held` 是排序去重的键集合，`QueueInput::push_key` 记绝对状态，录制文本多一个可选 `held=`，`Step::held` 在每个固定步都带同一份状态、`events` 仍只给第一步；`Runtime::CameraFollow` 把相机跟随从 demo 的 `after_tick` 提升为内建策略，`frame_owned_dt_with` 与纯逻辑的 `advance_owned_dt` 都走同一个跟随函数（§5.70）。M1.93 把关卡资源从包级下放到实体：`Body.asset`（0 表示用帧默认）、场景格式 `trit-world 3`（body 行末多一个 asset 字段，v1/v2 仍可读）、manifest `trit-pack 2`（`asset <id> <name> <path>`，v1 按顺序补 id）、`unknown_asset_refs` 拒绝悬空引用；`LevelPack::save` 改成同级临时目录写完后 `rename`，失败清理临时目录、目标保持原样（§5.71）。M1.94 把“胶囊”从说法变成求解器形状：`trit-spatial` 新增 `Capsule` / `Shape`，`trit-sim` 用线段-盒子最近点做窄相位、保守推进求 TOI、滑墙与去穿透，`Mover.shape` 按形状分派；`Body.shape` 进世界，`spawn_capsule_filtered[_asset]` / `set_body_capsule_keep_feet` 建胶囊并保脚底换形，`teleport_body` 按形状分派到 `teleport_capsule`，碰撞、蹲伏和传送都走同一形状；场景升到 `trit-world 4`，body 行末多 `box` 或 `capsule:<r>:<hh>`，v1–v3 仍读成盒子；玩家改成站立 `Capsule(150,300)`、蹲伏 `Capsule(150,100)`，`PlayerState.shape` 直接给出形状。M1.94 时胶囊只撞静态几何，对 body 的 AABB 通道被显式跳过，不用假接触凑数（§5.72）。M1.95 把胶囊的 body 通道接上：`Contact.normal` 是精确单位法线（×1000，other→body），`swept_pass` 按任意法线裁剪计划并做质量加权冲量，`resolve_pushes` 用 `capsule_pair_distance` 沿法线分开后回夹静态几何，`observe_contacts` 对动态 body 与静态体都给圆角法线；胶囊-盒、盒-胶囊、胶囊-胶囊三种组合都有窄相位（§5.73）。M1.96 把胶囊送进画面：LSSMJ v0.2 的 `InstanceView` 没有形状槽，`trit-view-adapter::shape_hint` 在 `flags` 的 8..32 位编码可选胶囊（半径与半高各 11 位，低 8 位留给后端），`trit-runtime` 从 `Body.shape` 写入 hint，`trit-swrast` 解码后画 20 段圆柱加两端半球（480 三角形），不再只画包络盒；超过 2047 mm 的胶囊不塞进 hint，仍回退包络，`capsule_demo` 输出 480×270、480 三角形、4 016 covered px（§5.74）。M1.97 让体检也认识胶囊：`trit-check::Body` 带 `Shape`，`with_capsule` 只改窄相位，`aabb()` 用真包络；body-body 与 body-static 的重叠先用包络粗筛，再用“竖直线段到盒/线段到线段”的距离判深度，圆角外 10 mm 的包络重叠不再报，真重叠报 30/50 mm；world 桥接保留 `Body.shape`；M1.97 时盒子仍折成内切立方体（M1.103 起改为三轴半长），`pass-through` 仍走包络（§5.75）。M1.98 把穿模也推进到胶囊窄相位：`pair_sweep_toi` 对盒-盒仍用精确 slab，任一侧是胶囊时改用“路径上轴段到盒/轴段到轴段距离首次小于半径（或半径和）”的凸距离求根；起点是否已在形状内也改为形状判，不再让包络角挡掉一次真穿越。静态几何同一条路；圆角切过薄墙角不再多报，真穿薄墙仍报首次接触的位移（§5.76）。M1.99 把 body-body 扫掠放进相对帧：两边都动时按 `a_delta - b_delta` 扫较快的体对较慢体的起始位置，两个相向而行的盒子不再因为各自只扫到对方的新位置而漏报；`amount_mm` 在双动时是相对接近距离（单动仍是原位移），起点/终点仍用形状判（§5.77）。M1.100 把胶囊的 tunneling 门槛改回窄宽度：包络半高 450 会让默认两倍宽门槛变成 1800 mm，600 mm 的快速玩家不会被预筛看到；现在按半径 150 算 600 mm，700 mm 的步进会报一条 700 mm 的 `tunneling`，599 mm 不报。宽相位格仍用最大包络（§5.78）。M1.101 把 Gate 漏掉的穿越补进账本：`PassThrough` / `StaticPassThrough` 现在归入 `GateVerdict::Crossed { crossings, travel_mm, zone }`，`crossed()` 计次、`worst_crossed_mm()` / `worst_crossed_zone()` 给最深一次，`is_ok()` 要求为 0；优先级是越界 > 穿越 > 重叠四态，因为“越界”和“穿过去后终点干净”都不是一次推挤能解释的。新增 2 条单元：穿墙报告即使伴随 30 mm 重叠也判 `crossed`（2 条、最深 420 mm），越界与穿越同时出现仍判 `out-of-bounds`（§5.79）。M1.102 让 Gate 也读世界保留的静态扫掠：逐区把 `world.static_sweeps()` 折进本区报告，`StaticSweep` 与两类 pass-through 一起进 `Crossed`，`crossings` / `travel_mm` 因此覆盖“移动的墙穿过身体、终点零重叠”的形态；`record_sweeps` 复用 M1.76 就有的桥接，不新增几何算法。新增 1 条集成：40 mm 平台在 250 ms 内上移 500 mm 穿过 200..400 的身体，旧 Gate 判 `clean`，现在判 `crossed`（1 条、travel 与世界记录一致、区 1），`crossed()` / `worst_crossed_*` 同步。Windows 本地 `target-dir` 从已写满的 D: 换到 E:，并拷入已有构建缓存（§5.80）。M1.103 让检查体保留三轴半长：`Body::new_box` / `with_half_extents`，`half_mm` 从单值变成 `[i64;3]`，world 桥接不再取 `smallest_half`；box-box 重叠、body-static、盒-胶囊扫掠都按真实三轴，`tunneling` 门槛取三轴最小值。三条新测试：100×1000×100 的高盒与 y=800 的 20 mm 立方体重叠 30 mm（旧 50 mm 立方体漏报）、同一高盒在静态几何里报 30 mm、600 mm 扫掠在 300 mm 处碰到胶囊（旧立方体从下方穿过）；桥接的 1000×20×1000 薄板保留 `[500,10,500]` 且 `aabb()` 与源盒逐位相同（§5.81）。M1.104 让静态扫掠也认形状：`collect_sweeps` 的起点/终点从包络重叠改成形状重叠，盒子仍走精确 `sweep_toi`，胶囊把墙固定在旧盒子、让胶囊走反向相对位移，用凸距离的 80 步三分加 60 步二分找首次接触；`move_static` 与移动平台共用这条路径。两条新集成：贴着胶囊包络但实际最近距离 164 mm 的盒子不再记扫掠；终点包络重叠 10 mm 但真实间隙 198 mm 的路径，不再被“终点重叠”跳过，记录下 366 mm 处的真实穿越（§5.82）。M1.105 把平台乘客从包络判改成形状判：盒子仍是“底面贴顶 2 mm 内 + footprint 重叠”，胶囊则要求底部点（x/z 中心）落在顶面内，立在平台边缘、只有包络相交的胶囊不再被横移平台带走；电梯抬升仍走同一条 `place_body` 搬运，`prev` 不动、sweep 为 0。新增 2 条集成：胶囊随平台抬高 100 mm、边缘胶囊中心在顶面外时保持 x 不动（§5.83）。M1.106 让盒子也把真实三轴半长送进画面：`shape_hint::with_box` 用 kind 2 加 3×7 位，20 mm 精度覆盖到 2540 mm，任一轴超过时用 1 个 coarse 位切到 40 mm 单位、覆盖到 5080 mm；`trit-runtime` 对 `Shape::Box` 写 hint，`trit-swrast` 有 hint 时按三轴投影，无 hint 仍回退 asset 立方体。新增 4 条 hint 单测和 1 条渲染测试：500×100×100 的薄盒覆盖像素显著少于 500³ 立方体（§5.84）。M1.107 把静态几何送进画面：`Runtime::owned_instances` 在 body 之后按 zone 追加 `StaticBox`，实体 id 用 `static_instance_id(zone, id)` 把高位静态标记、zone 与静态 id 分开，静态盒同样带真实半长 hint；`shape_hint` 新增 100 mm 单位的 large box kind，把真实尺寸上限从 5080 mm 抬到 12 700 mm，地板和长墙不再只能回退 asset 立方体。新增 1 条跨 zone 静态实例集成，`world_in_loop` 的 8 面墙也进入帧（64 body + 8 static）（§5.85）。M1.108 让静态体也有逐实体 asset，并让移动平台拥有上一姿态：`World` 在 `StaticBox` 之外保存 `static_assets` / `static_prev`，`add_static_filtered_asset` / `set_static_asset` 不改求解器；场景格式升到 `trit-world 5`，static 行末尾多一个 asset，v1–v4 的 11 字段仍读成 0。平台每个 tick 记录移动前的盒子（含零位移），`move_static` 明确清掉，`owned_instances` 用它填 `prev_transform_m`，普通墙仍是 `None`；`trit-swrast` 无需改动。新增 1 条静态 asset 生命周期测试、1 条平台插值测试，场景往返保留 asset 9（§5.86）。M1.109 把关卡包的 asset 校验补到静态体：`LevelPack::unknown_asset_refs` 同时扫描 `zone.statics()` 的 `static_asset(id)`，未声明的地板和未声明的箱子一样会在 `save` / `load` 前被拒，`PackError::UnknownAsset` 的文案从“body”改成“scene”。新增 2 条关卡包测试：未声明的静态 asset 99 不创建目录，声明后的静态 asset 1 可保存并重新加载；场景格式仍是 v5，求解器仍不认识 asset（§5.87）。M1.110 让跑起来的循环能把场景集写回关卡包：`LevelPack::meta()` 取出不含场景的 `PackMeta`（名字、asset 表、场景路径），`LevelPack::save_set(&meta, &WorldSet, dir)` 借用场景集、复用同一条 staged-rename 写入路径；`Runtime::with_level_pack` 把 `PackMeta` 留在循环里，`save_level_pack(dir)` 因此写出带 manifest 与 asset 表的包，而不是丢掉资源的单场景文件。场景数变化时路径回退到 `scenes/scene-NNN.trit`，没有包头的循环以 `runtime` 为名保存（§5.88）。M1.111 把形状从 `flags` 的量化 hint 升级成正式契约槽：LSSMJ `lssmj-view` `view-api/1`（tag `lssmj-view-v1.0.0`，commit `fe31001`）新增 `ShapeView { Box { half_m } | Capsule { radius_m, half_height_m } }` 与 `InstanceView::shape: Option<ShapeView>`，单位米、尺寸精确；`SceneFrame::validate` 拒绝非正/非有限形状。引擎侧 `trit-view-adapter::ShapeSpec` 用整数毫米保留 `InstanceSpec` 的 `Eq`，`Runtime::owned_instances` 给每个 body 和静态盒填 `Some(shape)`；`trit-swrast` 优先读形状槽，只有 `None` 才回退旧的 `flags` hint，所以 20 m 墙和 8 m 直径胶囊不再被 12.7 m / 5.1 m 的 hint 上限截断。旧 hint 仍写入以兼容 view-api/0 后端，但不再是权威数据。新增 6 条测试：adapter 精确尺寸与非法形状拒绝、swrast 超上限盒子/胶囊与 hint 冲突优先级、runtime 静态与胶囊形状；LSSMJ `lssmj-view` 自身 6 条测试通过（新增形状合法性 1 条）（§5.89）。 M1.112 把“包时钟落后于场景”从可接受的怪状态变成显式错误：`WorldSet::add` 收养已跑过的世界时把集合 tick 抬到它的 tick（`set.ticks()` 不再小于任一场景），新 `PackError::TickMismatch { manifest, scene, scene_ticks }` 在 `LevelPack::load`、`save_set` / `save`、`manifest_text` 三个入口拒绝场景 tick 大于包 tick；包 tick 仍允许大于场景 tick，因为场景可以后挂，严格相等会拒绝合法的增量装卸。新增 4 条 world 测试：包 2/场景 3 拒载、直接 tick 场景后保存与 manifest 文本都拒写、收养已跑 1 tick 的世界后包 tick 为 1 且能往返。默认 575、SQLite 580、crc-soft 575（§5.90）。M1.113 让静态几何也拥有真实形状：`trit-sim::StaticBox` 变成 `StaticBody`（id / aabb / shape / layer / mask），静态窄相位分盒-盒、盒-胶囊、胶囊-盒、胶囊-胶囊四种组合，盒 mover 在含胶囊静态的空间里改走通用法线滑动；`trit-world` 新增 `add_static_capsule_asset`，场景升到 `trit-world 6`（static 行尾多 `box` / `capsule:<r>:<hh>`，v1–v5 仍读成盒），`overlaps` / `raycast` 对胶囊做圆角判定而不是只看包络；运行时把静态胶囊的 `ShapeSpec::Capsule` 与旧 hint 一起写进帧，画面不再把胶囊画成盒子；体检的 `StaticBody` 也带形状，圆角外的包络重叠不再报。新增 14 条测试（sim 2、spatial 3、world 4、check 5；runtime 改 1 条既有形状测试），默认 **589**、SQLite **594**、`crc-soft` **589**（§5.91）。M1.114 让胶囊也能当平台：`trit-sim::StaticBody` 新增 `moved_to` / `with_filter`，`SpaceSim::set_static_aabb` 只接受与胶囊包络完全一致的平移，改尺寸仍返回 `false`；`World::add_capsule_platform` 走与盒平台同一条 `install_platform`，`advance_platforms` 用 `previous.moved_to(new.center())` 保留形状，`move_static` / `set_static_filter` 不再把胶囊静默变盒。`rides_platform` 按平台形状分派：盒平台保持原 footprint 规则，胶囊平台按 AABB 顶部圆盘判乘员（中心距 ≤ 半径、垂直 2 mm 内），胶囊和盒乘员都能被抬走。扫掠历史新增 `SweepEdit.shape`，起点/终点用 `geometry_overlaps_body` 按真实形状判，移动胶囊对盒/胶囊分别走 `capsule_box_gap` / `capsule_capsule_gap` 的凸距离求根，穿过盒与穿过胶囊的首次接触分别约 550 mm / 450 mm。顺手修掉 `capsule_capsule_distance` 的竖直法线符号：a 在 b 上方时原来返回 -1，会把被抬的乘员往平台里推，现在返回 +1，并新增回归 `a_capsule_rests_on_a_static_capsule_without_sinking`。场景仍是 `trit-world 6`，胶囊平台由 static 行的形状 token 提供，往返后平台 id 与形状都在；runtime 把形状与上一姿态一起送进帧。新增 10 条测试（sim 2、world 7、runtime 1），默认 **599**、SQLite **604**、`crc-soft` **599**（§5.92）。M1.115 让平台乘员拥有并继承平台速度，同时不把搬运变成双倍移动：`Body::support_velocity_mm_s` 记录当前支撑平台的瞬时速度（非乘员为零，不进入场景文本）；`advance_platforms` 在搬运前收集旧支撑、按本 tick 的平台速度回填，`tick` 在求解与网格重建之后调用 `rebuild_support`，乘员仍站着就更新、刚离开（跳下、被墙挡下、平台消失）才把旧支撑速度一次性加进自身 solver 速度，`dt_ns == 0` 不继承。平台停止时乘员留在上面，速度与支撑速度一起归零，不会被“发射”出去。新增 5 条集成：乘员被横移 500 mm 而 solver 速度仍 0、离开时 `-500 + 1000 = +500` 且下一 tick 不再继承、平台停住不抛乘员、零时长 tick 不产生动量、平台被删除时把最后一次支撑速度继承一次；胶囊平台的两条既有乘员测试补上速度记录断言。默认 **604**、SQLite **609**、`crc-soft` **604**（§5.93）。M1.116 把胶囊窄相位补到查询与体检的剩余入口：`World::overlaps` 先用 body 网格做宽相位，再按形状过滤，胶囊体不再因为包络角命中而返回；未过滤 `raycast` 在含胶囊体的 zone 改为逐 body 精确求交，避免 DDA 只拿最近包络候选、错过圆角后继续不了；`Capsule::contains_point` 让 `trit-check` 的 `camera-inside` 不再把静态胶囊包络角当成实体；`trit-check` 的静态扫掠把 Box/Capsule、Capsule/Capsule 从 80 采样 + 40 二分换成与 body-body 相同的圆角距离根，极薄交叉不再落在样本之间。新增 6 条测试（world 查询 2、check 相机 2、check 静态胶囊 1、spatial 1），默认 **610**、SQLite **615**、`crc-soft` **610**（§5.94）。M1.117 给查询加胶囊形入口：`Capsule::overlaps_capsule` 用两条竖直线段的间隙加半径和判重叠，`World::overlaps_capsule` / `overlaps_capsule_filtered` 仍用 query 的 AABB 做宽相位，再让盒体走圆角距离、胶囊体走线段间隙，所以盒 / 胶囊 / 盒静态 / 胶囊静态四种目标都按真实形状判定，包络角不再返回。层过滤沿用 `interacts` / `interacts_with`，返回顺序仍是 body 表 / 静态表顺序。新增 5 条测试（spatial 1、world 4），默认 **615**、SQLite **620**、`crc-soft` **615**（§5.95）。M1.118 把 `overlaps_capsule` 接到玩家控制器：站起检查不再问站立 AABB，而是问真实的站立胶囊，所以包络顶角外侧的天花板不再阻止站起；地面探针改成底部内缩 1 mm 的球形胶囊，AABB 角下但不属于圆形足底的地面不再报 grounded；step-up 的前探和抬起检查也都换成胶囊 query，300 mm 台阶与楼梯坡道测试仍通过。新增 2 条测试（圆形足底角、胶囊站起），默认 **617**、SQLite **622**、`crc-soft` **617**（§5.96）。M1.119 把胶囊平台的乘员支撑面从“包络顶面平盘”改成真实球冠：`rides_platform` 对胶囊平台按水平距离算是球冠高度，盒乘员取脚下 footprint 最近点的最高支撑，胶囊乘员用两个底部/顶部半球的距离；中心在盘外但底部球仍够得着平台的胶囊乘员也能被正确抬走。新增 2 条测试（偏心胶囊乘员、偏心盒乘员），默认 **619**、SQLite **624**、`crc-soft` **619**（§5.97）。M1.120 把球冠的横向支撑速度接进乘员搬运：`World::support_velocity` 对胶囊平台不再原样复制平台速度，而是把水平分量投到接触切平面；胶囊乘员用底部球心到平台顶部球心的法线，盒乘员用 footprint 最近点的球冠法线，垂直平台速度仍作为抬升保留。字面位移仍按平台 delta，所以乘员在台上不会因为投影而滑走；离开平台时继承的是切向速度，能带下坡分量。平台 `Capsule(200,100)`、横向 500 mm/s 时，偏心 200 mm 的胶囊乘员记录约 `[278,-248,0]`，盒乘员约 `[375,-216,0]`，居中仍 `[500,0,0]`。新增 3 条测试（胶囊偏心、盒偏心、离开继承），默认 **622**、SQLite **627**、`crc-soft` **622**（§5.98）。M1.121 给平台加侧向摩擦参数，仍不引入 Body 角速度：`Platform` 新增 `friction_permille`（`0..=1000`，默认 `1_000`），`set_platform_friction` 越界会夹到 `1_000`；`advance_platforms` 只把平台水平 delta 乘 `friction/1000` 后搬运乘员，垂直 delta 始终全量，`support_velocity` 也先缩放水平分量、再对胶囊平台做切平面投影。这是“平台 delta 传给乘员的比例”，不是 Coulomb 静 / 动摩擦，也没有切向相对速度求解。场景格式升到 `trit-world 7`，platform 行追加 `friction:<permille>`，v1–v6 的旧行按 `1_000` 读，写文件总是写 v7；`trit-pack 2` 与 LSSMJ `view-api/1` 未改。新增 3 条测试：500 mm/s、100 ms、friction 500 的盒平台把乘员搬 25 mm 而非 50 mm；friction 0 时平台从乘员脚下滑过而乘员 x 不动；胶囊平台半摩擦只搬一半并记录一半切向速度。默认 **625**、SQLite **630**、`crc-soft` **625**（§5.99）。
M1.122 让球体第一次真正滚起来：`Body` 新增 `orientation_q30` / `prev_orientation_q30`（Q30 单位四元数 `[x,y,z,w]`）与 `angular_velocity_mrad_s`，只有球体（`Shape::Capsule` 且 `half_height_mm == 0`）允许非单位朝向与自旋；盒和竖直胶囊仍强制 identity，场景行带 spin 或非 identity 朝向会解析失败。`set_body_spin` 把分量夹到 ±100000 mrad/s；球体在平台上时 `rolling_spin` 用切向速度 `v_t = body.velocity + support_velocity` 和接触法线 `n` 算 `ω = (n × v_t) / R`，离开平台保留自旋，自由飞行只按这个运动学速度积分。积分是纯整数 Q30 四元数，每子步最多 50 mrad，没有 `sin/cos` 平台差异，也没有角动量、转动惯量、扭矩或 Coulomb 摩擦。场景格式升到 `trit-world 8`：body 行从 21 字段扩到 23 字段，shape 后追加 `spin:<x>:<y>:<z>` 与 `quat:<x>:<y>:<z>:<w>`；球体写 `sphere:<radius>`，旧 `capsule:<r>:0` 仍可读，v1–v7 缺省 identity / 零自旋。LSSMJ `lssmj-view` 升到 `view-api/2`（commit `35fc345`，tag `lssmj-view-v2.0.0`）：`InstanceView.rotation` / `prev_rotation: Option<[f32;4]>`，`interpolate_rotation` 走短弧 nlerp，`SceneFrame::validate` 拒绝非有限或非单位四元数。`trit-view-adapter::InstanceSpec` 用 `rotation_q30` / `prev_rotation_q30` 保留整数精度，`q30_to_view` 转 f32 并校验 0.1% 容差；`Runtime::owned_instances` 只给球体填这两个字段；`trit-swrast` 用旋转在球面涂两条正交色带，让“圆但看起来没转”的球体有可见朝向。新增 8 条 world 球体测试、1 条 runtime 旋转桥接、1 条 swrast 色带渲染测试，默认 **635**、SQLite **640**、`crc-soft` **635**（§5.100）。
M1.123 让平台上的滚动第一次反向影响平动：`Platform` 新增 `rolling_grip_permille`（`0..=1000`，默认 `0`），`set_platform_rolling_grip` 越界夹到 `1000`。`grip > 0` 的球体先算接触点滑移 `v_slip = (v + ω × r) - v_platform_t`，其中 `r = -R n`；按球体有效质量 `2m/7` 施加切向冲量，`J = -(2m/7)·grip/1000·v_slip`，同一冲量同时改 `body.velocity_mm_s` 和 `angular_velocity_mrad_s`（`I = 2/5 m R²`）。平台仍做位置搬运，但只补 `delta - v_new·dt` 的剩余水平量，所以乘员不会被搬两次；静止平台没有位移可补，已有的自旋因此能把球推走。垂直 delta 始终全量搬运，升降台不会给乘员竖直速度；`grip = 0` 或平台 `friction = 0` 走 M1.122 的运动学路径。 带 grip 的球体的 `support_velocity_mm_s` 为 0，因为冲量已经把平台运动并进自身速度，离开时不能再继承一次；`rebuild_support` 也不再覆盖冲量算出的自旋。场景格式升到 `trit-world 9`，platform 行末尾追加 `grip:<permille>`；解析器接受 6–8 字段，旧 v1–v8 缺省 `0`，写文件总是 v9。新增 8 条 world 测试：grip 1000 的盒平台/胶囊平台保持 50 mm 位移并得到 `[142,0,0]` 与 `+3550 mrad/s`、grip 500 和 friction 500 都只给一半冲量、垂直升降仍零速度、静止平台上 `-5000 mrad/s` 自旋把球推 14 mm、v9 往返保留 grip、setter 夹值与解析器拒绝 `grip:1001`。默认 **643**、SQLite **648**、`crc-soft` **643**（§5.101）。

M1.124 把同一套接触冲量从移动平台扩到静态支撑：`World::static_rolling_grip(id)` 按静态体给出 `0..=1000` 的抓地值，默认 `1000`；`set_static_rolling_grip(zone, id, p)` 越界夹到 `1000`，`0` 是冰面。球体每 tick 用 **solver 前** 的球心查询 `RIDE_SKIN_MM` 内的静态几何，盒取最近点、竖直胶囊取轴段最近点，只接受朝上的法线（`n_y > 0`），并优先最高法线；然后用与 M1.123 相同的 `J = -(2m/7)·grip/1000·v_slip` 同时更新线速度与自旋。平台静态体被跳过，避免和平台自己的 support 路径重复施冲量；球体没有位置搬运，静摩擦由 solver 的法向接触负责。静态体没有表面速度，所以滑动的球会转成滚动，已有的自旋也能把球推走。场景格式升到 `trit-world 10`，static 行末尾追加 `grip:<permille>`；解析器接受 11–14 字段，旧 v1–v9 缺省 `1000`，写文件总是 v10。新增 7 条 world 测试：静态盒地板上 `[1000,0,0]` 变成 `[715,0,0]` / `-7125 mrad/s`、静止球 `-5000` 自旋推 14 mm、grip 0 保持滑动、胶囊顶帽同样滚、v10 往返、setter 夹值与解析器拒绝 `grip:1001`。默认 **650**、SQLite **655**、`crc-soft` **650**（§5.102）。

M1.125 把 M1.124 留下的两条边界补上。静态接触不再只接受朝上的法线：`static_contact_normal_millionths` 对盒的最近点、竖直胶囊的轴段最近点返回任意方向的单位法线，`apply_static_contacts` 按静态表顺序把该 tick 内的所有候选逐个交给同一个 `tangent_contact_impulse`。因此球在楼层-墙角的两个切向约束都会生效，而不是只选 `n_y` 最大的一个；平台静态体仍通过 `platforms.contains_key` 跳过，平台乘员仍只走 M1.123 的路径。球-球新增 `sphere_pair_impulse`：法线从 `b` 指向 `a`，接触点是 `-Ra n` 与 `+Rb n`，相对接触速度包含两边的自旋；切向有效质量是 `2·ma·mb/(7·(ma+mb))`，同一个 `J` 等大反向更新两球的线速度与角速度。`apply_sphere_contacts` 用 **本步开始中心** 重建一个只含球体的小网格做宽相位、用 `prev_center_mm` 判接触，每对只处理一次，并按 body 表顺序把前一对的冲量给后一对看到；这样两个都快到已分开的球，仍按本步开始时是否接触来施冲量。球-球抓地固定 `1000`，没有逐对材质字段。场景仍是 `trit-world 10`，`trit-pack 2`、LSSMJ `view-api/2`、`SceneFrame` / `InstanceView` 均未改。新增 4 条 `contact_m1125.rs` 测试：静态侧壁把 `[0,0,1000]` 变成 `[0,0,715]` / `+7125 mrad/s` y 自旋；grip 0 保持滑动；两球 `[0,0,1000]` 与静止球给出 858 / 142 mm/s，两球 y 自旋都是 `+3550 mrad/s`；5000 / 3000 mm/s 的快球对仍按本步开始的接触得到 4715 / 3285 mm/s、两球 y 自旋 `+7125 mrad/s`，证明宽相位用的是本步开始中心而不是 solver 后的位置。默认 **654**、SQLite **659**、`crc-soft` **654**（§5.103）。

- `crates/trit-spatial`（M1.51、M1.52；M1.61 起只剩几何）：零依赖的空间结构——`Aabb`（触碰面不算重叠）、`Grid`（均匀网格宽相位，`pairs`/`query`/`raycast` DDA）、`AabbM` 与 `Frustum`（保守 8 角判定，给 `trit-swrast` 剔除用）、`Ray`、`sweep_toi`（闵可夫斯基 + slab）。它被两条分支共用：求解器和渲染器都可以依赖它，它谁都不依赖。13 个测试（§5.29、§5.30）。示例：`--example spatial_demo`、`--example sweep_demo`。
- `crates/trit-sim`（M1.55、M1.57–M1.60；M1.61 从 `trit-spatial` 拆出）：动力学层，只依赖几何——`move_and_slide`/`Slider`（停在墙前 1 mm、沿墙滑动、起点陷进去会推出来）、`Sim`/`SpaceSim`（拥有 body 表，每空间一份静态网格、只在地形改动时重建，按 space 隔离）、M1.59 起 body 之间走真 swept（宽相位 `prev ∪ prev+plan`、窄相位相对运动求 TOI 后按比例截断，`swept`/`sweep_passes` 可配）、M1.60 在接触上做按质量加权的完全非弹性动量交换（`mass` 可设、0 = 无限大），静态挡住的轴把速度清零，于是“推”成立。25 个测试（§5.33、§5.35–§5.38）。示例：`--example swept_demo`、`--example push_demo`、`--example slide_demo`。
- `crates/trit-sched`（M1.48）：唯一允许 FFI 的 crate——`deny(unsafe_code)` + 平台模块 `#[allow]`，Windows 走 `kernel32`、Linux 走 `setpriority`/`sched_setaffinity`；`set_current_thread_priority` / `pin_current_thread` / `current_thread_priority` / `core_count`，全部返回 `io::Result`，失败由调用方报告。不接线，`Pacer` 与 `RenderThread` 保持无副作用（§5.26）。
- `crates/trit-latency`：七个 marker、六段预算（input age / sim / prepare / submit / queue / present）、`TraceRing`、p50/p90/p99 报告与 CSV、`PresentPolicy`。设计见 [`docs/LATENCY.md`](docs/LATENCY.md)。
- `PresentPolicy::LOW_LATENCY` = 队列深度 1 / vsync off / 晚锁存 on；`added_frames()` 把策略换算成“额外几帧延迟”，不是低延迟策略时报告会告警。
- 相机独立时基：`CameraPose` + `CameraDrive`（灵敏度、pitch 钳制 89.9°、yaw 归一化、按 `sample_ns` 去重）+ `ViewAdapter::poll_camera` 在 tick 之后、提交之前读最新样本；`latch_camera_rotation` 只改旋转与镜头，不动实例表（`transform_m` 是相机位置相对的）。
- `TimeBase` 把本进程的 `Instant` 桥到 host 纳秒轴，`FrameClock::mark_sample` 让 `Marker::Input` 直接用样本自己的时间戳；晚锁存帧的 `input age` 结构上为 0，真实信息在 `input_lead()` 和报告的 `late latch: N/M` 行。
- 旋转 warp：`crates/trit-view-adapter/src/warp.rs`，纯旋转单应 `H = K_new·(R_newᵀ·R_old)·K_old⁻¹`，不需要深度、不需要 inpainting，只有边缘洞；`guard_band()` 给出需额外保留的视场。
- 平移 warp 骨架：`DepthWarp` 做逐像素重投影（`x_new = R_newᵀ·R_old·x_old − R_newᵀ·Δ`），`shift_ndc` 给位移、`border_margin_ndc` 给边界余量；深度取线性 `+Z` 米，内部遮挡洞不填。
- 整帧金标：`warp_frame` 前向光栅化一帧，按**新相机空间**的 z 解决碰撞，把洞分成 `Border` / `Disocclusion` 两类，给 GPU pass 做逐像素比对基准（`--example warp_cpu_demo` 打印 ASCII 洞图）。
- 位姿外推：`PosePredictor` 用 8 样本窗口最小二乘估角速度；`max_horizon_ns` / `max_rate_deg_s` / `stale_after_ns` 三道夹子，样本陈旧时返回 `None` 而不是外推噪声。
- 预测器校准：`predict_eval` 拿 6 条固定运动曲线量「预测后的 warp 残差 vs 保持锁存姿态的残差」。稳态转动省 100%，2 Hz 摆动省 91%，停止不会比不预测更差（窗口 8 ms ≤ 地平线 8.33 ms），但 ±0.5°/样本的手抖把收益吃到 1%、42% 的帧反而更差（`--example predict_eval_demo` 打印角度/像素两张表和地平线扫描，结论见 LATENCY.md §5.8）。
- 洞填充：`fill_holes` 给 `warp_frame` 的洞补颜色，两种策略可对比——`RowStretch`（同行最近已写像素，报施主距离 p50/p95/max 与 >8 px 占比）、`Temporal`（上一帧已 warp 到当前屏幕空间的同位置取色）。demo 场景 11 px 宽的 disocclusion 条：RowStretch 填满 288/288，但 p95 = max = 11 px、25% 的填充像素超过 8 px；Temporal 只填得上历史覆盖到的 144/288（`--example hole_fill_demo`，结论见 LATENCY.md §5.9）。
- 相机手感：`camera_feel` 用一次合成甩枪（300 px / 250 ms，手势自身过冲 12%）量化"平滑换抖动"的汇率。`alpha ≥ 0.15` 的逐帧平滑在 120 Hz 下 settle 仍为 0 ms（settle 看不见追踪滞后，见下），却削掉 39% 抖动、把 0.79° 过冲压到 0.04°；`alpha = 0.08` 开始付 41.7 ms 的 settle。死区类（1/2/4 px 门限）实测会让姿态永久短 0.47°/0.53°/6.60°，已否决（`--example camera_feel_demo`，结论见 LATENCY.md §5.10）。输入采样率扫描（M1.33，§5.11）：同一只手按 1 kHz/500/250/125/62.5 Hz 报点，手感指标几乎不动（`alpha = 0.15` 五档都是 settle 0 ms、削 39–42%），但 `input age` 从 0.7/1.0 ms 变到 **8.2/14.3 ms**（均值/p90）——采样率买的是延迟，不是手感，按设备调 `alpha` 是调错旋钮。M1.34 更正了 §5.10 的「`alpha ≥ 0.15` 免费」：settle 看不到追踪滞后，匀速追踪下 `alpha = 0.15` 要付 **46.9 ms**、`alpha = 0.5` 付 8.1 ms，汇率约 1.2 ms / 1% 抖动削减（§5.12）。M1.35 把平滑接进运行时 `CameraDrive::with_smoothing`（锁存前、按 `dt` 连续化、默认关）：同一 `alpha` 的连续化实现比"每帧一步"贵 9–44%，`alpha = 0.5` 运行时是 **12.0 ms**（模型列 8.1）而不是一帧（§5.13）。
- 游戏运行时：`crates/trit-runtime` 是真正跑一帧的地方（M1.36，§5.14；M1.61 起还管状态机，§5.39）。顺序是 begin → `sim start` → **游戏 tick（`run_frame_with` 的 `simulate`，拿 `&mut WorldPos`）** → 构快照 → `sim end` → tick 之后轮询指针（late latch）→ `submit start` → 构帧 + 锁存 → `submit end` → `present start → backend.submit → present end`。Linux 实测（120 Hz 真实节拍、2.0 ms tick、1 kHz 鼠标折成每帧一个样本）：轮询放在 tick 之后比放在 tick 起点样本年轻 **1.49 ms**（进帧年龄 2.57 → 1.07 ms，`end to end` 2.57 → 1.08 ms；M1.44 复测 2.51 → 1.01 ms，设备报点模型在 M1.39 修过），而循环自己在 tick 之外每帧只花 **0.069 ms**。同一组 `alpha` 在循环里落在"每帧一步"那一列（0.5 → **8.3 ms**、0.15 → 47.2 ms），更正了 §5.13 的"运行时要付连续列"——那笔账取决于 `apply` 的节奏。指针契约（比帧快的设备必须折叠增量）与 `coalesce_pointer` 已写进 `run_frame_with` 文档。M1.37 给它补上固定时间步（§5.15）：`with_fixed_step_hz(120)` 后帧时间进累加器、够一步跑一步，`simulate` 拿 `Step { tick, dt_ns }` 用步长而不是帧长；`with_max_steps`（默认 8）挡住死亡螺旋、丢掉的步记在 `dropped_steps()`，余量以 `alpha()` 暴露给插值。实测同一段 2.00 s：120 Hz 与 60 Hz 节拍都是 240 步、6000 mm、11.00°，差 0 mm / 0.002°。M1.38 把离散输入接进循环（§5.16）：`drain_input` 在 tick 开始时取一次，`Step::events` 只交给当帧第一步（同帧后续步骤为空），所以 60 Hz 下每帧两步也不会把一次按键应用两遍——demo 里 4 次按键 4 次生效；0 步帧取到的事件会在 M1.39 里改成排队等下一个 step（否则每两帧丢一次按键）。M1.39 补上相机位置插值（§5.17）：位置跟 tick 走、实体按 `alpha` 插、两者不同步时静止物体每步被推一下——`render_camera = lerp(prev_step, camera, alpha)` 后，120 Hz 帧 + 60 Hz 步下每帧可见位移从"0/50 mm 交替"变成"25 mm 匀速"，抖动 50 → **0 mm**，走过的距离不变（3000 mm）。旋转仍不插值：它有原始输入流，插值等于自己造延迟。M1.40 把循环接到真渲染器（§5.18）：`lssmj-view` 那个 pin 里没有渲染器，只有契约，所以自己写了 `crates/trit-swrast`——相机基向量、透视投影、`1/z` 深度缓冲、天空与棋盘地面、按 asset id 生成的立方体，输出 RGBA 与 PPM。960×540 单线程光栅 **8.42 ms**（640×360 3.80 ms；M1.44 复测 7.36–8.55 ms，随负载），132 三角形 / 31 470 覆盖像素；帧预算里 `submit`（构帧+锁存）0.00 ms、`present`（`backend.submit`）8.42 ms、end-to-end 8.43 ms——**循环自己的开销被光栅淹没了**。插值与否在同一帧上差 **560 个像素**（平均 |Δ| 0.10/255），把 §5.17 的毫米账变成了像素账。M1.41 把光栅挪出循环线程（§5.19）：`RenderThread` 让 `submit` 变成一次交接——同一份循环代码、只换后端，960×540 下循环 CPU 从 **7.43 ms 降到 0.04 ms**，像素年龄只多 **0.95 ms**（7.40 → 8.35），234 帧逐帧哈希一致、同一帧 0 像素差。但渲染器追不上帧率时线程是亏的：1280×720 上同步臂 76.9 fps / 12.86 ms 旧，线程臂循环守住 120 Hz 却只剩 144/240 帧、像素 **25.00 ms** 旧——线程不把慢渲染器变快，只把"掉帧"改写成"掉帧 + 更旧"。M1.42 给相机加外推（§5.20）：`with_camera_extrapolation(true)` 把 `lerp(prev, cur, alpha)` 换成 `cur + alpha·(cur−prev)`，同一个 `alpha`、同一套整数算术。脚本化行走（40 步前进、20 步后退、10 步停）对真值实测：插值的匀速段误差是**恒定 −50 mm / −16.7 ms**（顺带更正 §5.17 的"平均 8.3 ms"——滞后是整整一个 step，与 `alpha` 无关），不插值 −12.5 mm，外推 **0.0 mm**；代价是每次方向翻转**一帧**的过冲（`alpha` 0.5 时 50 mm ≈ 16.7 ms），一帧后归零。全程 RMS 45.8 → **5.2 mm**。像素上同一帧 957 个像素不同、最佳位移 −1 px——50 mm 在 9–27 m 上只值一个像素，所以这一节的证据是毫米和毫秒。M1.43 补上"一帧之间"（§5.21）：`Pacing` 把等法做成策略（`Sleep` / `Hybrid { spin_ns }` / `Spin` / `Free`），`Pacer` 走绝对网格、落后一个周期就重新对齐，`PaceReport` 把"定时器不准"（`wake_ns`）和"这一帧算太久"（`overrun_ns`）分开。300 帧 × 3 轮实测：`sleep` 的唤醒误差 p50/p90 是 **64–89 µs**（每帧都付），`hybrid 300 µs` 是 **0.2 µs**，帧间隔 p99−p50 从 115 µs 降到 **30 µs**，代价 2.7 % CPU；100 µs 的自旋不够（比唤醒粒度还窄），1 ms 只是多烧 11 % CPU。尾巴（0.03–3 ms）是调度器问题不是定时器问题——2 vCPU 的机器上一被换下 CPU，自旋多长都没用。M1.44 把 M1.36 以后的数字收成一张全链路总表（段 / 口径 / 平台 / 复跑命令各一列），并把 §5.10–§5.19 里被后续实现改掉的结论逐条标出来——包括 §5.14 的 input age 复测成 2.51/1.01 ms、§5.19 的像素年龄只在"光栅追平"时是 8.35 ms（§5.22）。M1.45 让 demo 自己说"没拿住帧率"：实际帧长超预算 2% 就在表前打 `WARNING`（`TRIT_RUNTIME_SIM_MS=12` 时报 83.3 Hz / 12.01 ms，`render_thread_demo` 的同步臂 116 fps 也报），不再只把线索留在表下面的 `wall` 行（§5.23）。M1.46 第一次在 Windows 上真跑（盘上腾出 43 GB，不再只做 apply/push）：`sleep` 的唤醒是 **292 µs** 不是传说中的 15.6 ms，但比 Linux 粗 4 倍，所以 300 µs 的自旋窗口盖不住（p90 198 µs ≈ 窗口），**1 ms** 才是拐点（0.2/0.3/0.4 µs、帧间隔 p99−p50 0.5 µs、8.4% CPU），`Pacing::DEFAULT` 因此按平台取值；循环本身在 Windows 逐位同量级（8.31 ms/帧、sim 2.01、e2e 1.01、0 丢步），光栅 7.33 ms（§5.24）。M1.47 把 Windows 补齐：720p 复现 §5.19 的“线程守住节拍但像素晚 25 ms”（24.86 ms、143/240 帧），相机表逐位相同（整数毫米算术），`timeBeginPeriod(1)` 实测是空操作（p50 328→335 µs），而像素哈希跨平台不等——同帧 114/518 400 px 差、最大 12/255，来自 `sin/cos` 的 CRT 差异，所以哈希只在同平台内当证据（§5.25）。M1.48 补了 §5.25 清单第三行（线程优先级与 CPU 亲和性，§5.26）：六个 crate 都 `forbid(unsafe_code)`，所以新建唯一允许 FFI 的 `crates/trit-sched`，API 全部返回 `io::Result`。Windows 上第一次量到这一层的真实收益——起始优先级就是 normal（不是被降级），一个 normal 线程在忙的 24 核桌面上 p90 晚 **10.9–12.3 ms**、106.7 fps；抬到 `AboveNormal` 后 p90 **0.3 µs**、120.0 fps，`High` 的 p99 是 0.9–1.1 ms，但 `max` 仍有 12–50 ms（内核/驱动的时间，优先级买不到）。亲和性相反：钉核在本机是负收益，Windows 钉核 1 把 p99 从 0.8–3.9 µs 变成 2.9–5.7 ms、`max` 到 289–295 ms，Linux 钉核 0 把 p99 从 6–11 µs 变成 354–533 µs——**迁移本身是保护**。Linux 容器 `ulimit -r 0`，提优先级必 EPERM，所以这一节优先级的数据全部来自 Windows。M1.49 顺着往下问了两件事（§5.27）：两个线程一起抬会不会互相挤压——不会，渲染线程单抬就把 240 帧里画出的从 186–191 提到 223–228、像素年龄 p90 从 25.0 ms 压到 17.0 ms，循环线程单抬只有 5–6 帧（它每帧才 0.01 ms，从来不是瓶颈），两个一起抬等于只抬渲染线程；以及 p99 的尾巴能不能靠加宽自旋窗口消掉——不能，1 ms 扫到 8 ms、600 和 2400 帧都试过，同配置两次差 200 倍，尾巴来自机器上别的活，**归因失败记为未决**。接线只加了 `RenderThread::spawn_with_setup`（线程内才能设优先级），`Runtime` 不动，规则是宿主启动时调一次、失败打印不致命。M1.50 补的是另一类东西：一帧画出来了不等于这一帧是对的（§5.28）。新 crate `trit-check` 只看位置不看像素，六项检查——`interpenetration`（AABB 三轴重叠，深度取最省分离轴）、`sunk`、`floating`（只报 info）、`tunneling`（一步超过自身宽度，本引擎没有 sweep 才要报）、`teleport`、`camera-low`（眼高低于近裁面余量）。第一次跑干净档就抓到这批 demo 从 M1.40 起的一个真错：11 个方块只有 6 个坐标，后 5 个与第一圈完全重合，每帧 5 条互穿、最深 2400 mm；`health_demo` 把第二圈沿 z 挪开 12 m 才干净。240 帧 13 200 次配对，单帧开销 p50 **1.4 µs**（Linux 2 vCPU；Windows 桌面 0.2 µs）；五类注入缺陷全部检出且深度对得上，demo 里每个用例都 `assert`。M1.51 补的是空间结构（§5.29）：新 crate `trit-spatial`（`Aabb`/`Grid`/`AabbM`/`Frustum`），一万个盒子的宽相位从 178 ms 的全配对降到 **13.3 ms**（候选只占 0.040%），但一千个盒子时网格是**不赚**的（2.6 ms 对 1.4 ms）——`trit-check` 的阈值因此定在 24 个实体。视锥剔除接进 `trit-swrast`：3 000 个实例里挡掉 2 167 个，**像素差 0**，但 960×540 只快 1.01×（省的是每实例投影，0.08 µs/个；大头是光栅化），64×36 才 1.14×。这一节还抓到一次测量事故：纯函数被优化器 CSE，全配对读出来 0.00 ms，`black_box(结果)` + `best of 7` 才是真数。M1.52 把"这一步太大"变成"真的穿过去了"（§5.30）：`Ray`/`Grid::raycast`（DDA）/`sweep_toi`，`trit-check` 第七项 `pass-through`。2 000 个方块一帧走 1.8 m 穿过 500 面薄墙：逐帧重叠 **0 对**、sweep **2 000 次穿越**、网格 0.54 ms 对全配对 12.19 ms（22.6×）。只做平移、只做检测不做响应。M1.53 把"一个关卡"变成"同时开着的几个关卡"（§5.31）：`trit-check` 新增 `scene::{Scene, World}`，`origin_mm` 把局部坐标搬进世界，静态场景走缓存、一帧只重查 dirty 的那个；三类只有多场景才存在的判定 `ghost-overlap` / `duplicate-id` / `scene-hop`（hop 是 info，且会丢掉跨坐标系的旧位置，避免 60 m 位移被误报成 teleport）。跨场景宽相位两级（先比场景包围盒，再比 body）：8 场景 4 000 body 的跨场景账 0.038 ms（两级前约 2.0 ms），稳态每帧 1.16–1.32 ms（只有 500 body 的场景在动），全 8 dirty 8.1–10.7 ms，同规模合并成一个场景 7.5–8.4 ms 且完全做不了跨场景判定；卸载再回来是 hop 不是 teleport。M1.54 给循环一个"关渲染、不关逻辑"的开关（§5.32）：`set_render_enabled` + `frame_with`（关着返回 `None`），tick / 输入 / 晚锁存 / 固定步长照常，只跳过快照、组帧和 `backend.submit`；两条路共用同一段 tick 代码（`advance_with` 也给服务器档用）。960×540、120 Hz 帧 / 60 Hz 步、关 60 帧再开：tick 数与走过距离与"一直画"完全一致，恢复后那一帧**逐像素相同**（0 px、哈希一致），末帧哈希相同；纯逻辑帧 59 ns（循环本身，不含 sim）。paced 臂从 93.6 Hz 回到 120.7 Hz；sim 14 ms 那档从自锁的 17.5 Hz 回到 119.5 Hz / 90 tick。跳过帧不进 `TraceRing`，`report()` 的分位数不被 0 稀释。 M1.56 把 §5.33 的响应接进同一个 step 闭包，并让 `trit-check` 收口：300 mover 正面撞 500 mm 墙，naive 每 tick 1 799 mm 全部穿过去（check 报 300 条 pass-through、终态 0 重叠），响应臂 0 条、盒子停在墙面前 1 mm；沿 80 m 墙滑 60 tick，被挡的 x 停住、z 走满 30 000 mm，pass-through/重叠都是 0（319–407 ns/body-tick）。 M1.57 把这一层收成 `trit-spatial::Sim`：每空间一份静态网格、只在地形改动时重建（8 空间 5 tick 实测 1 次/空间），空间之间不互相阻挡；8 个空间各 60 mover 全部停在墙前 2 999，对照的 naive 空间被抓到 60 条 pass-through，跨空间 pair 0、hop 0（409 ns/body/tick）。 M1.58 收掉五件欠账：mover 步末重叠消解（`pushed` 计数、可关）、`max_slides` 可配、`Scene::set_bodies` 消灭忘记 `mark_dirty` 的坑、`RenderThread` 关渲染 20 帧零投帧（真线程验证）、`scene_demo` 复测与 §5.31 记录重合（一次 27 ms 离群已判为争用，不记回归）。M1.61 把“这一帧该不该发生”收成状态机（`Boot`/`Running`/`Paused`/`Headless`/`Shutdown`，非法迁移报错）：`Paused` 不 tick 不提交、屏幕停在最后一帧，`Headless` 照跑逻辑零提交，`Shutdown` 之后再来一帧返回 `Err(RuntimeError::State)`；暂停帧实测 **5 ns**（§5.39、`--example state_demo`）。M1.62 把输入从渲染后端里分出来（`trit-input`，`frame_with_input` / `frame_with_source`，§5.40）：960 份 1 kHz 报告折成 480 px 得到 10.5597°（算 10.5600°），无输入帧照常 tick，2 步帧里 240 个事件正好落 240 次。M1.63 让输入能被写下来（`Record`/`Replay`，文本 `trit-input 1`，60 帧往返后 ticks/steps/events/yaw 逐位相同），并把世界移进循环（`trit-world`：zone 即场景、每 tick 全量重建网格、`frame_owned`；128 体 115–128 µs/tick，暂停 30 帧世界 ticks 不变，§5.41）。M1.64 把体检接到这个世界（`trit-check::check_world`，§5.42）：4 zone × 8 体 120 帧每帧体检，干净跑 20 对/帧、注入重叠报 50 mm、注入 100 m/s 一步报 833 mm，`check_world` 本身 41–74 µs/帧（35 体）；撞出两件“像 bug 其实不是”——求解器在 tick 内已把重叠推开（tick 后查不到，只能 tick 前查），以及 `pair tests` 为 0 不代表没在体检（网格格太大时宽相位没有候选对）。
- 渲染侧三条（`desired_maximum_frame_latency = 1`、flip model + waitable object、persistent mapped 相机 UBO）不在本仓，交换链归 LSSMJ。M1.40 的 `trit-swrast` 是这条边界的唯一例外：它不是生产渲染器，只是一个实现 `ViewBackend` 的参考光栅化器，用来把帧循环接到真像素（§5.18）。

## 明确不在 M0

- 生产渲染器、Vulkan 图形管线、GPU 资源、材质、LOD、大气散射、交换链——**不在本引擎权威仓实现**，由上层建在 **`gpulib` 原生 Vulkan（`ash`）** 上的渲染执行器承担（LSSMJ 仅提供纯数据视图契约与渲染参数层；旧「归 LSSMJ wgpu」表述按 2026-12-25 铁律作废；禁 D3D12/OpenGL/wgpu 替代路线在本项目的采用）。`trit-swrast` 是刻意的例外：标量软件光栅（自身单线程，但可以整体跑在渲染线程上，§5.19），只画天空/棋盘地面/立方体，用来验证循环递出去的帧**画出来是对的**，不追求可用的画质或性能。
- 物理、碰撞、broadphase、CCD、BVH。
- 网络、复制层、ZoneServer、权威租约。
- 资产管线、模组加载、WASM、持久化。
- `trit-scan` 的穿透/隧穿/轨迹/信号能力；它保持独立仓库，后续以依赖/服务方式接入。

> M1.5 只补了日志/内存存储边界；渲染、物理、网络、DB adapter 仍然不在本仓。M1.7/M1.8 只做本地文件 Journal/Snapshot 与视图契约，不建第二套前端/RHI。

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

Windows PowerShell（在 `code/` 这个仓根目录执行）：

```powershell
cargo test --workspace
cargo test --workspace --features trit-store/sqlite
cargo test -p trit-store --features duckdb --test cold_duckdb
# PostgreSQL 要真服务器；没服务器这 5 个测试只报 ignored（故意不假绿）
$env:TRIT_PG_URL='host=127.0.0.1 user=trit password=trit dbname=trit_test'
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

## 演示中的关键结果

```text
Terra 世界位置                 149597870700000 mm（1 AU）
Terra.Surface 世界近似         (149595987940763, 6086448772, 0) mm
ship 点 (100,0,0)              -> zone:6 ship.cabin（同帧更深区域胜出）
origin rebase                  landing 世界坐标 before == after，preserved=true
相机相对渲染                   [9.819, 3.610, 0.500] m
3 ticks @ 60 Hz                0.050000 s
```

## 内核不变量

1. **世界是整数毫米。** 权威位置不做 `f32` 累加；跨 1 AU、跨行星、跨星系都不丢精度。
2. **局部可以浮点。** 物理/动画在自己帧内用 `f64` 米，离开帧边界必须回到权威坐标。
3. **渲染是相机相对。** 先做 `i64` 减法，再转 `f32` 米；不是把世界坐标直接塞进 `f32`。
4. **重基不是移动世界。** `rebase_origin(delta)` 的 `delta` 在父帧坐标中；直接子帧补偿 `-R_frame⁻¹ · delta`，后代通过帧树自动保持世界位置。
5. **区域是模拟/权威范围。** 区域不是加载画面；`Active / Background / Dormant / Abstract` 是模拟等级，不是渲染开关。
6. **时间是 tick。** `WorldTime` 不读墙钟；同样 tick 序列得到同样时间。
7. **错误显式。** 帧/区域不存在、循环、溢出、非有限变换都返回 `KernelError`，不静默修正。

## 验收

- `cargo test --workspace`：654 项通过（32 内核单测 + 1 无头演示回归 + 8 store 单测 + 5 CAS/GC + 6 cold queue + 5 cold start + 11 CommitCoordinator + 22 Journal/reader/GC + 1 multi-zone + 6 Snapshot + 2 zone GC + 1 online GC + 3 GC scheduler + 68 view-adapter + 16 latency + 15 input（5 帧 + 10 录制/held）+ 156 world（6 世界 + 6 触发器 + 5 接触 + 5 接触边 + 13 查询 + 6 静态体 + 4 移动静态体 + 7 静态扫掠 + 5 层过滤 + 2 边界 + 14 平台 + 3 卡住 + 3 刚体搬运 + 5 场景集 + 6 场景文件 + 19 关卡包 + 4 胶囊 + 3 静态胶囊 + 13 胶囊平台 + 8 球体滚动 + 8 滚动牵引 + 7 静态支撑滚动 + 4 球体接触）+ 79 runtime（含 6 状态机单元 + 5 状态集成 + 2 分层 + 7 输入接帧 + 2 录制回放 + 6 世界接帧 + 3 静态实例 + 6 场景集 + 1 场景文件 + 3 关卡包 + 1 形状槽 + 1 球体旋转）+ 25 swrast（含 3 集成 + 3 形状槽 + 1 球体条带）+ 4 sched + 17 game（落地 + 撞墙 + 跳跃 + runtime 钩子 + 两场景 + 台阶 + 蹲伏 + 跑 + 持键 + 内建相机 + 纯逻辑相机 + 坡道 + owned 持键 + 玩家胶囊 + 推箱 + 圆形足底 + 胶囊站起）+ 101 check（19 场景 + 6 世界 + 5 看门狗 + 17 gate + 5 inspector + 7 关卡几何 + 1 门扫过 + 3 层过滤 + 4 越界 + 5 相机 + 2 卡住 + 3 场景集 + 2 场景轮转 + 13 胶囊 + 3 三轴盒 + 6 静态胶囊）+ 19 spatial（14 单测 + 5 胶囊形状）+ 51 sim（含 14 胶囊））。
- `cargo test --workspace --features trit-store/sqlite`：659 项通过（默认 654 + 5 个 `cold.rs` SQLite 冷层测试）；`--features trit-store/crc-soft` 同样 654 项（回 slicing-by-8，值逐位相同）。`crc-hw` 自 M1.29 起默认开。
- `cargo test -p trit-store --features duckdb --test cold_duckdb`：5 项通过（DuckDB 冷层 catalog）。
- `TRIT_PG_URL=... cargo test -p trit-store --features postgres --test cold_postgres -- --ignored`：5 项通过（Ubuntu 22.04 + PostgreSQL 14.25，`--test-threads=8`）。不带 `TRIT_PG_URL` 时同一命令报 5 ignored，不是通过。
- `cargo clippy -p trit-store --features postgres --all-targets -- -D warnings`：通过。
- `cargo clippy --workspace --all-targets -- -D warnings`：通过。
- `cargo clippy -p trit-store --features sqlite --all-targets -- -D warnings`：通过。
- `cargo clippy -p trit-store --features duckdb --test cold_duckdb -- -D warnings`：通过。
- `cargo fmt --all -- --check`：通过。
- `lake build`：通过。
- 演示输出包含 `M0 OK`、`preserved=true`、`zone:6 ship.cabin`、`seconds=0.050000`。
- `trit-store` Journal / Commit 基准可复跑；数字与边界见 [`docs/STORAGE-M1.5.md`](docs/STORAGE-M1.5.md)。

详细验收记录见 [`docs/M0.md`](docs/M0.md)，完整演示输出见 [`docs/m0-demo-output.txt`](docs/m0-demo-output.txt)，存储基准见 [`docs/STORAGE-M1.5.md`](docs/STORAGE-M1.5.md)。

## 下一步

M0 之后才进入 M1：把 `FrameGraph` / `ZoneGraph` 接到 LSSMJ 提供的原生前端/渲染接口（窗口、交换链、相机、一个行星级网格），本仓不再自建 `trit-view` / `trit-gfx`，只保留适配层；同时保持“渲染不是权威”的边界。`trit-scan` 仍不搬进本仓库；需要穿透/隧穿/轨迹/信号时，以独立依赖或服务接入。

存储侧已过 M1.6–M1.14：独立 `CommitCoordinator` + `durable_lsn`、Zone 独占写锁 + 共享 reader、在线 `snapshot_meta`/段 GC、writer 存活时的联合 zone GC、Snapshot v3 envelope + prefix CRC、CAS 分块与 dry-run GC、跨层 zone GC、GC 触发水位/后台调度、冷层异步队列、冷层批量事务与队列攒批、协调器 metrics/故障注入、CAS 基准、8 Zone / 1M 条回放基准，以及 SQLite / DuckDB / PostgreSQL 三种冷层 catalog 均已完成（默认 565 个测试、SQLite 570、DuckDB feature 5；PostgreSQL 5 个 `#[ignore]` 测试已在 Linux + PG 14 上真跑通过）。Journal 的 CRC 已换成 slicing-by-8（925 → ~460 ns/条），每记录一次的 272 ns 分配也已用 `replay_visit`（复用缓冲、回调式消费）去掉，1 Zone 回放现在 **123–128 ns/条**；冷启动（尾部 LSN + 全量校验 + manifest）也收成一遍扫描，`cold_manifest()` 比 `latest_lsn` + `snapshot_meta` + `validate_snapshot_meta` 快 **2.5–3.2×**（1 Zone 125k：91 → 19 ms，见 §4.3–§4.5）。快照读写已建基准（8 Zone × 16 MiB，§4.7）：`crc-hw` 把 16 MiB 加载从 17.4–19.0 压到 10.8–11.3 ms（Linux 76.9 → 65.0 ms），而 Linux 上剩下的钱主要花在 `Arc::from(Vec<u8>)` 那次整块拷贝上；M1.28 把它换成 `Arc::new(Vec)` 后，Linux 加载 76.9 → 15.0 ms（`crc-hw` 4.4 ms，§4.8）。冷启动现在也有库侧的多 Zone 入口 `cold_open_zones`（Linux 8 Zone 430 → 77.6 ms，§4.10）。冷启动已收成引擎级入口 `cold_start_zone(s)`：Linux 8 Zone 1 线程 520 → 2 线程 304 ms（§4.11）；M1.32 把「证两遍 journal」改成拿已证过的 manifest 校验快照后，同一 bench 降到 2 线程 257.5–267.3 ms、1 线程 437.4 ms，Windows 8 线程 77.0 → 47.8 ms，快照段重新跟 payload 走（1 MiB 对照 Linux 15.0 → 5.0 ms，§4.12）。下一批是回放侧的多 Zone 入口、Parquet analytics、Linux NVMe 复跑、PostgreSQL 连接池与 `COPY` 批量导入；不要先做 DB adapter，再回来补 tick 热路径。

存储与 GPU 的下一层设计见 [`../design/00-主线/trit-engine-v0.5-存储与GPU路线.md`](../design/00-主线/trit-engine-v0.5-存储与GPU路线.md)：热层 Journal + Snapshot、冷层可插拔数据库、LSSMJ 提供的原生渲染接口，以及 `trit-gpu` 只做 lab/金标的边界。

