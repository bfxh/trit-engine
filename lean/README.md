# Lean 模型

本目录只验证 M0 内核的**代数骨架**，不复制 Rust 实现。

## 已验证

- `Vec3.add` 结合律、零元；
- `Xform.compose` 结合律；
- `Xform` 与逆变换组合回到零；
- 嵌套 `Zone` 的 `child` 深度严格大于父深度；
- 帧树变更（第 105 轮内核加固，`TritEngine/Frame.lean`）：
  - `Xform.rebase_preserves_child`：原点平移 `delta`、直接子帧补偿 `-delta`，子帧世界平移不变；
  - `Xform.rebase_preserves_subtree`：直接子帧以下的整棵子树世界变换不变；
  - `Xform.reparent_keep_world`：`parent ∘ (parent⁻¹ ∘ world) = world`（`keep_world = true` 的重新挂父）；
- 定点舍入与整数边界（第 105 轮内核加固，`TritEngine/Rounding.lean`）：
  - `roundToMm_error_le_half`：单次舍入的误差 ≤ 半毫米（128 个 1/256 mm 单位）；
  - `roundToMm_exact_whole_mm`：整毫米输入舍入后无漂移；
  - `roundToMm_whole_add_small`：偏离恰好半毫米时，加整毫米与舍入可交换；
  - `roundToMm_tie_not_translation_invariant`：恰好半毫米处「五入远离零」不平移不变（+0.5 → 1，−0.5 → −1）；
  - `per_level_rounding_drifts`：逐级舍入会漂移（两个半毫米分别舍入成 2 mm，合并舍入是 1 mm）——单次舍入的直接理由；
  - `i64_min_is_in_range` / `i64_max_is_in_range` / `two_pow_63_is_out_of_range`：`round_to_i64` 的半开区间 `[-2^63, 2^63)`，`2^63`（即 `i64::MAX as f64` 的值）被拒绝而不是饱和。

- 力场内核（第 108 轮，`TritEngine/FieldKernel.lean`，对应 `crates/trit-physics/src/field.rs`）：
  - `drag_step_blend`：半隐式风阻一步 `v' = v + dt·k(u−v)/(1+k·dt)` 等于凸组合 `(1−s)·v + s·u`，其中 `s = dt·k/(1+dt·k)`；
  - `drag_weight_bounds` / `drag_step_bounds`：`s ∈ [0,1]`，一步后的速度仍落在 `[v, u]` 区间内（不会冲过风速）；
  - `drag_gap_factor` / `drag_gap_factor_bounds` / `drag_closes_gap`：速度差按 `1/(1+k·dt) ∈ [0,1]` 收缩；
  - `drag_zero_coeff` / `drag_no_change_at_wind`：阻力为 0 是恒等；已经在风速上的物体不再被推动；
  - 软化重力、浮力、风场的公式与界见 `Gravity.lean` / `NsWind.lean`（`softGrav_norm_bound`、`clamp_vec_bounds`、`buoyancy_restoring_direction`、`wind_at_component_bounds` 等），Rust 采样器的单测按这些界逐条断言。

- 整数力场内核（第 110 轮，`TritEngine/IntegerFields.lean`，对应 `crates/trit-world/src/fields/`）：
  - 风阻：`iDragWeight_bounds`（权重 `k·dt/(1+k·dt) ∈ [0,1]`，`num = drag_micro_s·dt_ns`，`DRAG_DEN = 10^15`）、`iDragStep_between`（四舍五入到整数后一步仍落在 `[min(u,v), max(u,v)]`，不冲过风速）、`iDragStep_gap_shrinks`（速度差 natAbs 不增）、`iDragStep_zero_drag` / `iDragStep_at_wind`；
  - 浮力与加速度积分：`tdiv_sign` / `tdiv_abs_le`（Rust 向零截断除法的符号与幅值界）、`iBuoyancy_restoring`（`N² ≥ 0` 时向参考高度恢复的符号）、`iBuoyancy_magnitude`（`|a_y| ≤ |N²·dy|`，省略了 `10^6` 分母前的精确界）、`iIntegrateAccel_sign`（`a·dt/10^9` 同号且不超过 `a·dt`）、`clampAccel_bounds`（`±max_accel` 夹取）；
  - 点重力：`gravity_integer_component_error`（Plummer 分量取整误差 ≤ 1/2 mm/s²）、`gravity_integer_clamped_bound`（夹取后界）；
  - Q30 风场：`fromQ30_error`（取整误差 ≤ 1/2 LSB）、`fromQ30_round_trip`（整数→Q30→整数无损）、`q30Mul_error`（乘法误差 ≤ 1/2 LSB）、`ceilQ30_spec`（`wind_bound_x_mm_s` / `wind_bound_y_mm_s` 的向上取整覆盖 Q30 值且为最小 2^30 倍数）、`q30Clamp01_bounds` / `q30ClampUnit_bounds`、`wind_assembly_bounds`（在预阵风界上叠加阵风项仍落在 `windBoundX` / `windBoundY` 内，对应 `WindField::wind_at` 的整数装配）。

