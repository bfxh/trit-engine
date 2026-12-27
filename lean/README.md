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
  - 断裂阈值与连接体过滤（第 121 轮）：`reduced_mass_symmetric`（两动态体约化质量 `ma·mb/(ma+mb)` 对两端对称）、`joint_load_zero_when_static`（零相对速度且零位置误差时载荷为零）、`break_strictly_above_iff`（`exceedsBreak` 即严格 `limit < load`）、`break_at_threshold_false`（恰好等于阈值不断裂）、`break_zero_limit_of_pos`（正载荷会击穿零阈值）、`pair_ordered_symmetric`（`(min, max)` 连接体对键与参数顺序无关，对应 `ignored_pairs` 的对称查询）。
  - 铰链限位与马达（第 122 轮）：`motor_impulse_reaches_target`（未限幅马达冲量 `(target−w)·Q30/k` 把相对角速度精确推到目标）、`clamp_impulse_within_cap` / `clamp_impulse_eq_self_of_within`（对称夹取后冲量仍落在 `[-cap, cap]`，范围内保持不变）、`hinge_angular_momentum_preserved`（两端等大反向角冲量按惯性除后 `Ia·wa + Ib·wb` 守恒）、`lower_limit_impulse_nonneg` / `upper_limit_impulse_nonpos`（下限冲量非负、上限冲量非正，单边只推不拉）、`lower_limit_sets_separating_spin` / `upper_limit_sets_separating_spin`（零相对角速度且 bias 非负时，下限/上限分别把相对角速度设为 `+bias` / `−bias`）、`limit_bias_nonneg`（非负穿透、正分母/时间步与非负上限的 Baumgarte bias 非负）、`angular_budget_zero_when_exhausted` / `angular_budget_positive_remaining`（负载达到断裂预算时剩余角冲量额度归零，未达到时等于 `budget − load`）。
  - 未建模：`isqrt` 精确性、`i128` 截断与饱和、`solve_joint_constraints` 的整数除法取整、20 步 CORDIC 的微弧度量化（由 Rust 单测断言整数界）。

- 接触求解器内核（第 113 轮，`TritEngine/ContactKernel.lean`，对应 `crates/trit-physics/src/world/solver.rs`）：
  - Split-impulse 位置修正（精确有理数模型）：`split_push_lands_at_slop`（`0 ≤ c ≤ 1` 时推力后的穿透落在 `[slop, pen]`，不过冲不加深）、`split_push_zero_at_slop`（`pen = slop` 时推力为零）、`split_push_com`（按逆质量 `ia/ib` 分配冲量，质量加权中心 `xa/ia + xb/ib` 不变）、`split_push_fixed_a` / `split_push_fixed_b`（一端逆质量为零时该端不动，另一端恰好移动 `excess·correction`）；
  - 速度求解：`normal_impulse_nonneg`（`max(0, old+lambda)` 非负）、`normal_impulse_positive`（已非负时夹取不改变值）、`warm_tangent_within_cone`（warm start 重放的摩擦冲量夹在 `[-μ·jn, μ·jn]` 内）、`restitution_bias_nonneg`（撞击速度超过阈值时恢复偏置 `-e·vn0 ≥ 0`）。
  - 未建模：四元数角项、`f64` 舍入与 `effective_mass` 的 `1e-12` 下限（由 Rust 单测断言）。

