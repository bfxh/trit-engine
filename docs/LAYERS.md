# 分层：谁可以知道谁

一句话：**几何在最下面，动力学只依赖几何，逻辑只通过一份不可变快照和渲染说话，渲染只吃那份快照。**

这不是风格问题。约束的起因很具体：M1.51 之前一个实例的"能不能看见"要问渲染器，M1.52 之前"这一帧会不会穿墙"要问检查器，两边都能改世界，于是任何一处改动都要在三处验证。分层之后，每一层只能看见它下面那一层，跨层只有一个数据结构。

## 1. 依赖图（`cargo test` 会检查这张图）

```text
        trit-kernel (L0)      trit-latency (L0)      trit-sched (L0 · 唯一 FFI)
             ▲   ▲                    ▲                    ▲
             │   │                    │                    │
  trit-view-adapter (L1) ──────► trit-runtime (L3) ◄────────┘
                                      ▲   ▲   ▲
                        trit-input (L1)┘   │   └──── trit-check (L3)
                                          │
                        trit-world (L2) ◄─┘ (sim + spatial 之下)
        trit-swrast (L4)          │                    │
             │                    ▼                    ▼
             └──────────► trit-spatial (L1) ◄──── trit-sim (L2)
                                 ▲
                        trit-store (L3) · trit-headless (sample)
```

`trit-check` 另有第二条箭头指向 `trit-world`（M1.64，见 §7.3）；为了这张图还能读，没画。

箭头是"依赖"，不是"调用顺序"：`swrast` 依赖契约和几何，不依赖运行时；`sim` 依赖几何，不依赖任何上层。

## 2. 每层负责什么

| 层 | crate | 负责 | 允许依赖 | 不许知道 |
| --- | --- | --- | --- | --- |
| L0 | `trit-kernel` | 坐标系、世界位置、Zone | 无 | 一切 |
| L0 | `trit-latency` | marker、环形缓冲、分位数 | 无 | 谁在产生时间 |
| L0 | `trit-sched` | 线程优先级、亲和性（唯一 FFI） | 无 | 帧、像素、body |
| L1 | `trit-spatial` | AABB、网格、视锥、射线、sweep | 无 | body 表、帧、像素 |
| L1 | `trit-view-adapter` | `SceneFrame` 快照与 `ViewBackend` 契约 | kernel | 谁填充快照、谁画它 |
| L1 | `trit-input` | `InputFrame`、`InputSource`、队列与折叠 | 无（只用外部 `lssmj-view` 的按键/指针类型） | 帧循环、渲染器、快照 |
| L2 | `trit-sim` | body 表、扫掠响应、动量交换、步末接触观察 | spatial | 帧循环、像素、检查器 |
| L2 | `trit-world` | zone（场景）、body、可移动的带 id 静态体、触发器、接触边沿、空间查询、每 tick 重建的网格 | sim · spatial | 帧循环、渲染器、快照 |
| L3 | `trit-runtime` | 帧循环、状态机、固定步、提交、输入接 tick、拥有世界与可选布料层（按固定步 dt 自动子步，并从世界刚体/静态体派生 SDF 碰撞体） | kernel · latency · view-adapter · input · world · scene · cloth（生产）/ sim · check（仅测试） | 像素怎么来、按键从哪个设备来 |
| L3 | `trit-game` | 玩家规则：输入意图 → 速度，重力/跳跃/落地探测；跑在 `World::tick` 之前 | spatial · world | 帧循环、渲染器、检查器、帧格式 |
| L3 | `trit-check` | 只看位置的场景体检（可接调用方的体表，也可接循环拥有的世界与关卡几何） | spatial · world | 帧循环、渲染器、怎么 tick |
| L3 | `trit-store` | Journal / Snapshot / CAS / GC | kernel | 帧内的一切 |
| L1 | `trit-audio` | 确定性 PCM 混音、WAV 解码、空间衰减/声像、事件队列与优先级/限额配音（不接设备） | 无 | 世界、帧循环、后端、真实音频设备 |
| L1（设备） | `trit-audio-device` | Windows WASAPI 共享模式事件驱动输出流（原始 COM FFI，零第三方依赖）、f32/PCM16/PCM32 混音格式编码、`WavSink` 离线输出、`StreamResampler`（非 Windows 返回 Unsupported） | 无 | 世界、帧循环、渲染、混音算法 |
| 独立（3D 物理） | `trit-physics` | 确定性 3D 刚体求解器：球/有向盒/胶囊、SAT 15 轴+面裁剪与边-边接触、顺序冲量、库仑摩擦/恢复/阻尼、四元数精确积分、分裂冲量位置修正（零依赖，不接入旧 World/帧循环） | 无 | 旧 World 求解器、帧循环、渲染、视图契约 |
| 独立 | `trit-media` | 2D 素材/合成编辑文档、混合/蒙版/效果/预设、撤销与 CLI | 无 | 帧循环、物理、渲染、音频设备 |
| 独立 | `trit-scene` | 通用实体/组件、层级整数变换、预制体与库、场景组合/引用、schema、diff/patch、索引、生命周期事件与订阅 | 无 | body/物理世界、帧循环、渲染、视图契约 |
| 独立 | `trit-cook` | 资产 GUID/路径库、importer 注册表、依赖拓扑、内容寻址缓存、增量 cook 清单/bundle、变更检测 | 解码器、场景格式、物理世界、帧循环、渲染 |
| L3 | `trit-anim` | 通用场景关键帧 clip、缓动/四元数 slerp、标记、播放器与交叉淡入、状态机与文本快照、BlendTree（含 Blend2D）/层/事件/根运动、IK 元数据与 FABRIK IK 求解器（`solve_ik_chain`/`solve_ik_chain_scene`，极向量/权重/不可达拉伸）、统一动画图 | 物理/World、帧循环、渲染、视图契约 |
| L3 | `trit-scene-runtime` | 通用场景固定步阶段调度、顺序约束、原子回滚、查询、资源、事件/订阅、计时器、命令缓冲、变更检测、并行系统、v1/v2 checkpoint | World/求解器、帧循环、渲染、视图契约 |
| L3 | `trit-assets` | 实际内置 importer、项目配置、cook CLI、外部 importer 协议、GUID 运行时资产库/热重载、场景资产引用校验、bundle/签名工具 | 不依赖运行时调度器、物理求解器、帧循环、渲染器；图片/glTF 解码由 LSSMJ 适配 crate 提供 |
| L3 | `trit-netcode` | 通用实体复制快照/增量编码、可靠 UDP+拥塞控制、通用 Predictable 预测回滚 | 不认物理 World/求解器/帧循环/渲染/视图契约；可靠层不建 socket/线程，不加密 |
| L3 | `trit-netsvc` | 基于 link/secure/nat/predict 的 TLS 权威服务循环、租约重连、客户端预测服务、NAT UDP 通道；通用 `SceneRuntime` 权威服务/客户端（增量/全量快照、AOI、带宽预算、校验器、录制回放、组件命令预测、可靠 UDP 直连/NAT 数据面与回退、响应式重连基线、`trit-netserver` 无头服务端） | 不直接依赖求解器/帧循环/渲染/视图契约，不改 link/secure/nat/predict 格式，不加密 NAT 明文载荷；通用场景帧经中性 link Snapshot 信封承载 |
| 独立 | `trit-config` | CVar/配置值、注册表、控制台命令与变量持久化 | 无（不依赖运行时/World/渲染） |
| 独立 | `trit-l10n` | Locale、消息表、回退/插值、目录加载与确定性文本 | 无（不依赖运行时/World/渲染） |
| 独立 | `trit-rig` | 自动绑骨与蒙皮：体素域与测地教师权重、无模板骨架提取、Q16 蒙皮权重、端侧本地小网络蒸馏（纯 Rust 零依赖） | 无（不依赖运行时/World/求解器/渲染） |
| 独立 | `nedo-trit` | 纯 Rust NeDO 神经布料/软体/tet/关节/蒙皮体 rollout 与 NTP 多 trit 权重打包（不再依赖旧仓 `trit-core`，内置 5-trit/byte 线格式） | `trit-rig`（仅做蒙皮体骨架与权重） |
| L3（通用场景） | `trit-cloth` | NeDO 布料场景组件（`cloth` / `cloth.positions` / `cloth.pins` / `cloth.pin_indices` / `cloth.impulse` / `cloth.mesh` / `cloth.colliders`）、`ClothSystem` 固定步系统（多速率子步 + 外部临时 SDF/OBB/网格碰撞体）与检查点、`SceneReplay` 录制/播放 | `trit-scene` · `trit-scene-runtime` · `trit-replay` · `nedo-trit`；不认帧契约、渲染或 `trit-runtime` |
| 质量（harness） | `trit-qa` | golden 兼容基线（v1 冻结 + v2 当前）、格式版本迁移/检测（含 v1→v2）、确定性 fuzz/属性、10k 实体与高丢包 soak、基准预算、质量脚本/CI | 不进入运行时依赖图；只读调用各格式/资产/编辑 crate API 与 `trit-netcode`；不伪造历史版本格式 |
| L3 | `trit-mod` | manifest 治理、确定性脚本 VM、预算内命令产出 | kernel | 可变世界、帧循环、渲染 |
| L3 | `trit-link` | 服务器权威命令、快照与有界 wire 协议 | kernel · world | 帧循环、求解器、渲染 |
| L3 | `trit-stream` | 场景距离滞回、容量/每帧预算、Runtime 装卸 | kernel · runtime · world | 求解器、渲染、体检 |
| L3 | `trit-editor` | 无界面编辑命令、事务、撤销重做、保存基线 | world | 帧循环、求解器、渲染、UI |
| L4 | `trit-swrast` | 把 `SceneFrame` 变成真像素 | view-adapter · spatial | body、tick、循环 |
| — | `trit-headless` | M0 演示（示例，不是层） | kernel | — |

## 3. 四条规定

1. **只能向下依赖。** 上层知道下层，下层不知道上层存在。`sim` 里出现 `SceneFrame`、`swrast` 里出现 `Sim`，都算破坏。
2. **渲染不碰世界。** 渲染器拿到 `SceneFrame`（值语义、只读），画完返回 `FrameOutput`；它没有可变借用到任何 body，也不推进 tick。
3. **动力学不碰像素。** `trit-sim` 的单位只有毫米和纳秒，返回值是位置与统计；它不知道屏幕多大、有没有屏幕。
4. **输入不经过渲染器。** `trit-input` 只产出 `InputFrame`（值语义）；它不认识帧循环，也不认识任何后台。运行时既可以从 `ViewBackend::drain_input` 取输入（真设备），也可以由调用方直接递一帧进来（回放、网络、测试）——两条路在运行时里汇合成同一个 `pending_events`。
5. **世界不知道帧。** `trit-world` 只产出 `Body`（中心、半长、速度），运行时把它映射成实例；世界里出现快照或绘制实例，测试就失败。
6. **平台只在 `trit-sched`。** 六个 crate 都是 `#![forbid(unsafe_code)]`，`unsafe` 只在这一处，且是 `io::Result` 的薄封装。

## 4. 怎么保证它不腐化

两条测试，`cargo test -p trit-runtime --test layers`（CI 的 Linux 和 Windows 两趟都会跑）：

- `crates_only_depend_downward`：解析每个 `crates/*/Cargo.toml` 的 `[dependencies]` / `[build-dependencies]`，跟本文件第 2 节的表逐条比对；新增 crate 不登记表就失败。
- `no_crate_names_the_layer_above_it`：扫描 `src/**/*.rs` 的标识符（整词匹配，`Sim` 不会误伤 `Simple`），禁止 `trit-sim` 提 `SceneFrame`、`trit-swrast` 提 `Sim`/`Mover`/`move_and_slide` 等。

dev-dependencies 故意不检查：集成测试需要把两条分支接起来（`collision_in_tick` 就是逻辑 + 响应 + 检查器），那是测试的自由。**被检查的是出厂时链接什么。**

## 5. 运行期也分层：状态机

crate 图管的是链接，帧里管的是"这一帧该不该发生"。`GameState` 把它变成状态，而不是散落的 bool：

```text
Boot ──► Running ──► Paused
           │  ▲        │
           ▼  └────────┘
        Headless
           │
           ▼
        Shutdown（任何状态可进；终态）
```

| 状态 | tick | present | 说明 |
| --- | --- | --- | --- |
| `Boot` | — | — | 场景还没就绪，帧被消费但不做事 |
| `Running` | ✓ | ✓ | 正常 |
| `Paused` | — | — | 世界冻住，屏幕停在最后一帧（交换链本来如此） |
| `Headless` | ✓ | — | 服务器/跑分：逻辑照跑，零提交；它接管 `render_enabled` |
| `Shutdown` | — | — | 终态，再要帧返回错误，非法迁移也返回错误 |

非法迁移（`Paused → Headless`、`Shutdown → Running`）返回 `TransitionError`，不静默吞掉。实测（`cargo run --release -p trit-runtime --example state_demo`，空场景、HashBackend）：

| 阶段 | 帧 | ticks | drawn | skipped | us/frame |
| --- | --- | --- | --- | --- | --- |
| running | 40 | 40 | 40 | 0 | 0.408 |
| paused | 30 | 0 | 0 | 30 | 0.005 |
| running（恢复） | 1 | 1 | 1 | 0 | 0.328 |
| headless | 60 | 60 | 0 | 60 | 0.016 |
| running | 20 | 20 | 20 | 0 | 0.293 |

（一次实测；`us/frame` 列每次运行抖 ±0.1 µs，`ticks`/`drawn`/`skipped` 三列逐位可复现。）

暂停帧每帧 5 ns：一次计数加一次帧号自增，不建快照、不提交、连指针都不轮询——因为暂停的世界不该因为鼠标移动而改变相机朝向。恢复那 1 帧走了 25 mm，和 tick 数对得上，说明冻结的是世界而不是计数器。

## 6. M1.61 实际动了什么

- **拆 crate**：`Sim`/`Mover`/`SpaceSim`/`Slider`/`move_and_slide` 的 25 个测试从 `trit-spatial` 搬到新的 `trit-sim`（L2）。`trit-spatial` 只剩几何与空间，13 个测试。全量测试 294 → 307（新增 6 个状态机单元 + 5 个状态集成 + 2 个分层检查）。
- **依赖图收敛**：渲染器从"依赖整个 spatial（含动力学）"变成"依赖几何 + 契约"；动力学不再和几何共用一张 crate 图。
- **API 位移**：`trit_spatial::Sim` → `trit_sim::Sim`，`trit_spatial::move_and_slide` → `trit_sim::move_and_slide`，`SKIN_MM` 同去 `trit-sim`。行为一个字节没变，§5.35–§5.38 的实测数字仍然成立，只是路径要换。
- **状态机**：`trit-runtime` 新增 `state.rs`，`frame_with` / `frame_with_dt` 成为"遵守状态"的循环入口，`run_frame_with` 也拒绝在暂停/关闭态下偷偷推进；`frame_with` 在 `Paused` 返回 `Ok(None)`，在 `Shutdown` 返回 `Err(RuntimeError::State)`。
- **每个 crate 首行标层**：打开 `src/lib.rs` 第一眼就知道它在第几层、不许知道什么。

## 7. 还没分层的，别装作分了

