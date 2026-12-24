# shimotsuki

Shimotsuki IDE — Rust core 编辑内核 + 可替换前端（ED-01 文本编辑核心）。

> English version: [README_EN.md](README_EN.md)

- 架构：文本状态、命令与协议全部在 Rust core（`crates/core`），前端只做展示与输入，方案切换只替换前端层。
- 版本控制：仅 git。
- 详细设计与验收记录见 `.evolve/requirements/active/story-ed01-text-editing-core/`。

## 目录结构

| 路径 | 说明 |
|-----|------|
| `crates/core` | Rust core：rope 缓冲、文件 I/O、编辑命令/事件、撤销栈、IME、编辑辅助、大文件降级、延迟采样 |
| `crates/protocol` | 强类型协议契约：golden corpus + serde 往返测试 + ts-rs 生成 `bindings/ed01.d.ts` |
| `crates/frontend` | 前端方案 B（spike）：egui/eframe(wgpu) 原生渲染 + `FrontendInputBridge` Rust 实现 |
| `apps/desktop` | 前端方案 A（spike）：Tauri 2 + WebView2 + TypeScript（`src-tauri/` host + `src/` TS） |
| `perf/scripts` | 基准与 A/B 对比脚本（PowerShell） |
| `perf/baseline` | 基线报告与数据（正式门禁结论落这里） |
| `perf/exploratory` | 非参考机探索性数据（`gate_enforced: false`，不作为门禁结论） |
| `perf/reference-machine.md` | §5.2 参考机规格与采样口径 |

## 环境要求

- Rust（cargo，edition 2021）
- Node.js + npm（仅方案 A；依赖经 npmmirror 或 npm 均可）
- Windows（当前主要验证平台；IME 与原子写路径含 Windows 特有分支）

## 构建与测试

```bash
cd shimotsuki

# 全仓编译检查（默认 feature）
cargo check --workspace

# 全部单测（core 88 + protocol 6 + frontend 6）
cargo test --workspace
# 仅跑 core（合同硬门禁口径）
cargo test -p shimotsuki-core

# protocol feature（serde/ts-rs 序列化派生）编译检查
cargo check --workspace --all-features

# Release 测试
cargo test --release --workspace
```

## 运行前端 spike

### 方案 A（Tauri 2 + WebView2 + TS）

```bash
cd shimotsuki/apps/desktop

npm install            # 首次
npm run dev            # Vite 前端 + Tauri 窗口（开发模式）
npm run tauri dev      # 等价：Tauri CLI 启动
npm run typecheck      # tsc --noEmit
npm test               # vitest 契约测试（消费 golden corpus）
npm run tauri build    # 发布构建
```

Tauri host（`src-tauri`）持有 `Mutex<Document>`，提供 `open_file / execute / begin_input /
viewport_slice / run_idle_step / memory_budget_report / latency_stats` 等类型化命令；
`CoreEvent` 经 mpsc 线程转发为 Tauri event 推送给前端。

### 方案 B（原生 Rust，egui/eframe wgpu）

```bash
cd shimotsuki
cargo run -p shimotsuki-frontend --release
cargo test -p shimotsuki-frontend   # bridge 单测 6 项
```

> 方案 A/B 为 A/B spike 双实现并存，最终形态待 `perf/baseline/ed01-ab-spike.md` 判定链
> 结论经确认后归档落选方（`_archived/`）。

## 性能基准

### 10MB 键入延迟（sub-4）

```powershell
# 探索性运行（非参考机，写 perf/exploratory/，gate_enforced=false）
powershell -ExecutionPolicy Bypass -File perf/scripts/ed01_latency.ps1 -AllowNonReferenceMachine -Runs 1 -WarmupRuns 0

# 参考机正式口径（需先在 perf/reference-machine.md 锁定参考机，写 perf/baseline/）
powershell -ExecutionPolicy Bypass -File perf/scripts/ed01_latency.ps1 -Runs 3 -WarmupRuns 1
```

常用参数：`-MemoryProbe`（内存采样）、`-InputMode ascii|ime|fullwidth|mixed`、
`-FileSizeBytes`（默认 10MB）。输出含总体与 `Ascii / ImePreedit / ImeCommit /
FullwidthPunctuation` 四类 origin 的 p50/p95/p99，门禁 16,700µs（60Hz 一帧）。

### A/B spike 对比（sub-5）

```powershell
powershell -ExecutionPolicy Bypass -File perf/scripts/ed01_ab_spike.ps1 -AllowNonReferenceMachine
```

同一 10MB fixture、同一输入序列对方案 A/B 采集五组数据（空闲内存、键入 p95、多光标、
IME + 全角标点、撤销一致性 + 实现耗时），输出 `perf/baseline/ed01-ab-spike.md/.json`；
非参考机时落 `perf/exploratory/`。GUI 采样与人工确认组需在有 GUI 会话的环境按报告提示操作。

### 共用输入 harness（脚本内部调用，也可手动驱动）

```bash
cargo run --release -p shimotsuki-core --example ed01_spike_harness -- \
  --fixture <10MB文件路径> --inputs 200
# 输出 JSON 行：p95、core 内存估算、BOM/undo 一致性等
```

## 协议绑定再生成

TS 绑定由 Rust 类型单向生成，禁止手改 `crates/protocol/bindings/ed01.d.ts`：

```bash
# bash
SHIMOTSUKI_REGEN_BINDINGS=1 cargo test -p shimotsuki-protocol
```

```powershell
# PowerShell
$env:SHIMOTSUKI_REGEN_BINDINGS = "1"; cargo test -p shimotsuki-protocol
```

测试会比对已提交的 `.d.ts` 与再生成产物，逐字节一致才通过。

## 许可证与第三方依赖

第三方依赖登记见 `THIRD_PARTY_LICENSES.md`（cargo + npm 逐项）；新增依赖须先核对包内
LICENSE 并登记。Apache-2.0 摘用代码片段需在 `NOTICE` 署名。禁止 fork / vendored 第三方
IDE 仓库。