- 整数接触取整与角冲量朝向（第 115 轮，`TritEngine/IntegerContactKernel.lean`，对应 `crates/trit-sim/src/sim/space_impulse.rs` 与 `crates/trit-world/src/body_math.rs`）：
  - 整数动量交换（Rust 向零截断除法，Lean 用 `Int.tdiv`）：`commonVelocity_rounding_bound`（总动量亏损的绝对值严格小于总质量）、`commonVelocity_positive_defect`（正动量、正总质量时 `0 ≤ 亏损 < ma + mb`）、`commonVelocity_error_lt_one`（截断后的公共速度与精确有理质心速度相差 < 1 mm/s）、`unequal_mass_example`（第 114 轮 `m=1,2; v=1000,0` 得 `333`、亏损恰好 `1 kg·mm/s`）、`resolvedCommon_fixed_a` / `resolvedCommon_fixed_b` / `resolvedCommon_positive`（质量 0 一端原样保留速度，两端可动才走截断平均）；
  - 角冲量朝向步（`integrate_orientation` 的小角度增量四元数 `(ω·dt/2, 1)` 归一化）：`stepDenom_pos`（归一化分母 `1+|θ|²/4 > 0`）、`rotateSmall_zero`（零角度步不动）、`rotateSmall_preserves_normSq`（精确有理旋转保持向量长度平方，因此角冲量不改变朝向范数）、`rotateSmall_euler_residual`（等于一阶欧拉更新 `v+θ×v` 加显式残差）、`residualNumerator_decomposes` / `quadraticResidual_smul` / `cubicResidual_smul`（残差拆成关于 `θ` 的二次项与三次项：缩放 `s` 时分别乘 `s²` 与 `s³`，所以拆分 tick 会按相应阶数缩小误差）。
  - 未建模：`i128`/`i64` 溢出饱和、`quat_mul` 的整数舍入与 Q30 量化（由 Rust 单测断言）。
- 旋转盒查询内核（第 116 轮，`TritEngine/ObbQueryKernel.lean`，对应 `crates/trit-world/src/obb.rs`、`obb_queries.rs`、`world_queries.rs` 与 `world_casts.rs`）：
  - 旋转包络：`ceilMillion_spec`（`(reach + 10^6 - 1) / 10^6` 是 reach 的向上取整百万分之一界）、`cornerFitsEnvelope`（任意带符号角点坐标的分量和落在取整后的包络内）、`envelope_within_sum_half`（各轴分量绝对值为单位时，包络半长不超过 `hx + hy + hz`）；
  - 局部距离：`localDistSq_eq_zero_iff_inside`（局部坐标距离平方为零当且仅当三个分量都在 `[-half, half]` 内，对应球心/OBB 局部判定）；
  - 射线局部变换：`matVec_add` / `matVec_smul`（旋转矩阵在有理数域线性）、`ray_local_parameter`（`R(o + t·d) = Ro + t·(Rd)`，把射线移入盒体局部系时参数 `t` 不变）。
  - 未建模：胶囊-旋转盒的三分搜索数值过程、四元数到旋转矩阵的 Q30 整数舍入（由 Rust 单测与桥接对齐测试覆盖）。

- 扫掠旋转盒 SAT 内核（第 117–118 轮，`TritEngine/SweptObbKernel.lean`，对应 `crates/trit-world/src/obb.rs::swept_aabb_obb_toi` / `swept_obb_toi` 与 `sweep_math.rs`）：
  - 投影线性：`swept_projection`（相对中心 `b - (a + t·delta)` 在固定 SAT 轴上的有符号间距为 `d0 - t·dv`，其中 `d0 = n·(b - a)`、`dv = n·delta`）；
  - 单轴区间：`axis_overlap_iff_interval`（`dv ≠ 0` 时，`-r ≤ d0 - dv·t ≤ r` 当且仅当 `axisLo d0 dv r ≤ t ∧ t ≤ axisHi d0 dv r`，边界时间按 `dv` 符号取 `(d0 ± r)/dv` 的 min/max，与 Rust 实现一致）；
  - SAT 区间交：`foldEntry_le_iff` / `le_foldExit_iff`（折叠求最大下界与最小上界）、`swept_hit_iff`（全部轴在 `[0, limit]` 内同时重叠当且仅当 entry ≤ t ≤ exit）、`no_hit_of_entry_gt_exit`（entry > exit 时整个扫掠区间内无命中，即 15 轴分离论证）；
  - 任意朝向 OBB 支撑半径（第 118 轮）：`supportProjectionBound`（任意带符号角点偏移 `Σ s_i·half_i·axis_i` 在 SAT 轴 `n` 上的投影绝对值不超过 `reachQ half axes n = Σ_i half_i·|axis_i·n|`，即 Rust `swept_obb_toi` 的 reach 公式）、`obbPointProjectionInterval`（整盒投影落在 `[n·center - reach, n·center + reach]`）、`relativeProjectionBound`（两盒角点偏移差的投影绝对值 ≤ 两盒 reach 之和）、`satAxisSeparates`（中心投影间距严格大于 `reach_a + reach_b` 时，任意一角点对在 `n` 上的投影都不相等，即真正分离轴）；辅以有理数绝对值三角不等式与乘法界 `abs_bounds` / `abs_add_le` / `abs_sub_le` / `abs_mul_le_of_bounds`。
  - 未建模：15 条叉积轴的构造与 `norm_sq ≤ 1e-6` 跳过规则、f64 容差 `1e-9` 与 Q30 轴转 f64（由 Rust 单测与 `trit-bridge` 对齐测试覆盖）。

