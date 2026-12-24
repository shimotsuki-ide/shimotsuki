# ED-01 Reference Machine and Sampling Rules (§5.2 / AC-1)

> 中文版：[reference-machine.md](reference-machine.md)

> Current status: **the reference machine is not locked yet — records only, no
> gate enforcement**. This file fixes the §5.2 spec and the reproducible
> sampling rules. Until the reference machine model and its Defender real-time
> scanning status are confirmed, `perf/scripts/ed01_latency.ps1` writes results
> to `perf/exploratory/` with `gate_enforced: false` and must not be presented
> as a `perf/baseline/` gate conclusion.

## 1. Reference machine spec (§5.2)

| Dimension | Locked value |
|-----------|--------------|
| OS | Windows 11 x64 |
| CPU | 8 cores / 16 threads |
| Memory | 32 GB |
| Storage | NVMe SSD |
| Display | 1080p 60Hz |
| Antivirus | Windows Defender real-time scanning disabled |
| Cargo profile | `release` (`cargo 1.100.1` / `rustc 1.100.1` or newer) |

Fields pending lock-in: machine model, `machine-id`, actual Defender policy,
measured display refresh rate. Once locked, fill this section and set
`reference_machine_locked` to "local spec fully matches".

### Reference machine identification commands

```powershell
Get-CimInstance Win32_OperatingSystem | Select-Object Caption, TotalVisibleMemorySize
Get-CimInstance Win32_Processor | Select-Object Name, NumberOfCores, NumberOfLogicalProcessors
Get-CimInstance Win32_DiskDrive | Select-Object Model, MediaType
Get-MpComputerStatus | Select-Object RealTimeProtectionEnabled
```

`ed01_latency.ps1` collects these fields automatically and records them under
the `machine` node of the summary JSON; if the spec is unmet and
`-AllowNonReferenceMachine` was not passed explicitly, results go to
`perf/exploratory/` with exit code 2.

## 2. One-shot rerun and baseline output

```powershell
# Reference machine (after spec lock-in)
powershell -ExecutionPolicy Bypass -File shimotsuki/perf/scripts/ed01_latency.ps1 -Runs 3 -WarmupRuns 1

# Non-reference-machine exploration (first round): record only, no gate
powershell -ExecutionPolicy Bypass -File shimotsuki/perf/scripts/ed01_latency.ps1 -AllowNonReferenceMachine -Runs 1 -WarmupRuns 0 -MemoryProbe
```

The script invokes `cargo run --release --example ed01_latency -- --fixture
<tmp> --runs N --warmup M --input-mode mixed --json`; the harness generates a
10MB BOM + mixed CRLF/LF C# fixture (UTF-8 BOM on the first line, untouched
line endings preserved) and executes 1000 deterministic mixed inputs, emitting
per-sample JSON lines.

- Baseline naming: `perf/baseline/<machine-id>/<yyyyMMdd>-ed01-latency.json`
- Exploratory naming: `perf/exploratory/<yyyyMMdd>-ed01-latency.json`
- Summary JSON fields: `machine`, `cargo_profile`, `fixture`, `input_mode`,
  `runs`, `warmup_runs`, `sample_count`, `cold_start_excluded`,
  `cold_start_rule`, `gate_budget_us: 16700`, `gate_pass`, `gate_enforced`,
  `stats` (`overall` plus `Ascii`/`ImePreedit`/`ImeCommit`/
  `FullwidthPunctuation` with `p50_us`/`p95_us`/`p99_us`/`max_us`/
  `over_budget_count`), `memory_probe`, `render_receipt`.

## 3. Cold-start exclusion and percentile formulas

- **Cold-start window**: after `Document::open_file` / `ReloadFile`, the
  window is "first 5 seconds" or "first 120 input samples", whichever comes
  **first**; samples inside get `cold_start = true`, are written to JSON but
  excluded from `stats()` and gate decisions.
- **Dual clocks**: `duration_us = render_timestamp_ns - input_timestamp_ns`
  (frontend reports back via `CoreCommand::ReportRenderSubmitted { input_seq,
  timestamp_ns }`); without a render receipt it degrades to
  `CommandCompleted - InputReceived` with `core_only = true`, representing
  only the Rust core command duration — end-to-end render p95 is verified by
  RC-1 on a real frontend.
- **nearest-rank percentiles**: ascending samples `d[0..n-1]`,
  `rank = ceil(p/100 * n)`, `pXX_us = d[rank - 1]` (e.g. n=100 → p95 = `d[94]`).
- **Gate**: `gate_budget_us = 16700` (one 60Hz frame, 16.7ms); the core-internal
  target is `CORE_BUDGET_US = 8000`, leaving ~8.7ms for frontend rendering.
  The overall p95 and the p95 of all four origin classes
  (`Ascii` / `ImePreedit` / `ImeCommit` / `FullwidthPunctuation`) must be
  ≤ 16,700µs for `gate_pass = true`; `gate_enforced = true` only after the
  reference machine is locked.

## 4. Input sequence (incl. Chinese IME and fullwidth punctuation)

The `mixed` mode loops every 10 steps over:

1. ASCII single-character inserts (`a`..`z`)
2. Chinese IME `CompositionStart("ni")` → `CompositionUpdate("nihao")` → `CompositionCommit`
3. Fullwidth punctuation `，。！？（）？` inserted character by character
4. Newline `InsertNewline` (inherits the line's CRLF/LF)
5. `Undo` → `Redo`
6. Multi-cursor `SetSelection` (3 cursors) + `InsertText`
7. `Backspace`

`InputOrigin` enum: `Ascii`, `ImePreedit`, `ImeCommit`,
`FullwidthPunctuation`, `MultiCursor`, `Newline`, `UndoRedo`; the gate covers
the four core input origins.

## 5. Memory budget rules (§6.1)

- `Document::memory_budget_report()` reports `rope_bytes`,
  `line_ending_bytes`, `lex_bytes`, `folding_bytes`, `undo_bytes`,
  `latency_bytes` and `total_core_estimate_bytes`.
- Rust core idle ≤ 300MB; total idle ≤ 1.2GB (target 800MB); growth over 30
  idle minutes ≤ 10%.
- In degraded mode the `UndoStack` caps tighten to 500 entries / 16MiB,
  sharing the memory budget; `perf/scripts/ed01_latency.ps1 -MemoryProbe`
  records `max_core_estimate_bytes`, and the 30-minute growth is evidenced
  manually by RC-3.

## 6. Large-file degradation and hot-path rules

- Files ≥ 10MiB enter `LargeFileMode::Degraded` and emit
  `LargeFileModeChanged` with the open event; degradation only disables/defers
  whole-file real-time lexing/folding and whole-file bracket scanning — it
  never forbids editing, IME, undo/redo, find/replace, indentation or saving.
- Degraded mode keeps only per-1024-line `LexCheckpoint`s and in-window
  `LexLine`s (`viewport_lines=200`, `viewport_margin_lines=100`,
  `viewport_max_bytes=512KiB`); the edit hot path emits only bounded
  `FoldingDelta`s (`max_fold_delta_ranges=256`), and `FoldingChanged` is
  reserved for full synchronization.
- The edit path is fully closed-loop inside the Rust core with no Roslyn /
  LSP / background-task synchronous waiting; idle slicing
  `Document::run_idle_step()` is called by the frontend on idle frames,
  ≤ `idle_chunk_lines` (default 2000 lines) per step, and must not be called
  inside `execute` / `save_file`.