- **渲染线程还在 `trit-swrast` 里面**（`RenderThread`），和逻辑同进程、同步提交。它解决的是"光栅别占循环"，不是进程隔离；真要分离得先把 `SceneFrame` 变成可跨进程的字节或共享内存。
- **`trit-check` 认识 `trit-spatial` 的 `Grid`**：它需要宽相位来跑得动，这是"认识几何"，不是"认识动力学"。可以接受，但记在这里。
- **`trit-check` 也认识 `trit-world` 了**（M1.64）：`check_world` 直接吃 `&World`。方向是 check → world（体检读世界），不是 runtime → check——`Runtime` 仍然不知道检查器存在，帧后的那一次调用属于调用方。代价是 M1.64 时 check 的 `Body` 只有立方体半长，世界体的三轴半长被折成最小轴（低报重叠，见 §7.3）；M1.103 起 check `Body` 也保留三轴半长。
- **`trit-store` 和引擎同进程**：它默认不在帧内（快照是帧末的可选动作），但要"存储进程"还差一层 IPC。
- **输入层只有"一帧输入"，没有设备线程模型**：`InputSource` 是拉取式（`poll(now_ns)`），谁在什么线程上采集、要不要自己的环形缓冲，都没定。真设备仍然走 `ViewBackend::drain_input` / `latest_pointer`；`trit-input` 目前服务于回放、脚本和测试。
- **世界只有盒子，且串行**：没有球/胶囊/凸包/三角网格；8 个 zone 顺序 tick；网格每 tick 全量重建（128 体约 115 µs/tick，见 §5.41.4），没有睡眠体或脏区增量。
- **zone 不卸载**：按需创建，但没有"离得远就休眠/流式加载"。
- **输入语义仍有设备边界**：`InputState` 已提供持键快照的按下/释放边沿，`ActionMap` 已提供多键动作和数字轴；按键重复、IME 组字态、多指/触摸和手柄模拟轴尚未提供。设备失焦由调用方清理输入源和动作状态，运行时进入暂停/关闭时会清掉待消费输入。

## 7.1 M1.62 实际动了什么：输入成为一层

- **新 crate `trit-input`（L1）**：`InputFrame{events,pointer,dropped}`、`InputSource`（`poll(&mut self, now_ns) -> InputFrame`）、`NullInput`、`QueueInput`。`QueueInput` 按时间戳出队，指针按"delta 相加、时间戳取最新"折叠——1 kHz 的报告喂 120 Hz 的循环，一帧只看见一个合并样本。
- **运行时的第二条入口**：`frame_with_input` / `frame_with_input_dt` / `frame_with_source`。给了输入就不再问后端要（`drain_input` 与 `latest_pointer` 这一帧都不被调用），没给就完全走原来的路。`ViewBackend` 契约一个字段没改。
- **指针晚锁存**：`supplied_pointer` 和真设备的指针走同一个 `CameraDrive::apply`，在提交前消费一次；同一帧里既有的 `sample_ns` 去重规则继续生效。
- **不 tick 的帧丢弃输入**：`Paused`/`Boot` 帧递进来的输入不会排队，恢复时也不会"补放"——暂停的世界不该因为攒了 3 秒的鼠标而转一个角度。
- **守门表**：`("trit-input", &[])`，且禁止它提 `trit_runtime` / `trit_swrast` / `SceneFrame` / `ViewBackend`。runtime 的允许依赖加了 `trit-input`。

## 7.2 M1.63 实际动了什么：输入可录制，世界归调用方之上的一层

- **`trit-input` 加录制**：`Record` / `RecordedFrame` / `Replay`，文本格式 `trit-input 1`（`frame` + `event` 行，`\\`/`\n`/`\t` 三个转义，空串 `\0`）。60 帧的会话写出去再读回来，重放出来的 `ticks`/`steps`/`events`/`yaw` 与原始运行逐位相同。
- **新 crate `trit-world`（L2）**：zone = 场景，自带 statics、bodies、grid；`tick(dt_ns)` 调 `Sim::step`、把求解器的答案抄回 `Body`、再全量重建该 zone 的网格。body id 是世界级自增，不是 zone 内编号。
- **运行时侧**：`with_world` / `world` / `world_mut`，`frame_owned(_dt)` 与 `advance_owned_dt`。拥有世界时循环每固定步 tick 一次，并自己生成实例列表；`RuntimeError::NoWorld` 是"要了拥有世界的帧但没有世界"的答案。
- **守门表**：`("trit-world", &["trit-sim", "trit-spatial"])`，禁止它提 `trit_runtime` / `trit_swrast` / `SceneFrame` / `InstanceSpec`；runtime 的允许依赖加 `trit-world`。

## 7.3 M1.64 实际动了什么：体检接上循环拥有的世界

- **`trit-check::owned`**：`bodies_of(&World) -> Vec<Body>` 与 `check_world(&World, Option<&Camera>, &CheckConfig) -> Report`。zone id 直接当 `space`，`prev_center_mm` 与 `center_mm` 不同才填 `moved_from`（静止体没有"上一帧位置"，不该被 tunnel/teleport 预筛看见）。
- **单向**：没有把检查结果写回世界的 API；检查器只观察。
- **不变的部分**：七项判定一行未改，`check(&[Body], …)` 原样保留（M1.50 以来的调用方不受影响）。
- **守门表**：`("trit-check", &["trit-spatial", "trit-world"])`；`Runtime` 的允许依赖不变，仍然不含 `trit-check`。
- **两处折衷**：M1.64 时世界体的三轴半长折成最小轴（立方体检查器的固有近似；M1.103 起已去掉这一条）；两个 zone 同坐标时不报互穿，记 `cross_space_pairs`。

## 7.4 M1.65 实际动了什么：体检的形状与门槛

- **`trit-check::Checker`**：`observe`（全量）、`observe_zone`（单区）、`observe_next`（游标轮转，一帧一区）。体表 `Vec` 归 checker 所有、稳态复用；`Health`、`zone_checks`、`cycles` 一起给出"查了多少"和"覆盖了几遍"。
- **没有新层、没有新依赖**：`Checker` 仍在 `trit-check`（L3）里，仍只认识 `spatial · world`；`Runtime` 仍不依赖它。
- **门槛校准**：`CheckConfig::grid_min_bodies` 24 → 768（实测交叉点 ~700，见 §5.43）。这是纯配置修正，不改变任何判定的语义；测试里比较两条宽相位的用例改成显式强制 `0` / `usize::MAX`，不再依赖默认值。
- **相机**：轮转时只在循环的第一区查（相机不属于任何 zone）。


## 7.5 M1.66 实际动了什么：求解器的账本进了体检

- **`trit_check::Gate`**（L3，`trit-check`）：`observe(&World, &WorldStats) -> GateVerdict`，四态 `clean` / `resolved` / `residual` / `unexplained`。它只读 `WorldStats`（`solver.pushed` / `solver.pushed_mm`），**不依赖 `trit-sim`**——层表没变，`check` 仍只认识 `spatial · world`；`Runtime` 仍不依赖它。
- **`trit-world` 的出口**：`World::last_stats() -> Option<WorldStats>`（只保留最后一 tick）与 `World::with_push_passes(u8)`（`0` 用来制造 `unexplained`）。世界是唯一知道"这一 tick 的求解器做了什么"的一层，所以账本从这里出，而不是让 Gate 去猜。
- **L2 内部算法变更，不改分层**：`trit-sim::resolve_pushes` 从逐对施力改为 Jacobi（整轮累积再一次施加），默认轮数 2 → 16。这是 `trit-sim` 自己的事，`trit-world` 只透传一个设置项。
- **计数字段语义**：`StepStats::pushed_mm` 从"墙夹持毫米"扩成"本步施加的总去穿透毫米"；`Mover::last().pushed_mm` 仍是墙夹持。两个字段不再同义，写进 §5.44.5。
- **为什么 Gate 不放进 `trit-world`**：它要跑完整七项体检（sunk/floating/tunneling…），那是 `trit-check` 的知识；世界只该提供账本，不该长出判定。

## 7.6 M1.67 实际动了什么：Gate 的入口与区归属

- **`Gate::observe(&World)`**（L3，`trit-check`）：统计量从 `World::last_stats()` 读、tick 号从 `World::ticks()` 读，调用方不再能递错账本。`Gate::judge(&World, &WorldStats)` 保留给刚 tick 完的循环，是不防呆的逃生口。
- **`skipped`**：两次观察之间漏掉的 tick 数量；`is_ok` 要求它为 0（没看全每一 tick 的闸门不能宣布通过）。
- **区归属**：`GateVerdict::Residual` / `Unexplained` 带 `zone: Option<u64>`，来自 finding 的 body id 在世界体表里反查。世界发的 id 全局唯一；手工体表若跨空间重复 id，只取第一个匹配。
- **没有新层、没有新依赖**：仍然只用 `trit_world` 的公开出口（`last_stats` / `ticks`），`trit-check` 的依赖仍是 `spatial · world`，`Runtime` 仍不依赖它。

## 7.7 M1.68 实际动了什么：账本按区分，Gate 逐区判

- **`trit-sim` 内部**：`SpaceSim` 记住最后一步的 `SpaceStats`，`last()` 暴露。`Sim::step` 的汇总 `StepStats` 不变；新增的只是"每区一份"的副本，不改变步进语义。
- **`trit-world` 出口**：`ZoneSolve { pushed, pushed_mm }` 与 `World::zone_solve(zone)`。`ZoneSolve` 定义在 world，`trit-check` 因此仍不必依赖 `trit-sim`；层表 `check → spatial · world` 不变。
- **`trit-check::Gate`**：`judge(&World)` 逐 zone check + 本区账本，产出 `ZoneGate { zone, verdict }`、`zones()`、`dirty_zones()`；整体 verdict 取最坏的区。`judge` 不再接收 `WorldStats`（对 §5.45 的签名更正）。
- **没有新层、没有新依赖**：`Runtime` 仍不依赖 `trit-check`，Gate 仍是 CI/调试工具。
## 7.8 M1.69 实际动了什么：体检的策略收进一个开关

- **`trit-check::Inspector`**（L3，`trit-check`）：持有 `Checker` 与 `Gate`，`InspectionMode { Audit, Rotate, Gate }` 决定每帧走哪条；`frame(&World, Option<&Camera>) -> FrameInspection` 是唯一入口。`FrameInspection.report` 借 checker 的那份报告，`gate` 只在 gate 模式出现。
- **模式切换的语义**：切进 `Gate` 时重建 `Gate`（此前那些帧不是 tick，带过来会伪造 `skipped`）；切出去保留上一份 gate 供读取。
- **没有新层、没有新依赖**：`Inspector` 仍在 `trit-check`（L3），仍只认识 `spatial · world`；`Runtime` 仍不依赖 `trit-check`。"谁来决定用哪种策略"依旧属于调用方，`Inspector` 只是把三个入口收成一个。
- **不合并语义**：`Gate` 模式不看相机，`Audit` / `Rotate` 不做求解器账本判定——门面只负责选择，不负责把三种证据混成一种。

## 7.9 M1.70 实际动了什么：触发器归世界，事件不归求解器

- **`trit-world`**（L2）：`Trigger { id, zone, aabb }`、`add_trigger` / `remove_trigger` / `triggers` / `trigger` / `trigger_bodies` / `trigger_events`，`TriggerPhase { Enter, Exit }`。触发器不进 `Sim`，不参与碰撞与分离，只做空间查询和集合差分。
- **每个 tick 的时序**：先跑求解器、把 body 位置抄回、重建 zone 的 body 网格，然后才 diff trigger。所以事件描述的是这一 tick 结束时的位置，宽相位也是这一 tick 的网格。
- **没有新层、没有新依赖**：仍在 `trit-world`（L2），依赖表 `world → sim · spatial` 不变；`Runtime` 不知道 trigger 存在，游戏从 `rt.world()` 读事件。
- **事件是“最近一次 tick 的”，不是队列**：读不清空、不累积；暂停的世界保留上一 tick 的事件。这样调用方不需要决定“谁来消费”，也不会因为漏读一帧而把队列撑大。

## 7.10 M1.71 实际动了什么：接触是求解器的观察出口

- **`trit-sim`**（L2）：`Contact { space, body, other, depth_mm, axis }`、`ContactOther::{Body, Static}`；`Sim::with_contacts` / `contacts()`，`SpaceSim::contacts()`。步末在 `resolve_pushes` 之后重建一次放大的 mover 网格、查静态网格，再用 `Aabb::contact` 做窄相位。
- **`trit-world`**（L2）：`with_contacts` 转发给 `Sim`；`tick` 把各 space 的结果抄进 `World::contacts()`，`Contact::space` 即 zone id；重导出 `Contact` / `ContactOther`。`StepStats` / `SpaceStats` 各多一个 `contacts` 计数。
- **没有新层、没有新依赖**：依赖表 `sim → spatial`、`world → sim · spatial` 不变；`Runtime` 仍不知道接触存在。
- **观察不是求解**：contacts 开关只决定步末是否记录，不能改变 body 落点；测试用开/关两个世界逐 body 比对位置与速度。

## 7.11 M1.72 实际动了什么：接触的边沿留在 world

- **`trit-world`**（L2）：`ContactPhase::{Begin, Stay, End}`、`ContactEvent { contact, phase }`；`World` 多一份 `prev_contacts`，`tick` 把当前 pair 按 `(space, body, other)` 排序后与上一份归并；`contact_events()` 只保留最近一 tick。
- **`trit-sim`**（L2）：只给 `Contact` / `ContactOther` 加了 `Ord`（排序键），求解路径一行没改。
- **没有新层、没有新依赖**：`Runtime` 仍不知道接触；触发器与接触边沿都归 world，游戏逻辑在 runtime 之上读。
- **关闭即清历史**：`with_contacts(false)` 清 `prev_contacts` 与事件，再打开从 `Begin` 重新开始；不会出现凭空 `End`。

## 7.12 M1.73 实际动了什么：查询是 world 的读出口

- **`trit-world`**（L2）：`overlaps` 查 body 网格 + zone 自己的 static 网格；`raycast` 让两张网格各走一次 DDA 再取近者；`HitTarget` / `ZoneOverlap` / `RayHit` 都在 world 定义。
- **`trit-spatial`**（L2）：`Grid::raycast` 现在会把起点在包围盒外的射线裁进来；这是修 bug，不是新层。
- **`despawn` 立即重建 body 网格**：查询不能读到已经删掉的 body；tick 仍然是全量重建。
- **没有新依赖**：`Runtime` 不知道查询存在；游戏逻辑在 runtime 之上读 world，渲染器仍然只拿 `Body`。

## 7.13 M1.74 实际动了什么：静态体从下标变成 id

- **`trit-sim`**（L2）：`StaticBox { id, aabb }`；`add_static` 自动编号、`add_static_id` 接调用方 id、`remove_static`、`set_statics` 重编号；`ContactOther::Static` 从 `u32` 下标改成 `u64` 稳定 id，`observe_contacts` 负责翻译。
- **`trit-world`**（L2）：`add_static -> u64`（世界级、从 1 开始、不复用）、`remove_static`；`Zone::statics()` 返回 `&[StaticBox]`；`ZoneOverlap.statics` / `HitTarget::Static` 改成 id。
- **查询网格当场重建**：删静态体后 `raycast` / `overlaps` 立刻看不到它；求解器下一步才丢。
- **没有新层、没有新依赖**：`Runtime` 仍不知道静态体；渲染器仍只拿 `Body`。

## 7.14 M1.75 实际动了什么：移动静态体是编辑，不是删加