- 旋转盒保守扫掠内核（第 119 轮，`TritEngine/RotatingSweepKernel.lean`，对应 `crates/trit-world/src/rotating_cast.rs` 的区间扩张剪枝）：
  - 扩张包围包含性：`inflate_nonneg`（非负 half 与非负 bound 扩张后仍非负）、`inflated_contains_shifted`（局部坐标 `|u_i| ≤ half_i` 的点叠加每坐标 `|e_i| ≤ b` 的位移后落在 `half + b` 的扩张盒内，对应 Rust 的 `inflated_half` 包住真实旋转盒）、`inflate_mono`（更大的 bound 只会扩大包含范围）；
  - 内部点支撑界：`dotQ_localPoint` / `abs_mul_le_of_abs_le` / `insideProjectionBound`（任意内部点 `|u_i| ≤ half_i` 在 SAT 轴 `n` 上的投影绝对值仍不超过 `reachQ half axes n`，而不只是第 118 轮的带符号角点）；
  - 分离轴剪枝：`separated_inside_points` 与 `inflated_separation_prunes`（中心投影间距严格大于两盒 reach 之和时，任意内部点对的投影都不相等；结合扩张包含性，扩张后的固定朝向 swept SAT 无命中即证明该时间区间内真实旋转盒不可能接触目标）。
  - 未建模：slerp 的三角弦误差界 `2R·sin(δ/2) ≤ Rδ`、Q30/f64 中点朝向舍入与递归二分过程本身（由 Rust 单测覆盖）。第 120 轮起 Rust 改用精确弦长界 `2R·sin(angular/2)`（仍由 `INFLATION_SLACK_MM` 吸收 Q30/f64 舍入）并把递归改为带 4096 探测预算的显式栈；预算耗尽时回退到根区间 `t=0` 的保守命中，不改变 Lean 包含性/分离剪枝结论。

- 胶囊-OBB 扫掠根求解内核（第 120 轮，`TritEngine/CapsuleSweepKernel.lean`，对应 `crates/trit-world/src/sweep_math.rs::sweep_gap_root`）：
  - 三分点与收缩：`ternary_order`（`lo ≤ a < b ≤ hi`）、`ternary_left_width` / `ternary_right_width`（保留左/右三分区间宽度恰为原宽度的 2/3，保证循环收缩）；
  - 凸函数弦界：`ternary_chord_bounds`（凸函数在三分点的值分别不超过 `(2 f(lo) + f(hi))/3` 与 `(f(lo) + 2 f(hi))/3`，即 Rust 比较 `gap(a) < gap(b)` 舍弃外侧三分之一的代数依据）；
  - 二分区间不变量：`bisection_keeps_sign_change`（若 `f(lo) > 0` 且 `f(hi) ≤ 0`，检查中点后保留的左半或右半仍保持左端正值、右端非正值）；
  - 局部盒距离：`localDistSq_nonneg`（`ObbQueryKernel.localDistSq` 非负；零值当且仅当在盒内由已有 `localDistSq_eq_zero_iff_inside` 给出）。
  - 未建模：胶囊/OBB 距离函数的欧氏几何与平移凸性证明、f64 三分/二分迭代次数（由 Rust 单测与跨层 parity 覆盖）。

