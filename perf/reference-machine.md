# ED-01 参考机与采样口径（§5.2 / AC-1）

> English version: [reference-machine_EN.md](reference-machine_EN.md)

> 首轮状态：**参考机尚未锁定，仅记录不设门禁**。本文件固化 §5.2 规格与可复跑口径；在参考机型号与 Defender 实时扫描状态确认前，`perf/scripts/ed01_latency.ps1` 将结果写入 `perf/exploratory/` 并标记 `gate_enforced: false`，不冒充 `perf/baseline/` 门禁结论。

## 1. 参考机规格（§5.2）

| 维度 | 锁定值 |
|-----|-------|
| 操作系统 | Windows 11 x64 |
| CPU | 8 核 16 线程 |
| 内存 | 32 GB |
| 存储 | NVMe SSD |
| 显示 | 1080p 60Hz |
| 防病毒 | Windows Defender 实时扫描关闭 |
| Cargo profile | `release`（`cargo 1.100.1` / `rustc 1.100.1` 或更新） |

待锁定字段：参考机型号、`machine-id`、实际 Defender 策略、显示刷新率实测值。锁定后填入本节并把 `reference_machine_locked` 判定为本机规格全匹配。

### 参考机识别命令

```powershell
Get-CimInstance Win32_OperatingSystem | Select-Object Caption, TotalVisibleMemorySize
Get-CimInstance Win32_Processor | Select-Object Name, NumberOfCores, NumberOfLogicalProcessors
Get-CimInstance Win32_DiskDrive | Select-Object Model, MediaType
Get-MpComputerStatus | Select-Object RealTimeProtectionEnabled
```

`ed01_latency.ps1` 自动采集上述字段并在汇总 JSON 的 `machine` 节点留证；未满足规格且未显式传 `-AllowNonReferenceMachine` 时写 `perf/exploratory/` 并以退出码 2 提示。

## 2. 一键复跑与基线落盘

```powershell
# 参考机（规格锁定后）
powershell -ExecutionPolicy Bypass -File shimotsuki/perf/scripts/ed01_latency.ps1 -Runs 3 -WarmupRuns 1

# 非参考机探索（首轮）：仅记录不设门禁
powershell -ExecutionPolicy Bypass -File shimotsuki/perf/scripts/ed01_latency.ps1 -AllowNonReferenceMachine -Runs 1 -WarmupRuns 0 -MemoryProbe
```

脚本调用 `cargo run --release --example ed01_latency -- --fixture <tmp> --runs N --warmup M --input-mode mixed --json`，由 harness 生成 10MB BOM + 混合 CRLF/LF C# fixture（首行 UTF-8 BOM，未触及行行尾不变）并执行 1000 次确定性混合输入，输出逐样本 JSON 行。

- 基线文件命名：`perf/baseline/<machine-id>/<yyyyMMdd>-ed01-latency.json`
- 探索文件命名：`perf/exploratory/<yyyyMMdd>-ed01-latency.json`
- 汇总 JSON 字段：`machine`、`cargo_profile`、`fixture`、`input_mode`、`runs`、`warmup_runs`、`sample_count`、`cold_start_excluded`、`cold_start_rule`、`gate_budget_us: 16700`、`gate_pass`、`gate_enforced`、`stats`（`overall` 与 `Ascii`/`ImePreedit`/`ImeCommit`/`FullwidthPunctuation` 的 `p50_us`/`p95_us`/`p99_us`/`max_us`/`over_budget_count`）、`memory_probe`、`render_receipt`。

## 3. 冷启动排除与分位数公式

- **冷启动窗口**：`Document::open_file` / `ReloadFile` 后，取「前 5 秒」与「前 120 个输入样本」中**先到者**为冷启动窗口；窗口内样本 `cold_start = true`，写入 JSON 但被 `stats()` 与门禁判定排除。
- **双时钟**：`duration_us = render_timestamp_ns - input_timestamp_ns`（前端经 `CoreCommand::ReportRenderSubmitted { input_seq, timestamp_ns }` 回传）；未收到渲染回执时退化为 `CommandCompleted - InputReceived` 且 `core_only = true`，仅代表 Rust core 命令耗时，端到端渲染 p95 由 RC-1 在真实前端验证。
- **nearest-rank 分位数**：升序样本 `d[0..n-1]`，`rank = ceil(p/100 * n)`，`pXX_us = d[rank - 1]`（如 n=100 时 p95 = `d[94]`）。
- **门禁**：`gate_budget_us = 16700`（60Hz 一帧 16.7ms）；`core` 内部目标 `CORE_BUDGET_US = 8000`，为前端渲染留约 8.7ms。总体与 `Ascii` / `ImePreedit` / `ImeCommit` / `FullwidthPunctuation` 四类 origin 的 p95 均须 ≤ 16,700µs 才算 `gate_pass = true`；仅参考机锁定后 `gate_enforced = true`。

## 4. 输入序列（含中文 IME 与全角标点）

`mixed` 模式每 10 步循环覆盖：

1. ASCII 单字符插入（`a`..`z`）
2. 中文 IME `CompositionStart("ni")` → `CompositionUpdate("nihao")` → `CompositionCommit`
3. 全角标点 `，。！？（）？` 逐字插入
4. 换行 `InsertNewline`（沿用所在行 CRLF/LF）
5. `Undo` → `Redo`
6. 多光标 `SetSelection`（3 光标）+ `InsertText`
7. `Backspace`

`InputOrigin` 枚举：`Ascii`、`ImePreedit`、`ImeCommit`、`FullwidthPunctuation`、`MultiCursor`、`Newline`、`UndoRedo`；门禁同时覆盖四类核心输入 origin。

## 5. 内存预算口径（§6.1）

- `Document::memory_budget_report()` 给出 `rope_bytes`、`line_ending_bytes`、`lex_bytes`、`folding_bytes`、`undo_bytes`、`latency_bytes` 与 `total_core_estimate_bytes`。
- Rust core 空闲 ≤ 300MB；总空闲 ≤ 1.2GB（目标 800MB）；空闲 30 分钟增长 ≤ 10%。
- 降级模式 `UndoStack` 上限收紧至 500 条 / 16MiB，与内存预算共享约束；`perf/scripts/ed01_latency.ps1 -MemoryProbe` 记录 `max_core_estimate_bytes`，30 分钟增长由 RC-3 人工留证。

## 6. 大文件降级与热路径口径

- 文件字节数 ≥ 10MiB 进入 `LargeFileMode::Degraded`，随打开事件下发 `LargeFileModeChanged`；降级仅关闭/延迟全文件实时词法/折叠与全文件括号扫描，不禁止编辑、IME、撤销/重做、查找替换、缩进或保存。
- 降级模式仅保留每 1024 行 `LexCheckpoint` 与窗口内 `LexLine`（`viewport_lines=200`、`viewport_margin_lines=100`、`viewport_max_bytes=512KiB`），编辑热路径仅发有界 `FoldingDelta`（`max_fold_delta_ranges=256`），`FoldingChanged` 仅用于全量同步。
- 编辑链路完全在 Rust core 闭环，无 Roslyn / LSP / 后台任务同步等待；空闲分片 `Document::run_idle_step()` 由前端在空闲帧调用，单次 ≤ `idle_chunk_lines`（默认 2000 行），不得在 `execute` / `save_file` 中调用。