- **`trit-sim`**（L2）：`set_static_aabb(id, aabb)` 改盒子并标脏；下一步重建静态网格。
- **`trit-world`**（L2）：`move_static(zone, id, aabb)` 替换 zone 里的 `StaticBox`、当场重建查询网格，再更新求解器；id 不变。
- **接触仍是 M1.72 的边沿**：门滑走时同一个 `Static(id)` 下一 tick 报 `End`，不产生新 id。
- **没有新层、没有新依赖**：这是 teleport，不是 kinematic；平台速度和 swept 门不在这一层。

## 7.15 M1.76 实际动了什么：关卡几何进了体检，层没动

**这一轮没有新增 crate，也没有改依赖图**，改的是“体检看得见什么”：

- `trit-check` 新增 `StaticBody { id, space, aabb }`：几何不属于 `Body`（没有质量/速度/tick），也不走 `Body` 的“三轴折最小轴”规则——门是 100 mm 薄的，折成立方体就查不出站在门里的箱子。（M1.103 起 `Body` 也不再折，见 §7.39。）
- 两个新判定 `static-overlap` / `static-pass-through`，不并进 `interpenetration`：窄相位不同、修法不同（墙不会让开）、读旧判定的人不该误以为墙也查过了。
- 入口分成 `check_with(bodies, statics, …)` 与 `check(bodies, …)`（后者委托、语义不变）；世界侧 `statics_of(&World)`、`check_world`、`Checker`、`Gate` 都逐 zone 带几何；`Gate` 把几何重叠与 body 重叠一起算，所以“在墙里且一次没推”是 `unexplained`。
- 多场景：`Scene::statics` + `with_statics` / `set_statics`（后者 `mark_dirty`），几何随场景加载/卸载，缓存不会在卸载后继续说“有 body 在墙里”。

**分层上谁没动，比谁动了更重要**：

- 渲染仍然只读 `Body`（`trit-swrast` 不认识 `StaticBox`、更不认识 `StaticBody`）：几何是碰撞/体检的世界，不是绘制列表。要画墙，走 `SceneFrame` 的实例，不从这里读。
- `trit-world` 一行没改：几何早就在 zone 里（M1.74/75 的 `StaticBox`），M1.76 只是把已有的东西**读出去**，没有为了体检在 world 里加接口。
- `Runtime` 仍然不认识 `trit-check`：帧后那次调用属于调用方，`Gate` 也还是调用方手里的工具。

## 7.16 M1.77 实际动了什么：历史归世界，判定归体检

滑门穿过玩家，是 M1.75 亲手留下的缺口：`move_static` 是 teleport，没人扫。这一轮把它变成一条检测，分层上的意思是“**只有编辑知道旧盒子，所以历史只能留在世界；单帧检查器的职责只是把事件变成 finding**”。

- `trit-world` 新增 `StaticSweep { zone, geometry, body, travelled_mm }`，在 `move_static` 里用 `sweep_toi(old, delta, body_box)` 记录；`static_sweeps()` 与 `contact_events` 同一节拍（tick 顶部取走，只活一 tick）。
- `trit-check` 新增第 10 项 `Kind::StaticSweep`，**只能由世界桥接产生**：`check_with` 拿不到旧盒子，所以永远不会报这一类；`check_world` / `Checker` 用 `Report::record` 折进同一份报告。
- `Gate` 仍然只判重叠与推力：扫过可以以零重叠收尾，硬塞进四态会让 `clean` 变含糊。这是有意的“不覆盖”，不是遗漏——§5.55.4 写明。
- 几何与 body 的边界没变：body 之间、body 与几何、几何扫 body，三种关系三种来源（求解器接触 / 位置检查 / 编辑历史），没有一类被塞进别人的出口。

## 7.17 M1.78 实际动了什么：一条规则，两个执行者

碰撞层看起来是“碰撞代码里加个 if”，真正的工作是让**求解器和体检用同一条规则**，否则报告会说谎：求解器放行的子弹，体检照样报“在墙里”。

- 规则写在 `trit-sim::interacts(a_layer, a_mask, b_layer, b_mask)`，双向都要过。单向的版本会让一对物体的结果取决于求解器先访问谁。
- 过滤发生在三个层次，各有各的入口：`Slider::slide_filtered`（滑动，含 `park_flush`/`depenetrate` 的候选）、`swept_pass`/`resolve_pushes`/`observe_contacts` 的 pair 循环（扫掠、推挤、接触）、`check_with` 的三个窄相位循环（体检）。**只改滑动不改推挤，等于子弹还是会被墙“推”出去**。
- `trit-world` 是唯一知道“层和盒子怎么对齐”的地方：网格只存盒子，层存在 `StaticBox`/`Body` 上，`LayerFilter` 拿同一个列表按索引查。世界重建盒子（`move_static`、平台）时必须**复制原层**，否则一次移动就把门变成全碰撞。
- 渲染仍然一无所知：`trit-swrast` 不认识 layer/mask，也不需要认识——它画的是 `Body` 的位置，不是碰撞关系。这一轮没有给渲染加任何字段。
- 默认值 `layer = 1`、`mask = u16::MAX` 让“没有层”的世界逐位保持旧行为；所有旧测试一行未改仍然过。

## 7.18 M1.79 实际动了什么：边界不是几何

越界检查放在 `trit-check`，存储放在 `trit-world`，两者都不是碰撞：

- `World` 只记 `zone -> Aabb`，`tick` 完全不读它：边界不阻挡、不推挤、不产生接触。把它塞进 `statics` 会让求解器对一面看不见的墙施力，那才是真正的分层错误。
- `check_bounded` 是新的体检入口，`check_with` 委托并传空 bounds；`Kind::OutOfBounds` 与 `Kind::StaticOverlap` 的区别是“没有东西可重叠，只是位置不合法”。
- `Gate` 单独给一态 `OutOfBounds`：门面原来只有重叠四态，硬塞进 `Unexplained` 会让“重叠但没推”这条最有用的信号变含混。层级上这仍是“调用方手里的工具”，`Runtime` 不知道。

## 7.19 M1.80 实际动了什么：kinematic 平台横跨两层，但没打穿它们

平台是静态盒 + 速度：几何归 `trit-world` 的静态列表（可查询、有 id、有层），运动归 `World::tick` 的 `advance_platforms`，位置写入归求解器（`SpaceSim::place_body`）。

- **没有新 crate，没有新依赖**，也没有把平台做成“会动的 body”：那会让它进入质量/冲量/接触那套规则，而电梯不需要被子弹推动。
- 载人只改位置、不改速度，`prev_center_mm` 仍是搬运前的位置：体检于是能看见“这一 tick 被搬了多远”，而不是被伪装成没动。
- `collect_sweeps` 接 `except`：乘客不算穿过，非乘客照常记。**“被载”和“被碾过”必须是两条记录**，否则电梯一上升就报一堆穿透。
- 渲染照旧只读 `Body`：平台是静态盒，本来就不在实例列表里，画它是场景/实例的事，不是碰撞层的事。


## 7.20 M1.81 实际动了什么：相机是点，不是 body

- `camera-inside` 完全在体检层：`Camera` 有 `space` 与 `eye_mm`，几何有 `space` 与 `aabb`，同 space 才比。没有新 crate、没有新字段进世界。
- 没有把相机折成一个 1 mm 的 `Body`：那会复用 body 的“三轴折最小轴”规则，还会让近裁面附近的贴面变成假阳性。点是点，盒子是盒子。
- 渲染层仍然不知道体检存在：这条检查读的是几何列表，不是帧缓冲，也不是 `SceneFrame`。

## 7.21 M1.82 实际动了什么：历史归求解器，判定归体检

“卡住”是第一条**必须有历史**的判定，分层上它把同一件事拆成两半：

- **意图在求解器**：`asked` 是 step 自己算的（速度 × dt），只有它知道“这一 tick 到底想不想动”。`blocked_ticks` 因此放在 `Mover` 上，而不是世界或体检里。
- **账本在世界**：`Body::stuck_ticks` 只是每 tick 的复制品，`stuck_bodies` 按阈值查询；世界不解释“卡住”，只负责把计数带到帧边界。
- **判定在体检**：`Kind::Stuck` 只能由 `check_world` / `Checker` 折进报告，`check_with` 拿一帧永远看不见它——和 `static-sweep` 同一个形状：**单帧没有历史，就不要在单帧入口假装有**。
- **顺手修的是求解器自己的锅**：贴面起始的 `t = 0` 曾被当成“无碰撞”，body 可以直接穿过墙。修在 `slide_with` 里，按运动方向判断是“顶进去”还是“走开”；这条修复没有改任何 API，但改变了一个真实结果，回归测试在滑动层。
- 渲染、世界、体检的依赖方向一条没动：`trit-check` 仍然只向下看 `trit-world`，`Runtime` 仍然不知道体检存在。



## 7.22 M1.86 实际动了什么：身份归循环，容器只借槽位

场景一能删，“索引就是场景”这条隐含约定就破了。这一轮把身份和位置拆开：

- **句柄归循环**：`SceneId` 由 `Runtime` 发、永不复用；`WorldSet` 只会把元素前移，它不知道谁曾经坐在哪个槽位。过期句柄查不到，是正确结果，不是错误。
- **相机一半是场景状态、一半是输入状态**：位置随场景保存（每个关卡有自己的原点），朝向不随场景保存（同一双手、同一个视线）。`SceneView` 因此只存 `camera` / `prev_camera`，不存 yaw。
- **删除不是销毁**：`remove_scene` 把世界还给调用方，世界自己的 tick 历史原样保留；循环的时钟不回退。容器没有 `Drop` 语义，也没有隐式清理。
- **渲染仍然只画 active**：装卸没有把多场景合成偷带进来；`active_scene()` 换成句柄只改了“指谁”，没改“画几个”。



## 7.23 M1.87 实际动了什么：轮转是调度，不是判定

多场景看门狗只加了一个游标，没有加一条判定：

- **游标归体检**：`(scene, zone)` 是 `Checker` 的调度状态，世界与场景集都不知道“下一帧该审谁”。`last_audit` 是审计回执，不是检测结果。
- **一回合只有一区**：`report()` 仍是那一区的报告，不是整个 set 的合并报告；要全量结论走 `observe_set`，要便宜走轮转，两条路不混证据。
- **相机留在场景侧**：set 没有“当前眼”，所以轮转不跑 `camera-inside`；这是分层，不是遗漏。
- **空场景不是错误**：没有 zone 的场景被跳过，不产生空报告，也不推进 zone 游标。



## 7.24 M1.88 实际动了什么：存档是世界的出口，不是循环的

场景文件只写 `trit-world` 这一层，这条边界比格式本身重要：

- **世界存世界**：body、静态体、平台、触发器、边界、tick 和 id 计数器都属于世界；相机属于视图，输入属于设备，帧历史属于循环，都不进文件。
- **id 是身份，不是排序结果**：加载写回原 id，触发器 / 平台 / 调用方引用才不会错位；`next_*` 也写下来，避免读档后第一次 `spawn` 复用活 id。
- **inside 是状态，事件是输出**：触发器当前包含哪些 body 属于世界状态，随档保存（加载时按几何重算）；`Enter` / `Exit` 是某一 tick 的输出，不存、不重放。
- **`Runtime` 只做适配**：`attach_scene_file` 读一个世界再走 `attach_scene`，`save_scenes_file` 把当前场景集交给世界层；运行时不认识文本格式，也没有新增依赖方向。
- **确定性优先**：全量、排序、纯文本，先让“同一世界同一串字节”成立；压缩、增量和版本迁移都是以后在这层之上加的事。


## 7.25 M1.89 实际动了什么：包在世界之上，升级在解析器里

关卡包不是一个更大的世界，而是世界的目录约定：

- **manifest 归包层**：场景顺序、包级 tick、外部资源引用写在 `trit-pack 1`；每个场景仍是独立的世界文件，`World::load_scene` 不需要知道包存在。
- **升级在解析器**：`trit-world 1` 与 `2` 都由 `World::from_scene_text` 读入，v1 在内存里补成当前形状，下一次保存写 v2。调用方、Runtime、体检都不需要版本分支。
- **v2 多出来的是空 zone**：`zone` 记录让没有实体的场景也能存；这是格式升级的真实理由，不是为了改版本号而改。
- **资源只到引用**：包记录 `name -> relative path`，检查存在性由 `missing_assets` 回答；字节的复制、导入和流式加载属于资源层，包层不碰。
- **不覆盖非空目录**：保存拒绝混合旧包，避免 manifest 与残留场景文件不一致；这是包层的保守规则，不是世界层的。
- **Runtime 仍是适配器**：`with_level_pack` 只把包里的 `WorldSet` 交出去，帧循环不认识 manifest，也不认识资源。



## 7.26 M1.90 实际动了什么：玩家规则是一层，不是循环里的 if

玩家控制器没有进 `Runtime`，也没有进 `trit-world`：它是一条独立的 L3 规则，只认识世界和几何。

- **写速度的时机是契约**：`PlayerController::step` 必须在 `World::tick` 之前调用；`Runtime::frame_owned_dt_with(before_tick, after_tick)` 就是这个位置。`before_tick` 拿到的场景集仍在上一个 tick 的位置，写入的 velocity 由本 tick 的求解器消费；`after_tick` 读到的是本 tick 的结果，相机跟随放这里。
- **落地是查询，不是求解器写的标志**：脚下 2 mm 的探针用 `overlaps_filtered(PLAYER_LAYER, WORLD_LAYER)`，玩家自己的 body 因 mask 不匹配被排除。站上箱子、站上墙顶、走下楼沿都走同一条查询，不需要世界长一个 `grounded` 字段。
- **跳跃是边沿**：控制器记住上一帧的 `jump`，只消费上升沿；按住不会在落地帧自动再跳。重力是每步 `v -= g·dt`，没有浮点，也没有把 `World` 的 tick 拆开。
- **分层没破**：`trit-game` 只依赖 `spatial · world`；`Runtime` 不认识玩家，`World` 不认识输入，渲染器更不知道有玩家这回事。demo 里渲染关掉后玩家照走、相机照跟，submits 不变。
- **代价**：玩家是普通 AABB，没有胶囊/台阶自动上台/斜坡；输入映射（按键→`PlayerInput`）仍在调用方，`InputFrame` 没有“按住”语义。

## 7.27 M1.91 实际动了什么：状态在玩法层，几何在世界层

- **`PlayerMotion` 属于 L3 玩法**：它由输入与落地查询推导，`Runtime` 不认识它，`trit-world` 也不存它。渲染若要用，只读这个值；状态机不反向依赖渲染。
- **蹲伏是世界的矩形，不是玩法的标志**：`PlayerController` 通过 `World::set_body_half_keep_feet` 改的是 body 的半长与中心，脚底不动；能否站起由 `overlaps_filtered` 回答。玩法不复制一份碰撞盒，世界也不会替玩法决定"该不该蹲"。
- **step-up 是玩法写位置，但写在世界 API 上**：`try_step_up` 先用 `overlaps_filtered` 找唇口，再 `teleport_body` 同时改 body 与 `prev`。这是玩法唯一直接改位置的地方，时机仍在 `World::tick` 之前；不能让求解器事后把玩家推上去，那会变成一帧迟的修正。
- **斜坡是关卡几何**：`add_stair_ramp` 只加静态盒，不新增求解器形状。平台/Slope 的"斜"由关卡作者表达成台阶，碰撞层仍是纯 AABB；这条边让 `trit-sim` 不必为玩法长一个斜面。
- **没动的层**：`trit-sim` 的扫掠、穿透、接触一行未改；`trit-check` 仍只认 AABB；`Runtime` 仍不依赖 `trit-game`。