- 铰链轴对齐内核（第 123 轮，`TritEngine/JointKernel.lean`，对应 `crates/trit-world/src/joints.rs` 的 `solve_hinge_alignment_velocity` / `correct_hinge_alignment_position` 与 `crates/trit-physics/src/joint.rs` 的符号修复）：
  - 偏置与速度冲量：`clampSymmetric` / `alignmentBias`（`clampSymmetric (row * factor) maxBias`，正号与 Rust 一致）、`alignmentImpulse`（`-(rowSpeed + bias)·Q30/k`）、`applyAlignmentImpulse`（`rowSpeed + impulse·k/Q30`）；`alignment_bias_nonneg_of_row_nonneg` 证明非负行误差、非负系数与非负上限给出非负偏置；`alignment_impulse_cancels_row_speed` 证明未限幅时一步后该行速度精确等于 `-bias`；
  - split 位置修正：`splitShareA`（`row·ka/(ka+kb)`）、`splitShareB`（`-row·kb/(ka+kb)`）；`hinge_alignment_split_zeroes_row` 证明 `row + splitShareB − splitShareA = 0`，即位置修正一步抹平该行误差。
  - 未建模：Q30 四元数旋转与朝向更新、两切线基构造、整数除法截断、`MAX_ANGULAR_BIAS_MRAD_S` 上限与断裂预算/移除语义（由 Rust 单测与跨层 parity 覆盖）。

- 关节本地锚点、杠杆臂与铰链 warm-start 内核（第 124 轮，`TritEngine/JointKernel.lean`，对应 `crates/trit-world/src/joints.rs` 的 `rotated_anchor` / `point_velocity` / `point_axis_inv_scaled` / `angular_axis_inv_scaled_at_point` / 铰链缓存与 180° 退化分支）：
  - 锚点旋转与有效质量：`rotate2` / `normSq2`（平面旋转保范数）、`perpSq`（杠杆臂垂直分量平方非负）、`pointEffectiveMass` / `pinInertia` / `pinInv`（点有效质量与绕销钉惯量）。`rotation2_preserves_norm`、`anchor_offset_norm_preserved` 说明刚体朝向旋转锚点偏移不改变其长度；`lever_perp_sq_nonneg`、`point_effective_mass_zero_lever`、`point_effective_mass_pos`、`point_effective_mass_le_linear` 说明偏心锚点增加的有效质量上界与零杠杆退化；`pin_inertia_ge_centre`、`pin_inverse_positive`、`pin_inverse_le_centre_inverse` 说明绕偏心销钉的转动惯量不小于质心惯量、倒数关系正确。
  - warm-start：`warmStart` 与 `warm_start_accumulates`、`warm_start_zero_identity` 说明累积冲量在零初值下是恒等、连续冲量可加，对应跨 tick 缓存预施加/回写。
  - 180° 反向退化：`halfTurn` / `alignmentErrorWithFallback` 与 `half_turn_nonneg`、`nonantiparallel_uses_cross`、`antiparallel_fallback_uses_half_turn`、`antiparallel_bias_nonneg`、`antiparallel_split_zeroes_half_turn` 说明非反平行时使用叉积方向、恰好反平行时回退到 `π·t1` 且偏置非负、split 位置修正一步抹平半周转角。
  - 未建模：Q30 四元数旋转与归一化、整数除法截断与饱和、`MAX_ANGULAR_BIAS_MRAD_S` 上限、缓存失效路径与断裂预算（由 Rust 单测与跨层 parity 覆盖）。

