/**
 * Plan-A spike renderer / input wiring (WebView2 + TS).
 *
 * Shows viewport lines (monospace), preedit overlay, folding gutter driven by
 * FoldingDelta/FoldingChanged, degradation banner (LargeFileModeChanged),
 * read-only / external-change hints, and the output panel fed by
 * LatencyStatsReport. Every painted frame reports ReportRenderSubmitted and
 * idle frames run run_idle_step. No text buffer lives here.
 *
 * Highlight rendering consumes only HighlightSpansReady.spans and
 * ThemeChanged.palette retrieved through pull-based QueryHighlightSpans.
 */
import type {
  CoreCommand,
  CoreEvent,
  HighlightSpanWire,
  LatencyStats,
  ThemeMode,
  ThemePalette,
  ThemeSlot,
  ViewportLine,
  ViewportSlice,
} from "../../../crates/protocol/bindings/ed01";
import uiTheme from "../../../resources/ui_theme.json";
import { FrontendInputBridge } from "./editor_input";
import { DirtyTracker, mountSearchPopup } from "./search_everywhere";
import type { FlatResult, SearchPopupController } from "./search_everywhere";

const FULLWIDTH = new Set(["，", "。", "！", "？", "（", "）"]);
const VISIBLE_LINES = 40;
const HIGHLIGHT_POLL_INTERVAL_FRAMES = 6;

// Read-only single source of truth (ED-04 sub-1); never copied or persisted here.
type ThemeModeValue = "Light" | "Dark";
type ChromePalette = typeof uiTheme.chrome.light;
type StringKey = keyof typeof uiTheme.strings.zh_cn;
const chrome: Record<ThemeModeValue, ChromePalette> = {
  Light: uiTheme.chrome.light,
  Dark: uiTheme.chrome.dark,
};
const strings: Record<StringKey, string> = uiTheme.strings.zh_cn;

/** Looks up an externalized string and fills `{param}` placeholders. */
export function tr(key: StringKey, params?: Record<string, string | number>): string {
  const raw = strings[key];
  if (!params) return raw;
  return raw.replace(/\{(\w+)\}/g, (match, name: string) =>
    Object.prototype.hasOwnProperty.call(params, name) ? String(params[name]) : match,
  );
}

/** Maps the 12 chrome keys of the requested mode onto CSS custom properties. */
export function chromeVariables(mode: ThemeMode): Record<string, string> {
  const palette = chrome[mode];
  return {
    "--chrome-background": palette.background,
    "--chrome-foreground": palette.foreground,
    "--chrome-gutter-background": palette.gutter_background,
    "--chrome-gutter-foreground": palette.gutter_foreground,
    "--chrome-border": palette.border,
    "--chrome-selection": palette.selection,
    "--chrome-button-background": palette.button_background,
    "--chrome-button-foreground": palette.button_foreground,
    "--chrome-banner-foreground": palette.banner_foreground,
    "--chrome-notice-foreground": palette.notice_foreground,
    "--chrome-preedit-background": palette.preedit_background,
    "--chrome-preedit-border": palette.preedit_border,
  };
}

export function degradeBannerText(reason: string, hint: string): string {
  return `${tr("degrade_banner_prefix")}${reason}${hint ? tr("degrade_banner_hint_format", { hint }) : ""}`;
}

export type ByteRange = { start_byte: number; end_byte: number };
export type ColoredSegment = { text: string; slot: ThemeSlot | null; color: string | null };

/** UTF-8 byte length of a single Unicode code point (1 / 2 / 3 / 4). */
export function utf8CharByteLength(ch: string): number {
  const cp = ch.codePointAt(0) ?? 0;
  if (cp <= 0x7f) return 1;
  if (cp <= 0x7ff) return 2;
  if (cp <= 0xffff) return 3;
  return 4;
}

/** Maps BOM-stripped absolute UTF-8 byte offsets to JS UTF-16 code unit indices. */
export function byteToUtf16Map(line: ViewportLine): Map<number, number> {
  const map = new Map<number, number>();
  let byteOffset = line.start_byte;
  let utf16Index = 0;
  for (const ch of line.text) {
    map.set(byteOffset, utf16Index);
    byteOffset += utf8CharByteLength(ch);
    utf16Index += ch.length;
  }
  map.set(line.end_byte, line.text.length);
  return map;
}

