# trit-cloth

NeDO 神经布料到 TRIT 通用场景栈的适配 crate（workspace 第 44 个成员），依赖 `trit-scene`、`trit-scene-runtime`、`trit-replay`、`nedo-trit`。

## 场景组件

| 组件 | 值 | 说明 |
| --- | --- | --- |
| `cloth` | `Map` | `ClothSpec`：`res`、`side_mm`、`height_mm`、`iterations`、`dt_ns`、`gravity_mm_s2`、`pin_row` |
| `cloth.positions` | `List<Vec3i>` | 每步写出的顶点位置（mm；网格行优先 `i * res + j`，mesh/tet 按对应拓扑顺序） |
| `cloth.mesh` | `Map` | 可选 `{ vertices: List<Vec3i>, faces: List<Vec3i> }`（顶点 mm，三角形索引）；存在时表示任意三角网格布料，`cloth` 中 `res`/`side_mm`/`height_mm`/`pin_row` 被忽略 |
| `cloth.tet` | `Map` | 可选四面体可变形体 `{ vertices: List<Vec3i>, tets: List<List<Int>> }`（顶点 mm，tet 四个索引），上限 1024 个 tet；与 `cloth.mesh` 互斥，`spawn_cloth_tet` 在改场景前校验正体积/完整引用 |
| `cloth.pin_indices` | `List<Int>` | 可选显式钉住顶点索引；网格下覆盖 `j == 0` 行，mesh/tet 下是唯一定义 pins 的方式 |
| `cloth.pins` | `List<Vec3i>` | 可选钉住目标位置（mm，按 `pin_indices` 或网格行顺序）；不设置则使用 rest 位置 |
| `cloth.impulse` | `Map` | 可选一次性速度冲量：`vertex`（Int）+ `velocity_mm_s`（Vec3i），步进后自动移除 |
| `cloth.colliders` | `List<Map>` | 可选静态碰撞体（mm）：解析 SDF `sphere` / `box` / `obb` / `capsule` / `torus`（Y 轴）以及任意三角网格 `mesh` |
| `cloth.stitches` | `Map` | 可选单实体网格内缝线约束：`{ stiffness: 正数, items: [{ indices: Vec3i([i,j,k]), ratio: 0..=1 }] }`，索引三点互异且在布料顶点范围内，最多 1024 条 |
| `cloth.attachments` | `Map` | 可选静态附着弹簧：`{ stiffness: 正数, items: [{ vertex: Int, target_mm: Vec3i }] }`，顶点不重复且在范围内，`target_mm` 各轴 ≤ ±1,000,000 mm，最多 512 条 |
| `cloth.stitch_links` | `Map` | 可选跨实体缝线：`{ stiffness: (0,1], items: [{ vertex, target_entity, target_pair: [j,k], ratio }] }`，上限 512 条；每步末尾按逆质量加权把 owner 顶点投影到目标实体边 `x_j + (x_k - x_j) * ratio`，两侧位置同时修正 |
| `cloth.surface_attachments` | `Map` | 可选刚体表面绑定弹簧：`{ stiffness: 正数, items: [{ vertex, zone, body, offset_mm }] }`，上限 512 条；运行时把 `offset_mm` 用目标刚体的平移与 Q30 朝向旋到世界坐标作为 attachment 目标，不能与静态 `cloth.attachments` 同实体混用 |

碰撞体 map 字段（所有长度单位 mm，全部为正）：

- `sphere`: `kind`, `center_mm`(Vec3i), `radius_mm`(Int)
- `box`: `kind`, `center_mm`, `half_mm`(Vec3i，三轴 > 0)
- `obb`: `kind`, `center_mm`, `half_mm`(Vec3i，三轴 > 0), `orientation_q30`(4 个 Int，Q30 单位四元数 `[x,y,z,w]`)
- `capsule`: `kind`, `a_mm`, `b_mm`, `radius_mm`
- `torus`: `kind`, `center_mm`, `major_radius_mm`, `minor_radius_mm`
- `mesh`: `kind`, `vertices_mm`(List<Vec3i>，1..=512 个顶点), `faces`(List<Vec3i>，1..=1024 个三角形索引)

