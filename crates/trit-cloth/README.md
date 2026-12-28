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
| `cloth.colliders` | `List<Map>` | 可选静态解析 SDF 碰撞体（mm）：`sphere` / `box` / `capsule` / `torus`（Y 轴） |

碰撞体 map 字段（所有长度单位 mm，全部为正）：

- `sphere`: `kind`, `center_mm`(Vec3i), `radius_mm`(Int)
- `box`: `kind`, `center_mm`, `half_mm`(Vec3i，三轴 > 0)
- `capsule`: `kind`, `a_mm`, `b_mm`, `radius_mm`
- `torus`: `kind`, `center_mm`, `major_radius_mm`, `minor_radius_mm`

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

- `ClothSystem` 实现 `trit_scene_runtime::System`，可注册到 `Update` 阶段；`step_scene` 先全量校验 spec / mesh / pins / impulse / colliders 与待重建模拟，失败不改场景或 sim。
- 系统 `save_state` / `load_state`（以及公开的 `state_text` / `load_state_text` / `validate_state_text`）保存每个实体的 spec、mesh 拓扑（`trit-cloth-system 2`）与 `ClothSim` 浮点状态、历史、速度、帧号，因此 `SceneRuntime::checkpoint` / `restore_checkpoint` 可逐位恢复后续轨迹；旧 `trit-cloth-system 1` 网格状态仍可解析。
- 默认使用 `Network::gradient_descent(4.0)` 确定性解析负梯度优化器（不需要 NTP 权重）；需要学习优化器时用 `ClothSystem::new(Network::from_ntp_file(path)?)`。
- `record_cloth_replay` / `play_cloth_replay` 复用 `trit_replay::SceneReplayRecorder` 与 `SceneReplay::play_with`；回放命令可用 `SetComponent` 编辑 `cloth.pins`、`cloth.colliders` 或注入 `cloth.impulse`，二进制回放文件与 digest 逐帧一致。
- `trit-runtime::Runtime` 直接拥有布料：`attach_cloth(id)` / `attach_cloth_with(id, scene, system)` / `remove_cloth(id)` / `cloth_ids()` / `cloth_scene(_mut)(id)` / `cloth_system(_mut)(id)`。每个 owned 固定步在 `WorldSet::tick` 之后按 `SceneId` 升序步进全部布料层；`RuntimeCheckpoint` v2 会在 `#trit-runtime-cloth` 段保存布料场景与求解器状态，恢复后逐位续跑（`RuntimeError::Cloth` 上报失败）。布料层按场景 id 而非活跃场景步进，`remove_scene` / `with_scenes` 会清理对应布料。

## 限制

- 网格布料最多 512 顶点 / 1024 三角形；`dt_ns` 与 `Runtime` 固定步长应保持一致，Runtime 每固定步只调用一次 `step_scene`，不会按 `dt_ns` 自动细分。
- 碰撞体仅四种静态解析 SDF，且不进入 `ClothSystem` 状态快照（由场景组件持有并在每步重建）；尚未接动态刚体、OBJ 网格碰撞、tet 可变形体、多层缝线/attachment 到场景组件，也没有布料渲染实例输出。
- `cloth.positions` 是毫米量化观测/存档输出，不是浮点权威状态；精确续跑依赖 `ClothSystem` 检查点状态或确定性回放。
- 非 NTP 的解析优化器只保证可复现，不等价于训练好的 NeDO 权重质量。

## 测试

```powershell
cargo test -p trit-cloth --offline   # 8 passed (2 unit + 6 integration)
```

覆盖：方形/网格布料场景文本往返与步进一致、网格 + SDF 碰撞体检查点逐位续跑、`SceneRuntime` 调度与失败原子回滚、含 pin 提升与冲量命令的回放二进制/digest 一致、非法 mesh/collider/spec/impulse 被拒绝且不修改场景、四种解析碰撞体解析与未知字段拒绝。