## 7.28 M1.92 实际动了什么：held 在 L1，跟随在 L3

- **held 是输入层的值**：`InputFrame.held` 与 `events` 并列，`QueueInput` 只维护"当前按下的键集合"，不知道 W 是前进还是开火。键位映射在 `PlayerKeyMap`，再往上是玩法。
- **`Step` 是边界，不是全局**：`Step::held` 每个固定步都给，`Step::events` 只给第一步。循环不需要知道按键语义，只需要把同一份状态交给每个 step。
- **`CameraFollow` 是运行时的策略，不是渲染的**：它读 `trit-world::Body` 的 `center/half`，写 `WorldPos`，不碰 `SceneFrame`，也不依赖 `trit-view-adapter` 的具体后端。渲染只收到已经跟随好的相机。
- **两条帧路共用一次跟随**：`frame_owned_dt_with` 与 `advance_owned_dt` 都调用 `apply_camera_follow`，所以"关渲染"不是另一套相机逻辑。跟随目标消失时保持原位，避免跨场景瞬移。
- **没破的边**：`trit-input` 仍不依赖 `trit-world`；`trit-runtime` 仍不依赖 `trit-check`/`trit-game`；`trit-game` 仍只依赖 `spatial · world`。

## 7.29 M1.93 实际动了什么：asset 是数据，包是目录，事务在包层

- **世界存 id，不存路径**：`Body.asset: u64` 只是渲染身份；`LevelPack` 拥有 `id -> name/path` 表。这样世界文件可以独立加载，不需要知道包目录在哪。
- **版本在解析器里**：`trit-world 1/2/3` 都由 `World::from_scene_text` 读，v1/v2 补 asset=0，保存统一写 v3；`trit-pack 1/2` 都由 `parse_manifest` 读，v1 按顺序补 id。上层 API 不需要版本分支。
- **Runtime 只做一次替换**：`owned_instances` 在组 `InstanceSpec` 时把 `body.asset == 0` 换成帧默认，别处不知道 asset 表存在。渲染器拿到的仍是 `InstanceSpec`，不是 manifest。
- **事务属于包层**：临时目录、`rename`、失败清理都在 `LevelPack::save`，`World` 不知道"包"这回事。非空目录拒绝是包的产品规则，不是文件系统事务的替代。
- **没破的边**：`trit-world` 仍不依赖 `trit-runtime`；`LevelPack` 不解析场景内容之外的资源字节；`trit-check` 完全不知道 asset。

## 7.30 M1.94 实际动了什么：形状属于几何，选择属于玩法

- **`Shape` 在 L1，不在玩法层**：`trit-spatial` 定义 `Capsule` 与 `Shape`，`trit-sim` 是唯一实现圆角窄相位的层；`trit-game` 只挑"玩家用胶囊"，不实现距离场。求解器不知道“玩家”，几何不知道“角色”。
- **世界存形状，不存规则**：`trit-world::Body.shape` 与 `half_mm` 一起走场景 v4；世界不做胶囊 vs body 的窄相位，也不决定胶囊该不该有摩擦。它只把形状交给求解器、把包络交给查询和绘制。
- **胶囊的 body 通道是关闭的，不是近似的**：`swept_pass` / `resolve_pushes` / `observe_contacts` 见到胶囊就跳过。`trit-sim` 内部有一条明确边界：静态几何用真形状，body 对 body 仍只认盒子；不把圆角偷偷退回 AABB。
- **存档版本在解析器里**：`trit-world 4` 的 shape token 只在 `scene_file` 解析；`WorldSet`、`LevelPack`、`Runtime` 都不知道 token 长什么样，v1–v3 的升级仍是一处。
- **玩家状态仍不进世界**：`PlayerMotion`、蹲/站意图、台阶搜索都在 `trit-game`；世界只收到“换成这个胶囊/这个半长”，`Runtime` 仍不认识玩家。
- **没破的边**：`trit-check` 仍只认 AABB（胶囊按包络保守判）；`trit-view-adapter` 的 `SceneFrame` 契约未改，渲染仍画包络盒；`trit-runtime` 不依赖 `trit-sim` 的形状。

## 8. 新增一个 crate 的清单

1. 在 `crates/trit-runtime/tests/layers.rs` 的 `ALLOWED` 里加一行（写清它允许依赖谁）。
2. 在 `src/lib.rs` 第一行写 `//! **L<层> · <职责>** — ...`。
3. 在这份文档第 2 节的表里加一行。
4. `cargo test -p trit-runtime --test layers`；不顺就说明它依赖了不该依赖的东西，先改代码，别改表。

## 7.31 M1.95 实际动了什么：法线是求解器契约，不是渲染提示

- **形状选择仍在玩法，形状碰撞仍在 L2**：`trit-game` 只决定玩家用 `Capsule(150,300)`；`trit-sim` 才拥有 `capsule_box` / `capsule_capsule_distance` / `capsule_toi`。世界不实现窄相位，也不认识“胶囊应该推箱子”这条规则。
- **`Contact.normal` 属于 L2 的公共契约**：它和 `depth_mm` / `axis` 一起由 `trit-sim` 产出，`trit-world` 的 `ContactEvent` 只是把 `Contact` 包上 `Begin/Stay/End`，不重新解释法线。上层要画接触点、要做受力反馈，读同一个值；渲染器仍不需要知道求解器内部。
- **扫掠和去穿透共享一个法线**：`swept_pass` 用它裁剪计划，`resolve_pushes` 用它分开重叠，`observe_contacts` 用它报接触。三处各算一套会把“停住的位置”和“报出的方向”分开；这里只有 `capsule_pair_distance` / `capsule_pair_toi` 两个入口。
- **回夹静态几何按形状分派**：推挤之后 `Box` 回 `slide_filtered`、`Capsule` 回 `capsule_filtered`。如果为了省事统一按盒子回夹，胶囊会被塞进圆角本来能过的角落——那是把 L1 的形状在 L2 里丢掉。
- **没破的边**：`trit-world` 仍不依赖 `trit-sim` 的私有 helper；`trit-game` 仍只依赖 `spatial · world`；`trit-check` 仍只认 AABB；`SceneFrame` 契约未改，渲染仍画包络盒。

## 7.32 M1.96 实际动了什么：形状提示在 L1 契约，网格在 L4

- **hint 属于 L1 的适配层**：`shape_hint` 只定义“怎样把形状塞进已有的 `flags`”，不定义 body、不做碰撞、不认识玩家。`trit-runtime` 是唯一把 `Body.shape` 翻成 hint 的地方；`trit-swrast` 是唯一解释 hint 的地方。
- **渲染器仍不知道 `Body`**：`trit-swrast` 只看到 `SceneFrame` 和 flags；它没有 `World`、没有 tick、没有 `Shape` 类型。它把 hint 解码成自己的三角形网格，和盒子路径一样只写像素。
- **不支持的后端可以忽略**：hint 是可选提示，不是新的权威数据。LSSMJ v0.2 的契约当时没有变（M1.111 已加正式形状槽，见 §7.47），其他 backend 继续画包络；这比在 `SceneFrame` 里塞一个 engine 私有类型更守边界。
- **低 8 位没有被动过**：`with_capsule` 清掉高 24 位后把低 8 位原样带回，`trit-swrast` 的 hot tint（bit 0）继续有效。位布局写死在适配层，渲染器只读不猜。
- **没破的边**：`trit-world` 不依赖 `trit-view-adapter`；`trit-swrast` 不依赖 `trit-world`；`trit-game` 仍只依赖 `spatial · world`；LSSMJ 的 `SceneFrame` 契约未改。

## 7.33 M1.97 实际动了什么：形状检查在 L3，窄相位不借求解器

- **`Shape` 来自 L1 几何，不来自 L2**：`trit-check` 只依赖 `trit-spatial` 的 `Capsule` / `Shape`，不依赖 `trit-sim`。检查器的 `capsule_box_depth` / `capsule_capsule_depth` 是自己的实现；如果直接调求解器的私有 helper，求解器算错时体检会跟着一起错，第二双眼睛就没了。
- **世界桥接只搬数据**：`bodies_of` / `Checker` 从 `trit_world::Body.shape` 复制形状；盒子在 M1.97 时仍按 `smallest_half` 折成内切立方体（M1.103 起保留三轴半长），胶囊保留真半径/半高。世界不知道检查器存在，检查器不回写世界。
- **包络用于粗筛和地面，形状用于窄相位**：`aabb()` 是胶囊的真包围盒，粗相位、越界、sunk/floating、扫掠粗筛都读它；只有“这两个东西到底叠没叠”才走线段距离。这样不会为了圆角正确而让粗相位漏 pair。
- **`pass-through` 仍保守**：它问的是“这一 tick 有没有从另一侧穿过去”，扫掠仍按包络；圆角切过薄墙角可能多报一条。重叠判定已经精确，穿模判定仍是保守近似，这个差异写在 §5.75 的缺口里。
- **没破的边**：`trit-check` 仍不依赖 `trit-sim` / `trit-game`；`trit-world` 仍不依赖 `trit-check`；`trit-runtime` 的帧循环仍不调用体检；`SceneFrame` 契约未改。

## 7.34 M1.98 实际动了什么：扫掠是 L3 的距离，不是 L2 的推进器

- **`trit-check` 仍不借 `trit-sim`**：胶囊扫掠用的是检查器自己的 `capsule_box_axis_distance` / `capsule_capsule_axis_distance`，不是求解器的 `capsule_toi`。两条实现会各自漂移，这是有意的：求解器算错时，体检必须还能独立说“不对”。共享的只有 L1 的 `Capsule` / `Aabb` / `sweep_toi`。
- **盒-盒走 L1 的精确扫掠**：`sweep_toi` 仍在 `trit-spatial`，检查器只在两种形状都还是盒子时调用它。胶囊的圆角让 slab 法不再精确，才换成凸距离求根；这不是把 L1 的扫掠整体替换。
- **起点/终点是形状语义，不是包络语义**：`pair_depth_at` 与 `body_aabb_depth_at` 回答“这一对在起点到底叠没叠”，扫掠只在两端都不叠时才有意义。包络仍用于宽相位格；`tunneling` 门槛自 M1.100 起改用窄宽度（胶囊取半径，盒子取半长），不能再拿包络半高当身宽。
- **静态几何同层同规则**：`static-pass-through` 与 `pass-through` 共用 `swept_distance_toi` 的判定方式，区别只在静态入口没有 body 的宽相位、几何来自 `StaticBody`。几何仍不会让开，报告仍只是诊断。
- **没破的边**：`trit-check` 不依赖 `trit-sim` / `trit-game`；`trit-world` 不依赖 `trit-check`；`trit-runtime` 的帧循环仍不调用体检；`SceneFrame` 契约未改，渲染仍只认 flags 里的可选 hint。

## 7.35 M1.99 实际动了什么：相对帧属于 L3 的体检，不属于 L2 的求解器

- **相对位移是检查器的语义**：`trit-check` 自己算 `a_delta - b_delta`、自己挑报告主体；`trit-sim` 仍按每个 mover 的绝对路径推进，不知道体检把两边放进同一个相对帧。求解器的 TOI 和体检的 TOI 继续是两套实现。
- **形状判仍只有一套入口**：`pair_depth_at` 同时接受两个中心，起点和终点都用它；`pair_sweep_toi` 只接受一个相对位移和另一个体的起始中心，盒-盒/胶囊-盒/盒-胶囊/胶囊-胶囊四种组合共用同一条分派。没有为“双动”新增第二套窄相位。
- **`amount_mm` 的口径写进 L3**：单动是原位移，双动是相对接近距离。`Finding` 的读法不变，但数字的含义随运动状态变；这条写进 §5.77，避免把双动的 180 mm 误读成某一个体走了 180 mm。
- **没破的边**：`trit-check` 不依赖 `trit-sim` / `trit-game`；`trit-world` 不依赖 `trit-check`；`trit-runtime` 的帧循环仍不调用体检；静态几何路径与 `SceneFrame` 契约未改。


## 7.36 M1.100 实际动了什么：诊断门槛不是形状契约

- **两把半长各管一件事**：`widest_half_mm` 是宽相位格的覆盖半径，必须取包络最大半长；`tunneling_half_mm` 是“一 tick 走了几个身位”的诊断尺度，胶囊取半径、盒子取半长。把两者合成一个数，会让高胶囊的预筛门槛被身高放大。
- **只动 L3 的预筛**：`tunneling` 仍是 warning，不参与 Gate 的 `clean/resolved/residual/unexplained` 四态，也不改 `pass-through` 的形状判。窄相位、扫掠、越界、地面判定都没有改。
- **没破的边**：`trit-check` 仍不依赖 `trit-sim` / `trit-game`；`trit-world` 不依赖 `trit-check`；`trit-runtime` 的帧循环不调用体检；`SceneFrame` 契约未改。

## 7.37 M1.101 实际动了什么：Gate 的账本要覆盖“终点干净”的缺陷

- **Gate 是 L3 的验收器，不是检测器**：`Crossed` 不新增任何几何算法，只把 `check_bounded` 已经产出的 `PassThrough` / `StaticPassThrough` 折进 tick 账本。检测仍由 `pass-through` 的扫掠负责，Gate 只回答“这一 tick 能不能放行”。
- **优先级是语义，不是数值**：越界高于穿越，穿越高于重叠四态。终点干净是穿越最容易骗过 Gate 的形态；把它排在 residual / unexplained 之前，避免一个同时存在的 30 mm 重叠把“穿墙”说成普通残留。
- **计数器与 verdict 同源**：`crossed` 只在整体 verdict 为 `Crossed` 时加一；`worst_crossed_mm` / `worst_crossed_zone` 也只由该 verdict 更新。一个区穿墙、另一个区残留时，整体仍是穿越，逐区行仍各自保留。
- **没破的边**：`trit-check` 不依赖 `trit-sim` / `trit-game`；`trit-world` 不依赖 `trit-check`；`Gate` 仍不读 `StaticSweep`；`SceneFrame` 契约未改。

## 7.38 M1.102 实际动了什么：`StaticSweep` 属于 Gate 的穿越账

- **同一份报告，不同的历史来源**：`check_bounded` 只看一帧，看不到移动的墙；`world.static_sweeps()` 是编辑留下的旧盒子。`record_sweeps` 把后者折进前者的 `Report`，Gate 再按区裁决。没有新增第二套 sweep 检测。
- **`Crossed` 是事件类，不是重叠类**：`StaticSweep` 与 `PassThrough` / `StaticPassThrough` 都表示“这一 tick 穿过去了”，终点是否重叠不影响它。`travel_mm` 对 sweep 是几何走的距离，对 body sweep 是首次接触前的位移；读法写在 §5.80。
- **逐区过滤**：`record_sweeps` 接受 `only_zone`，所以 zone 1 的 sweep 不会把 zone 2 判脏；`Gate` 的逐区 `ZoneGate` 仍各自保留。
- **构建配置不是引擎层**：`.cargo/config.toml` 的 E: 只影响 Windows 本地编译输出；CI 用环境变量覆盖，Linux 不受影响。`trit-check` 仍不依赖 `trit-sim` / `trit-game`，`trit-world` 不依赖 `trit-check`。


## 7.39 M1.103 实际动了什么：L3 的 Body 与 L2 的三轴半长对齐

