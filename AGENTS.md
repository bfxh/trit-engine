# trit-engine（游戏引擎）仓库规则补充（2026-12-25）

> 本文件不改动 `trit-engine` 既有 crate 分层与测试门禁，只补充 **图形 / GPU 渲染后端**的最高优先级口径，防止智能体把 OpenGL、wgpu 或软光栅当成引擎渲染后端。

## 1. 引擎与渲染的边界（沿用并明确）

- 本仓（`bfxh/trit-engine`）负责权威世界、`tick`、物理、场景（`trit-scene` / `trit-world`）、资产身份/持久化、回放/网络、`trit-view-adapter` 的**纯数据视图契约适配**。
- **生产 GPU 渲染器不在本仓实现，也不再用 LSSMJ 的 wgpu 执行器实现**：按用户 2026-12-25 拍板，渲染与 GPU 计算后端统一走 **`bfxh/gpulib` 原生 Vulkan（`ash`）**（计算 `gpulib-vulkan` + 原生 Vulkan 图形/呈现扩展 `gpulib-vk-gfx`）。
- 原 `00-总纲/决策记录.md` D-01（wgpu 30 三级降级含 `wgpu(GL)`）及 `分层与依赖.md` 中的 wgpu GPU 段**已废止**，以修订 D-01 与 `00-总纲/渲染后端口径-原生Vulkan.md` 为准。

## 2. 硬性禁令

1. **严禁 OpenGL**：本仓及消费本仓的游戏运行时、编辑器（`引擎编辑器.exe` 整个进程）、渲染器均不得引入 OpenGL（`glow` / `glutin` / `egui_glow` / `wgpu/gles` 等）。
2. **禁止 wgpu 渲染路线**：新增代码不得把 `wgpu` 当作场景/天气/UI 渲染后端（包括用 wgpu 再调 Vulkan 的做法——要求的是原生 `ash` Vulkan）。
3. **`trit-swrast` 只是参考光栅**：README 与 `docs/LATENCY.md` 里的 `crates/trit-swrast` 只用来验证 `Runtime` 帧循环递出的帧**画出来对不对**（纯 CPU 标量软光栅，只画天空/棋盘/立方体），**不得当作产品画质后端在其上扩展天气/龙卷风/体积云**。
4. **权威层不碰图形 API**：`World` / `trit-sim` / `trit-physics` 等权威模拟保持纯 CPU 数据与整数/确定性语义；天气物理参数（温湿压、风场模型、雨滴/积雪微物理）若进引擎，必须是不依赖窗口/图形 API 的纯数据类型，由上层原生 Vulkan 渲染器消费。

## 3. 判定方式（按 ~/AGENTS.md §九）

- §2.1、§2.2 与 §2.4 前半句：机器判定，`pwsh -File scripts/check-render-boundary.ps1` 扫描全部 `Cargo.toml` 与 `Cargo.lock`，出现 OpenGL / wgpu 系依赖或特性、或权威层 crate 依赖图形/窗口 API crate 即判红。
- §2.3 与 §2.4 后半句：人工判定，由用户或评审人在 review 时看代码（`trit-swrast` 是否被扩展为产品画质/天气后端、天气物理参数是否保持纯数据类型）。