# trit-cloth

NeDO 神经布料到 TRIT 通用场景栈的适配 crate（workspace 第 44 个成员），依赖 `trit-scene`、`trit-scene-runtime`、`trit-replay`、`nedo-trit`。

## 场景组件

| 组件 | 值 | 说明 |
| --- | --- | --- |
| `cloth` | `Map` | `ClothSpec`：`res`、`side_mm`、`height_mm`、`iterations`、`dt_ns`、`gravity_mm_s2`、`pin_row` |
| `cloth.positions` | `List<Vec3i>` | 每步写出的顶点位置（mm；网格行优先 `i * res + j`，mesh 按 `cloth.mesh.vertices` 顺序） |
| `cloth.mesh` | `Map` | 可选 `{ vertices: List<Vec3i>, faces: List<Vec3i> }`（顶点 mm，三角形索引）；存在时表示任意三角网格布料，`cloth` 中 `res`/`side_mm`/`height_mm`/`pin_row` 被忽略 |
| `cloth.pin_indices` | `List<Int>` | 可选显式钉住顶点索引；网格下覆盖 `j == 0` 行，mesh 下是唯一定义 pins 的方式 |
| `cloth.pins` | `List<Vec3i>` | 可选钉住目标位置（mm，按 `pin_indices` 或网格行顺序）；不设置则使用 rest 位置 |
| `cloth.impulse` | `Map` | 可选一次性速度冲量：`vertex`（Int）+ `velocity_mm_s`（Vec3i），步进后自动移除 |
| `cloth.colliders` | `List<Map>` | 可选静态碰撞体（mm）：解析 SDF `sphere` / `box` / `obb` / `capsule` / `torus`（Y 轴）以及任意三角网格 `mesh` |
| `cloth.stitches` | `Map` | 可选单实体网格内缝线约束：`{ stiffness: 正数, items: [{ indices: Vec3i([i,j,k]), ratio: 0..=1 }] }`，索引三点互异且在布料顶点范围内，最多 1024 条 |
| `cloth.attachments` | `Map` | 可选静态附着弹簧：`{ stiffness: 正数, items: [{ vertex: Int, target_mm: Vec3i }] }`，顶点不重复且在范围内，`target_mm` 各轴 ≤ ±1,000,000 mm，最多 512 条 |

碰撞体 map 字段（所有长度单位 mm，全部为正）：

- `sphere`: `kind`, `center_mm`(Vec3i), `radius_mm`(Int)
- `box`: `kind`, `center_mm`, `half_mm`(Vec3i，三轴 > 0)
- `obb`: `kind`, `center_mm`, `half_mm`(Vec3i，三轴 > 0), `orientation_q30`(4 个 Int，Q30 单位四元数 `[x,y,z,w]`)
- `capsule`: `kind`, `a_mm`, `b_mm`, `radius_mm`
- `torus`: `kind`, `center_mm`, `major_radius_mm`, `minor_radius_mm`
- `mesh`: `kind`, `vertices_mm`(List<Vec3i>，1..=512 个顶点), `faces`(List<Vec3i>，1..=1024 个三角形索引)

```rust
use trit_cloth::{ClothSpec, ClothSystem, add_cloth_system, spawn_cloth, spawn_cloth_mesh};
use trit_scene::Scene;
use trit_scene_runtime::SceneRuntime;

// 1) 方形网格
let spec = ClothSpec::default();
let mut scene = Scene::new();
let entity = spawn_cloth(&mut scene, &spec)?;
let mut runtime = SceneRuntime::new(scene, spec.dt_ns)?;
add_cloth_system(&mut runtime, ClothSystem::default())?;
runtime.step()?;

// 2) 任意三角网格（spawn_cloth_mesh 在改场景前先用求解器校验网格）
let mut scene = Scene::new();
let entity = spawn_cloth_mesh(&mut scene, &spec, &vertices_mm, &faces)?;
```

