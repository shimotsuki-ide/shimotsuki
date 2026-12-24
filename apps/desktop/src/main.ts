/**
 * Plan-A spike renderer / input wiring (WebView2 + TS).
 *
 * Shows viewport lines (monospace), preedit overlay, folding gutter driven by
 * FoldingDelta/FoldingChanged, degradation banner (LargeFileModeChanged),
 * read-only / external-change hints, and the output panel fed by
 * LatencyStatsReport. Every painted frame reports ReportRenderSubmitted and
 * idle frames run run_idle_step. No text buffer lives here.
 */
import type { CoreEvent, ViewportSlice } from "../../../crates/protocol/bindings/ed01";
import { FrontendInputBridge } from "./editor_input";

const FULLWIDTH = new Set(["，", "。", "！", "？", "（", "）"]);

const gutterEl = document.getElementById("gutter") as HTMLDivElement;
const editorEl = document.getElementById("editor") as HTMLDivElement;
const preeditEl = document.getElementById("preedit") as HTMLDivElement;
const bannerEl = document.getElementById("banner") as HTMLDivElement;
const noticeEl = document.getElementById("notice") as HTMLDivElement;
const outputEl = document.getElementById("output") as HTMLDivElement;

let slice: ViewportSlice | null = null; // render snapshot ONLY (no text authority)
let composition: string | null = null;
let foldedLines = new Map<number, boolean>(); // start_line -> collapsed (from core events)
let pendingDetection: number | null = null;
let frameRequested = false;

const bridge = new FrontendInputBridge(handleEvents);
bridge.attach().then(() => refreshSlice());

function handleEvents(events: CoreEvent[]): void {
  for (const event of events) {
    if ("LatencyStatsReport" in event) {
      const { stats, cold_start } = event.LatencyStatsReport;
      const ms = (us: number) => `${(us / 1000).toFixed(3)}ms`;
      outputEl.textContent =
        `LatencyStats${cold_start ? "（冷启动样本，仅记录）" : ""} ` +
        `p50=${ms(stats.p50_us)} p95=${ms(stats.p95_us)} p99=${ms(stats.p99_us)} ` +
        `max=${ms(stats.max_us)} count=${stats.count} over_budget=${stats.over_budget_count}\n` +
        `前端仅缓存视口快照；core 空闲估算见下方交叉核对。`;
      bridge.memoryBudgetReport().then((mem) => {
        outputEl.textContent +=
          `\ncore 空闲估算 ${(mem.total_core_estimate_bytes / 1048576).toFixed(1)} MiB`;
      });
    } else if ("LargeFileModeChanged" in event) {
      bannerEl.textContent = `降级模式：${event.LargeFileModeChanged.reason}`;
    } else if ("ReadOnlyWriteRejected" in event) {
      noticeEl.textContent = `只读禁止写入：${event.ReadOnlyWriteRejected.path}（${event.ReadOnlyWriteRejected.reason}）`;
    } else if ("ExternalChangeDetected" in event) {
      // u64 wire number despite bigint declaration (appendix ruling).
      pendingDetection = Number(event.ExternalChangeDetected.detection_id);
      noticeEl.textContent = `外部修改已检测 (id=${pendingDetection})`;
      const reload = document.createElement("button");
      reload.textContent = "重新加载";
      reload.onclick = () => resolve("Reload");
      const keep = document.createElement("button");
      keep.textContent = "继续编辑";
      keep.onclick = () => resolve("KeepEditing");
      noticeEl.appendChild(reload);
      noticeEl.appendChild(keep);
    } else if ("CompositionStarted" in event) {
      composition = event.CompositionStarted.preedit_text;
      showPreedit();
    } else if ("CompositionUpdated" in event) {
      composition = event.CompositionUpdated.preedit_text;
      showPreedit();
    } else if ("CompositionEnded" in event) {
      composition = null;
      preeditEl.style.display = "none";
    } else if ("FoldingDelta" in event) {
      const delta = event.FoldingDelta;
      for (const range of delta.changed) foldedLines.set(range.start_line, range.collapsed);
      for (const start of delta.removed_start_lines) foldedLines.delete(start);
    } else if ("FoldingChanged" in event) {
      foldedLines = new Map(event.FoldingChanged.ranges.map((r) => [r.start_line, r.collapsed]));
    }
  }
  refreshSlice();
}

function resolve(choice: "Reload" | "KeepEditing"): void {
  if (pendingDetection !== null) {
    bridge.resolveExternalChange(pendingDetection, choice);
    pendingDetection = null;
    noticeEl.textContent = "";
  }
}

