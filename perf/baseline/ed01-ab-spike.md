# ED-01 前端 A/B spike 报告（sub-5 / FP-5）

> English version: [ed01-ab-spike_EN.md](ed01-ab-spike_EN.md)

> 状态：**探索性记录，`gate_enforced: false`**（参考机未锁定，`perf/reference-machine.md` 待锁定字段未填）。
> 数据来源：`perf/exploratory/ed01-ab-spike-20261223-235622.json`（`ed01_ab_spike.ps1 -AllowNonReferenceMachine` 实跑退出码 0）。
> 参考机锁定后以门禁口径重跑并另行落 `perf/baseline/<machine-id>/`；本报告不冒充 §5.2 正式门禁结论。
> 回写路径：结论经白夜确认后回写需求案 §5.2 / §6.1 / §7.3（本子需求交付「回写路径明确 + 报告可审」，不代用户拍板）。

## 1. 对比切片与口径

- **同一 fixture**：10 MiB（10,485,841 bytes）UTF-8 BOM + 混合 CRLF/LF C# 文本，由 `crates/core/examples/ed01_spike_harness.rs` 与 sub-4 `ed01_latency.rs` 共用同一 block 口径生成。
- **同一输入序列**：脚本化混合输入（ASCII / IME 四相 / 全角标点 / 换行 / 撤销重做 / Alt+Click 多光标 / Backspace），复用 sub-4 混合输入模式；两方案 core 侧由同一 harness 驱动，真实 IME 人工部分按 RC-1/RC-2 清单执行。
- **五组数据口径**（design.md「SpikeHarness 与五组数据」）：

| 组 | 口径 | 本轮采集方式 |
|----|------|-------------|
| 1 空闲总内存 | 进程私有内存 30s 空闲采样 + `memory_budget_report()` 交叉核对 | 交互模式下 `Invoke-WithProcessMemory` 启动窗口采样；**本轮自动化实跑为无 GUI 会话，进程内存未采样（JSON 中 `idle_memory: null`），core 侧 10,990,892 bytes ≈ 10.5 MiB 已核对远低于 300MB 门禁** |
| 2 10MB 键入 p95 | `LatencyRecorder` 总体 + `Ascii` / `ImePreedit` / `ImeCommit` / `FullwidthPunctuation` 四类 origin，非冷启动口径 | harness 实测（200 输入 smoke；正式口径 1000 输入待 RC-2） |
| 3 多光标 | Alt+Click ≥3 光标同时编辑中文+ASCII，`SelectionChanged`/`TextChanged` 与撤销一致性 | 脚本化 `AddCursor`/`SetSelection` 3 光标 + 人工确认项（本轮 skip，待 RC） |
| 4 中文 IME 组字与全角标点 | 微软拼音组字全程 + 全角标点，preedit 无重复写入、一次撤销回组字前 | 脚本化四相命令流 + 人工确认项（本轮 skip，待 RC） |
| 5 撤销栈一致性 + 实现耗时 | IME 提交后 undo/redo 与逐字输入逐字节一致（脚本断言）+ 两方案累计工时 | 脚本断言 `undo_consistent: true`；工时待白夜回填 |

## 2. 实测数据（探索性，200 输入）

| 指标 | 实测值 | §5.2 门禁 | 判定 |
|------|--------|-----------|------|
| core 空闲估算 | 10,990,892 bytes（≈10.5 MiB） | ≤300MB | ✅ 远低于门禁 |
| 键入 p95（Ascii） | 45 µs | ≤16,700 µs | ✅ |
| 键入 p95（ImePreedit） | 15 µs | ≤16,700 µs | ✅ |
| 键入 p95（ImeCommit） | 15 µs | ≤16,700 µs | ✅ |
| 键入 p95（FullwidthPunctuation） | 15 µs | ≤16,700 µs | ✅ |
| 撤销一致性（脚本断言） | undo→redo 后逐字节一致 | 必须一致 | ✅ |
| BOM/混合换行保持 | `bom_kept: true`, mixed endings 保持 | 必须保持 | ✅ |
| 10MB 降级 | `degraded: true` 自动进入 | 按 §6.1 降级 | ✅ |