- `ClothSystem` 实现 `trit_scene_runtime::System`，可注册到 `Update` 阶段，由 `SceneRuntime` 固定步按 `ctx.time.delta_ns` 驱动。`step_scene_elapsed` 按每个 `ClothSpec::dt_ns` 累计时间、执行 `floor((pending + elapsed) / dt_ns)` 次求解并保留余数；单次最多 `MAX_CLOTH_SUBSTEPS = 64` 步，超出即报错且不改场景或状态。`step_scene_elapsed_with_colliders` 在每步把临时碰撞体追加到场景碰撞体之后（不写入场景/快照）；`step_scene` 是强制步进一次并清空余数的入口。所有入口都先全量校验 spec / mesh / pins / impulse / colliders / stitches / attachments 与额外碰撞体，失败原子回滚。每步都会从场景重新调用 `ClothSim::set_stitches` / `set_attachments`，组件缺失即清空对应约束，因此场景文本往返与检查点恢复后约束保持生效；stitch/attachment 本身不进入求解器 `snapshot_text`。
- 系统 `save_state` / `load_state`（以及公开的 `state_text` / `load_state_text` / `validate_state_text`）保存每个实体的 spec、mesh 拓扑、`pending_ns` 未满一步的余数与 `ClothSim` 浮点状态、历史、速度、帧号（格式 `trit-cloth-system 3`，既有 `trit-cloth-system 2` / `1` 状态仍可解析），因此 `SceneRuntime::checkpoint` / `restore_checkpoint` 可逐位恢复后续轨迹。
- 默认使用 `Network::gradient_descent(4.0)` 确定性解析负梯度优化器（不需要 NTP 权重）；需要学习优化器时用 `ClothSystem::new(Network::from_ntp_file(path)?)`。
- `record_cloth_replay` / `play_cloth_replay` 复用 `trit_replay::SceneReplayRecorder` 与 `SceneReplay::play_with`，按回放帧固定 `dt_ns` 子步；回放命令可用 `SetComponent` 编辑 `cloth.pins`、`cloth.colliders`、`cloth.stitches`、`cloth.attachments` 或注入 `cloth.impulse`，二进制回放文件与 digest 逐帧一致。
- `trit-runtime::Runtime` 直接拥有布料：`attach_cloth(id)` / `attach_cloth_with(id, scene, system)` / `remove_cloth(id)` / `cloth_ids()` / `cloth_scene(_mut)(id)` / `cloth_system(_mut)(id)`。owned 固定步在 `WorldSet::tick` 之后按 `SceneId` 升序步进全部布料层：每层先按 `step.dt_ns` 自动子步，并把对应 `World` 中全部 `Body` 与 `StaticBody` 经 `cloth_world_colliders` 派生为临时碰撞体（竖直胶囊按中心 ± 半高拆成线段端点，零半高退化为球；单位朝向 `Box` 用轴对齐 `Box`，带有效 Q30 朝向的旋转盒用精确 `Obb`，朝向无效才回退 `broad_aabb` 包络；退化尺寸跳过）。耦合是单向的：世界刚体/静态体影响布料，布料不会回推力。非 owned `advance_with` / `advance_with_dt` 与 `frame_with*` 逻辑分支在每个实际执行的固定步后步进已挂载布料层（使用当前 `WorldSet` 快照派生碰撞体，不 tick `WorldSet` 本身），求解器错误经 `RuntimeError::Cloth` 上报；owned 路径不会二次步进。`RuntimeCheckpoint` v2 的 `#trit-runtime-cloth` 段保存含 `pending_ns` 的 v3 求解器状态，恢复后余数与碰撞体继续生效。布料层按场景 id 而非活跃场景步进，`remove_scene` / `with_scenes` 会清理对应布料。

## 限制

- 网格布料最多 512 顶点 / 1024 三角形；`ClothSpec::validate` 限制 `res` 2..=16、`iterations` 1..=64、`dt_ns` 1..=1e9。
- 碰撞体支持四种解析 SDF + 精确 OBB + 任意三角网格 `mesh`（scene 组件静态列表 + Runtime 从世界派生的临时列表）；网格碰撞体上限 512 顶点 / 1024 三角形，不接任意 SDF 布尔组合或 tet 碰撞体；`World` 刚体/静态体对布料的碰撞仍是单向的，不反向推动世界刚体；未接 tet 可变形体场景组件，也没有布料渲染实例输出。
- `cloth.stitches` 仅在单个实体布料网格内部约束，跨实体缝合需要调用方组合为单个断开 mesh；`cloth.attachments` 只支持静态世界坐标目标，动态控制 / 表面绑定目标尚未组件化。
- 布料未进入 `WorldSet` 的整数 body 表；auto-collider 耦合没有每层开关；非 owned 路径不 tick `WorldSet`，仅使用其当前快照。
- `cloth.positions` 是毫米量化观测/存档输出，不是浮点权威状态；精确续跑依赖 `ClothSystem` 检查点状态或确定性回放。
- 非 NTP 的解析优化器只保证可复现，不等价于训练好的 NeDO 权重质量。

## 测试

```bash
cargo test -p trit-cloth --offline   # 16 passed (7 unit + 9 integration)
```

覆盖：方形/网格布料场景文本往返与步进一致、网格 + SDF 碰撞体检查点逐位续跑、`SceneRuntime` 固定步按 `dt_ns` 自动子步且检查点携带 `pending` 余数、子步上限与非法额外碰撞体原子拒绝、v2 无 pending 状态兼容载入、含 pin/impulse/stitches 命令的回放二进制与 digest 一致、非法 mesh/collider/spec/impulse 被拒绝且不修改场景、四种解析碰撞体 + OBB/mesh 解析与未知字段拒绝、OBB 与 mesh 场景碰撞体托住下落布料、`cloth.stitches`/`cloth.attachments` 解析校验、拉布抬升与检查点续跑。