- **同名同形，不是新契约**：`trit-check::Body.half_mm` 从 `i64` 改成 `[i64; 3]`，与 `trit-world::Body.half_mm` 同名同形。桥接只做复制，不再做 `smallest_half` 的语义变换；检查器仍不回写世界。
- **`new` 保留旧形状**：`Body::new` 收一个值并展开成三个相等半长，旧的立方体调用逐位不变；需要三轴时用 `Body::new_box` 或 `with_half_extents`。这样 cube 是显式的方便构造，不是默认折叠。
- **几何集中在 L1**：三轴包络仍由 `trit-spatial::Aabb` 表达，box-box 重叠仍用 `Aabb::penetration`，盒-胶囊扫掠仍用 L3 自己的距离函数；没有把 `trit-sim` 的窄相位搬进检查器。`trit-check` 仍只依赖 `trit-spatial` 和 `trit-world` 的只读数据。
- **诊断尺度随形状走**：`tunneling_half_mm` 对盒子取三轴最小值，对胶囊取半径；`widest_half_mm` 仍取包络最大半长服务宽相位。两个数继续各管一件事，没有合成一个“平均半长”。
- **没破的边**：`trit-world` 不依赖 `trit-check`；`trit-runtime` 的帧循环不调用体检；`trit-check` 不依赖 `trit-sim` / `trit-game`；场景格式、`SceneFrame` 契约、LSSMJ 的 flags hint 都未改。


## 7.40 M1.104 实际动了什么：历史记录属于 L2，形状判也留在 L2

- **不是把 L3 的扫掠搬下来**：`collect_sweeps` 新增的 `capsule_box_gap` / `swept_capsule_box_toi` 是 `trit-world` 自己的实现，不依赖 `trit-check`，也不调用 `trit-sim` 的私有推进器。检查器仍保留自己那份独立距离函数，求解器仍是第三份；三份实现继续互为对照。
- **盒-盒路径不变**：`Shape::Box` 仍直接调 L1 的 `sweep_toi`，端点仍用 `Aabb::overlaps`，所以旧盒子场景的 `travelled_mm` 逐位不变。只有胶囊分支换了算法。
- **“重叠不是穿越”改成形状语义**：起点/终点是否已经重叠，原来问包络，现在问真实形状。这是 M1.77 就写下的规则（停在身体里是 overlap，不是 sweep），只是当时胶囊还没有形状，规则只能落在包络上。
- **两条编辑路径共用一次修正**：`move_static` 和 `advance_platforms` 都走 `collect_sweeps`，所以滑门与平台不会各自维护一套扫掠口径；Gate 在 M1.102 起读的就是这条记录，因此它看到的 `Crossed` 也跟着从包络语义变成形状语义。
- **没破的边**：`trit-world` 仍不依赖 `trit-check`；`trit-runtime` 的帧循环不调用体检；`trit-check` 不依赖 `trit-sim` / `trit-game`；场景格式、`SceneFrame` 契约、平台乘客规则都未改。


## 7.41 M1.105 实际动了什么：乘客判定留在 L2，按形状而不是包络

- **一个谓词，两个形状**：`World::rides_platform` 把“站着”拆成垂直和水平两半。垂直仍是包络底边贴顶 2 mm；水平对盒子用 footprint 重叠，对胶囊用底部点是否落在顶面内。没有新增求解器通道，也没有把 `trit-check` 的胶囊距离搬进 L2。
- **包络仍负责搬运，不再负责投票**：胶囊的 AABB 仍是 `place_body` 的入参和垂直底边的来源；它不再决定水平接触。这样 300 mm 宽的包络不会把一个中心在平台外的胶囊判成乘客。
- **保守的边缘规则**：球面搭在顶角、中心在顶面外的情况不搬。物理上它可能被顶角支撑，但“站在顶面上”与“擦着边缘”在玩法上不是一回事；规则选择可预测的一侧，并写进测试。
- **没破的边**：`trit-world` 不依赖 `trit-check`；`trit-runtime` 的帧循环不调用体检；`trit-check` 不依赖 `trit-sim` / `trit-game`；平台仍只搬位置，`prev` 不动，非乘客仍记 `StaticSweep`；场景格式、`SceneFrame` 契约、LSSMJ flags 都未改。


## 7.42 M1.106 实际动了什么：盒子尺寸仍由 L1 适配器借 flags 表达

- **不新增视图契约（当时）**：LSSMJ v0.2 仍没有形状槽，`shape_hint` 继续用 `flags` 的 8..32 位；M1.111 已把形状槽加进 `view-api/1`，见 §7.47。盒子是 kind 2、胶囊是 kind 1，kind 位互斥；低 8 位仍是后端自己的。
- **精度换覆盖**：3×7 位放三个半长，细档 20 mm 到 2540 mm，coarse 位切 40 mm 到 5080 mm。它是有损提示，不是引擎的碰撞尺寸；超范围或不足半个单位的盒子宁可不写，也不画一个更小的谎。
- **运行时只做复制**：`Runtime` 把 `Body.half_mm` 交给适配器，不参与量化；`trit-swrast` 解码后按三轴投影。渲染层仍不知道 body、tick 或求解器，只知道实例和 hint。
- **回退保留**：没有 hint 的实例仍按 asset 立方体画，所以手工构造的 `InstanceSpec`、旧后端和超范围盒子行为不变；胶囊分支先判，盒子分支不会截走胶囊。
- **没破的边**：`trit-world` 不依赖 `trit-check`；`trit-runtime` 的帧循环不调用体检；`trit-check` 不依赖 `trit-sim` / `trit-game`；场景格式、`SceneFrame` 契约、平台乘客规则都未改。


## 7.43 M1.107 实际动了什么：L2 的静态几何由 L4 适配器复制进帧

- **不是把物理搬进渲染**：`owned_instances` 仍只读世界的只读视图（`zones()` / `statics()`），把 `Aabb` 折成位置、半长和 hint；`trit-swrast` 仍不知道 `StaticBox`、层、求解器或 tick。
- **id 是视图命名空间**：body 用世界级 id，static 用 `static_instance_id(zone, id)`。高位的 static 标记让两类实体在同一份 `InstanceView` 列表里不互相覆盖；这不改变物理 id，也不改变场景存档。
- **第三个形状 kind 是 hint 的扩展，不是新契约**：100 mm 单位的 large box 仍塞在 `flags` 的保留位里，LSSMJ `InstanceView` 没有新字段；不懂 hint 的后端仍只看到变换。
- **回退仍在**：没有 hint 的超大静态盒仍按 asset 立方体画；平台这种会动的静态体因为 `prev_position = None` 不做插值，画面会跟当前盒子走，而不是伪造上一帧。
- **没破的边**：`trit-world` 不依赖 `trit-check`；`trit-runtime` 的帧循环不调用体检；`trit-check` 不依赖 `trit-sim` / `trit-game`；场景格式、`SceneFrame` 契约、平台乘客规则都未改。


## 7.44 M1.108 实际动了什么：asset 与上一姿态都留在世界，渲染只读

- **asset 不塞进 `StaticBox`**：`StaticBox` 是 `trit-sim` 的碰撞类型，加一个包 id 会让求解器持有它不理解的字段。`World` 用旁边的 `static_assets` 映射保存，`trit-runtime` 只读 `static_asset(id)`；碰撞、层过滤、查询和扫掠的代码路径一行未改。
- **世界级 id 是真键**：M1.74 起静态 id 世界级、不复用，所以 asset 和上一姿态都不需要 zone 前缀；`set_static_asset` 仍校验 zone，防止调用方拿错关卡改到另一个同名 id。删除静态会同时清 asset 与上一姿态，不存在“删了墙还留着资源”的悬空记录。
- **上一姿态只属于平台**：`static_prev` 只在 `advance_platforms` 写入，`move_static` 明确清掉。这样平台是动画、滑门是瞬移；渲染层不需要判断“这个静态到底会不会动”，它只看 `prev_transform_m` 有没有值。
- **v5 是存档版本，不是求解器版本**：static 行末尾的 asset 只在 `scene_file` 解析/写出；`trit-world` 的内存模型、`SceneFrame`、LSSMJ `InstanceView` 都没有新字段。旧 v1–v4 文件照读，asset 补 0。
- **没破的边**：`trit-world` 不依赖 `trit-check`；`trit-runtime` 的帧循环不调用体检；`trit-check` 不依赖 `trit-sim` / `trit-game`；平台乘客规则、`Gate` 判定和渲染契约都未改。


## 7.45 M1.109 实际动了什么：包校验读 L2 的静态 asset，不读求解器

- **校验面扩大，规则不变**：`LevelPack::unknown_asset_refs` 仍只回答“这个数字在 manifest 里有没有声明”，现在把 `zone.statics()` 也纳入同一遍扫描。静态 asset 从 `World::static_asset(id)` 读，`StaticBox` / `trit-sim` 仍不知道包。
- **同一个 id 空间**：body 与 static 共用 manifest 的 asset 表；这不是把两个命名空间合并，而是承认它们本来就在同一个包资源表里取号。`add_asset` 的分配、`unknown_asset_refs` 的排序去重和 `save`/`load` 的拒绝点都没有分叉。
- **错误文案不再偏 body**：`UnknownAsset` 改成“scene references unknown asset”，因为触发者可能是地板。错误类型、返回时机和目录不被创建的保证都没变。
- **没破的边**：`LevelPack` 仍只依赖 `trit-world`；`trit-world` 不依赖渲染；场景格式仍是 v5；静态 asset 仍不参与碰撞、平台搬运或 `Gate`。


## 7.46 M1.110 实际动了什么：包头留在 L3，包写入借用 L2 的场景集

- **包头是 L2 的类型，L3 只持有**：`PackMeta` 定义在 `trit-world`，因为 asset 表与场景路径本来就是关卡包的概念；`Runtime` 只多一个 `Option<PackMeta>`，不把 manifest 解析、资源路径或文件写入搬进帧循环。
- **`save_set` 借用而不是接管**：运行时仍拥有 `WorldSet`，保存只是在 `&WorldSet` 上逐场景调用 `to_scene_text`，不需要 clone 世界，也不需要在保存期间把场景移出循环。`LevelPack::save` 与 `save_set` 共用 `save_package`，临时目录、未知 asset 检查和 `rename` 只有一份。
- **没有新依赖，也没有新契约**：`trit-runtime` 仍只依赖 `trit-world` 与既有层；`SceneFrame`、LSSMJ `InstanceView`、场景格式和 `Gate` 都未改。`PackMeta` 不是渲染数据，`trit-swrast` 看不到它。
- **回退规则写在 L2**：场景数变化时由 `scene_files_for` 生成默认路径，运行时不做文件名推断；裸循环用 `PackMeta::new("runtime")`，未知资源仍由 `save_package` 拒绝。
- **没破的边**：`LevelPack` 仍只依赖 `trit-world`；`trit-world` 不依赖 `trit-runtime` / 渲染；`trit-runtime` 不依赖 `trit-check`；包保存仍不复制资源文件。

## 7.47 M1.111 实际动了什么：形状槽属于 LSSMJ 契约，L4 只做整数毫米到米的适配

- **契约归 LSSMJ，不归引擎**：`ShapeView` 与 `InstanceView::shape` 定义在 `lssmj-view`，引擎只 re-export 和使用。`trit-view-adapter` 不复制一份“引擎版形状契约”，`trit-swrast` 也只认 `lssmj-view` 的类型。形状槽从 `view-api/0` 升到 `view-api/1` 是外部仓的 major 变更，引擎两处 pin 同步到 `fe31001`（tag `lssmj-view-v1.0.0`）。
- **权威尺寸仍是整数毫米**：`ShapeSpec` 用 `i64` 毫米，`InstanceSpec` 保持 `Eq`，适配器在 `build_snapshot` 才换算成 `f32` 米。这样求解器、场景文件、`Body.half_mm` 与画面共享同一组整数来源，不在 L4 先把尺寸量化一次。非法形状在适配器边界就被拒，不会生成一个 `SceneFrame::validate` 才发现的帧。
- **旧 hint 降级为兼容层**：`shape_hint` 仍写 `flags` 的 8..32 位，因为可能还有只懂 view-api/0 的后端。`trit-swrast` 先读形状槽，`None` 才解码 hint；两者冲突时槽胜出。这不是“双权威”：槽是权威，hint 是回退。
- **静态体只多一个字段**：`owned_instances` 给静态盒填 `ShapeSpec::Box`，不解算器、不改 `StaticBox`、不改场景格式。M1.111 时静态体仍只有盒，没有静态胶囊（M1.113 才补上双形状）。
- **没破的边**：`trit-world` 不依赖 `trit-check`；`trit-runtime` 的帧循环不调用体检；`trit-check` 不依赖 `trit-sim` / `trit-game`；`trit-swrast` 仍只认 `SceneFrame`，不知道 body、zone 或 tick。盒/胶囊仍轴对齐、胶囊仍竖直，没有旋转/OBB。

## 7.48 M1.112 实际动了什么：包时钟的规则留在 L2，运行时不参与

- **集合时钟归 `WorldSet`**：`add` 在 L2 内抬高 `ticks`，因为“集合不落后于被收养的世界”是场景集自己的不变量，不需要 `Runtime` 或 `LevelPack` 替它维护。`Runtime::attach_scene` 仍只是把世界交给 `WorldSet`，没有新字段、没有新回调。
- **包校验归 `LevelPack`**：`TickMismatch` 与 `unknown_asset_refs` 一样，是包层对“这份 manifest 与这些场景文件是否自洽”的回答；它不读求解器、不读渲染，也不把 tick 写进 `SceneFrame`。`load` 在收养前查，`save_package` 在落盘前查，`manifest_text` 在返回文本前查，三处用同一个 `tick_mismatch` 辅助函数。
- **为什么不是严格相等**：场景可以在循环跑过之后才挂进来，要求 manifest tick 等于每个场景 tick 会拒绝这种合法状态。包时钟是上界；只有“场景比包新”才是坏数据。格式因此不需要 v3，也不需要逐场景 tick 记录。
- **没破的边**：`trit-world` 仍不依赖 `trit-check` / `trit-runtime` / 渲染；`trit-runtime` 的帧循环仍不调用体检；`trit-check` 仍不依赖 `trit-sim` / `trit-game`；`LevelPack` 仍只依赖 `trit-world`。`WorldSet::get_mut` 的直接 tick 逃生口保留，但保存与 manifest 文本会拒绝由此产生的不一致。

## 7.49 M1.113 实际动了什么：静态形状从 L2 长到 L4，契约没有新槽

- **形状归 `trit-spatial`，静态体归 L2**：`Capsule::overlaps_aabb` / `ray_hit` 是纯几何，放在 L1；`trit-sim::StaticBody` 只是把 `Shape` 和层过滤收进静态表，不依赖 `trit-world`、`trit-check` 或渲染。`trit-world` 的 `add_static_capsule_*` 负责 id、包络网格、asset 与求解器四件事，和 `add_static` 同一层。
- **场景格式是 L2 的持久化，不是渲染契约**：v6 只在 static 行尾加形状 token，body 行、zone 行、平台行和 manifest 都没改；旧 v1–v5 仍按盒读，v6 的胶囊必须与 AABB 自洽。`LevelPack` 只调用 `World::to_scene_text` / `from_scene_text`，不知道 token 细节。
- **运行时只做形状搬运**：`owned_instances` 从 `StaticBody.shape()` 生成 `ShapeSpec`，LSSMJ 的 `ShapeView` 契约没有新增字段——M1.111 已经给出 `Capsule`，M1.113 只是第一次让静态体用它。旧 `flags` hint 仍写，作为 view-api/0 的后备，不是第二权威。
- **体检仍是 L3 的只读消费者**：`trit-check::StaticBody` 多一个 `shape`，`body_static_depth` 复用 L1 的形状距离；它不依赖 `trit-sim`，也不知道 `StaticBody` 的 id 分配或场景文本。世界桥接 `owned.rs` 只把 `geometry.shape()` 带过去。
- **没有破的边**：`trit-world` 仍不依赖 `trit-check` / `trit-runtime` / 渲染；`trit-runtime` 的帧循环仍不调用体检；`trit-check` 仍不依赖 `trit-sim` / `trit-game`；`trit-swrast` 仍只认 `SceneFrame`。静态胶囊不能移动、不能当平台，平台仍是盒；没有旋转/OBB。

