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