/** Picks the innermost (shortest) span covering the given byte segment. */
export function pickInnermostSpan(segment: ByteRange, spans: HighlightSpanWire[]): HighlightSpanWire | null {
  let best: HighlightSpanWire | null = null;
  for (const span of spans) {
    if (span.start_byte > segment.start_byte || span.end_byte < segment.end_byte) continue;
    const length = span.end_byte - span.start_byte;
    const bestLength = best === null ? Infinity : best.end_byte - best.start_byte;
    if (
      best === null ||
      length < bestLength ||
      (length === bestLength && span.start_byte > best.start_byte)
    ) {
      best = span;
    }
  }
  return best;
}

/** Splits one viewport line by UTF-8 span boundaries into colored/plain segments. */
export function splitLineIntoColoredSegments(
  line: ViewportLine,
  spans: HighlightSpanWire[],
  palette: ThemePalette | null,
): ColoredSegment[] {
  const plain: ColoredSegment[] = [{ text: line.text, slot: null, color: null }];
  if (!palette || spans.length === 0 || line.text.length === 0) return plain;

  const overlapping = spans.filter(
    (s) => s.end_byte > line.start_byte && s.start_byte < line.end_byte,
  );
  if (overlapping.length === 0) return plain;

  const cuts = new Set<number>([line.start_byte, line.end_byte]);
  for (const s of overlapping) {
    if (s.start_byte > line.start_byte && s.start_byte < line.end_byte) cuts.add(s.start_byte);
    if (s.end_byte > line.start_byte && s.end_byte < line.end_byte) cuts.add(s.end_byte);
  }
  const boundaries = [...cuts].sort((a, b) => a - b);
  const map = byteToUtf16Map(line);
  // A cut inside a multibyte character cannot map to a UTF-16 boundary: fall back to plain text.
  if (boundaries.some((b) => !map.has(b))) return plain;

  const result: ColoredSegment[] = [];
  for (let i = 0; i + 1 < boundaries.length; i++) {
    const segment = { start_byte: boundaries[i], end_byte: boundaries[i + 1] };
    if (segment.end_byte <= segment.start_byte) continue;
    const winner = pickInnermostSpan(segment, overlapping);
    const rgb = winner ? palette.slots[winner.slot] : undefined;
    result.push({
      text: line.text.slice(map.get(segment.start_byte)!, map.get(segment.end_byte)!),
      slot: rgb && winner ? winner.slot : null,
      color: rgb ? `rgb(${rgb.r},${rgb.g},${rgb.b})` : null,
    });
  }
  return result;
}

// —— DOM references (assigned inside bootstrap, guarded for node/import safety) ——

let gutterEl: HTMLDivElement;
let editorEl: HTMLDivElement;
let preeditEl: HTMLDivElement;
let bannerEl: HTMLDivElement;
let noticeEl: HTMLDivElement;
let outputEl: HTMLDivElement;
let themeButton: HTMLButtonElement;
let highlightButton: HTMLButtonElement;

let slice: ViewportSlice | null = null; // render snapshot ONLY (no text authority)
let composition: string | null = null;
let foldedLines = new Map<number, boolean>(); // start_line -> collapsed (from core events)
let pendingDetection: number | null = null;
let frameRequested = false;
let frameCount = 0;

// Highlight render inputs (core-authoritative, never parsed locally).
let palette: ThemePalette | null = null;
let spans: HighlightSpanWire[] = [];
let themeMode: ThemeMode = "Light";
let highlightEnabled = true;
let pollInFlight = false;
let lastLatency: { stats: LatencyStats; coldStart: boolean } | null = null;
let lastCoreEstimateMib: number | null = null;

const bridge = new FrontendInputBridge(handleEvents);

// nav-01 sub-3: revision-fingerprint dirty tracking (S0 gate, DD-1) plus the
// Search Everywhere popup controller handle (mounted in bootstrap).
const dirtyTracker = new DirtyTracker();
let searchPopup: SearchPopupController | null = null;

