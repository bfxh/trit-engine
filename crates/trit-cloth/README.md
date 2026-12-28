# trit-cloth

NeDO 神经布料到 TRIT 通用场景栈的适配 crate（workspace 第 44 个成员），依赖 `trit-scene`、`trit-scene-runtime`、`trit-replay`、`nedo-trit`。

## 场景组件

| 组件 | 值 | 说明 |
| --- | --- | --- |
| `cloth` | `Map` | `ClothSpec`：`res`、`side_mm`、`height_mm`、`iterations`、`dt_ns`、`gravity_mm_s2`、`pin_row` |
| `cloth.positions` | `List<Vec3i>` | 每步写出的顶点位置（mm，行优先 `i * res + j`） |
| `cloth.pins` | `List<Vec3i>` | 可选；`j == 0` 钉住行的目标位置（mm，按行顺序）；不设置则使用初始位置 |
| `cloth.impulse` | `Map` | 可选一次性速度冲量：`vertex`（Int）+ `velocity_mm_s`（Vec3i），步进后自动移除 |

```rust
use trit_cloth::{ClothSpec, ClothSystem, add_cloth_system, spawn_cloth};
use trit_scene::Scene;
use trit_scene_runtime::SceneRuntime;

let spec = ClothSpec::default();
let mut scene = Scene::new();
let entity = spawn_cloth(&mut scene, &spec)?;
let mut runtime = SceneRuntime::new(scene, spec.dt_ns)?;
add_cloth_system(&mut runtime, ClothSystem::default())?;
runtime.step()?;
```

- `ClothSystem` 实现 `trit_scene_runtime::System`，可注册到 `Update` 阶段；`step_scene` 先全量校验 spec / pins / impulse 与待重建模拟，失败不改场景或 sim。
- 系统 `save_state` / `load_state` 保存每个实体的 spec 与 `ClothSim` 浮点状态、历史、速度、帧号，因此 `SceneRuntime::checkpoint` / `restore_checkpoint` 可逐位恢复后续轨迹。
- 默认使用 `Network::gradient_descent(4.0)` 确定性解析负梯度优化器（不需要 NTP 权重）；需要学习优化器时用 `ClothSystem::new(Network::from_ntp_file(path)?)`。
- `record_cloth_replay` / `play_cloth_replay` 复用 `trit_replay::SceneReplayRecorder` 与 `SceneReplay::play_with`；回放命令可用 `SetComponent` 编辑 `cloth.pins` 或注入 `cloth.impulse`，二进制回放文件与 digest 逐帧一致。

## 限制

- 目前只支持 `res × res` 方形网格（`res <= 16`）、`j == 0` 钉住行与空碰撞体；任意三角网格资产、SDF/体碰撞与 tet 可变形体尚未包进场景组件。
- `cloth.positions` 是毫米量化观测/存档输出，不是浮点权威状态；精确续跑依赖 `ClothSystem` 的检查点状态或确定性回放。
- `trit-runtime::Runtime` 的整数 `WorldSet` 没有直接持有布料；可在其固定步 `simulate` 回调里调用独立 `SceneRuntime::step()`，或在应用层直接使用 `SceneRuntime`。
- 非 NTP 的解析优化器只保证可复现，不等价于训练好的 NeDO 权重质量。

## 测试

```powershell
cargo test -p trit-cloth --offline   # 4 passed
```

集成测试覆盖：场景文本往返后步进结果与规范文本一致、`SceneRuntime` 调度及检查点恢复、含 pin 提升与速度冲量命令的回放二进制往返/digest 一致、非法 spec/impulse 被拒绝且不修改场景。