> 以上为 core 侧（两方案共享）数据；方案 A 的 IPC 与 WebView2 渲染开销、方案 B 的 egui 帧开销属于 RC-2 人工采集面（`LatencyStatsReport` 分 origin 显示已在两前端落地）。探索性数据不冒充门禁。

## 3. 判定链（AC-8）与分支走向

```text
1. §5.2 门禁核对（A、B 分别）：core 内存 ≤300MB ✅ / 总内存待 RC 采样 /
   键入 p95 ≤16.7ms ✅（四类 origin 全部通过）
2. A、B 均过门禁 → 优先选 A
3. A 不达标 且 B 可行且过门禁 → 切 B
4. 均不达标 → 回白夜审定
```

- **本轮脚本判定输出**：Round 1 曾输出 `PLAN_A_PREFERRED`（未采样内存被宽松计入通过）；Round 2 修正脚本门禁语义为三态——`total_memory_pass: null`（未采样）→ `overall: unknown` → 自动判定 `ESCALATE_TO_BAIYE_INSUFFICIENT_EVIDENCE`（证据不足不自行拍板）。core 侧可测维度（core 内存 ✅、四类 origin p95 ✅、撤销一致性 ✅）的**探索性信号仍指向 A**，但完整判定需待 RC-1/RC-2 人工证据补齐后复核。
- **该结论为探索性初判**：待 ① 参考机锁定、② RC-1/RC-2 真实 IME 与进程内存证据齐全后复核。**最终前端形态选择待白夜确认**，确认后执行需求案 §5.2 / §6.1 / §7.3 回写。
- 落选方案处置：代码归档不删除（移入 `apps/_archived/` 或 `crates/_archived/` 并从 workspace members 移除），保留可复活性；胜出方案成为 0.1.0 前端形态。

## 4. 方案 B 可行性（gpui 优先 → egui 备选，判定过程）

| 步骤 | 事实 |
|------|------|
| crates.io 发布状态 | **已发布**：`gpui 0.3.0`（sparse index 实查 `index.crates.io/gp/ui/gpui` 命中 0.3.0，含完整依赖清单）——「非 crates.io 发布」不成立 |
| Windows MSVC 构建链 | **实测通过**：探针 crate（`gpui = "0.3"`，空 main）`cargo check` 成功——「构建链要求过高」在编译层面不成立 |
| 输入模型适配成本 | gpui 0.3 的 IME/文本输入走 `gpui_platform` + `EntityInputHandler`（`platform.rs:2559`「interface for native text input, IME composition, and selection」）+ action/keybinding 体系；官方 `examples/input.rs` 约 700 行才呈现完整文本输入。本 spike 的 FrontendInputBridge 需要四相组字事件（composition_start/update/commit/cancel）显式映射，gpui 抽象层把组字折叠进 InputHandler 回调，四相映射需整体移植该示例层 |
| 运行时可行性 | gpui/Windows 需要 DirectX 渲染；本执行环境无 GUI 会话（自动化采样的窗口进程被宿主终止，实测 0xC000013A），DirectX 运行时**无法在本环境验证** |
| 结论 | 按需求既定备选顺序**切 egui**（eframe 0.29 wgpu 后端）。egui 直接暴露 `ImeEvent::Preedit/Commit/Disabled` 四相事件，与映射表一一对应，IME 口径可测。判定为 ⚠️ DEVIATION（design 原则 gpui 优先；本判定依据记录于此，供白夜复核，可随时以本节为基线重评 gpui） |
| 附带事实 | eframe 默认 glow/glutin 后端在本机构建脚本执行失败（os error 5/87，构建脚本无法执行）；切换 wgpu 后端后编译通过。该环境问题已记录于 `crates/frontend/Cargo.toml` 注释 |

## 5. §7.3 UE 调试与索引（占位节——独立 spike 项，本单不代做）

> 边界声明：以下仅为接口约束记录，供后续独立 spike 消费；本子需求**未执行任何 LLDB/Natvis/PDB/UBT 实操**。

