# Lean 模型

本目录只验证 M0 内核的**代数骨架**，不复制 Rust 实现。

## 已验证

- `Vec3.add` 结合律、零元；
- `Xform.compose` 结合律；
- `Xform` 与逆变换组合回到零；
- 嵌套 `Zone` 的 `child` 深度严格大于父深度。

## 未验证

- 四元数旋转、毫米取整、浮点边界；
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