/** Pull-based viewport span query (sub-3 risk 17 D1: no push-model delta in degraded tier). */
function pollHighlightSpans(): void {
  if (pollInFlight) return;
  pollInFlight = true;
  bridge
    .executeCommand({
      QueryHighlightSpans: { first_line: scrollFirstLine(), line_count: VISIBLE_LINES },
    })
    .catch(() => {
      pollInFlight = false;
    });
}

/** Writes the 12 chrome variables onto <html>; core's ThemeChanged is the sole caller. */
export function applyChrome(mode: ThemeMode): void {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  for (const [name, value] of Object.entries(chromeVariables(mode))) {
    root.style.setProperty(name, value);
  }
  root.style.colorScheme = mode === "Dark" ? "dark" : "light";
  root.setAttribute("data-theme", mode === "Dark" ? "dark" : "light");
}

/** Formats a cached LatencyStatsReport using only externalized strings. */
export function formatLatencyOutput(
  stats: LatencyStats,
  coldStart: boolean,
  coreEstimateMib: number | null,
): string {
  const ms = (us: number | bigint) => `${(Number(us) / 1000).toFixed(3)}ms`;
  let text =
    `LatencyStats${coldStart ? tr("latency_cold_start_note") : ""} ` +
    `p50=${ms(stats.p50_us)} p95=${ms(stats.p95_us)} p99=${ms(stats.p99_us)} ` +
    `max=${ms(stats.max_us)} count=${stats.count} over_budget=${stats.over_budget_count}\n` +
    tr("latency_frontend_note");
  if (coreEstimateMib !== null) {
    text += `\n${tr("core_estimate_label", { core: coreEstimateMib.toFixed(1) })}`;
  }
  return text;
}

/** Assembles the output panel from the cached report and resource strings. */
export function renderOutputText(): string {
  if (lastLatency === null) return tr("output_panel_title");
  return formatLatencyOutput(lastLatency.stats, lastLatency.coldStart, lastCoreEstimateMib);
}

/** Refreshes DOM-only strings (toolbar + output panel); sends zero commands. */
export function applyStrings(): void {
  if (typeof document === "undefined") return;
  updateToolbar();
  if (outputEl) outputEl.textContent = renderOutputText();
}

