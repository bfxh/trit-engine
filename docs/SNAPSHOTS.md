# 文件 Snapshot 后端（M1.7b / M1.9 envelope）

状态：v3 envelope（段前缀 CRC）已实现、已测试；v2/v1 只读兼容。日期：2026-12-01。

## 1. 范围

`FileSnapshotStore` 实现 `SnapshotStore` 契约，把不可变快照字节落到本地文件。v3 在 header 里写入 `durable_lsn` 和 journal segment manifest，manifest 每个 span 带段文件前缀 CRC，恢复时可以把快照钉到具体日志位置并发现“截断到记录边界再重写”。

它仍然不做分块/去重、压缩、GC，也不负责自动停止 writer；CAS 分块与 GC 在独立的 `CasSnapshotStore` 层（[`CAS-GC.md`](CAS-GC.md)）。在线一致性由 `CommitCoordinator::snapshot_meta()` 提供；`JournalReader` 的路径只在 writer 退出后使用。

## 2. 目录

```text
<root>/snapshots/zone-<zone_id>/<snapshot_id:020>.snap
<root>/snapshots/zone-<zone_id>/.<snapshot_id:020>.<pid>.<nanos>.tmp
```

- 每个 Zone 一个目录。
- `SnapshotId` 在 store 内全局递增；`put_with_meta` 会扫描所有 zone 目录的 `.snap` 文件，取最大 id + 1。
- 目标文件已存在时递增重试；不会覆盖已有快照。
- `.tmp` 是写入中的临时文件，`list` / `get` 都忽略。

## 3. 文件格式

### v3 header（64 B，当前写入格式）

| 偏移 | 长度 | 内容 |
|---:|---:|---|
| 0 | 4 | `TRSP` |
| 4 | 1 | version = 3 |
| 5 | 3 | reserved = 0 |
| 8 | 8 | `zone_id`（u64 LE） |
| 16 | 8 | `snapshot_id`（u64 LE） |
| 24 | 8 | `durable_lsn`（u64 LE） |
| 32 | 4 | `payload_len`（u32 LE） |
| 36 | 4 | `segment_count`（u32 LE） |
| 40 | 8 | `manifest_len`（u64 LE） |
| 48 | 8 | reserved = 0 |
| 56 | 4 | CRC32 |
| 60 | 4 | reserved = 0 |

manifest 每项 28 B（v3）：

| 偏移 | 长度 | 内容 |
|---:|---:|---|
| 0 | 8 | `first_lsn`（u64 LE） |
| 8 | 8 | `last_lsn`（u64 LE） |
| 16 | 8 | `file_len`（u64 LE，快照时该段文件的字节长度） |
| 24 | 4 | `prefix_crc32`（u32 LE，该段前 `file_len` 字节的 CRC32） |

v2 manifest 每项 24 B，没有 `prefix_crc32`；读 v2 时 `prefix_crc32 = 0`、`prefix_crc_valid = false`，`JournalReader::validate_snapshot_meta` 对旧格式跳过前缀校验。v3 读取时 manifest 长度必须等于 `segment_count * 28`，v2 为 `segment_count * 24`。

磁盘布局是 `header || manifest || payload`。CRC32（IEEE）覆盖 `header[0..56] || manifest || payload`，所以 magic/version/zone/id/durable_lsn/长度/manifest/payload 被一起校验。

### v1 header（32 B，只读兼容）

| 偏移 | 长度 | 内容 |
|---:|---:|---|
| 0 | 4 | `TRSP` |
| 4 | 1 | version = 1 |
| 5 | 3 | reserved = 0 |
| 8 | 8 | `zone_id` |
| 16 | 8 | `snapshot_id` |
| 24 | 4 | `payload_len` |
| 28 | 4 | CRC32 over `header[0..28] || payload` |

v1 仍然可以 `get` / `get_with_meta`，但读出来的 `SnapshotMeta` 是 `default()`（`durable_lsn = 0`、segments 为空）。新写入一律 v3。

### 读取校验

`get_with_meta` 会校验：

- magic / version；
- header 中的 zone / id 与路径一致；
- `payload_len` 不超过 store 的 `max_bytes`；
- manifest 长度等于 `segment_count * 28`（v2 为 `* 24`），且不超过 64 MiB；
- 每个 `SegmentSpan` 的 `last_lsn >= first_lsn`，段严格递增不重叠；
- `durable_lsn != 0` 时必须落在某个 segment span 内；
- 文件 CRC；`FileSnapshotStore` 本身不读 journal 文件，`prefix_crc32` 由 `JournalReader::validate_snapshot_meta` 对照磁盘校验；
- 文件长度恰好等于 `header_len + manifest_len + payload_len`（拒绝 trailing bytes）。

## 4. 写入流程

1. `put_with_meta(zone, bytes, meta)` 先 `meta.validate()`。
2. 检查 `payload_len <= max_bytes`（默认 1 GiB，且不超过 `u32::MAX`）。
3. `manifest_bytes(&meta.segments)` 序列化并检查数量/大小。
4. 扫描现有快照，分配 `id`。
5. 在目标 zone 目录创建 `.tmp`，写 v3 header + manifest + payload，`sync_data`。
6. 检查最终路径不存在后，`rename(.tmp → .snap)`。
7. 任一步失败都删除 `.tmp`，不会留下半个正式快照。