- 铰链执行器稳定化（第 125 轮，`TritEngine/JointKernel.lean`，对应 `trit-world/src/joints.rs` 的 warm-start 马达/限位回放与 `correct_hinge_limits_position`，以及 `trit-physics/src/joint.rs` 的 `warm_start_hinge_actuators` 与 `solve_joint_positions` 限位投影）：
  - 限位位置投影：`limitPositionDelta` 给出区间外的带符号越界量（下界 `min-angle`、上界 `max-angle`、区间内 `0`）；`limit_position_delta_zero_inside`、`lower_limit_position_delta_lands_on_min`、`upper_limit_position_delta_lands_on_max` 说明区间内不做修正、越界时一步落到停止位；`limitShareA` / `limitShareB` 与 `limit_split_shares_sum`、`limit_split_lands_on_lower_stop` 说明按逆惯量分配的双方转角份额之和等于完整越界量，下停止位被精确抹平且不改变速度。
  - 限位 warm-start 释放：`releaseLimit`、`warm_limit_kept_when_penetrating`、`warm_limit_released_when_clear` 说明缓存单边冲量只在停止位仍被穿透时重放，限位解除即归零。
  - 未建模：Q30 整数限位换算、`correct_hinge_limits_position` 的整数截断、禁用 `warm_start` 的缓存清空路径、断裂预算、`axis_ok` 轴变化失效与锚点/对齐 sweep 耦合（由 Rust 单测与跨层 parity 覆盖）。

- 铰链累计角与零偏置限位内核（第 126 轮，`TritEngine/JointKernel.lean`，对应 `trit-world/src/joints.rs` 的 `unwrap_angle_urad` / `solve_hinge_constraints` 与 `trit-physics/src/joint.rs` 的 `unwrap_hinge_angle` / 限位速度行）：
  - 累计角提升：`liftAngle` 把 wrapped 读数加整数个周期（Rust 中为 `2π`）；`lift_one_turn_shift` 说明多计一圈恰好多一个周期，`lift_wrap_plus_period` 说明读数向回绕一个周期可由少计一圈抵消（累计角与表示无关），`lift_recovers_reading_one_turn_below` 说明绕到 `target − 2π` 的读数抬升一圈后恢复为真正的累计角 `target`（超 `π` 限位不再误判）。
  - 零偏置限位速度不等式：`lower_limit_zero_bias_no_impulse_at_rest`、`lower_limit_zero_bias_no_impulse_when_separating`、`upper_limit_zero_bias_no_impulse_when_separating` 说明静止或已在分离方向的物体不会收到限位冲量；`lower_limit_zero_bias_stops_approach`、`upper_limit_zero_bias_stops_approach` 说明仅把接近速度精确压到 0，不再留下 Baumgarte `±bias` 速度；`zero_bias_deep_overshoot_lands_without_velocity` 把两者与第 125 轮 split 位置投影合成：静止深穿透首 tick 不注入速度，位置投影一步落到停止位。
  - 未建模：trit-world 整数解缠的 `i128` 最近 `2π` 取整与半圈远离零 tie、限位方向 `Q30` 换算截断与 `i64` 饱和、`trit-physics` `f64` 位置修正系数（由 Rust 单测与跨层 parity 覆盖）。

