# nedo-trit

纯 Rust 的 NeDO 神经布料推理/物理 rollout（`trit-engine` workspace 成员 `crates/nedo-trit`），只依赖本地 `trit-rig`，不调用 Python / PyTorch / Warp / CUDA。

- 不再依赖旧仓 `C:\Users\lbx13\trit\crates\trit-core`：NTP 线格式所需的 5-trit/byte 打包/严格解码已内置于 `src/pack.rs`（行为与原 `trit-core::pack` 一致，并带独立单测）。
- 蒙皮体 `SkinnedBody` 已改为消费 `trit-rig`：自动生成骨架、测地教师权重 + 本地神经细化，每顶点最多 4 个影响、Q16 权重转 f32；`auto_rig_with_min_joints` 保证直管/长骨也有中间弯曲关节；`trit-rig` 拒绝退化网格时才回退旧的按轴均匀绑骨。`pose` 已从 LBS 换成双四元数蒙皮（DQS），大扭转下保持骨长刚性。
- 已库化：`src/lib.rs` 为库入口、`main.rs` 仅调用 `run_cli()`；`api.rs` 提供 `Network` / `ClothOptions` / `ClothSim` / `ClothCollider` / `grid_cloth_mesh` / `grid_pin_row`，并支持 `ClothSim::new_tet`（四面体网格、密度 1000 kg/m³ 与 NeDO `mu`/`lam` 换算）、`velocities` / `vertex_masses` / `faces`（tet 返回边界三角形）/ `is_tet` / `validate_tet_topology`、`project_vertex_positions`（步后位置投影，用于跨实体约束）、`set_colliders`（`Sphere` / `Box` / `Obb` / `Capsule` / `Torus` 解析 SDF 与任意三角网格 `Mesh`，可混合，空切片清除；上限 512 顶点 / 1024 三角形）、`ClothCollider::from_obj(text)` 严格 OBJ 文本解析、公开的 `ClothCollider::validate`（供场景适配层在改状态前校验）、`set_stitches(&[[usize; 3]], &[f32], f32)` 与 `set_attachments(&[usize], &[[f32; 3]], f32)` 约束配置（严格校验索引/比例/目标/刚度，空切片清除；约束属于求解器配置，不写入 `snapshot_text`，由场景适配层每步重新应用）与 `snapshot_text` / `restore_snapshot_text` 供场景检查点精确恢复。无 NTP 权重时可用 `Network::gradient_descent(gain)` 作为确定性解析负梯度优化器。场景/回放适配见 `crates/trit-cloth`，`trit-runtime` 已可直接挂载并步进布料层。

## 能力

- NTP 权重打包 / 解包（`3-trit`、`4-trit`，5 trits/byte 压缩）与纯 Rust 网络前向（`infer.rs`）。
  - `forward_components` 支持 `scale_scope = component`：按连通分量池化 hidden、逐分量过 `scale_head`，每顶点使用所属分量的 `log_scale`。
- 三角布料 rollout（`rollout.rs`）：
  - 三角网格模型构建（拉伸、弯曲 hinge、顶点质量、Solver 邻接图、ring 过滤）
  - 13 项解析能量与梯度：惯性 / 重力 / 拉伸 / 弯曲 / 静态体接触与摩擦 / 布料 VT+EE 自接触与摩擦 / stitch / attachment / tet 弹性 / 可变形体 target spring / 可变形体膜规则化
  - VT / EE 接触检测、ring 拓扑过滤、DAT 分隔平面裁剪与 refresh
  - 自适应 predict、网络迭代、`soft_clip` 特征、`log_scale` 更新、跨 step history 与接触快照复用
  - pins 约束：支持 `Control` 动态目标（`step_control`）、`prescribe_pins` 位置级运动学钉扎，以及 `twist` 双排反向旋转驱动
  - stitches（NeDO 动态比例约束）与 attachment（静态目标 / 动态 override / 绑定移动表面）
  - 四面体（tet）网格：NeDO stable neo-Hookean 弹性、边界三角面/边与邻接图构建，tet 场景独立求解路径
  - 静态碰撞体：
    - icosphere 与地面盒
    - 解析 SDF 体：`sphere` / `box` / `obb`（Q30 四元数朝向）/ `torus` / `capsule`，直接返回最近点 / 法向 / 有符号距离
    - 任意 OBJ/三角网格（`parse_obj_checked` 严格校验非有限坐标与越界索引，`parse_obj` 保持旧 panic 语义；支持多边形扇形三角化与负索引；闭合网格用射线奇偶判内外，开放网格保留法向符号）
  - 多 component 独立 `scale_scope`：连通分量由面边 / tet 图边计算，网络特征 RMS 与更新尺度按分量独立。
  - 广相加速：均匀网格空间哈希（`detect_contacts_grid`），按半径扩张 AABB 插入单元格，超大跨度图元自动落入 fallback 列表；`broad_phase=false` 可切回暴力遍历，测试验证结果集合一致。