```rust
use trit_cloth::{ClothSpec, ClothSystem, add_cloth_system, spawn_cloth, spawn_cloth_mesh, spawn_cloth_tet};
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

// 3) 四面体可变形体（spawn_cloth_tet 先校验正体积与顶点覆盖）
let mut scene = Scene::new();
let entity = spawn_cloth_tet(&mut scene, &spec, &vertices_mm, &tets)?;
```

- `ClothSystem` 实现 `trit_scene_runtime::System`，可注册到 `Update` 阶段，由 `SceneRuntime` 固定步按 `ctx.time.delta_ns` 驱动。`step_scene_elapsed` 按每个 `ClothSpec::dt_ns` 累计时间、执行 `floor((pending + elapsed) / dt_ns)` 次求解并保留余数；单次最多 `MAX_CLOTH_SUBSTEPS = 64` 步，超出即报错且不改场景或状态。`step_scene_elapsed_with_colliders` 在每步把临时碰撞体追加到场景碰撞体之后（不写入场景/快照）；`step_scene_elapsed_with_colliders_and_attachments` 额外接收 `BTreeMap<EntityId, ClothAttachmentOverride>` 为 `cloth.surface_attachments` 实体提供运行时解析目标；`step_scene` 是强制步进一次并清空余数的入口。所有入口都先全量校验 spec / mesh / tet / pins / impulse / colliders / stitches / attachments / surface_attachments / stitch_links 与额外碰撞体，失败原子回滚。每步都会从场景重新调用 `ClothSim::set_stitches` / `set_attachments`，组件缺失即清空对应约束，因此场景文本往返与检查点恢复后约束保持生效；约束本身不进入求解器 `snapshot_text`。跨实体 `cloth.stitch_links` 在所有实体步进后执行位置级质量加权投影，并写回受影响实体的 `cloth.positions`。
- 系统 `save_state` / `load_state`（以及公开的 `state_text` / `load_state_text` / `validate_state_text`）保存每个实体的 spec、mesh/tet 拓扑、`pending_ns` 未满一步的余数与 `ClothSim` 浮点状态、历史、速度、帧号（格式 `trit-cloth-system 4`，既有 `trit-cloth-system 3` / `2` / `1` 状态仍可解析），因此 `SceneRuntime::checkpoint` / `restore_checkpoint` 可逐位恢复后续轨迹。
- 默认使用 `Network::gradient_descent(4.0)` 确定性解析负梯度优化器（不需要 NTP 权重）；需要学习优化器时用 `ClothSystem::new(Network::from_ntp_file(path)?)`。
- `record_cloth_replay` / `play_cloth_replay` 复用 `trit_replay::SceneReplayRecorder` 与 `SceneReplay::play_with`，按回放帧固定 `dt_ns` 子步；回放命令可用 `SetComponent` 编辑 `cloth.pins`、`cloth.colliders`、`cloth.stitches`、`cloth.attachments`、`cloth.surface_attachments`、`cloth.stitch_links` 或注入 `cloth.impulse`，二进制回放文件与 digest 逐帧一致。
- `trit-runtime::Runtime` 直接拥有布料：`attach_cloth(id)` / `attach_cloth_with(id, scene, system)` / `remove_cloth(id)` / `cloth_ids()` / `cloth_scene(_mut)(id)` / `cloth_system(_mut)(id)`。owned 固定步在 `WorldSet::tick` 之后按 `SceneId` 升序步进全部布料层：每层先按 `step.dt_ns` 自动子步，并把对应 `World` 中全部非代理 `Body` 与 `StaticBody` 经 `cloth_world_colliders` 派生为临时碰撞体（竖直胶囊按中心 ± 半高拆成线段端点，零半高退化为球；单位朝向 `Box` 用轴对齐 `Box`，有效 Q30 朝向的旋转盒用精确 `Obb`，朝向无效才回退 `broad_aabb` 包络；退化尺寸跳过）。布料步前向世界刚体计算法向 + Coulomb 摩擦反作用冲量，步成功后施加回世界刚体（双向耦合）；同时为目标刚体表面绑定解析世界坐标、把每个布料实体的整数 AABB 代理写入 `World` 整数 body 表（id `1<<63 | entity`、mass 0、layer `0x8000`、mask 0、asset `1<<63`，不序列化，渲染/碰撞推导跳过）。非 owned `advance_with` / `advance_with_dt` 与 `frame_with*` 逻辑分支在每个实际执行的固定步后步进已挂载布料层（使用当前 `WorldSet` 快照派生碰撞体，不 tick `WorldSet` 本身），求解器错误经 `RuntimeError::Cloth` 上报；owned 路径不会二次步进。`RuntimeCheckpoint` v2 的 `#trit-runtime-cloth` 段保存含 `pending_ns` 的 v4 求解器状态，恢复后余数、约束、表面绑定与双向耦合继续生效。布料层按场景 id 而非活跃场景步进，`remove_scene` / `with_scenes` / `remove_cloth` 会清理对应布料与派生代理。