- 逐体摩擦配对组合内核（第 127 轮，`TritEngine/IntegerContactKernel.lean`，对应 `crates/trit-world/src/types.rs` 的 `combine_friction_permille` / `isqrt(a·b)`，静态墙按 500‰）：`combineFriction_le_max`（配对摩擦不超过两面中较抓的一侧）、`combineFriction_between_min_max`（配对摩擦在两面之间，混合不越界）、`combineFriction_mono_left` / `combineFriction_mono_right`（任一表面增大，配对摩擦不降，对应 OBB 摩擦锥随系数单调收紧）、`combineFriction_self` / `combineFriction_zero_left` / `combineFriction_zero_right`（相同表面保持系数，零摩擦一侧使配对无摩擦）、`combineFriction_full_static`（1000‰ 动体对 500‰ 静态墙混合为 707‰，与 OBB parity 实测一致）；`nat_sqrt_zero` 记录 `Nat.sqrt 0 = 0`。未建模：`i128` 乘法溢出（输入已夹在 `0..=1000`）、Rust `isqrt` 实现细节（由 Rust 单测断言）。
- 参考面裁剪多点流形内核（第 128 轮，`TritEngine/ObbManifoldKernel.lean`，对应 `crates/trit-world/src/obb.rs::box_box_obb_manifold`）：
  - 线段/平面交点参数：`clipT da db = da / (da − db)`，`clipSegment` 把入射边端点按该参数插值到平面 `n·x = c`；`clip_segment_on_plane` 证明交点投影恰好等于 `c`（Rust 侧随后才四舍五入到整毫米），`clip_segment_unique` 证明落在该平面上的插值参数唯一，等于 `clipT`；
  - 跨界裁剪不越出边：`clip_t_bounds` 证明外端 `da > 0`、内端 `db ≤ 0` 时 `0 ≤ t ≤ 1`，裁剪点是入射面两端点的凸组合，逐条 reference-face 侧平面裁剪后多边形仍留在入射矩形内；
  - 另含 `dotQ_qsmul` 线性辅助引理。未建模：整数裁剪坐标的取整、`10^12` 半空间比较缩放、排序去重与四点上限（由 Rust 单测与跨层 parity 覆盖）。
- 接触 skin 与边-边投影区间内核（第 129 轮，`TritEngine/ObbContactSkinKernel.lean`，对应 `crates/trit-world/src/obb.rs` 的 `OBB_CONTACT_SKIN_MM = 2` 与 `edge_edge_points_scaled` 近平行区间裁剪）：
  - 接触 skin 单调性：`admitted separation skin := separation ≤ skin`，`contact_skin_admits` 证明较小 skin 接纳的间隙必然被更大的 skin 接纳（对应整毫米向上取整后残余亚毫米间隙仍保留接触与 warm 缓存）；
  - 近平行边投影区间：`spanLo` / `spanHi` 把两条边在长度为 `L` 的轴上的投影夹到 `[0, L]`；`span_bounds` 证明夹取后的两个端点均落在 `[0, L]` 内（不越出有限边），`span_lo_le_hi` 证明下端点不大于上端点（Rust 仅在两端点不同即 `hi > lo` 时输出双点流形，否则回退到最近端点单点）。未建模：单位向量百万分量化取整、`10^-6` 近平行阈值、`i128` 除法截断与坐标整毫米四舍五入（由 Rust 单测与跨层 parity 覆盖）。
- 休眠计数与场景持久化内核（第 130 轮，`TritEngine/SleepStateKernel.lean`，对应 `crates/trit-world/src/sleep.rs` 的 30 tick 计数与 `World::from_scene_text` 的 `sleep_enabled` / `asleep` 恢复）：
  - 资格单调性：`eligible_mono` 证明速度在较紧线速度/角速度阈值内的物体，在放宽任一阈值后仍合格；
  - 闲置计数：`countdownStep` 合格加一、不合格归零；`runEligible_eq` 说明连续 `n` 个合格 tick 把计数从 `start` 提到 `start+n`，`countdown_reaches_sleep` 推导出连续 30 个合格 tick 达到休眠门槛；`ineligible_resets_countdown` 说明任一超速 tick 清空累积；
  - 场景往返：`persistState` / `persist_roundtrip` 说明场景 v19 保存的 `(sleep_enabled, sleeping)` 状态读回不变。
  - 未建模：休眠岛并查集与关节/接触唤醒传播、静态/运动学体排除、整数速度运算和回放命令层（由 Rust 单测与回放测试覆盖）。静态墙逐墙摩擦复用第 127 轮 `combineFriction` 结论。
- 以上定理都在各自文件末尾 `#print axioms` 自检，只依赖 `propext` / `Classical.choice` / `Quot.sound`（或零公理），没有 `sorry`。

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