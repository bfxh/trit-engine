# trit-rig

纯 Rust、零第三方依赖的本地自动绑骨与蒙皮 crate：输入静态三角网格，输出带父级关系的整数毫米骨架、每顶点最多 4 个影响且 Q16 归一化的蒙皮权重，以及可选的端侧微型神经网络权重细化报告。

## 用法

```rust
use trit_rig::{auto_rig, AutoRigOptions, Mesh};

let mesh = Mesh::box_mesh([0.0; 3], [1000.0; 3]);
let result = auto_rig(&mesh, &AutoRigOptions::default()).expect("auto rig");
println!("{} joints / {} bones", result.skeleton.joint_count(), result.skeleton.bone_count());
println!("loss {:.4} -> {:.4}", result.report.skin.loss_before, result.report.skin.loss_after);
```

也可以直接对已有骨架调 `skin_mesh`，或单独使用 `LocalSkinNet`。需要简单直管/长条至少得到若干弯曲关节时调用 `auto_rig_with_min_joints(&mesh, &options, min_joints)`（或对现有骨架调 `Skeleton::subdivide_long_bones(min_joints)`）；`auto_rig` 等价于 `min_joints = 2`，不改变既有调用方。

## 管线

1. **体素域（`voxel.rs`）**：按最长包围盒轴的分辨率（`8..=48`，默认 24）体素化；点到三角形距离标表面体素；从边界 6 邻域洪泛区分外部与内部；封闭网格使用 `surface ∪ interior`，过薄/开放网格自动退回表面域。
2. **无模板骨架（`skeleton.rs`）**：内部最厚种子 → 在实体域做 26 邻域整数代价 Dijkstra，迭代选离当前树最远的若干站点（最多 12 个，受 `max_joints` 约束）→ 树内最短路连接 → 度 2 链收缩为骨，分支点作为关节 → 最高度分支点 BFS 定根 → 若超过 `max_joints`，反复裁剪最短叶骨 → 关节重命名为 `joint_0..`。
3. **测地体素蒙皮（`skin.rs`）**：每根骨在实体体素上多源 Dijkstra，按 Geodesic Voxel Binding 的逆距离衰减生成教师概率；沿网格边做 Jacobi Laplacian 平滑（默认 2 轮）；最多保留 4 个影响并量化到 Q16 总和 `65535`。
4. **端侧神经细化（`neural.rs`）**：每资产训练一个 `(2*bones+3) -> hidden(默认 8) -> bones` 的 tanh MLP，输入是每根骨两档测地距离指数特征 `exp(-4*dn)`、`exp(-16*dn)` 加归一化顶点坐标 xyz；用教师概率作为 softmax 目标，xorshift 确定性初始化，纯 Rust SGD + weight decay（默认 24 epochs、lr 0.08）。不使用外部 ML 运行时，也不下载模型。

## 实测（`examples/auto_rig_demo.rs`）

T 形封闭网格：930 顶点 / 1856 三角形，体素 `[23, 24, 8]`、cell 65 mm、内部体素 96；输出 10 关节 / 9 骨；神经细化开启（24 epochs）时蒸馏 loss `0.03486 -> 0.00417`（约 -88%）；debug 构建单次 `auto_rig` 约 161.8 ms（含两次体素化，release 未测量）。

```powershell
cargo run -p trit-rig --example auto_rig_demo --offline
cargo test -p trit-rig --offline
```

集成测试 `tests/auto_rig.rs` 10 项：立方体自动绑骨与权重归一化、T 形分支骨架、左右臂权重分离与平滑、四点影响上限、开放曲面体素回退、退化输入/选项错误、非法骨架拒绝、玩具网络训练降 loss、神经细化降 loss 且确定性、直链/长条盒长骨细分到指定关节数。

## 已知限制

- 骨架提取是几何中线启发式，不保证人体语义（没有左右/手/脚命名、对称性、模板适配）；粗体素下薄壳会退回表面域，可能少分支。`max_joints` 超过 12 个站点预算时不会继续细分，只保证输出不超过上限。
- 神经细化是每资产的小 MLP 蒸馏，只学测地教师；没有跨资产预训练权重、GPU 批处理或持久化模型格式。
- 权重与骨架只在内存结构中，尚未序列化到场景/资产格式，也未接入 `trit-anim`、导入器或编辑器。
- `auto_rig` 为了出报告体素化一次，`skin_mesh` 内部又体素化一次；大网格应合并两次体素化或缓存体素域。
- 无 tetrahedral / 四面体变形体、关节约束、骨骼碰撞或布料蒙皮。

## 调研背景

见当前工作目录文档 `01-自动绑骨与蒙皮调研与方案.md`：包括 Pinocchio、Bone Glow、Geodesic Voxel Binding、RigNet、RigAnything、UniRig、MagicArticulate、Anymate、SkinTokens 与 2026 neural skinning 先验工作的对比与后续路线。