## 限制

- 网格布料最多 512 顶点 / 1024 三角形；tet 最多 1024 个四面体；`ClothSpec::validate` 限制 `res` 2..=16、`iterations` 1..=64、`dt_ns` 1..=1e9。
- 碰撞体支持五种解析 SDF + 精确 OBB + 任意三角网格 `mesh`（scene 组件静态列表 + Runtime 从世界派生的临时列表）；网格碰撞体上限 512 顶点 / 1024 三角形，不接任意 SDF 布尔组合或 tet 碰撞体。
- 布料对世界刚体是每步一次的法向/摩擦冲量预测（含接触偏移力矩），不是连续接触流形，冲量整数化后极小值可能被 `World` 截断，无每层开关；`World` 里的代理 body 只是每步刷新的整数 AABB 派生表项（不参与刚体求解、不序列化、不渲染）。
- 布料渲染实例由 `trit-runtime::cloth_render_instances` 为每个三角面输出一个定向薄盒（1 mm 法向厚度），不是带 UV/索引的完整网格渲染实例；`trit-swrast` 已支持实例旋转投影。
- `cloth.stitches` 仅在单个实体网格内弹簧约束；跨实体缝合用 `cloth.stitch_links`，它是步后位置级逆质量投影、不改速度、无断裂；`cloth.attachments` 只支持静态世界坐标目标，`cloth.surface_attachments` 绑定到 target body 的刚体局部点（平移 + Q30 朝向），不是可变形三角形重心绑定。
- `cloth.positions` 是毫米量化观测/存档输出，不是浮点权威状态；精确续跑依赖 `ClothSystem` 检查点状态或确定性回放。
- 非 NTP 的解析优化器只保证可复现，不等价于训练好的 NeDO 权重质量。

## 测试

```bash
cargo test -p trit-cloth --offline   # 19 passed (7 unit + 12 integration)
```

覆盖：方形/网格/tet 布料场景文本往返与步进一致、网格 + SDF/OBB/mesh 碰撞体检查点逐位续跑、tet 状态 v4 与检查点续跑、`SceneRuntime` 固定步按 `dt_ns` 自动子步且检查点携带 `pending` 余数、子步上限与非法额外碰撞体原子拒绝、v2 无 pending 状态兼容载入、含 pin/impulse/stitches 命令的回放二进制与 digest 一致、非法 mesh/tet/collider/spec/impulse 被拒绝且不修改场景、四种解析碰撞体 + OBB/mesh 解析与未知字段拒绝、OBB 与 mesh 场景碰撞体托住下落布料、`cloth.stitches`/`cloth.attachments`/`cloth.stitch_links`/`cloth.surface_attachments` 解析校验、拉布抬升与跨实体双向拉动、表面绑定 override 必填与检查点续跑。