- **PDB / debuginfo**：调试 `shimotsuki-core` 需在 `[profile.dev]`/`[profile.release]` 显式约定 `debug = true`（或 `debuginfo = "line-tables-only"`）；release 门禁测量与调试构建分离。
- **Natvis**：`ropey::Rope` 的 `.natvis` 可视化片段为**可选交付**（rope 内部为 chunked 树，建议按 chunk 切片展示）；未随本单交付。
- **compile_commands.json**：UBT 侧导出路径约定待 UE 工程侧 spike 确定；Rust 侧可由 `cargo build --export-cfg`/`bindgen` 类工具链对接（记录约定，不代做）。

## 6. 协议映射核定附录（SC-1）

| 项 | 核定结论 | 佐证 |
|----|---------|------|
| `ReportRenderSubmitted.timestamp_ns: u128` | serde 与 TS 绑定**双侧均为十进制 string**（core 内 `u128_decimal` serde helper + `ts(type = "string")`）；`u128::MAX` 全量程往返无损 | `timestamp_ns_u128_roundtrip_is_lossless` 测试 |
| `FileFingerprint.sha256: [u8; 32]` | 双侧 64 字符 hex string（`sha256` serde helper + `ts(type = "string")`） | corpus 往返逐字节相等测试 |
| `FileFingerprint.modified: Option<SystemTime>` | serde 原生 `{secs_since_epoch, nanos_since_epoch}`；TS 绑定同形对象覆盖（ts-rs 10.1 无 SystemTime builtin，实测） | ts-rs 编译期 + corpus 往返 |
| SystemTime 精度 | serde 在 Windows 经 FILETIME **100ns 粒度**序列化（实测 nanos …789 → …700）；NTFS 时间戳本身即 100ns 粒度，文件指纹语义无损；corpus 样本已按 100ns 对齐 | 独立探针复现 + corpus 对齐 |
| `u64` 字段（detection_id/input_seq/revision/len） | ts-rs 声明 `bigint`，wire JSON 为 `number`；TS 契约测试按 number 运行时核对、bigint 仅作类型安全标注（值 ≤ 2^53） | contract.test.ts `validate("bigint")` |
| `Range<usize>` | serde/ts-rs 均为 `{ start, end }` 对象 | 生成 bindings + corpus |

## 7. 已知观察项（移交 evaluator / 白夜）

1. **[Round 1 记录，Round 2 已修复] workspace 构建下 lex 测试失败**：`edit::lex::tests::incremental_refresh_converges_without_full_rescan`（sub-3 既有测试）在 `cargo test --workspace` 下确定性失败。Round 1 报告曾误判为「偶发 flake / 过滤跑必过」——**该表述失实**，实测为确定性失败。Round 2 根因定位（双层）：
   - **扫描器真 bug（本轮修复）**：`LineScanner::feed` 的 token 列偏移取自单次调用内计数（`abs = i`），而 `scan_buffer_line` 按 rope chunk 分段喂入——chunk 边界劈开行时第二段 token 的 `col_byte_offset` 全错（实测 workspace 构建 chunk 边界 503 劈开 line 30，`Close@12` 应为 `15`）。修复：`feed(base_offset, s)` 用累计 cursor；同时加严收敛比较 `token_kinds_eq` 含 `col_byte_offset`/`byte_len`（feedback 方向 4）。该 bug 同时影响生产正确性（folding/bracket 的 `absolute_offset` 换算），修复属正确性修复而非迁就测试。
   - **chunk 布局漂移根因（构建布局差异，非 ropey 缺陷）**：workspace 特性统一改变 `smallvec` 布局（`size_of::<SmallVec<[u8;16]>>` 32→24），ropey `MAX_BYTES` 为依赖该 size 的编译期常量 → 984→992 → chunk 边界 499→503（独立探针 `Rope::from_str + insert` 双构建实测复现）。
   - 修复后证据：`cargo test --workspace` 连续 3 次全绿（core 88 + protocol 6 + frontend 6）；默认 feature `cargo test -p shimotsuki-core` 88/88 零回归；既有测试断言零改动。
2. 人工组数据（多光标/IME/进程内存）待 RC-1/RC-2 补齐后更新本报告与 JSON。
3. 实现工时（`implementation_hours`）由白夜回填。