function showPreedit(): void {
  if (composition === null) {
    preeditEl.style.display = "none";
    return;
  }
  preeditEl.textContent = composition;
  preeditEl.style.display = "block";
}

async function refreshSlice(): Promise<void> {
  slice = await bridge.viewportSlice(scrollFirstLine(), 40);
  renderSlice();
}

function scrollFirstLine(): number {
  const lineHeight = 17.55; // 13px * 1.35
  const first = Math.floor(editorEl.scrollTop / lineHeight);
  return Number.isFinite(first) && first > 0 ? first : 0;
}

function renderSlice(): void {
  if (!slice) return;
  gutterEl.textContent = "";
  for (const [startLine, collapsed] of foldedLines) {
    const fold = document.createElement("div");
    fold.className = "fold";
    fold.textContent = `${startLine + 1} ${collapsed ? "▸" : "▾"}`;
    fold.onclick = () =>
      bridge.executeCommand({ ToggleFold: { line: startLine } });
    gutterEl.appendChild(fold);
  }
  editorEl.textContent = "";
  for (const line of slice.lines) {
    const row = document.createElement("div");
    row.className = "line";
    row.textContent = line.text;
    editorEl.appendChild(row);
  }
}

// —— input mapping (design.md 统一输入映射表) ——

editorEl.addEventListener("keydown", (ev) => {
  const key = ev.key;
  if (composition !== null && key === "Escape") {
    bridge.compositionCancel();
    composition = null;
    showPreedit();
    return;
  }
  if (key === "Escape") {
    bridge.escapeCursors();
    return;
  }
  if (composition !== null) return; // IME owns the input flow
  if (ev.ctrlKey && (key === "z" || key === "Z")) {
    ev.shiftKey ? bridge.redoShortcut() : bridge.undoShortcut();
    ev.preventDefault();
    return;
  }
  if (ev.ctrlKey && (key === "y" || key === "Y")) {
    bridge.redoShortcut();
    ev.preventDefault();
    return;
  }
  if (key === "Enter") {
    bridge.pressEnter();
    ev.preventDefault();
  } else if (key === "Backspace") {
    bridge.pressBackspace();
    ev.preventDefault();
  } else if (key === "Delete") {
    bridge.pressDeleteForward();
    ev.preventDefault();
  } else if (key.length === 1 && !ev.ctrlKey && !ev.altKey) {
    const origin = FULLWIDTH.has(key) ? "FullwidthPunctuation" : "Ascii";
    bridge.typeText(key, origin);
    ev.preventDefault();
  }
});

editorEl.addEventListener("click", (ev) => {
  if (!ev.altKey) return;
  // Spike-simplified click target: start byte of the first snapshot line,
  // provided by core (ViewportLine.start_byte) — no local offset mapping.
  const offset = slice?.lines[0]?.start_byte;
  if (offset !== undefined) bridge.altClick(offset);
});

// IME composition events (WebView2): full preedit text each update.
document.addEventListener("compositionstart", (ev) => {
  composition = ev.data ?? "";
  bridge.compositionStart(composition);
});
document.addEventListener("compositionupdate", (ev) => {
  composition = ev.data ?? "";
  bridge.compositionUpdate(composition); // FULL text, not incremental
});
document.addEventListener("compositionend", (ev) => {
  const text = ev.data ?? "";
  if (text.length > 0) {
    bridge.compositionCommit(text);
  } else {
    bridge.compositionCancel(); // cancelled compositionend
  }
  composition = null;
  showPreedit();
});

editorEl.addEventListener("scroll", () => {
  bridge.viewportChanged(scrollFirstLine(), 40).then(renderSlice);
});

// Frame loop: after paint → render receipt (double-clock step 2), idle step.
function frame(): void {
  if (!frameRequested) {
    frameRequested = true;
    requestAnimationFrame(() => {
      frameRequested = false;
      bridge
        .reportRenderSubmitted(`${Date.now()}000000`) // ms → ns decimal string
        .then(() => bridge.runIdleStep())
        .catch(() => {});
    });
  }
  requestAnimationFrame(frame);
}
requestAnimationFrame(frame);

// Ctrl+S → save via the host's strong pre-save verification.
document.addEventListener("keydown", (ev) => {
  if (ev.ctrlKey && (ev.key === "s" || ev.key === "S")) {
    bridge.saveFile();
    ev.preventDefault();
  }
});