function handleEvents(events: CoreEvent[]): void {
  let needsRefresh = false;
  for (const event of events) {
    if ("HighlightSpansReady" in event) {
      spans = event.HighlightSpansReady.spans;
      pollInFlight = false;
      renderSlice(); // no refreshSlice / no QueryHighlightSpans — avoids the feedback loop
    } else if ("ThemeChanged" in event) {
      palette = event.ThemeChanged.palette;
      themeMode = event.ThemeChanged.theme;
      applyChrome(themeMode);
      applyStrings();
      renderSlice(); // incremental recolor with cached spans; no extra commands
    } else if ("LargeFileModeChanged" in event) {
      const reason = event.LargeFileModeChanged.reason;
      let hint = "";
      if (reason.includes("highlight user override: disabled") || !highlightEnabled) {
        hint = tr("highlight_disabled_hint");
      } else if (reason.includes("highlight user override")) {
        hint = tr("highlight_auto_hint");
      }
      bannerEl.textContent = degradeBannerText(reason, hint);
      needsRefresh = true;
    } else if ("LatencyStatsReport" in event) {
      const { stats, cold_start } = event.LatencyStatsReport;
      lastLatency = { stats, coldStart: cold_start };
      lastCoreEstimateMib = null;
      outputEl.textContent = renderOutputText();
      bridge.memoryBudgetReport().then((mem) => {
        lastCoreEstimateMib = mem.total_core_estimate_bytes / 1048576;
        outputEl.textContent = renderOutputText();
      });
    } else if ("ReadOnlyWriteRejected" in event) {
      noticeEl.textContent = tr("readonly_write_rejected", {
        path: event.ReadOnlyWriteRejected.path,
        reason: event.ReadOnlyWriteRejected.reason,
      });
    } else if ("ExternalChangeDetected" in event) {
      // u64 wire number despite bigint declaration (appendix ruling).
      pendingDetection = Number(event.ExternalChangeDetected.detection_id);
      noticeEl.textContent = tr("external_change_detected", { id: pendingDetection });
      const reload = document.createElement("button");
      reload.textContent = tr("reload_button");
      reload.onclick = () => resolve("Reload");
      const keep = document.createElement("button");
      keep.textContent = tr("keep_editing_button");
      keep.onclick = () => resolve("KeepEditing");
      noticeEl.appendChild(reload);
      noticeEl.appendChild(keep);
      needsRefresh = true;
    } else if ("CompositionStarted" in event) {
      composition = event.CompositionStarted.preedit_text;
      showPreedit();
      needsRefresh = true;
    } else if ("CompositionUpdated" in event) {
      composition = event.CompositionUpdated.preedit_text;
      showPreedit();
      needsRefresh = true;
    } else if ("CompositionEnded" in event) {
      composition = null;
      preeditEl.style.display = "none";
      needsRefresh = true;
    } else if ("FoldingDelta" in event) {
      const delta = event.FoldingDelta;
      for (const range of delta.changed) foldedLines.set(range.start_line, range.collapsed);
      for (const start of delta.removed_start_lines) foldedLines.delete(start);
      needsRefresh = true;
    } else if ("FoldingChanged" in event) {
      foldedLines = new Map(event.FoldingChanged.ranges.map((r) => [r.start_line, r.collapsed]));
      needsRefresh = true;
    } else if ("FileSaved" in event) {
      dirtyTracker.onFileSaved(); // save anchor for the S0 dirty gate (DD-1)
    } else if ("SearchEverywhereResults" in event) {
      searchPopup?.onResults(event.SearchEverywhereResults);
    } else if (
      "TextChanged" in event ||
      "FileLoaded" in event ||
      "ViewportSliceReady" in event
    ) {
      // DirtyTracker feeding: every content mutation bumps revision (incl.
      // undo/redo/IME phases); FileLoaded resets the clean baseline.
      if ("TextChanged" in event) {
        dirtyTracker.onTextChanged(Number(event.TextChanged.revision));
      }
      if ("FileLoaded" in event) dirtyTracker.onFileLoaded();
      needsRefresh = true;
    }
  }
  if (needsRefresh) refreshSlice();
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

function updateToolbar(): void {
  themeButton.textContent = tr(
    themeMode === "Light" ? "theme_switch_to_dark" : "theme_switch_to_light",
  );
  highlightButton.textContent = tr(
    highlightEnabled ? "highlight_disable_button" : "highlight_enable_button",
  );
}

async function refreshSlice(): Promise<void> {
  slice = await bridge.viewportSlice(scrollFirstLine(), VISIBLE_LINES);
  renderSlice();
  pollHighlightSpans();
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
  const activeSpans = highlightEnabled ? spans : [];
  for (const line of slice.lines) {
    const row = document.createElement("div");
    row.className = "line";
    for (const seg of splitLineIntoColoredSegments(line, activeSpans, palette)) {
      if (seg.color !== null) {
        const colored = document.createElement("span");
        colored.style.color = seg.color;
        colored.appendChild(document.createTextNode(seg.text));
        row.appendChild(colored);
      } else {
        row.appendChild(document.createTextNode(seg.text));
      }
    }
    editorEl.appendChild(row);
  }
}

/** Dynamically creates the top toolbar (styling lives in index.html CSS variables). */
function bootstrapToolbar(): void {
  const toolbar = document.createElement("div");
  toolbar.id = "toolbar";

  themeButton = document.createElement("button");
  themeButton.onclick = () => {
    const command: CoreCommand = {
      SetTheme: { theme: themeMode === "Light" ? "Dark" : "Light" },
    };
    bridge.executeCommand(command).catch(() => {});
  };
  highlightButton = document.createElement("button");
  highlightButton.onclick = () => {
    highlightEnabled = !highlightEnabled;
    updateToolbar();
    const command: CoreCommand = { SetHighlightEnabled: { enabled: highlightEnabled } };
    bridge.executeCommand(command).catch(() => {});
    renderSlice();
    pollHighlightSpans();
  };
  toolbar.appendChild(themeButton);
  toolbar.appendChild(highlightButton);
  updateToolbar();
  document.body.insertBefore(toolbar, document.body.firstChild);
}

/**
 * nav-01 DD-3: opens one search result through the S0 dirty gate (DD-1).
 * A dirty document is saved first via the exact Ctrl+S path (host `save_file`
 * with its strong pre-save verification); a failed save aborts the open — the
 * popup stays up and the notice bar shows the reason on the existing
 * `readonly_write_rejected` key. Nothing is ever silently dropped. Symbol
 * hits then locate via SetSelection (symbol start byte) + SetViewport
 * (symbol line at viewport top), each awaited after OpenFile completes.
 */
async function openSearchResult(entry: FlatResult): Promise<boolean> {
  if (dirtyTracker.isDirty()) {
    try {
      await bridge.saveFile();
    } catch (err) {
      noticeEl.textContent = tr("readonly_write_rejected", {
        path: entry.hit.absolute_path,
        reason: String(err),
      });
      return false; // abort the open; popup stays; edits preserved (S0)
    }
  }
  // update_root=false: opening a result must never shrink the workspace
  // root to the hit file's parent (DD-2 root-shrink trap).
  await bridge.openFile(entry.hit.absolute_path, false);
  if (entry.kind === "symbol") {
    const hit = entry.hit;
    await bridge.executeCommand({
      SetSelection: { ranges: [{ start: hit.start_byte, end: hit.start_byte }] },
    });
    await bridge.executeCommand({
      SetViewport: { first_visible_line: hit.start_line, visible_lines: VISIBLE_LINES },
    });
  }
  return true;
}

function bootstrap(): void {
  gutterEl = document.getElementById("gutter") as HTMLDivElement;
  editorEl = document.getElementById("editor") as HTMLDivElement;
  preeditEl = document.getElementById("preedit") as HTMLDivElement;
  bannerEl = document.getElementById("banner") as HTMLDivElement;
  noticeEl = document.getElementById("notice") as HTMLDivElement;
  outputEl = document.getElementById("output") as HTMLDivElement;
  bootstrapToolbar();
  applyStrings();

  bridge.attach().then(() => refreshSlice());

  // nav-01 sub-3: Search Everywhere popup (double-Shift entry, DD-4). The
  // popup owns its document-level key handling; focus lives in its input
  // while open, so the editor keydown listener below never conflicts.
  searchPopup = mountSearchPopup(bridge, {
    openResult: openSearchResult,
    isComposing: () => composition !== null,
    onClosed: () => editorEl.focus(),
  });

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
  document.addEventListener("keydown", (ev) => {
    if (ev.ctrlKey && (ev.key === "s" || ev.key === "S")) {
      bridge.saveFile(); // Ctrl+S → host's strong pre-save verification (AC-6 unchanged)
      ev.preventDefault();
    }
  });

  editorEl.addEventListener("scroll", () => {
    bridge.viewportChanged(scrollFirstLine(), VISIBLE_LINES).then(() => refreshSlice());
  });

  // Frame loop: after paint → render receipt (double-clock step 2), idle step,
  // then a bounded highlight poll every 6 frames (≈100ms @60fps).
  function frame(): void {
    if (!frameRequested) {
      frameRequested = true;
      requestAnimationFrame(() => {
        frameRequested = false;
        bridge
          .reportRenderSubmitted(`${Date.now()}000000`) // ms → ns decimal string
          .then(() => bridge.runIdleStep())
          .then(() => {
            frameCount = (frameCount + 1) % HIGHLIGHT_POLL_INTERVAL_FRAMES;
            if (frameCount === 0) pollHighlightSpans();
          })
          .catch(() => {});
      });
    }
    requestAnimationFrame(frame);
  }
  requestAnimationFrame(frame);
}

// Guard node/import environments so contract.test.ts can import the pure functions.
if (typeof document !== "undefined") bootstrap();
