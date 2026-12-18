# docs 索引

按"读它想解决什么问题"排，不按写完的时间排。

| 文档 | 回答什么问题 | 体量 |
| --- | --- | --- |
| [LAYERS.md](LAYERS.md) | 谁可以依赖谁、为什么这么切、状态机迁移表，以及两条守门测试怎么跑 | 8 KB |
| [LATENCY.md](LATENCY.md) | 一帧从输入到发光的六段延迟各花多少、怎么测、M1.16 之后每个引擎里程碑落地了什么（§5.x 按节可查） | 162 KB |
| [STORAGE-M1.5.md](STORAGE-M1.5.md) | Memory 后端、分段 Journal、CommitCoordinator 的总设计与取舍 | 34 KB |
| [MULTI-ZONE-BENCH.md](MULTI-ZONE-BENCH.md) | 多 Zone 与 1M 条回放的基准怎么跑、数字怎么读 | 33 KB |
| [CAS-GC.md](CAS-GC.md) | 分块 Snapshot 的 CAS 布局、GC 触发与回收策略 | 14 KB |
| [COLD-DB.md](COLD-DB.md) | 冷层 catalog（SQLite / DuckDB / PostgreSQL）的适配器边界与批量导入 | 13 KB |
| [SNAPSHOTS.md](SNAPSHOTS.md) | 文件 Snapshot 的 envelope、CRC 布局与加载/保存路径 | 8 KB |
| [ZONE-LOCK.md](ZONE-LOCK.md) | 谁能写一个 Zone、在线 reader 怎么共存 | 6 KB |
| [NOISE-STABILITY.md](NOISE-STABILITY.md) | 哪些数字差异算噪声、哪些算回归（判据本身） | 5 KB |
| [test-budget-note.md](test-budget-note.md) | `trit-cli` / self-update / `trit-build` 组合测试的预算判断：哪些维度可砍、哪些因故障相关性必须保留 | 12 KB |
| [M0.md](M0.md) | M0 的验收记录与失败修复 | 5 KB |

原始数据（`*-raw.txt`）是上面几份文档里数字的出处，**不清理**：结论可以改，证据要留。

读法建议：

- 想知道"现在引擎能做什么"→ 根目录 `README.md`。
- 想知道"某个数字凭什么"→ 在 LATENCY.md 里按 §5.x 找，节内都写了复跑命令。
- 想知道"这条结论后来被推翻了吗"→ 新节会明确写"更正 §x.y"，不要只读旧节。