## 7.50 M1.114 实际动了什么：形状留在 L2，平台与扫掠都在世界层收口

- **静态体平移归 `trit-sim`**：`StaticBody::moved_to` / `with_filter` 只改变换和过滤，不新增类型；`SpaceSim::set_static_aabb` 对胶囊采用“包络必须与形状一致”的判据，拒绝尺寸变化。这样 L2 的静态表仍是唯一权威，`trit-world` 不需要自己拼胶囊包络。
- **平台与乘员归 `trit-world`**：`add_capsule_platform` 与 `add_platform` 共用 `install_platform`；`advance_platforms` 用 `previous.moved_to` 保留形状，`rides_platform` 才需要按平台形状分派。乘员仍通过 `place_body` 搬运，不写速度；L2 不引入摩擦或运动学约束。
- **扫掠历史归世界，几何算法归 L1**：`SweepEdit.shape` 是 `trit-world` 的编辑记录；`geometry_overlaps_body` / `body_overlaps_capsule` / `geometry_sweep_toi` 使用 `trit-spatial` 的 `capsule_box_gap` / `capsule_capsule_gap`，不把胶囊距离复制进世界层。盒-盒仍走原来的精确 slab，只有移动几何是胶囊时才走 80+60 的凸距离求根。
- **运行时只搬形状与旧姿态**：`owned_instances` 不需要新分支，M1.113 的 `wall.shape()` 已经把胶囊平台送成 `ShapeSpec::Capsule`；`static_prev` 仍只存旧 AABB，帧里的 `prev_transform_m` 由中心插值。LSSMJ 契约与 `trit-world 6` 都没改。
- **没有破的边**：`trit-world` 仍不依赖 `trit-check` / `trit-runtime` / 渲染；`trit-runtime` 的帧循环仍不调用体检；`trit-check` 仍不依赖 `trit-sim` / `trit-game`；`trit-swrast` 仍只认 `SceneFrame`。平台乘员没有速度继承，胶囊平台顶面是 AABB 顶部圆盘，仍是轴对齐盒 + 竖直胶囊，没有旋转/OBB。

## 7.51 M1.115 实际动了什么：支撑速度是 L2 的瞬时状态，不进入持久化与渲染契约

- **速度记录归 `Body`，搬运仍归 `World`**：`support_velocity_mm_s` 和 `center_mm` / `velocity_mm_s` 一样是 body 的运行时状态；`advance_platforms` 只负责在搬运前收集旧支撑，`rebuild_support` 只负责在求解后重算并决定是否继承。两者都在 `trit-world` 内，`trit-sim` 不知道“支撑”这件事，乘员仍只通过 `place_body` 被搬运。
- **为什么继承放在求解之后**：搬运前无法知道乘员这一 tick 会不会被墙挡下、跳下或随平台停住；只有 `sim.step` 和位置回写之后，`rides_platform` 才能用真实落点回答“还在不在平台上”。所以 `tick` 的顺序是 `advance_platforms` → `sim.step` → 回写 → 网格重建 → `rebuild_support`，继承发生在最后，且只对“before 有、after 无”的乘员执行一次。
- **不是场景数据**：`support_velocity_mm_s` 不写进 `to_scene_text`，`from_scene_text` 加载时清零；它是“这一 tick 谁在托着我”的瞬时答案，不是可存档的动量。场景格式仍是 `trit-world 6`，`trit-pack 2` 不变，`LevelPack` 完全不知道这个字段。
- **不碰渲染契约**：`owned_instances` 仍只读位置、形状与 asset，帧里没有支撑速度；LSSMJ `InstanceView` / `view-api/1` 不需要新槽，`trit-swrast` 也不需要新分支。画面上的“站在平台上”仍由位置体现，不由速度体现。
- **没有破的边**：`trit-world` 仍不依赖 `trit-check` / `trit-runtime` / 渲染；`trit-runtime` 的帧循环仍不调用体检；`trit-check` 仍不依赖 `trit-sim` / `trit-game`；`trit-swrast` 仍只认 `SceneFrame`。没有摩擦、加速度、相对滑动或持续速度求解；平台停止不保留乘员动量，零时长 tick 不继承。

## 7.52 M1.116 实际动了什么：查询与体检共用胶囊形状，但层边界不变

- **形状知识留在 L1**：`Capsule::overlaps_aabb` / `ray_hit` 是 M1.102 就有的；M1.116 只补了 `Capsule::contains_point`，仍是 `trit-spatial` 内的纯几何，不碰 `trit-sim`、`trit-world` 或体检。点被当作零尺寸 AABB，圆角外自然不命中。
- **L2 查询先宽后窄**：`World::overlaps` 仍让 body grid 返回候选，filter 里再按 `body.shape` 分派盒 / 胶囊；`World::raycast` 仍先比较 body 与静态墙，但含胶囊体的 zone 改为遍历 body 表，保证圆角未命中时能继续走到后面的墙。宽相位、索引和 `ZoneOverlap` 的返回顺序都没变，调用方不需要新 API。
- **体检仍是侧车**：`trit-check` 的 `camera-inside` 只多读 `geometry.shape`，静态扫掠只把剩余的 80 采样分支换成 `swept_distance_toi` + 圆角距离；它仍只依赖 `trit-spatial`，不反向依赖 `trit-sim` / `trit-world`，也没有被接进 `trit-runtime` 的帧循环。
- **契约不动**：场景格式仍是 `trit-world 6`，`trit-pack 2`、LSSMJ `view-api/1`、`SceneFrame` / `InstanceView` 都没有新字段；查询结果仍只返回 body id / static 索引，不把形状或深度塞进渲染层。
- **边界**：`overlaps` 的 query 仍是 `Aabb`，没有胶囊形 query API；含胶囊体的 `raycast` 是 O(body 数) 的线性回退，全盒 zone 不受影响；`swept_distance_toi` 仍是数值根，不是闭式 TOI；`camera-inside` 的深度仍按包络面算。轴对齐盒 + 竖直胶囊仍是没有旋转/OBB 的形状集。

## 7.53 M1.117 实际动了什么：形状 query 是 L1 几何 + L2 组合，契约不动

- **胶囊对胶囊归 L1**：`Capsule::overlaps_capsule` 只做竖直段间隙加半径和，和 `overlaps_aabb` / `ray_hit` 一样是 `trit-spatial` 内的纯几何；它不读世界表，也不知道层。
- **世界层只组合已有形状**：`World::overlaps_capsule` / `overlaps_capsule_filtered` 仍用 body grid 和 static grid 做宽相位，窄相位按 `Shape` 分派到 `overlaps_aabb` 或 `overlaps_capsule`；没有新索引、没有新持久化结构，静态胶囊的中心仍从 `wall.aabb().center()` 取，不复制形状表。
- **层规则不分裂**：body 走 `interacts`，静态走 `interacts_with`，与 `overlaps` / `raycast_filtered` 同一个判断；返回顺序仍是表顺序，调用方可以继续按 id 或索引解释结果。
- **契约不动**：场景格式仍是 `trit-world 6`，`trit-pack 2`、LSSMJ `view-api/1`、`SceneFrame` / `InstanceView` 都没有新字段；查询 API 只返回 `ZoneOverlap`，不把形状送进渲染层。
- **没有破的边**：`trit-world` 仍不依赖 `trit-check` / `trit-runtime` / 渲染；`trit-check` 仍不依赖 `trit-world`；`trit-runtime` 的帧循环仍不调用体检；轴对齐盒 + 竖直胶囊仍是没有旋转/OBB 的形状集。

## 7.54 M1.118 实际动了什么：玩家探针成为形状 query 的第一个消费者

- **L3 → L2 的一次真实调用**：`trit-game` 的 `capsule_hits_at` 只是把脚底位置换算成胶囊中心，然后调 `World::overlaps_capsule_filtered`；`trit-game` 没有复制窄相位，也没有新增几何。站起、地面、step-up 三条探针都走这条路径，说明 M1.117 的 API 不是只为测试存在。
- **三条探针的分工**：站起用站立胶囊整体查天花板；地面用半径内缩 1 mm 的零半高胶囊（球）查脚底 2 mm；step-up 用当前 body 胶囊在 x/z 各探 2 mm，再按 10 mm 抬到 `step_height_mm`。它们仍只认 `PLAYER_LAYER` / `WORLD_LAYER`，自己的 body 被 mask 排除。
- **行为变化**：AABB 顶角外的天花板不再阻止站起；AABB 角下但圆形足底外的几何不再报 grounded；台阶前探从包络收缩到真实胶囊，300 mm 台阶与楼梯坡道仍通过。没有改 solver、没有改重力/速度/跳跃参数。
- **契约仍不动**：场景格式 `trit-world 6`、`trit-pack 2`、LSSMJ `view-api/1`、`SceneFrame` / `InstanceView` 都没有新字段；`trit-check` 和 `trit-runtime` 仍未用 `overlaps_capsule`，体检与帧循环的边界没变。

## 7.55 M1.119 实际动了什么：胶囊平台的支撑面归世界规则，几何仍归 L1

- **规则归 `trit-world`**：`rides_platform` 知道“谁算站在平台上”，所以球冠高度、box footprint 最近点、胶囊底部球与平台顶部球的距离都在这里组合；它只调用整数平方根，不往 `trit-spatial` 加平台概念。
- **两种乘员两种判据**：盒乘员是平底，支撑点是 footprint 离平台轴最近处的球冠高度；胶囊乘员是圆底，支撑点是两球中心距减半径。盒中心必须在盘内，胶囊中心可以到 `rp + rb`，因为圆底还能碰到球冠。
- **不动的层**：`StaticBody` 仍只保存形状与 AABB，`advance_platforms` 仍按平台 delta 搬运，求解器仍用同一套胶囊窄相位；没有新增平台速度、摩擦或旋转。场景格式和渲染契约不变。
- **边界**：球冠采用向下取整的整数高度，`RIDE_SKIN_MM` 吸收 1 mm 误差；平台水平移动时乘员随 delta 平移，球冠上的横向滚动没有建模；`trit-check` 仍只把平台当静态几何，不知道“乘员”概念。

## 7.56 M1.120 实际动了什么：切向支撑速度归 L2 规则，几何法线仍借用形状

- **规则归 `trit-world`**：`support_velocity` 决定“平台速度里有多少是乘员能继承的切向速度”。它读 `Body::shape`、`StaticBody::shape` 和 `Aabb`，但不新增 `trit-spatial` 的平台概念；法线只是盒 footprint 最近点或两球心的几何向量，投影是本地 i128 算术。
- **盒平台与胶囊平台分派**：盒平台平顶，速度原样返回；胶囊平台只投影水平分量，垂直分量仍作为抬升。这样 M1.115 的“平台停住不发射”、M1.119 的“球冠抬升”都不需要改，新增的只是偏心横向推动时的切向出口。
- **两个入口共用**：搬运前的 `riding_before` 和求解后的 `after` 都调用同一个函数；`rebuild_support` 仍只负责“还在台上就更新、刚离开才继承一次”，没有把切向速度写进 `velocity_mm_s` 的持续状态。
- **契约不动**：`Body::support_velocity_mm_s` 仍是瞬时状态，不进入 `to_scene_text`；场景 `trit-world 6`、`trit-pack 2`、LSSMJ `view-api/1`、`SceneFrame` / `InstanceView` 没有新字段。
- **边界**：没有摩擦系数、切向相对速度、静摩擦阈值、角速度、转动惯量或扭矩；乘员台上的位置仍按平台 delta 搬运，切向速度只在支撑记录和离开继承里出现；`trit-check` 仍只把平台当静态几何，`trit-runtime` 仍不调用体检。

## 7.57 M1.121 实际动了什么：平台侧向摩擦归 L2 数据与规则，求解器和渲染契约不动

- **参数归 `Platform`，不归求解器**：`friction_permille` 是平台动画自己的数据，`trit-sim::StaticBody` 仍不知道“摩擦”这件事；`World::set_platform_friction` 只改平台表，求解器的静态窄相位、层过滤和胶囊形状一行未改。
- **搬运仍在 `trit-world`**：`advance_platforms` 只把乘员 AABB 的水平位移乘 `friction/1000`，垂直位移仍全量；平台自身的位移仍由速度积分完整给出。乘员仍通过 `place_body` 搬运，不写 `velocity_mm_s`，所以不会把“跟随比例”变成持续速度。
- **支撑速度仍走 M1.120 的规则**：`support_velocity` 先把平台水平速度乘同一比例，再做球冠切平面投影；垂直平台速度仍原样保留。它仍只在 `riding_before` / `after` 两个入口调用，仍是瞬时状态，不进入场景文本。
- **v7 是 L2 的持久化，不是渲染契约**：`SCENE_VERSION = 7` 只在 platform 行尾加 `friction:<permille>`；解析器接受 6 或 7 字段，旧 v1–v6 按 `1_000` 读，写出总是 v7。`trit-pack 2`、LSSMJ `view-api/1`、`SceneFrame` / `InstanceView` 没有新字段，`trit-runtime` 的 `owned_instances` 也不需要新分支。
- **没有破的边**：`trit-world` 仍不依赖 `trit-check` / `trit-runtime` / 渲染；`trit-runtime` 的帧循环仍不调用体检；`trit-check` 仍不依赖 `trit-sim` / `trit-game`；`trit-swrast` 仍只认 `SceneFrame`。
- **边界**：这不是 Coulomb 静 / 动摩擦，没有法向力、μ、静摩擦阈值或切向相对速度求解；仍在台上的乘员只按缩减后的平台 delta 平移，不会在台上额外滑动。`Body` 仍没有角速度、朝向、转动惯量或扭矩，所以不是带自转的滚动。轴对齐盒 + 竖直胶囊仍是没有旋转/OBB 的形状集。

## 7.58 M1.122 实际动了什么：朝向归球体，旋转槽归视图契约，求解器仍只认轴对齐 / 竖直形状