`put(zone, bytes)` 等价于 `put_with_meta(zone, bytes, SnapshotMeta::default())`，所以旧调用方写出的也是 v3（durable=0、无 manifest）。

## 5. API

```rust
let mut store = FileSnapshotStore::open(root)?;          // 默认 1 GiB
// 或 FileSnapshotStore::with_limit(root, 256 * 1024 * 1024)?;

let id = store.put(zone, bytes)?;                         // v3, empty meta
let bytes = store.get(id)?;                               // Arc<[u8]>
let snapshot = store.get_with_meta(id)?;                  // Snapshot { meta, payload }
let ids = store.list(zone)?;                              // 按 id 升序

let meta = SnapshotMeta::new(
    durable_lsn,
    vec![SegmentSpan { first_lsn, last_lsn, file_len, prefix_crc32, prefix_crc_valid: true }],
);
let id = store.put_with_meta(zone, bytes, meta)?;
```

在线 writer 持锁时生成 manifest：

```rust
let durable = coordinator.flush()?;
let meta = coordinator.snapshot_meta()?;
let id = store.put_with_meta(zone, world_bytes, meta)?;
```

从 journal 生成 manifest：

```rust
let reader = JournalReader::open(root, zone, options)?;
let meta = reader.snapshot_meta(durable_lsn)?;      // 扫当前所有段，生成 spans
reader.validate_snapshot_meta(&meta)?;               // 对照磁盘
```

`JournalReader::snapshot_meta` 只读扫描，不截断 torn tail；torn tail 会报 `InvalidRecord`。`validate_snapshot_meta` 要求每个段文件长度不小于 manifest 里的 `file_len`，且最后 LSN 不小于 `last_lsn`。这样快照之后 writer 继续往同一段追加时，旧 manifest 不会因为“文件变长”而失效；如果段被截短或 LSN 范围丢失，则拒绝。

## 6. 已验证

`crates/trit-store/tests/snapshot.rs` 5 个测试：

1. `file_snapshot_roundtrip_and_reopen`：跨 Zone put/get/list，关闭重开后仍可读，id 全局递增；`get` 读 v3。
2. `file_snapshot_rejects_payload_corruption`：翻转 payload 一个字节，`get` 返回 `InvalidSnapshot`。
3. `file_snapshot_rejects_oversize_payload`：超过 `with_limit` 的 payload 返回 `SnapshotTooLarge`。
4. `file_snapshot_manifest_roundtrip`：`put_with_meta` 写入两个 segment span，`get_with_meta` 读出相同 `SnapshotMeta` 和 payload。
5. `file_snapshot_manifest_rejects_durable_lsn_in_a_gap`：`durable_lsn` 落在两个 span 之间的空隙时，`SnapshotMeta::validate` 和 `put_with_meta` 都拒绝。

`crates/trit-store/tests/journal.rs` 另有：

6. `journal_reader_builds_and_validates_snapshot_manifest`：writer 写 5 条并轮转段，`JournalReader::snapshot_meta(5)` 生成 manifest、`validate_snapshot_meta` 通过；请求 `durable_lsn=6` 报 `InvalidManifest`；随后 writer 继续向同一段追加，旧 manifest 仍然通过校验。
7. `read_only_latest_lsn_never_truncates_torn_tail`：共享 reader 遇到 torn tail 返回 `InvalidRecord`，不修改文件长度。
8. `journal_manifest_rejects_rewritten_segment_prefix`：同一段长度不变、只改一个字节，`validate_snapshot_meta` 因 `prefix_crc32` 不匹配返回 `InvalidManifest`。

## 7. 边界

1. **这个后端没有 CAS。** `FileSnapshotStore` 是 id 寻址，不是内容寻址；重复内容会重复落盘。需要去重时用 `CasSnapshotStore`（[`CAS-GC.md`](CAS-GC.md)）。
2. **没有 snapshot 级锁。** 两个 `FileSnapshotStore` 同时写同一 root 可能抢同一个 id；`create_new` + 重试能降低概率，但不是强保证。当前假定单写者。
3. **没有目录 fsync。** rename 后没有对父目录 `sync_all`；Linux 上极端断电可能丢 rename。后续要补平台相关目录同步。
4. **没有 GC。** 旧快照和 `.tmp` 不会自动删除；需要保留策略/PITR 窗口。
5. **`get` 全量读入内存。** 大快照后续应 mmap 或流式读取；当前 `Arc<[u8]>` 契约就是全量。
6. **manifest 的 prefix CRC 只覆盖前缀。** 它不是整段 merkle，也不覆盖目录/generation；段被整体替换、目录被替换仍需要上层 catalog。
7. **在线一致性走协调器，不是 reader。** `CommitCoordinator::snapshot_meta()` 可以在 writer 持锁时生成 manifest；`JournalReader` 仍是 writer 退出后的共享只读路径，writer 和 reader 不能并存。
8. **没有加密/压缩。** 和 Journal 一样，payload 原样落盘。