- 关节内核（第 111 轮，`TritEngine/JointKernel.lean`，对应 `crates/trit-world/src/joints.rs`）：
  - 位置投影（`Distance` / `Hinge` 共用）：`joint_projection_closes_gap`（质量加权投影后间距恰好等于 `rest`）、`joint_hinge_closes_gap`（`rest = 0` 时两端锚点重合）、`joint_projection_com`（投影前后 `ma·pa + mb·pb` 不变，质心不动）、`joint_projection_fixed_a` / `joint_projection_fixed_b`（一端 `mass = 0` 固定时权重 `0/1` 或 `1/0`，只移动可动体且间距仍为 `rest`）；
  - 速度投影：`joint_velocity_zero`（沿约束轴相对速度归零）、`joint_velocity_momentum`（沿轴动量 `ma·va + mb·vb` 守恒）；
  - 弹簧（`F = k·extension − c·vrel`）：`spring_zero_at_rest`（静止在 rest 长度时无冲量）、`spring_stretched_pulls_together`（拉伸时张力为正，a 被拉向 b）、`spring_compressed_pushes_apart`（压缩时张力为负，两体被推开）、`spring_damping_opposes_approach`（rest 长度下靠近时阻尼给负张力）、`spring_momentum_preserved`（等大反向冲量按质量除后总动量不变）。
  - 未建模：`isqrt` 精确性、`i128` 截断与饱和（由 Rust 单测断言整数界）。

- 接触求解器内核（第 113 轮，`TritEngine/ContactKernel.lean`，对应 `crates/trit-physics/src/world/solver.rs`）：
  - Split-impulse 位置修正（精确有理数模型）：`split_push_lands_at_slop`（`0 ≤ c ≤ 1` 时推力后的穿透落在 `[slop, pen]`，不过冲不加深）、`split_push_zero_at_slop`（`pen = slop` 时推力为零）、`split_push_com`（按逆质量 `ia/ib` 分配冲量，质量加权中心 `xa/ia + xb/ib` 不变）、`split_push_fixed_a` / `split_push_fixed_b`（一端逆质量为零时该端不动，另一端恰好移动 `excess·correction`）；
  - 速度求解：`normal_impulse_nonneg`（`max(0, old+lambda)` 非负）、`normal_impulse_positive`（已非负时夹取不改变值）、`warm_tangent_within_cone`（warm start 重放的摩擦冲量夹在 `[-μ·jn, μ·jn]` 内）、`restitution_bias_nonneg`（撞击速度超过阈值时恢复偏置 `-e·vn0 ≥ 0`）。
  - 未建模：四元数角项、`f64` 舍入与 `effective_mass` 的 `1e-12` 下限（由 Rust 单测断言）。
以上定理都在各自文件末尾 `#print axioms` 自检，只依赖 `propext` / `Classical.choice` / `Quot.sound`（或零公理），没有 `sorry`。

## 未验证

- 四元数旋转（Lean 模型只做平移）、浮点 `f64` 舍入到 `i64` 的实际位级行为；
- AABB 包含、体积饱和；
- `ZoneGraph` 的 ID 分配、错误路径；
- 网络权威、复制、持久化。

这些由 `crates/trit-kernel` 的 Rust 单测覆盖。Lean 证明与 Rust 测试是互补关系，不用 Lean 证明替代行为测试。

## 构建

```powershell
$env:Path = "C:\Users\<you>\.elan\bin;" + $env:Path
Push-Location .
lake build
Pop-Location
```

工具链见 `lean-toolchain`。