- **为什么朝向只放在 `Body` 上**：`orientation_q30` / `prev_orientation_q30` / `angular_velocity_mrad_s` 是 `trit-world` 的运行时状态，和 `center_mm`、`velocity_mm_s` 一样不进入求解器。`trit-sim` 仍只处理 box 与竖直 capsule；球体在求解器里仍是 `Capsule(r, 0)`，朝向由世界层单独积分。这样不会让求解器出现“有朝向但窄相位不会算”的半截形状。
- **为什么只允许球体**：球体旋转对称，非单位朝向不改变碰撞体；盒和竖直胶囊的碰撞体轴对齐，画出旋转就是假形状。`is_sphere()` 是唯一放行条件，`set_body_spin` 拒绝非球体，`set_body_shape_keep_feet` 把非球体换形时清零，`integrate_spins` 每 tick 再钉一次 identity。场景解析也执行同一条规则，非球体带 spin / 非 identity quat 直接报错。
- **滚动规则归世界，不归 L1/L2 求解器**：`rolling_spin` 只用 `Body`、`StaticBody` 的 `Shape` / `Aabb` 和 `support_velocity` 算切向速度与法线，结果是 `Body::angular_velocity_mrad_s`；`trit-spatial` 不知道“滚动”，`trit-sim` 不接收角速度。`support_velocity` 仍是 M1.120/M1.121 的切平面速度，没有摩擦系数或角冲量。
- **旋转槽是视图契约，不是求解器契约**：LSSMJ `view-api/2` 的 `InstanceView.rotation` / `prev_rotation` 只描述“画出来的朝向”，`SceneFrame::validate` 只校验有限 / 单位长度，不校验形状。`trit-view-adapter` 用 `rotation_q30` 保持整数 `Eq`，`Runtime::owned_instances` 只给球体填；`trit-swrast` 读这个槽画色带，盒 / 竖直胶囊的 `None` 仍走原路径。
- **场景 v8 是 L2 持久化**：`trit-world 8` 在 body 行尾追加 `spin:` 与 `quat:`，球体用 `sphere:<r>` token；v1–v7 缺省 identity / 零自旋。`trit-pack 2` 不变，`LevelPack` 只是搬运文本；`SCENE_VERSION` 的升级不改变 `trit-pack`。
- **没有破的边**：`trit-world` 仍不依赖 `trit-check` / `trit-runtime` / 渲染；`trit-runtime` 的帧循环仍不调用体检；`trit-check` 仍不依赖 `trit-sim` / `trit-game`；`trit-swrast` 仍只认 `SceneFrame`。球体在体检与玩法里仍是各向同性形状，`orientation_q30` 还没有被它们读取。
- **边界**：没有 OBB、角动量、转动惯量、扭矩、角冲量或摩擦系数；`ω=(n×v_t)/R` 是运动学规则，不是刚体动力学。球体在平台上的位置仍按平台 delta 搬运，自旋是事后由支撑速度推导；自由飞行自旋不衰减。旋转槽只对球体有值，盒 / 竖直胶囊仍是 identity。

## 7.59 M1.123 实际动了什么：接触冲量归世界，求解器仍只收线速度

- **参数归 `Platform`**：`rolling_grip_permille` 是平台动画自己的数据，和 `friction_permille` 一样存在 `trit-world::Platform` 上；`trit-sim::StaticBody` 仍不知道 grip、朝向或角速度。
- **冲量归世界**：`contact_normal_millionths` 与 `rolling_grip_impulse` 只用 `Body`、`StaticBody` 的 `Shape` / `Aabb`、球半径和质量，算 `v_slip`、`J`、`ω` 增量；`trit-spatial` 仍只提供几何，`trit-sim` 仍只做 box / 竖直 capsule 的线速度求解。世界把冲量后的线速度写回 `Mover`，把角速度写进 `Body::angular_velocity_mrad_s`，求解器不接收角速度。
- **搬运仍是世界规则**：`advance_platforms` 对带 grip 的球体补 `delta - v_new·dt` 的水平剩余量，垂直仍全量；这不是求解器的 swept / 去穿透路径，`trit-sim` 看到的只是一次 `place_body` 加一个线速度。
- **视图契约不变**：M1.122 的 `InstanceView.rotation` / `view-api/2` 已经能表达朝向；M1.123 只是让 `angular_velocity` 由冲量而不是 `rolling_spin` 产生，`Runtime::owned_instances` 与 `trit-swrast` 不需要新字段。
- **v9 是 L2 持久化**：`trit-world 9` 只在 platform 行尾加 `grip:<permille>`；v1–v8 缺省 0，写出总是 v9。`trit-pack 2`、LSSMJ `view-api/2`、`SceneFrame` / `InstanceView` 没有新字段。
- **没有破的边**：`trit-world` 仍不依赖 `trit-check` / `trit-runtime` / 渲染；`trit-check` / `trit-game` 仍不读 `orientation_q30`；`trit-swrast` 仍只认 `SceneFrame`。
- **边界**：只有球体；只有平台支撑点；没有重力、法向力、μN、滚动阻力、OBB、持久角动量张量、连续冲量队列或球-球 / 球-静态墙的滚动接触。M1.124 把同一冲量补到了静态支撑，但静态侧壁、球-球与自由飞行落地仍不处理。

## 7.60 M1.124 实际动了什么：静态支撑参数归世界，接触几何仍借用 L1/L2 形状

- **静态 grip 是 L2 数据**：`World` 用 `HashMap<u64, u16>` 保存每个静态体的 `static_rolling_grip`，默认 `1_000`。它和 `static_assets` 一样按 world-wide static id 索引，不写进 `trit-sim::StaticBody`；`trit-sim` 仍不知道滚动抓地，静态体的 `Shape` / `Aabb` 仍是唯一几何。
- **接触几何归世界组合**：`static_support_normal_millionths` 用 `trit-spatial` 的 `Shape` / `Aabb` / `Capsule` 字段做最近点：盒取 AABB 最近点，竖直胶囊取轴段最近点。`trit-spatial` 不知道“支撑”或“滚动”，`trit-sim` 不参与这个查询；世界只把朝上的法线交给同一个 `tangent_contact_impulse`。
- **查询用 solver 前的球心**：`apply_static_support_impulses` 在 solver 之后运行，但用 `Body::prev_center_mm` 和 `RIDE_SKIN_MM` 扩大 AABB 去静态网格里找候选。这样球在一步内从胶囊顶帽滚开时，仍按本步开始时存在的接触施冲量；它不是连续碰撞，也不改求解器的 swept 路径。
- **平台跳过**：平台静态体也在 `zone.statics` 和 `static_grid` 里，但 `platforms.contains_key` 把它们排除；平台乘员仍只走 M1.123 的 `advance_platforms` / `rebuild_support`，不会被静态路径再施一次冲量。
- **v10 是 L2 持久化**：`trit-world 10` 只在 static 行尾加 `grip:<permille>`；解析器接受 11–14 字段，旧 v1–v9 缺省 `1_000`，写出总是 v10。platform 行仍是 v9 的 8 字段，`trit-pack 2`、LSSMJ `view-api/2`、`SceneFrame` / `InstanceView` 没有新字段。
- **没有破的边**：`trit-world` 仍不依赖 `trit-check` / `trit-runtime` / 渲染；`trit-check` / `trit-game` 仍不读 `orientation_q30`；`trit-swrast` 仍只认 `SceneFrame`。静态 grip 只影响球体的线速度 / 角速度，不改变静态几何或渲染实例。
- **边界**：只处理朝上的静态支撑（盒顶 / 胶囊顶帽），不做静态侧壁摩擦；仍只有球体；没有重力、法向冲量、Coulomb μN、滚动阻力、球-球接触、OBB、持久角动量张量或连续冲量队列。查询用 solver 前球心，刚离开支撑的那一 tick 仍可能收到最后一次冲量，这是单次接触近似。

## 7.61 M1.125 实际动了什么：任意方向静态接触与球-球冲量仍归世界

- **法线仍由世界组合**：`static_contact_normal_millionths` 只读 `trit-spatial` 的 `Shape` / `Aabb` / `Capsule` 字段，盒取最近点、竖直胶囊取轴段最近点，不再要求 `n_y > 0`。`trit-spatial` 仍不知道“支撑”或“滚动”，`trit-sim` 不参与这个查询。
- **多接触是世界的单遍顺序**：`apply_static_contacts` 用局部 `Body` 副本依次施加每个静态候选的 `tangent_contact_impulse`，所以地面和侧壁的冲量会互相看到；这是本层的 Gauss-Seidel 一遍，不是求解器迭代，也不改变 `trit-sim` 的静态窄相位。
- **球-球冲量归世界**：`sphere_pair_impulse` 自己算接触点、相对接触速度、切向有效质量和角冲量；`apply_sphere_contacts` 用 `prev_center_mm` 重建本步开始的球体小网格做宽相位，只把最终的线速度 / 角速度写回 `Body` 和 `Mover`。`trit-sim` 仍只收线速度，不知道球-球摩擦或角速度。
- **求解器与视图契约不动**：`trit-sim` 的法向响应、扫掠、去穿透和层过滤一行未改；`SceneFrame` / `InstanceView` 没有新字段，`Runtime::owned_instances` 和 `trit-swrast` 仍只读已有的 `rotation`。
- **持久化不动**：场景仍是 `trit-world 10`，球-球抓地没有场景字段；`trit-pack 2`、LSSMJ `view-api/2` 不变。`World` 仍不依赖 `trit-check` / `trit-runtime` / 渲染。
- **边界**：球-球抓地固定 `1000`，没有逐对材质、μN 上限、静摩擦阈值或连续冲量队列；静态侧壁只是同一 `J` 的扩展，没有法向力 / 重力 / 恢复系数。多接触和球-球都按表顺序一遍，不迭代，也不处理盒 / 分段胶囊的球-球接触。

## 8. 基础扩展模块（2026-12-17）

本节记录非物理基础 crate 的层边界；求解器、视图契约和前端职责不变。

| crate | 层 | 依赖 | 对外只做 | 不越过的边 |
| --- | --- | --- | --- | --- |
| `trit-audio` | L1 | 无 | 原始 PCM 解码与确定性混音输出 | 不认世界/帧/后端，不接音频设备或 FFI |
| `trit-mod` | L3 | `trit-kernel` | manifest/版本/能力治理、字节码 VM、命令队列 | 不持有可变 `World`、不驱动帧循环、不建沙箱假象 |
| `trit-link` | L3 | `trit-kernel` · `trit-world` | 权威命令校验与 tick、全量快照、有界 wire/TCP 帧 | 不预测、不求解、不处理加密/认证、不建前端 |
| `trit-stream` | L3 | `trit-kernel` · `trit-runtime` · `trit-world` · `trit-scene` · `trit-jobs` | World 路径按观测位置滞回装卸场景；通用路径把 Scene 文件 compose/despawn 到宿主 Scene；异步有界解析加载器 | 不直接解析场景策略、不删外部 SceneId、不清理宿主已有实体，不做渲染或 Zone 求解 |
| `trit-editor` | L3 | `trit-world` · `trit-scene` | World 整数编辑命令/事务/撤销重做/保存基线；通用 SceneDocument 命令/预制体实例化/事务/保存 | 不驱动 tick、不做物理校验、不实现 GUI，不绕过历史直接给出可变 Scene |
| `trit-jobs` | L1 | 无 | 有界后台 worker、取消、超时、panic 隔离、优雅关闭 | 不认世界、帧循环或后端，不抢占正在运行的任务 |
| `trit-replay` | L3 | `trit-kernel` · `trit-mod` · `trit-world` · `trit-scene` | World 命令/摘要/TRITREPLAY 回放；通用 SceneReplayCommand、advance 钩子、diff 报告与 TRITSCENEREPLAY；可复现 RNG | 不伪造物理/求解器或 Scene 自动 tick，不自动捕获输入，不使用加密摘要 |
| `trit-save` | L3 | `trit-runtime` · `trit-scene` | 多槽多代 RuntimeCheckpoint 存档；SceneSaveLibrary 多代通用 Scene 存档、TRITSCENESAVE 与损坏回退 | 不驱动帧循环、不求解、不加密或认证，不改旧 TRITSAVE 或检查点格式 |
| `trit-wasm` | L3 | `trit-mod` · `wasmi` | 受限 WASM 模块、严格导入 ABI、燃料/内存/命令限制、命令输出 | 不接 WASI/OS、不持世界、不驱动帧循环，不冒充进程隔离 |
| `trit-secure` | L3 | `trit-link` · `rustls`/`ring`/`hmac`/`argon2` | TLS 1.2/1.3 传输、强制证书/主机名校验、mTLS、HMAC-PSK 与 Argon2id 密码认证、限流、PSK/TLS 热轮换 | 不提供跳过校验接口，不直接改 link 状态，不做无认证明文降级，不是用户数据库/CA 管理系统 |
| `trit-nat` | L3 | `getrandom` | STUN 映射探测、固定包 UDP 打洞、应用级 UDP 中继与直连失败自动兜底 | 不认得游戏状态/会话/帧循环，不含 TURN/ICE/UPnP，中继不加密/认证业务载荷 |
| `trit-predict` | L3 | `trit-link` | 本地玩家自由运动预测、pending 重放、权威快照校正与可视偏差 | 不拥有权威世界、不求解碰撞物理、不预测远端玩家 |
| `trit-scene` | 独立（L0 无依赖） | 无 | 稳定实体/组件、整数层级变换、预制体、场景组合、有界生命周期事件、版本化确定性文本 | 不依赖或提及 body/物理世界、帧循环、渲染器或帧契约；不是编辑器/GUI |
| `trit-cook` | 独立（无依赖） | 无 | 资产 GUID/路径库、importer 注册表、依赖图拓扑、内容寻址缓存、增量 cook 清单、打包依赖闭包、热重载变更集与原子文件 | 不解码图片/glTF、不认场景格式、不持物理世界/帧循环/渲染器 |
| `trit-anim` | L3（通用场景） | `trit-scene` | 确定性关键帧 clip、富插值/四元数 slerp、文本格式、标记事件、循环播放器与交叉淡入 | 不认物理/帧循环/渲染，不改 `trit-scene` 自身语义，不依赖 demo |
| `trit-scene-runtime` | L3（通用场景） | `trit-scene` | 固定步阶段/顺序约束系统调度、失败原子回滚、SceneQuery、命名资源、有界事件与 Timer | 不依赖 World/物理求解器/帧契约/渲染器，不另建渲染或物理循环 |

`crates/trit-runtime/tests/layers.rs` 的 `ALLOWED` 与 `FORBIDDEN` 已覆盖全部扩展 crate，并禁止它们提及帧契约、渲染后端或上层运行时；`trit-scene` 另外被禁止提及 `trit-world`/`trit-sim` 与物理求解入口；`trit-mod` 的脚本在集成测试中只把命令应用到真实 `World`，`trit-link` 的权威服务器通过公开世界 API 驱动真实 body，`trit-stream` 通过 `Runtime` 稳定 `SceneId` 装卸真实场景文件，`trit-editor` 只读/经自身命令修改 `World`。

**能力边界**：`trit-mod` 的 fingerprint 仅用于确定性比对（非加密签名），能力 allowlist 是准入不是安全沙箱；`trit-link` 是显式驱动的阻塞 TCP 帧库和服务器权威核心，不含自动 accept/tick 线程、UDP、预测/回滚、加密认证或跨服迁移；`trit-stream` 的 `SceneStreamer` 是同步内存调度，`AsyncSceneLoader` 只是有界后台读取/解析原语（不包含自动区域策略），运行中任务不可抢占；`trit-audio` 没有真实设备输出；`trit-editor` 不是 GUI 且不检查物理合理性；`trit-jobs` 是协作取消，不能强杀阻塞闭包；`trit-replay` 只复现 canonical 场景文本承载的状态，摘要与校验为非加密 FNV，不自动捕获输入；`trit-save` 只做损坏检测与多代回退，不做加密/认证，代轮换在并发写者下需要足够的最大代数。它们补齐的是引擎侧可测试基础，不是这些产品能力的全部实现。