- 耦合场景（`rollout_extra.rs`）：
  - 可变形体（deformable body）：布料下落压在软体上，软体带 target spring + membrane/laplacian 规则化，由网络求解更新
  - 关节/动画体（joint body）：body 按动画目标运动并推动布料，无 body 弹性能，clamp 到目标
  - tet 可变形体 / tet 关节体组合：`CoupledScene::new_tet` 将 tet 弹性并入组合能量（terms[10]），body 由四面体网格驱动
  - 骨骼蒙皮体（`rollout_bodies.rs`）：`SkinnedBody` 支持程序化闭合管 `tube_x`、任意网格 `auto_rig(axis, bone_count)` 经 `trit-rig` 自动绑骨（每顶点最多 4 影响、`min_joints` 长骨细分）；`pose` 按局部旋转 / 平移做双四元数蒙皮（DQS）
  - 表面动态 attachment：`SurfaceAttachment` 将顶点绑定到 body 三角形的重心坐标 + 局部帧偏移，每次迭代用当前 body 顶点重新求目标
  - 合并 cloth+body 网格做跨体 VT/EE 检测并剔除 body 自接触；支持布料 pins（含动态 `Control` 目标与 `prescribe_pins`）、stitches 与动态 attachment 目标；闭合网格的穿透指标用射线奇偶判符号，避免弯曲 LBS 网格上的假阳性

## 用法

```powershell
Set-Location 'C:\Users\lbx13\Doubao\chats\2026-12-01\new-chat-12\30-engine\code'
$env:CARGO_TARGET_DIR = 'D:\cargo-target\trit-engine-133'
cargo test -p nedo-trit --offline   # 29 passed（含 trit-rig 蒙皮体、DQS、snapshot、tet API、OBB/网格碰撞体、stitches/attachment 约束、位置投影与 pack 单测）
cargo build --release -p nedo-trit --offline

$exe = 'D:\cargo-target\trit-engine-133\release\nedo-trit.exe'
$ntp = 'C:\Users\lbx13\tmp\nedo_2026-12-05_4trit.ntp'

# 单层布料
& $exe rollout $ntp --frames 120 --res 9 --iterations 30 --print-every 30

# 双层布料 + 缝线 + 附着
& $exe rollout $ntp --frames 70 --res 9 --layers 2 --layer-gap 0.003 --iterations 20 --stitches --attach

# pins：固定 j == 0 一列顶点；--prescribe-pins 额外做位置级钉扎
& $exe rollout $ntp --frames 10 --res 6 --side 0.2 --height 0.03 --pins --prescribe-pins

# 动态扭转：左右两排反向旋转 pin，速度由 --twist-rate 控制（默认 1.5）
& $exe rollout $ntp --scene twist --res 11 --frames 20 --twist-rate 1.5

# 可变形体 / 动画体
& $exe rollout $ntp --scene deform --frames 48 --res 6 --side 0.3 --height 0.02 --iterations 10
& $exe rollout $ntp --scene joint  --frames 40 --res 6 --side 0.3 --height 0.02 --iterations 10

# tet 可变形体 / tet 关节组合
& $exe rollout $ntp --scene tet_deform --res 7 --frames 90 --iterations 10 --print-every 30
& $exe rollout $ntp --scene tet_joint  --res 9 --frames 30 --iterations 10

# SDF 布料场景（sphere / box / torus / capsule）
& $exe rollout $ntp --scene sdf --sdf-shape torus --frames 60 --res 9 --iterations 20

# 任意 OBJ 网格碰撞体
& $exe rollout $ntp --scene obj --body-obj C:\path\body.obj --frames 60 --res 9

# 骨骼蒙皮体 + 表面绑定 attachment（可选 --body-obj 自动 rig）
& $exe rollout $ntp --scene skinned --frames 12 --attach-body
& $exe rollout $ntp --scene skinned --body-obj C:\path\arm.obj --frames 60

# 多连通分量独立缩放（例如两层不连接布料）
& $exe rollout $ntp --scene cloth --layers 2 --scale-scope component --frames 10

# 关闭网格广相，退回暴力接触检测
& $exe rollout $ntp --scene cloth --frames 10 --no-broadphase

# tet 网格落地面（需较高地面接触刚度）
& $exe rollout $ntp --scene tet --frames 40 --res 4 --iterations 15 --dt 0.004 --body-stiffness 500000 --print-every 10
```

`--no-dat` 关闭 DAT；`--scale-scope global|component` 选择尺度范围；`--no-broadphase` 关闭网格广相；`--sdf-shape sphere|box|torus|capsule` 选择 SDF 形状；`--body-obj <file.obj>` 给 `obj` / `skinned` 场景提供网格；`--attach-body` 把布料中心行绑定到耦合场景 body 表面；`--prescribe-pins` / `--twist-rate` 控制动态 pin；`--pins` / `--stitches` / `--attach` / `--body-stiffness` / `--body-radius` / `--scene cloth|tet|deform|joint|tet_deform|tet_joint|sdf|obj|skinned|twist` 见 `src/rollout.rs` 的 `SceneArgs`。

## 验证结果（4-trit NTP）

