# shimotsuki

Shimotsuki IDE — Rust core editing kernel + swappable frontend (ED-01 text editing core).

> 中文版：[README.md](README.md)

- Architecture: text state, commands and protocol live entirely in the Rust core (`crates/core`); frontends only render and dispatch input, and switching plans only swaps the frontend layer.
- Version control: git only.
- Detailed design and acceptance records: `.evolve/requirements/active/story-ed01-text-editing-core/`.

## Directory layout

| Path | Description |
|------|-------------|
| `crates/core` | Rust core: rope buffer, file I/O, edit commands/events, undo stack, IME, edit assists, large-file degradation, latency sampling |
| `crates/protocol` | Strongly-typed protocol contract: golden corpus + serde round-trip tests + ts-rs generated `bindings/ed01.d.ts` |
| `crates/frontend` | Frontend plan B (spike): egui/eframe(wgpu) native rendering + `FrontendInputBridge` (Rust) |
| `apps/desktop` | Frontend plan A (spike): Tauri 2 + WebView2 + TypeScript (`src-tauri/` host + `src/` TS) |
| `perf/scripts` | Benchmark and A/B comparison scripts (PowerShell) |
| `perf/baseline` | Baseline reports and data (formal gate conclusions land here) |
| `perf/exploratory` | Non-reference-machine exploratory data (`gate_enforced: false`, not a gate conclusion) |
| `perf/reference-machine.md` | §5.2 reference machine spec and sampling rules |

## Requirements

- Rust (cargo, edition 2021)
- Node.js + npm (plan A only; npmmirror or npm both work)
- Windows (primary verification platform; IME and atomic-write paths contain Windows-specific branches)

## Build and test

```bash
cd shimotsuki

# Workspace compile check (default features)
cargo check --workspace

# All unit tests (core 88 + protocol 6 + frontend 6)
cargo test --workspace
# Core only (contract hard-gate wording)
cargo test -p shimotsuki-core

# protocol feature (serde/ts-rs derives) compile check
cargo check --workspace --all-features

# Release tests
cargo test --release --workspace
```

## Running the frontend spikes

### Plan A (Tauri 2 + WebView2 + TS)

```bash
cd shimotsuki/apps/desktop

npm install            # first time
npm run dev            # Vite frontend + Tauri window (dev mode)
npm run tauri dev      # equivalent: Tauri CLI launch
npm run typecheck      # tsc --noEmit
npm test               # vitest contract tests (consume the golden corpus)
npm run tauri build    # release build
```

The Tauri host (`src-tauri`) owns a `Mutex<Document>` and exposes typed commands:
`open_file / execute / begin_input / viewport_slice / run_idle_step /
memory_budget_report / latency_stats`; `CoreEvent`s are forwarded from an mpsc
thread as Tauri events to the frontend.

### Plan B (native Rust, egui/eframe wgpu)

```bash
cd shimotsuki
cargo run -p shimotsuki-frontend --release
cargo test -p shimotsuki-frontend   # 6 bridge unit tests
```

> Plans A/B are the two A/B spike implementations coexisting; the final shape
> awaits the decision chain in `perf/baseline/ed01-ab-spike.md` (confirmation
> pending), after which the losing plan is archived under `_archived/`.

## Performance benchmarks

### 10MB typing latency (sub-4)

```powershell
# Exploratory run (non-reference machine, writes perf/exploratory/, gate_enforced=false)
powershell -ExecutionPolicy Bypass -File perf/scripts/ed01_latency.ps1 -AllowNonReferenceMachine -Runs 1 -WarmupRuns 0

# Formal reference-machine wording (lock the machine in perf/reference-machine.md first; writes perf/baseline/)
powershell -ExecutionPolicy Bypass -File perf/scripts/ed01_latency.ps1 -Runs 3 -WarmupRuns 1
```

Common parameters: `-MemoryProbe` (memory sampling), `-InputMode ascii|ime|fullwidth|mixed`,
`-FileSizeBytes` (default 10MB). Output includes overall plus
`Ascii / ImePreedit / ImeCommit / FullwidthPunctuation` p50/p95/p99; gate budget
is 16,700µs (one 60Hz frame).

### A/B spike comparison (sub-5)

```powershell
powershell -ExecutionPolicy Bypass -File perf/scripts/ed01_ab_spike.ps1 -AllowNonReferenceMachine
```

Collects the five metric groups (idle memory, typing p95, multi-cursor, IME +
fullwidth punctuation, undo consistency + implementation hours) for plans A/B
against the same 10MB fixture and the same input sequence, writing
`perf/baseline/ed01-ab-spike.md/.json`; on a non-reference machine output goes
to `perf/exploratory/`. GUI sampling and human-confirmation groups require a
GUI session; follow the report prompts.

### Shared input harness (invoked by the scripts; can be driven manually)

```bash
cargo run --release -p shimotsuki-core --example ed01_spike_harness -- \
  --fixture <path-to-10MB-file> --inputs 200
# Emits JSON lines: p95, core memory estimate, BOM/undo consistency, etc.
```

## Regenerating protocol bindings

TS bindings are generated one-way from Rust types; never hand-edit
`crates/protocol/bindings/ed01.d.ts`:

```bash
# bash
SHIMOTSUKI_REGEN_BINDINGS=1 cargo test -p shimotsuki-protocol
```

```powershell
# PowerShell
$env:SHIMOTSUKI_REGEN_BINDINGS = "1"; cargo test -p shimotsuki-protocol
```

The test compares the committed `.d.ts` against the regenerated artifact and
only passes when they are byte-identical.

## Licenses and third-party dependencies

Third-party dependencies are registered in `THIRD_PARTY_LICENSES.md`
(cargo + npm, item by item); any new dependency must have its in-package
LICENSE verified before registration. Apache-2.0 code excerpts require a
`NOTICE` attribution. Forking / vendoring third-party IDE repositories is
forbidden.