**v0.2 补充（2026-12-17）**：`trit-jobs` 的任务句柄与取消、`trit-replay` 的命令转换/摘要/编解码/文件、`trit-save` 的代文件/恢复/列表、`trit-stream` 的异步加载器均有独立测试；`trit-replay` 使用真实 `World` 和 `ModHost` 验证“命令→录制→回放→同摘要”，`trit-save` 使用真实 `RuntimeCheckpoint` 恢复并验证损坏回退。v0.2 新增依赖只涉及 trit 内部 crate。

**v0.3 补充（2026-12-17）**：`trit-wasm` 使用 `wasmi 2.0.6` 解释真实 WASM 字节并把命令接入 replay/world 测试；`trit-secure` 使用 rustls/ring 做强制证书验证的 TLS 和 HMAC-SHA256 PSK 认证，并在真实 TCP 上验证错误密钥、错误证书、错误主机名、明文垃圾和失败后恢复；`trit-nat` 用假 STUN 服务器和真实 loopback UDP 验证映射探测/打洞；`trit-predict` 与真实 `AuthoritativeServer` 逐 tick 验证自由运动整数积分一致、pending 重放、快照偏差与校正平滑。v0.3 首次引入验证过的第三方基础库：`wasmi`、`rustls`、`ring`、`hmac`、`sha2`、`rustls-pemfile`、`getrandom`（测试 `wat`、`rcgen`），不触碰求解器、帧渲染和音频设备。

**v0.4 补充（2026-12-17）**：`trit-secure` 增加强制 mTLS（`WebPkiClientVerifier` 无跳过模式）、Argon2id 密码存储（`argon2 0.6.0`、PHC、随机盐、未知用户 dummy 验证、凭据 zeroize）、按 IP/用户名限流（TLS 前查 IP、用户名已知且昂贵 Argon2 之前复查）、协议 v3 PSK key-id 宽限轮换与 TLS 证书/私钥/密码热替换；`trit-nat` 增加 128-bit token 应用级 UDP 中继服务/客户端与直连失败自动兜底。真实 TCP/TLS/rcgen CA 测试覆盖 mTLS、不信任证书、错误密码/密钥、限流锁定与恢复、轮换后旧/新连接行为及并发；UDP 测试覆盖中继转发、端点隔离、过期和掉线回退。仍不触碰物理求解器、GUI、真实音频设备。

**v0.5 补充（2026-12-17）**：新增独立无依赖 `trit-scene`（实体/组件/层级变换/预制体/组合/生命周期事件/确定性文本）；`trit-editor`、`trit-stream`、`trit-replay`、`trit-save` 分别增量接入通用 `Scene`（`SceneDocument`、`GenericSceneStreamer`/`GenericAsyncSceneLoader`、`SceneReplay*`、`SceneSaveLibrary`），旧 `World` API、旧格式与旧测试全部保留；`ALLOWED` 表已登记四 crate 对 `trit-scene` 的依赖，`FORBIDDEN` 继续禁止它们触碰帧契约/渲染/上层循环。

**v0.6 补充（2026-12-17）**：新增三个通用场景/资产能力 crate：`trit-cook`（零依赖资产 GUID/路径库、importer 注册、依赖拓扑、内容寻址缓存、增量 cook 清单/bundle 与变更检测）、`trit-anim`（依赖 `trit-scene` 的关键帧 clip/采样/标记/播放器/交叉淡入）、`trit-scene-runtime`（依赖 `trit-scene` 的固定步阶段调度/系统/原子回滚/查询/资源/事件/Timer）；`ALLOWED` 与 `FORBIDDEN` 已覆盖并保持不触碰 World/物理/帧契约/渲染。

**v0.7 补充（2026-12-17）**：`trit-scene-runtime` 增加检查点、运行时 `Timers`、`Commands` 延迟缓冲、`SceneChanges` 组件变更检测、`ParallelSystem` 并行执行与 `Events` 订阅；`trit-save` 新增 `SceneRuntimeSaveLibrary`（`TRITRUNTIMESAVE 1`/`.runtime.sav`），`trit-replay` 新增 `SceneRuntimeReplay`（`TRITSCENERTREPLAY` v1）；新增 `trit-assets`（5 个内置 importer、`ProjectConfig`、`RuntimeAssetLibrary`/`RuntimeHotReload`、`validate_scene_assets`、bundle/verify、`trit-cook` CLI）；50-app 的 `trit-cook-lssmj` 提供 PNG/GLB importer 适配。分层 `ALLOWED`/`FORBIDDEN` 已覆盖并有测试；上述路径不涉及物理求解器与真实音频设备。

**v0.8 补充（2026-12-17）**：`trit-scene` 增加嵌套预制体/`PrefabLibrary`/`ComponentRegistry`/`SceneDiff`+patch/`SceneIndex`；`trit-anim` 增加 `AnimationStateMachine`/`BlendTree`+`AnimationLayerStack`/`AnimationEventRouter`；新增 `trit-netcode`（`TRITNCD1` 快照增量、`TRITRUD1` 可靠 UDP/AIMD、`RollbackPredictor`）与 `trit-netsvc`（TLS 权威服务循环、身份租约重连、`ClientService`、NAT UDP 通道）；`trit-editor` 增加 `SceneWorkspace`/完整命令/三路合并/资产引用/`trit-editor` CLI；新增 `trit-qa`（golden/fuzz/bench/迁移/脚本）并扩展跨平台 CI 与 `docs/QUALITY.md`。`ALLOWED`/`FORBIDDEN` 已覆盖新 crate；仍不触碰物理求解器与真实音频设备。

**v0.9 补充（2026-12-17）**：`trit-netsvc` 新增通用 `SceneRuntime` 权威服务/客户端（`SceneServerService`/`SceneClientService`、`ReplicationFilter`、`SnapshotHistory` 增量/全量快照、`SceneInputHandler`/`KinematicInputHandler`、`ScenePredictionConfig`+`RollbackPredictor<EntityKinematicState>`、身份租约重连、`RequestFull`）；50-app 的 `trit-cook-lssmj` 新增 cooked→LSSMJ `AssetLibrary` 加载（`build_lssmj_assets`/`LssmjAssetLoader`）与原子热重载（`LssmjAssetHotReload`），并扩展 PNG/GLB importer 的 `texture_id`/`model_id` 产物。旧 World 服务/客户端、物理求解器、真实音频设备与 demo 均未改动。

**v1.0 补充（2026-12-19）**：通用场景网络数据面补齐可靠 UDP 直连与 NAT 中继（`SceneUdpClientConfig`/`SceneUdpServerConfig`、`ReliableConnection` 握手/分片/ACK/RTO、`UdpDisable` 回退、suspend/resume、`UdpChannel::try_recv` 非阻塞中继接收）、AOI 焦点与滞回（清焦点强制全量）、每客户端带宽预算、输入校验器链（速度/速率/链）、服务端网络录制导出 `SceneNetReplay`、组件命令预测/回滚（`predict_command`/`SceneComponentCommand`）、无头服务端二进制 `trit-netserver`（配置文件/日志/JSON 指标/优雅退出/多实例）；`trit-audio` 增加 `SceneAudio`/`spatialize`/事件队列/配音限额与优先级抢占（仍不接设备）；`trit-anim` 增加 IK 元数据/统一动画图/状态机文本快照；`trit-qa` 增加 v1→v2 迁移（checkpoint/save）、10k 实体场景索引与最大快照 delta soak、31% 丢包可靠 UDP soak、`netcode_delta`/`reliable_udp_loss` 基准、真实 `fuzz/`（`cargo-fuzz` + `libfuzzer-sys`）5 个目标；`trit-netsvc` 增加确定性 wire 帧 fuzz、高级场景测试与 2 客户端重连 soak；50-app `trit-cook-lssmj` 增加 `CookedAssetRuntime`/场景引用往返/外部 importer 接入与变异 fuzz。`ALLOWED`/`FORBIDDEN` 已同步（`trit-qa` 新增 `trit-netcode`）；仍不实现物理求解器与真实音频设备。

**v1.1 补充（2026-12-20）**：全引擎补全新增两个零第三方依赖 crate：`trit-physics`（独立 3D 刚体物理：球/有向盒/胶囊、SAT 面裁剪+边-边接触、顺序冲量+库仑摩擦/恢复、四元数精确积分、分裂冲量位置修正）与 `trit-audio-device`（L1 设备层：Windows WASAPI 共享模式事件驱动输出流、原始 COM FFI、f32/PCM16/PCM32 编码、`WavSink` 离线输出、`StreamResampler`；非 Windows 返回 `Unsupported`）；`trit-anim` 在 IK 元数据之上新增纯 FABRIK 求解器（`solve_ik_chain`/`solve_ik_chain_scene`，精确保持骨长、极向量旋转弯曲平面、权重混合与不可达拉伸）。`trit-runtime` 的 `ALLOWED` 表补入 `trit-physics`、`trit-audio-device` 与既有的 `trit-media`（均为零依赖），`layers` 测试全绿。50-app 新增 `trit-gui`（MCP JSON-RPC 2.0 stdio 服务 + `call` 单次 CLI，19 个时间线工具）并把 `DeviceAudio` 接入游戏窗口（默认输出端点、暂停静音、事件提示音、无设备时静默回退）。旧的 `World` 物理、`trit-audio` 纯 PCM 混音与 `trit-physics`/`trit-audio-device` 互不替换、可并存。


**v1.2 补充（2026-12-20）**：新增 `trit-video`（独立视频解码：GIF/APNG/MJPEG·RGB AVI/Y4M → 有界 RGBA 帧缓冲与缩略图，依赖外部 `gif`/`weezl`/`jpeg-decoder`/`png`，不依赖任何引擎 crate 也不被引擎运行时依赖）；`trit-runtime` `layers` 测试 `ALLOWED` 补入 `("trit-video", &[])`，全工作区 292 个测试套件 2381 项通过。


**v1.3 补充（2026-12-27）**：`trit-world` 形状查询补齐 `overlaps_sphere(_filtered)` / `cast_sphere(_filtered)`（球对盒按最近点距离平方、对竖直胶囊按线段距离加半径和；扫掠对盒是圆角闵可夫斯基和、对胶囊加半径后分段二次求根，平手 body 优先），并新增 `World::set_body_orientation_q30`（仅球体，写入当前与上一朝向）。新增桥接 crate `trit-bridge`（依赖 `trit-physics` + `trit-world`，`layers.rs` `ALLOWED` 同步）：mm↔m、mm/s↔m/s、mrad/s↔rad/s 换算、Q30 四元数↔`Quat`、`body_shape`/`static_shape`/`desc_from_body`/`import_body`/`import_static`/`import_zone`/`export_body`/`export_body_to_world`/`export_zone`。盒/带段胶囊只导入导出位置与速度，只有球体往返朝向与自旋。两个底层 crate 互不依赖，分层不变。
**v1.4 补充（2026-12-28）**：新增 `trit-cloth`（依赖 `trit-scene`、`trit-scene-runtime`、`trit-replay`、`nedo-trit`）把 NeDO 神经布料以 `cloth` / `cloth.positions` / `cloth.pins` / `cloth.impulse` 组件接入通用场景文本、固定步 `SceneRuntime`（含检查点）和 `SceneReplay`；`nedo-trit` 增加库接口、确定性解析负梯度权重与状态快照，`SkinnedBody` 改用双四元数蒙皮；`trit-rig` 增加 `subdivide_long_bones` / `auto_rig_with_min_joints`。`ALLOWED` 已同步；不触碰 `trit-world` 整数物理、场景 v20/replay v10 与渲染边界。
**v1.5 补充（2026-12-28）**：`trit-runtime` 允许并实际依赖 `trit-scene` 与 `trit-cloth`，新增按 `SceneId` 归属的布料层（`attach_cloth*` / `remove_cloth` / `cloth_scene*` / `cloth_ids`）与 `RuntimeError::Cloth`，owned 固定步在 `WorldSet::tick` 后步进布料；`RuntimeCheckpoint` 升级 v2（尾部 `#trit-runtime-cloth` 段，仍读 v1）。`trit-cloth` 新增 `cloth.mesh` / `cloth.pin_indices` / `cloth.colliders` 与 `spawn_cloth_mesh`，系统状态升级 `trit-cloth-system 2`；`nedo-trit::api` 新增 `ClothCollider` / `ClothSim::set_colliders`。布料仍是独立 `trit_scene::Scene`，不进入 `trit-world` 的整数 body 表；`trit-world` 场景 v20 / `trit-replay` 回放 v10 与渲染边界不变。
**v1.6 补充（2026-12-28）**：`trit-cloth` 支持按 `ClothSpec::dt_ns` 多速率子步（`step_scene_elapsed` / `step_scene_elapsed_with_colliders`、`MAX_CLOTH_SUBSTEPS = 64`、`pending_ns` 余数），状态升级 `trit-cloth-system 3`（仍读 v1/v2）；`nedo_trit::api::ClothCollider::validate` 公开。`trit-runtime` 新增 `cloth_world_colliders(&World)`，owned 固定步在 `WorldSet::tick` 后按 `Step.dt_ns` 子步布料，并把对应世界的 `Body` / `StaticBody` 派生为临时 SDF 碰撞体追加（单向、盒用 `broad_aabb` 包络），`RuntimeCheckpoint` v2 格式不变。分层依赖不变。
**v1.7 补充（2026-12-28）**：`nedo_trit::api::ClothCollider` 新增精确 `Obb`（Q30 四元数朝向）与 `Mesh`（上限 512 顶点 / 1024 三角形）碰撞体及 `from_obj` 严格文本解析；`trit-cloth` 的 `cloth.colliders` 支持 `obb` / `mesh` 元素；`trit-runtime::cloth_world_colliders` 对旋转盒返回精确 `Obb`，仅无效朝向回退 `broad_aabb` 包络。耦合仍单向、布料仍未进入 `WorldSet` 整数 body 表，场景 v20 / 回放 v10 与渲染边界不变。
**v1.8 补充（2026-12-28）**：`trit-cloth` 新增 `cloth.stitches`（单实体网格内 stitch 约束，上限 1024）与 `cloth.attachments`（静态世界坐标目标，上限 512）场景组件，每步从场景重新应用；`nedo_trit::api::ClothSim` 新增 `set_stitches` / `set_attachments` 严格校验 API。`trit-runtime` 的 `advance_with` / `advance_with_dt` 改返回 `Result<LogicOutcome, RuntimeError>`，非 owned 帧路径在每个实际执行的固定步后步进已挂载布料层并上报 `RuntimeError::Cloth`；owned 路径不变且不会双步进。耦合仍单向、布料仍未进入 `WorldSet` 整数 body 表，场景 v20 / 回放 v10 与渲染边界不变。
**v1.9 补充（2026-12-28）**：`trit-cloth` 新增 `cloth.tet`（tet 可变形体场景组件，系统状态 `trit-cloth-system 4`）、`cloth.stitch_links`（跨实体缝线，步后位置级质量加权投影）、`cloth.surface_attachments`（绑定世界刚体局部点的动态 attachment），`ClothSystem::step_scene_elapsed_with_colliders_and_attachments` 接收运行时解析的 `ClothAttachmentOverride`。`trit-runtime` 新增精确 OBB/胶囊接触的双向布料反作用冲量、每三角面定向薄盒布料渲染实例（`cloth_render_instances`）与每个布料实体的派生代理 body；`trit-swrast` 投影支持实例旋转。`trit-world` 新增不序列化的派生 body 表项 API（`spawn_derived_box` / `update_derived_box` / `despawn_derived` / `is_derived_body`），场景文本跳过这些表项；`trit-world` 仍不依赖布料/运行时/渲染，场景 v20 / 回放 v10 格式不变。