- 质量门：`cargo test -p nedo-trit --offline` 29 passed（含 `pack` 线格式、`SkinnedBody` 消费 `trit-rig`、DQS、snapshot、`new_tet` 下落/快照/坏拓扑拒绝、`ClothCollider` 落箱后清除碰撞体再下落、OBB SDF 朝向与 OBJ/网格碰撞下单测、`set_stitches`/`set_attachments` 校验、`project_vertex_positions` 与拉布/抬升行为）；`cargo clippy -p nedo-trit --all-targets --offline -- -D warnings` 与 `cargo fmt -p nedo-trit --check` 通过。
- 梯度自测：布料能量（elastic / 含 body / 含自接触）、tet 弹性、stitch + attachment、耦合场景（含跨体接触与 body target/membrane）、tet body 弹性、SDF / OBJ / skinned 基础行为、表面 attachment 跟随、组件特征独立缩放、广相等价性、动态 pin / attachment 控制均通过。
- pins：10 帧 `pins count=6 max_drift_mm=0.000000`。
- stitches + attach（2 层）：`stitch=9.848e-4`、`attachment=1.274e-3` 非零，0 穿模。
- 双层 + stitches + `--pins --prescribe-pins`（10 帧）：`pins count=22 max_drift_mm=0.000000`，0 穿模。
- deform：48 帧 `body_max_depth_mm=0.000`、`penetrating_verts=0`，软体被压动（`body_rms` 峰值约 0.095 mm），0 穿模。
- joint：40 帧 `body_rms_mm=40.000`，0 穿模，布料接触与摩擦项生效。
- tet：40 帧 `dt=0.004 --body-stiffness 500000`：`body_max_depth_mm=0.000`、`penetrating_verts=0`，落地反弹、`tet_elasticity=1.468` 非零；默认 `body-stiffness=1000` 时 tet 会压入地面约 11 mm，需要调高刚度或减小 dt。
- 单层 120 帧：`body_max_depth_mm=0.000`、`penetrating_verts=0`、`min_gap_mm=1.489`、`edge_max=1.046`。
- 双层 70 帧：`body_max_depth_mm=0.000`、`penetrating_verts=0`、`min_gap_mm=0.904`、`edge_max=1.459`。
- SDF torus（60 帧，res 9，iterations 20）：`penetrating_verts=0`、`min_gap_mm=1.412`、`edge_max=1.066`；sphere / box / capsule 6 帧均 0 穿模。
- OBJ 四面体（12 帧，临时 OBJ）：`penetrating_verts=0`、`min_gap_mm=51.498`。
- skinned（12 帧，`--attach-body`）：`penetrating_verts=0`、`min_gap_mm=71.754`、`edge_max=1.122`、`attachments: count=11 stiffness=50.0 body_bound=true`；不带绑定时 12 帧 `min_gap_mm=76.367`、`body_rms_mm=66.457`、0 穿模。
- twist（res 11，20 帧，`--twist-rate 1.5`）：`pins: count=22 max_drift_mm=0.000000 dynamic=true`，0 穿模，`edge_max=1.107`。
- tet_deform（res 7，iterations 10，90 帧）：布料落到 tet 块上，`penetrating_verts=0`、`min_gap_mm=2.553`、`edge_max=1.087`、`cloth_contact=6.494e-4`、`tet_elasticity=1.046e-6`。
- tet_joint（res 9，iterations 10，30 帧）：`body_rms_mm=40.000`，0 穿模，`min_gap_mm=129.343`。
- 多 component `scale_scope=component`（2 层，10 帧）：`components=2`，求解与逐分量缩放正常，0 穿模；`global` 同场景对照结果一致（当前小型 NTP 的 scale 控制器输出近似相同）。

## 范围说明

- 已覆盖：三角织物、四面体网格、SDF 解析体、任意 OBJ 体、骨骼蒙皮体、tet 可变形体 / 关节体、动态 pins（含 twist）、动态 / 表面绑定 attachment、组件级 `scale_scope`、均匀网格广相。
- 纯推理 / rollout：不包含训练反向传播与 CUDA 内核。
- `SkinnedBody` 由 `trit-rig` 生成拓扑骨架（4 影响 Q16 权重），`pose` 已改为双四元数蒙皮（DQS）；`SkinnedBody::auto_rig` 保留旧的轴对齐均匀绑骨作为退化网格回退路径。
- SDF 仅五种解析基元（Sphere / Box / Obb / Capsule / Torus），不支持布尔组合或任意 SDF 文件；任意网格碰撞体走三角网格最近点 + 闭合网格奇偶内外判定，公开 API 仅接收 OBJ 文本（`from_obj`），文件读取由调用方负责。
- `ClothSim::set_stitches` / `set_attachments` 本身仍是单 mesh 索引与静态目标配置；跨实体缝线（`cloth.stitch_links`）、tet 场景组件（`cloth.tet`）与世界刚体局部点表面绑定（`cloth.surface_attachments`）已由 `trit-cloth` + `trit-runtime` 接入场景组件与检查点；逐子步动态 pin/twist 控制仍只在 rollout CLI / `Control` 路径，未组件化。