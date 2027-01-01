/**
 * Plan-A protocol contract test (SC-3): consumes the SAME golden corpus as the
 * Rust side (crates/protocol) and validates every sample against the generated
 * bindings — proving the TS frontends speak the frozen protocol without any
 * hand-written protocol types.
 *
 * Type-mapping rulings recorded in the spike report appendix (§timestamp_ns
 * 核定): u64 fields are declared `bigint` by ts-rs but arrive as JSON numbers
 * (≤ 2^53 in practice); sha256 / timestamp_ns are decimal/hex strings; ranges
 * are { start, end } objects.
 */
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import type { CoreCommand, CoreEvent, LatencyStats } from "../../../crates/protocol/bindings/ed01";
import { FrontendInputBridge } from "./editor_input";
import {
  DEBOUNCE_MS,
  LIMIT,
  SHIFT_DOUBLE_WINDOW_MS,
  DirtyTracker,
  flattenResults,
  formatSymbolRow,
  isStaleResponse,
  moveSelection,
  registerShiftPress,
} from "./search_everywhere";
import {
  applyChrome,
  applyStrings,
  byteToUtf16Map,
  chromeVariables,
  degradeBannerText,
  formatLatencyOutput,
  pickInnermostSpan,
  renderOutputText,
  splitLineIntoColoredSegments,
  tr,
  utf8CharByteLength,
} from "./main";

// vitest runs with cwd = apps/desktop; corpus lives in the shared bindings dir.
const corpusPath = resolve(
  process.cwd(),
  "../../crates/protocol/bindings/golden_corpus.json",
);
const corpus = JSON.parse(readFileSync(corpusPath, "utf-8")) as {
  commands: unknown[];
  events: unknown[];
};

const COMMAND_VARIANTS = [
  "OpenFile", "SaveFile", "ReloadFile", "ResolveExternalChange",
  "SetSelection", "AddCursor", "RemoveCursor", "ClearSecondaryCursors",
  "AlignCursors", "SelectWord", "SelectLine",
  "InsertText", "DeleteSelection", "Backspace", "DeleteForward",
  "InsertNewline", "Undo", "Redo",
  "CompositionStart", "CompositionUpdate", "CompositionCommit", "CompositionCancel",
  "ToggleFold", "CollapseAllFolds", "ExpandAllFolds", "Find", "ReplaceNext",
  "ReplaceAll", "ClearFind", "IndentLines", "InsertClosingBracket",
  "QueryBracketMatch", "JumpToMatchingBracket",
  "SetViewport", "ReportRenderSubmitted", "QueryLatencyStats", "QueryViewportSlice",
  "QueryHighlightSpans", "SetTheme", "SetHighlightEnabled",
  // —— nav-01 ——
  "SearchEverywhere",
];

const EVENT_VARIANTS = [
  "FileLoaded", "FileSaved", "ExternalChangeDetected", "ReadOnlyWriteRejected",
  "IoError", "SelectionChanged", "TextChanged", "UndoStateChanged",
  "CompositionStarted", "CompositionUpdated", "CompositionEnded",
  "FoldingChanged", "LargeFileModeChanged", "ViewportSliceReady",
  "FoldingDelta", "LatencyStatsReport", "FindResult", "BracketMatchResult",
  "HighlightSpansReady", "ThemeChanged",
  // —— nav-01 ——
  "SearchEverywhereResults",
];

function variantName(sample: unknown): string {
  if (typeof sample === "string") return sample;
  const keys = Object.keys(sample as object);
  expect(keys).toHaveLength(1); // externally tagged
  return keys[0];
}

/** Structural validator mirroring the generated bindings' wire format. */
function validate(value: unknown, expected: string, path: string): void {
  switch (expected) {
    case "number":
      expect(typeof value === "number" || typeof value === "bigint", `${path}: number`).toBe(true);
      return;
    case "bigint": // ts-rs maps u64 → bigint; wire JSON numbers accepted (see appendix)
      expect(typeof value === "number" || typeof value === "bigint", `${path}: u64`).toBe(true);
      return;
    case "string":
      expect(typeof value === "string", `${path}: string`).toBe(true);
      return;
    case "boolean":
      expect(typeof value === "boolean", `${path}: boolean`).toBe(true);
      return;
    default:
      break;
  }
  if (expected.startsWith("Array<")) {
    expect(Array.isArray(value), `${path}: array`).toBe(true);
    const inner = expected.slice("Array<".length, -1);
    for (const [i, item] of (value as unknown[]).entries()) validate(item, inner, `${path}[${i}]`);
    return;
  }
  if (expected === "{ start, end }") {
    const obj = value as Record<string, unknown>;
    expect(obj, path).toHaveProperty("start");
    expect(obj, path).toHaveProperty("end");
    validate(obj.start, "number", `${path}.start`);
    validate(obj.end, "number", `${path}.end`);
    return;
  }
  if (expected === "{ anchor, head }") {
    const obj = value as Record<string, unknown>;
    expect(obj, path).toHaveProperty("anchor");
    expect(obj, path).toHaveProperty("head");
    validate(obj.anchor, "number", `${path}.anchor`);
    validate(obj.head, "number", `${path}.head`);
    return;
  }
  if (expected === "HighlightSpanWire") {
    const obj = value as Record<string, unknown>;
    expect(obj, path).toHaveProperty("start_byte");
    expect(obj, path).toHaveProperty("end_byte");
    expect(obj, path).toHaveProperty("slot");
    validate(obj.start_byte, "number", `${path}.start_byte`);
    validate(obj.end_byte, "number", `${path}.end_byte`);
    validate(obj.slot, "string", `${path}.slot`);
    return;
  }
  if (expected === "ThemePalette") {
    const obj = value as Record<string, unknown>;
    expect(obj, path).toHaveProperty("mode");
    expect(obj, path).toHaveProperty("slots");
    validate(obj.mode, "string", `${path}.mode`);
    const slots = obj.slots as Record<string, unknown>;
    expect(slots, `${path}.slots`).toBeTypeOf("object");
    for (const [slot, rgb] of Object.entries(slots)) {
      expect(typeof slot === "string", `${path}.slots key`).toBe(true);
      const color = rgb as Record<string, unknown>;
      expect(color, `${path}.slots.${slot}`).toHaveProperty("r");
      expect(color, `${path}.slots.${slot}`).toHaveProperty("g");
      expect(color, `${path}.slots.${slot}`).toHaveProperty("b");
      validate(color.r, "number", `${path}.slots.${slot}.r`);
      validate(color.g, "number", `${path}.slots.${slot}.g`);
      validate(color.b, "number", `${path}.slots.${slot}.b`);
    }
    return;
  }
  if (expected === "SearchFileHit") {
    const obj = value as Record<string, unknown>;
    expect(obj, path).toHaveProperty("score");
    expect(obj, path).toHaveProperty("relative_path");
    expect(obj, path).toHaveProperty("absolute_path");
    validate(obj.score, "bigint", `${path}.score`); // i64 → bigint wire ruling
    validate(obj.relative_path, "string", `${path}.relative_path`);
    validate(obj.absolute_path, "string", `${path}.absolute_path`);
    return;
  }
  if (expected === "SearchSymbolHit") {
    const obj = value as Record<string, unknown>;
    expect(obj, path).toHaveProperty("score");
    expect(obj, path).toHaveProperty("name");
    expect(obj, path).toHaveProperty("kind");
    expect(obj, path).toHaveProperty("relative_path");
    expect(obj, path).toHaveProperty("absolute_path");
    expect(obj, path).toHaveProperty("start_line");
    expect(obj, path).toHaveProperty("start_byte");
    validate(obj.score, "bigint", `${path}.score`);
    validate(obj.name, "string", `${path}.name`);
    validate(obj.kind, "SearchSymbolKind", `${path}.kind`);
    validate(obj.relative_path, "string", `${path}.relative_path`);
    validate(obj.absolute_path, "string", `${path}.absolute_path`);
    validate(obj.start_line, "number", `${path}.start_line`); // 0-based
    validate(obj.start_byte, "number", `${path}.start_byte`);
    return;
  }
  if (expected === "SearchSymbolKind") {
    // ts-rs enum → bare string on the wire; frozen 8-variant set (nav-01).
    const kinds = [
      "Class", "Interface", "Struct", "Record", "Enum", "Method", "Property", "Field",
    ];
    expect(kinds, path).toContain(value);
    return;
  }
  if (expected === "?") {
    return; // Option<T>/unknown payloads — presence checked by variant rules
  }
  // Named enum/string unions arrive as bare strings.
  expect(typeof value === "string", `${path}: ${expected}`).toBe(true);
}

/** Per-variant required payload shapes (subset — discriminant + key fields). */
const COMMAND_SHAPES: Record<string, Array<[string, string]>> = {
  OpenFile: [["path", "string"]],
  ResolveExternalChange: [["detection_id", "bigint"], ["choice", "ExternalChangeChoice"]],
  SetSelection: [["ranges", "Array<{ start, end }>"]],
  AddCursor: [["offset", "number"]],
  InsertText: [["text", "string"]],
  CompositionStart: [["preedit_text", "string"]],
  CompositionUpdate: [["preedit_text", "string"]],
  CompositionCommit: [["final_text", "?"]],
  Find: [["options", "?"]],
  ReplaceNext: [["options", "?"], ["replacement", "string"], ["wrap_around", "boolean"]],
  ReplaceAll: [["options", "?"], ["replacement", "string"]],
  IndentLines: [["direction", "IndentDirection"]],
  InsertClosingBracket: [["ch", "string"]],
  SetViewport: [["first_visible_line", "number"], ["visible_lines", "number"]],
  ReportRenderSubmitted: [["input_seq", "bigint"], ["timestamp_ns", "string"]],
  QueryViewportSlice: [["first_visible_line", "number"], ["visible_lines", "number"]],
  QueryHighlightSpans: [["first_line", "number"], ["line_count", "number"]],
  SetTheme: [["theme", "ThemeMode"]],
  SetHighlightEnabled: [["enabled", "boolean"]],
  // —— nav-01 ——
  SearchEverywhere: [["query", "string"], ["limit", "number"], ["root", "?"]],
};

const EVENT_SHAPES: Record<string, Array<[string, string]>> = {
  FileLoaded: [["has_bom", "boolean"], ["line_count", "number"], ["dominant_line_ending", "LineEnding"]],
  FileSaved: [["fingerprint", "?"]],
  ExternalChangeDetected: [["detection_id", "bigint"], ["baseline", "?"], ["current", "?"]],
  ReadOnlyWriteRejected: [["reason", "ReadOnlyReason"]],
  IoError: [["stage", "IoStage"], ["code", "IoErrorCode"], ["message", "string"]],
  SelectionChanged: [["cursors", "Array<{ anchor, head }>"]],
  TextChanged: [["ranges", "Array<{ start, end }>"], ["revision", "bigint"]],
  UndoStateChanged: [["can_undo", "boolean"], ["can_redo", "boolean"]],
  CompositionStarted: [["preedit_range", "{ start, end }"], ["preedit_text", "string"]],
  CompositionEnded: [["committed", "boolean"]],
  LargeFileModeChanged: [["mode", "LargeFileMode"], ["policy", "?"], ["reason", "string"]],
  ViewportSliceReady: [["first_line", "number"], ["last_line", "number"], ["truncated", "boolean"]],
  FoldingDelta: [["removed_start_lines", "Array<number>"], ["full_sync", "boolean"]],
  LatencyStatsReport: [["cold_start", "boolean"]],
  FindResult: [["total", "number"], ["truncated", "boolean"]],
  BracketMatchResult: [["offset", "number"]],
  HighlightSpansReady: [
    ["first_line", "number"], ["last_line", "number"],
    ["spans", "Array<HighlightSpanWire>"], ["truncated", "boolean"],
  ],
  ThemeChanged: [["theme", "ThemeMode"], ["palette", "ThemePalette"]],
  // —— nav-01 ——
  SearchEverywhereResults: [
    ["query", "string"],
    ["files", "Array<SearchFileHit>"],
    ["symbols", "Array<SearchSymbolHit>"],
    ["truncated", "boolean"],
  ],
};

function checkShapes(
  samples: unknown[],
  variants: string[],
  shapes: Record<string, Array<[string, string]>>,
): void {
  const names = samples.map(variantName).sort();
  expect(names).toEqual([...variants].sort());
  for (const sample of samples) {
    const name = variantName(sample);
    const payload: Record<string, unknown> =
      typeof sample === "string" ? {} : (Object.values(sample as object)[0] as Record<string, unknown>);
    for (const [field, kind] of shapes[name] ?? []) {
      expect(payload, name).toHaveProperty(field);
      validate(payload[field], kind, `${name}.${field}`);
    }
    if (name === "ReportRenderSubmitted") {
      const ts = payload.timestamp_ns as string;
      expect(/^\d+$/.test(ts), "timestamp_ns is a lossless decimal string").toBe(true);
      expect(BigInt(ts) > 0n).toBe(true);
    }
  }
}

describe("plan-A golden corpus contract", () => {
  it("covers exactly 41 commands and 21 events", () => {
    expect(corpus.commands).toHaveLength(41);
    expect(corpus.events).toHaveLength(21);
  });

  it("commands match the frozen variant set and shapes", () => {
    checkShapes(corpus.commands, COMMAND_VARIANTS, COMMAND_SHAPES);
    const commands = corpus.commands as CoreCommand[];
    expect(commands.length).toBe(41);
  });

  it("events match the frozen variant set and shapes", () => {
    checkShapes(corpus.events, EVENT_VARIANTS, EVENT_SHAPES);
    const events = corpus.events as CoreEvent[];
    expect(events.length).toBe(21);
  });

  it("samples survive a JS JSON round-trip byte-identically", () => {
    for (const sample of [...corpus.commands, ...corpus.events]) {
      const canonical = JSON.stringify(sample);
      const reparsed = JSON.parse(canonical);
      expect(JSON.stringify(reparsed)).toBe(canonical);
    }
  });

  it("bridge typeText issues InsertText through the mapping table (no IPC needed)", async () => {
    // Simulates the host boundary: the sequence of invoke payloads must equal
    // the mapping table's fixed call sequence. (Full host round-trip runs
    // under RC with the real WebView2 process.)
    const sent: Array<{ command?: unknown; origin?: string }> = [];
    const { FrontendInputBridge } = await import("./editor_input");
    const bridge = new FrontendInputBridge(() => {});
    // Intercept by monkey-patching the private invoke path through public API:
    // typeText is composition of beginInput + execute; we assert the final
    // command shape produced for a fullwidth char.
    const anyBridge = bridge as unknown as { execute: (c: unknown) => Promise<unknown> };
    anyBridge.execute = async (c: unknown) => {
      sent.push({ command: c });
      return [];
    };
    (bridge as unknown as { beginInput: (o: string) => Promise<number> }).beginInput =
      async (o: string) => {
        sent.push({ origin: o });
        return 1;
      };
    await bridge.typeText("，", "FullwidthPunctuation");
    expect(sent).toEqual([
      { origin: "FullwidthPunctuation" },
      { command: { InsertText: { text: "，" } } },
    ]);
  });

  // —— SC-3 mapping-table cases, one-to-one with bridge_tests.rs (Rust side) ——

  /** Recording bridge: capture beginInput origins + execute commands. */
  function recordingBridge() {
    const sent: Array<{ origin?: string; command?: unknown }> = [];
    const bridge = new FrontendInputBridge(() => {});
    const anyBridge = bridge as unknown as {
      execute: (c: unknown) => Promise<unknown>;
      beginInput: (o: string) => Promise<number>;
      pendingSeq: number | null;
    };
    anyBridge.execute = async (c: unknown) => {
      sent.push({ command: c });
      return [];
    };
    anyBridge.beginInput = async (o: string) => {
      sent.push({ origin: o });
      anyBridge.pendingSeq = 1;
      return 1;
    };
    return { bridge, sent, anyBridge };
  }

  it("fullwidth punctuation maps to plain InsertText with FullwidthPunctuation origin", async () => {
    const { bridge, sent } = recordingBridge();
    for (const ch of ["，", "。", "！", "？", "（", "）"]) {
      sent.length = 0;
      await bridge.typeText(ch, "FullwidthPunctuation");
      expect(sent).toEqual([
        { origin: "FullwidthPunctuation" },
        { command: { InsertText: { text: ch } } },
      ]);
    }
    // ASCII must NOT use the fullwidth origin.
    sent.length = 0;
    await bridge.typeText("a", "Ascii");
    expect(sent[0]).toEqual({ origin: "Ascii" });
  });

  it("enter/backspace/delete use the fixed begin_input origin + command pair", async () => {
    const { bridge, sent } = recordingBridge();
    await bridge.pressEnter();
    expect(sent).toEqual([{ origin: "Newline" }, { command: "InsertNewline" }]);
    sent.length = 0;
    await bridge.pressBackspace();
    expect(sent).toEqual([{ origin: "Ascii" }, { command: "Backspace" }]);
    sent.length = 0;
    await bridge.pressDeleteForward();
    expect(sent).toEqual([{ origin: "Ascii" }, { command: "DeleteForward" }]);
  });

  it("IME four-phase mapping matches sub-2 contract (full preedit text, no flush on update)", async () => {
    const { bridge, sent } = recordingBridge();
    // Phase 1: compositionstart → beginInput(ImePreedit) + CompositionStart.
    await bridge.compositionStart("n");
    expect(sent).toEqual([
      { origin: "ImePreedit" },
      { command: { CompositionStart: { preedit_text: "n" } } },
    ]);
    // Phase 2: compositionupdate → execute ONLY, carrying the FULL preedit
    // text (non-incremental); the transaction stays open — no new begin_input.
    sent.length = 0;
    await bridge.compositionUpdate("ni");
    await bridge.compositionUpdate("ni hao");
    expect(sent).toEqual([
      { command: { CompositionUpdate: { preedit_text: "ni" } } },
      { command: { CompositionUpdate: { preedit_text: "ni hao" } } },
    ]);
    // Phase 3: commit → beginInput(ImeCommit) + CompositionCommit.
    sent.length = 0;
    await bridge.compositionCommit("你好");
    expect(sent).toEqual([
      { origin: "ImeCommit" },
      { command: { CompositionCommit: { final_text: "你好" } } },
    ]);
    // Phase 4: cancel path → CompositionCancel verbatim (core rolls back).
    await bridge.compositionStart("x");
    sent.length = 0;
    await bridge.compositionCancel();
    expect(sent).toEqual([{ command: "CompositionCancel" }]);
  });

  it("undo/redo shortcuts and multi-cursor commands forward verbatim", async () => {
    const { bridge, sent } = recordingBridge();
    await bridge.undoShortcut();
    await bridge.redoShortcut();
    await bridge.altClick(42);
    await bridge.escapeCursors();
    expect(sent).toEqual([
      { command: "Undo" },
      { command: "Redo" },
      { command: { AddCursor: { offset: 42 } } },
      { command: "ClearSecondaryCursors" },
    ]);
  });

  it("viewport scroll maps to SetViewport with core-provided window parameters", async () => {
    const { bridge, sent } = recordingBridge();
    await bridge.viewportChanged(100, 200);
    expect(sent).toEqual([
      {
        command: {
          SetViewport: { first_visible_line: 100, visible_lines: 200 },
        },
      },
    ]);
  });

  it("render receipt: single receipt for pending input; missing receipt sends nothing; stale receipt does not panic", async () => {
    const { bridge, sent } = recordingBridge();
    // No pending input → no receipt command (core marks such samples core_only;
    // the frontend never fabricates a receipt).
    await bridge.reportRenderSubmitted("1700000000123456789");
    expect(sent).toEqual([]);

    // Pending input → exactly one ReportRenderSubmitted with the decimal
    // string timestamp (u128 transport, spike report appendix).
    await bridge.typeText("a", "Ascii"); // sets pendingSeq via beginInput
    sent.length = 0;
    await bridge.reportRenderSubmitted("1700000000123456789");
    expect(sent).toEqual([
      {
        command: {
          ReportRenderSubmitted: {
            input_seq: 1 as unknown as bigint,
            timestamp_ns: "1700000000123456789",
          },
        },
      },
    ]);

    // Receipt consumed → a second (stale/out-of-order) call must not panic and
    // must not fabricate another receipt without a new pending input.
    sent.length = 0;
    await expect(bridge.reportRenderSubmitted("1700000000123456789")).resolves.toBeUndefined();
    expect(sent).toEqual([]);
  });
});

describe("plan-A UTF-8↔UTF-16 highlight segmentation", () => {
  // "a"(1) "b"(1) "中"(3) "文"(3) "，"(3) "😀"(4) = 15 UTF-8 bytes, 7 UTF-16 code units.
  const text = "ab中文，😀";
  const line = {
    line: 0, start_byte: 100, end_byte: 115, line_ending: "Lf" as const, text,
  };
  const palette = {
    mode: "Light" as const,
    slots: {
      string: { r: 180, g: 180, b: 180 },
      "keyword.control": { r: 200, g: 200, b: 200 },
      comment: { r: 150, g: 150, b: 150 },
    },
  };

  it("computes UTF-8 code-point byte lengths and maps absolute byte offsets to UTF-16 indices", () => {
    expect(utf8CharByteLength("a")).toBe(1);
    expect(utf8CharByteLength("中")).toBe(3);
    expect(utf8CharByteLength("，")).toBe(3);
    expect(utf8CharByteLength("😀")).toBe(4);

    const map = byteToUtf16Map(line);
    expect([...map.entries()]).toEqual([
      [100, 0], [101, 1], [102, 2], [105, 3], [108, 4], [111, 5], [115, 7],
    ]);
  });

  it("picks the shortest covering span (innermost wins over parent)", () => {
    const parent = { start_byte: 100, end_byte: 115, slot: "string" as const };
    const child = { start_byte: 102, end_byte: 108, slot: "keyword.control" as const };
    expect(pickInnermostSpan({ start_byte: 102, end_byte: 108 }, [parent, child])).toEqual(child);
    expect(pickInnermostSpan({ start_byte: 100, end_byte: 102 }, [parent, child])).toEqual(parent);
    expect(pickInnermostSpan({ start_byte: 0, end_byte: 1 }, [parent, child])).toBeNull();
  });

  it("splits ASCII / Chinese / fullwidth punctuation / 4-byte emoji with nested span attribution", () => {
    const spans = [
      { start_byte: 100, end_byte: 115, slot: "string" as const },
      { start_byte: 102, end_byte: 108, slot: "keyword.control" as const },
    ];
    const segments = splitLineIntoColoredSegments(line, spans, palette);
    expect(segments.map((s) => s.text).join("")).toBe(text);
    expect(segments).toEqual([
      { text: "ab", slot: "string", color: "rgb(180,180,180)" },
      { text: "中文", slot: "keyword.control", color: "rgb(200,200,200)" },
      { text: "，😀", slot: "string", color: "rgb(180,180,180)" },
    ]);
  });

  it("clamps cross-line spans to the line window and falls back to plain text when palette lacks the slot", () => {
    const crossLine = [{ start_byte: 90, end_byte: 120, slot: "comment" as const }];
    expect(splitLineIntoColoredSegments(line, crossLine, palette)).toEqual([
      { text, slot: "comment", color: "rgb(150,150,150)" },
    ]);
    // Missing palette color → plain text fallback; text preserved verbatim.
    expect(splitLineIntoColoredSegments(line, crossLine, { mode: "Dark", slots: {} })).toEqual([
      { text, slot: null, color: null },
    ]);
    // Empty palette / spans → plain text, matching the pre-highlight baseline.
    expect(splitLineIntoColoredSegments(line, [], palette)).toEqual([
      { text, slot: null, color: null },
    ]);
    expect(splitLineIntoColoredSegments(line, crossLine, null)).toEqual([
      { text, slot: null, color: null },
    ]);
  });
});

describe("ED-04 read-only ui_theme.json resource and chrome/string externalization", () => {
  const uiTheme = JSON.parse(
    readFileSync(resolve(process.cwd(), "../../resources/ui_theme.json"), "utf-8"),
  ) as {
    chrome: Record<"light" | "dark", Record<string, string>>;
    strings: { zh_cn: Record<string, string> };
  };

  it("ships 12 identical chrome keys with distinct light/dark #RRGGBB values and 24 non-empty strings", () => {
    const lightKeys = Object.keys(uiTheme.chrome.light).sort();
    const darkKeys = Object.keys(uiTheme.chrome.dark).sort();
    expect(lightKeys).toHaveLength(12);
    expect(darkKeys).toEqual(lightKeys);
    for (const key of lightKeys) {
      expect(uiTheme.chrome.light[key]).toMatch(/^#[0-9A-Fa-f]{6}$/);
      expect(uiTheme.chrome.dark[key]).toMatch(/^#[0-9A-Fa-f]{6}$/);
      expect(uiTheme.chrome.dark[key]).not.toBe(uiTheme.chrome.light[key]);
    }
    const stringKeys = Object.keys(uiTheme.strings.zh_cn);
    expect(stringKeys).toHaveLength(24);
    for (const key of stringKeys) {
      expect(uiTheme.strings.zh_cn[key].length).toBeGreaterThan(0);
    }
  });

  it("maps all 12 chrome variables 1:1 and index.html has zero hardcoded chrome colors or CJK", () => {
    const html = readFileSync(resolve(process.cwd(), "src/index.html"), "utf-8");
    for (const mode of ["Light", "Dark"] as const) {
      const vars = chromeVariables(mode);
      expect(Object.keys(vars).sort()).toHaveLength(12);
      const target = mode === "Light" ? uiTheme.chrome.light : uiTheme.chrome.dark;
      for (const [name, value] of Object.entries(vars)) {
        expect(name).toMatch(/^--chrome-[a-z_-]+$/);
        expect(value).toBe(target[name.slice("--chrome-".length).replace(/-/g, "_")]);
        expect(html).toContain(`var(${name},`);
      }
    }
    expect(chromeVariables("Light")).not.toEqual(chromeVariables("Dark"));
    expect(html).not.toMatch(/[\u4e00-\u9fff]/);
    expect(html).not.toMatch(/#[0-9A-Fa-f]{6}/);
    expect(html).not.toContain("color-scheme: dark");
    expect(html).toContain("color-scheme: light");
  });

  it("renders resource-backed strings with dynamic parameters and preserves cached output", () => {
    const s = uiTheme.strings.zh_cn;
    expect(tr("readonly_write_rejected", { path: "/tmp/a.cs", reason: "ReadOnly" }))
      .toBe(s.readonly_write_rejected.replace("{path}", "/tmp/a.cs").replace("{reason}", "ReadOnly"));
    expect(tr("external_change_detected", { id: 7 })).not.toMatch(/\{/);
    expect(tr("degrade_banner_hint_format", { hint: tr("highlight_disabled_hint") })).not.toMatch(/\{/);
    expect(degradeBannerText("too large", "")).toBe(`${s.degrade_banner_prefix}too large`);
    expect(degradeBannerText("too large", tr("highlight_auto_hint")))
      .toBe(`${s.degrade_banner_prefix}too large${s.degrade_banner_hint_format.replace("{hint}", s.highlight_auto_hint)}`);
    expect(renderOutputText()).toBe(s.output_panel_title);
    const stats: LatencyStats = {
      count: 3, p50_us: 1000n, p95_us: 2000n, p99_us: 3000n, max_us: 4000n, over_budget_count: 1,
    };
    const withStats = formatLatencyOutput(stats, true, 12.3);
    expect(withStats).toContain(s.latency_cold_start_note);
    expect(withStats).toContain(s.latency_frontend_note);
    expect(withStats).toContain(s.core_estimate_label.replace("{core}", "12.3"));
    expect(withStats).toContain("p50=1.000ms");
  });

  it("ThemeChanged branch only applies chrome/strings and incremental renderSlice", () => {
    const main = readFileSync(resolve(process.cwd(), "src/main.ts"), "utf-8");
    const start = main.indexOf('"ThemeChanged" in event');
    expect(start).toBeGreaterThan(0);
    const end = main.indexOf("} else if", start);
    expect(end).toBeGreaterThan(start);
    const branch = main.slice(start, end);
    expect(branch).toContain("applyChrome(themeMode)");
    expect(branch).toContain("applyStrings()");
    expect(branch).toContain("renderSlice()");
    const forbidden = ["refresh" + "Slice", "pollHighlight" + "Spans", "QueryHighlight" + "Spans", "reparse"];
    for (const token of forbidden) {
      expect(branch).not.toContain(token);
    }
  });

  it("keeps core as the sole theme authority and zero hardcoded chrome/CJK in main.ts", () => {
    const main = readFileSync(resolve(process.cwd(), "src/main.ts"), "utf-8");
    const forbidden = ["local" + "Storage", "session" + "Storage", "SHIMOTSUKI_" + "CONFIG_DIR", "readFile" + "Sync"];
    for (const token of forbidden) {
      expect(main).not.toContain(token);
    }
    expect(main).not.toMatch(/(?<!ui_)theme\.json/);
    expect(main).not.toMatch(/#[0-9A-Fa-f]{6}/);
    const codeLines = main.split(/\r?\n/).filter((line) => !line.trimStart().startsWith("//"));
    expect(codeLines.join("\n")).not.toMatch(/[\u4e00-\u9fff]/);
    expect(applyChrome).toBeTypeOf("function");
    expect(applyStrings).toBeTypeOf("function");
  });
});

describe("nav-01 Search Everywhere popup pure functions and wiring (sub-3)", () => {
  const searchEverywhereSource = readFileSync(
    resolve(process.cwd(), "src/search_everywhere.ts"),
    "utf-8",
  );
  const mainSource = readFileSync(resolve(process.cwd(), "src/main.ts"), "utf-8");
  const uiTheme = JSON.parse(
    readFileSync(resolve(process.cwd(), "../../resources/ui_theme.json"), "utf-8"),
  ) as { strings: { zh_cn: Record<string, string> } };

  const fileHit = {
    score: 12n, // ts-rs declares u64/i64 as bigint; wire JSON numbers accepted
    relative_path: "Assets/Scripts/Player.cs",
    absolute_path: "C:/ws/Assets/Scripts/Player.cs",
  };
  const symbolHit = {
    score: 7n,
    name: "Player",
    kind: "Class" as const,
    relative_path: "Assets/Scripts/Player.cs",
    absolute_path: "C:/ws/Assets/Scripts/Player.cs",
    start_line: 41,
    start_byte: 512,
  };

  it("keeps the frozen DD constants (debounce 100ms, limit 20, double-shift window 300ms)", () => {
    expect(DEBOUNCE_MS).toBe(100);
    expect(LIMIT).toBe(20);
    expect(SHIFT_DOUBLE_WINDOW_MS).toBe(300);
  });

  it("DirtyTracker: load resets, edits go dirty, save anchors, edit-after-save re-dirties", () => {
    const tracker = new DirtyTracker();
    expect(tracker.isDirty()).toBe(false); // nothing loaded yet
    tracker.onFileLoaded();
    expect(tracker.isDirty()).toBe(false); // clean baseline (FileLoaded reset)
    tracker.onTextChanged(5);
    expect(tracker.isDirty()).toBe(true); // content mutation (revision bump)
    tracker.onFileSaved();
    expect(tracker.isDirty()).toBe(false); // saved fingerprint anchored
    tracker.onTextChanged(6);
    expect(tracker.isDirty()).toBe(true); // edited again after save
    tracker.onFileLoaded();
    expect(tracker.isDirty()).toBe(false); // new document resets to clean
  });

  it("DirtyTracker fail-safe direction: revision drift past the save anchor reads dirty (extra save, never silent drop)", () => {
    const tracker = new DirtyTracker();
    tracker.onFileLoaded();
    tracker.onTextChanged(10);
    tracker.onFileSaved();
    // Pure IME cancel / undo back to the savepoint: bytes match the saved
    // content but revision moved on → dirty → one harmless no-op save.
    tracker.onTextChanged(11);
    expect(tracker.isDirty()).toBe(true);
  });

  it("registerShiftPress toggles only for two presses inside the 300ms window", () => {
    const first = registerShiftPress(null, 1000);
    expect(first).toEqual({ toggle: false, last: 1000 });
    const inside = registerShiftPress(first.last, 1000 + SHIFT_DOUBLE_WINDOW_MS);
    expect(inside.toggle).toBe(true); // exactly at the window boundary
    const outside = registerShiftPress(null, 500);
    const second = registerShiftPress(outside.last, 500 + SHIFT_DOUBLE_WINDOW_MS + 1);
    expect(second.toggle).toBe(false); // one millisecond past the window
    // The accumulator resets after a toggle: the next press starts a fresh pair.
    const after = registerShiftPress(inside.last, 1000 + SHIFT_DOUBLE_WINDOW_MS + 10);
    expect(after.toggle).toBe(false);
  });

  it("moveSelection wraps across group boundaries, holds a single result, clamps out-of-range", () => {
    expect(moveSelection(0, 5, -1)).toBe(4); // first ↑ → last
    expect(moveSelection(4, 5, 1)).toBe(0); // last ↓ → first
    expect(moveSelection(2, 5, 1)).toBe(3);
    expect(moveSelection(0, 1, -1)).toBe(0); // single result never moves
    expect(moveSelection(0, 1, 1)).toBe(0);
    expect(moveSelection(0, 0, 1)).toBe(0); // empty list → nothing selectable
    expect(moveSelection(7, 3, 1)).toBe(0); // clamped to last, then wraps to first
    expect(moveSelection(-2, 3, -1)).toBe(2); // clamped to first, then wraps to last
  });

  it("formatSymbolRow shows name · kind · path:line with 1-based display line", () => {
    expect(formatSymbolRow(symbolHit)).toBe("Player · Class · Assets/Scripts/Player.cs:42");
  });

  it("isStaleResponse discards responses whose echoed query differs from the current one", () => {
    expect(isStaleResponse("old query", "new query")).toBe(true);
    expect(isStaleResponse("same", "same")).toBe(false);
  });

  it("flattenResults keeps files first, symbols second, with continuous cross-group indices", () => {
    const flat = flattenResults({ files: [fileHit], symbols: [symbolHit] });
    expect(flat.map((entry) => entry.index)).toEqual([0, 1]);
    expect(flat.map((entry) => entry.kind)).toEqual(["file", "symbol"]);
    expect(flat[0].hit).toEqual(fileHit);
    expect(flat[1].hit).toEqual(symbolHit);
  });

  it("all six search_everywhere_* keys exist, are non-empty, and carry no {param} placeholders", () => {
    const keys = Object.keys(uiTheme.strings.zh_cn)
      .filter((key) => key.startsWith("search_everywhere_"))
      .sort();
    expect(keys).toEqual([
      "search_everywhere_empty_hint",
      "search_everywhere_files_group",
      "search_everywhere_key_hints",
      "search_everywhere_no_results",
      "search_everywhere_placeholder",
      "search_everywhere_symbols_group",
    ]);
    for (const key of keys) {
      expect(uiTheme.strings.zh_cn[key].length).toBeGreaterThan(0);
      expect(uiTheme.strings.zh_cn[key]).not.toMatch(/\{\w+\}/);
    }
  });

  it("popup module imports protocol types only from bindings and never bypasses the bridge", () => {
    expect(searchEverywhereSource).toContain('from "../../../crates/protocol/bindings/ed01"');
    expect(searchEverywhereSource).not.toContain("@tauri-apps/api");
    expect(searchEverywhereSource).not.toContain("import { invoke");
    // SC-5: no hardcoded CJK or hex colors in popup source (comment lines excluded).
    const codeLines = searchEverywhereSource
      .split(/\r?\n/)
      .filter(
        (line) =>
          !line.trimStart().startsWith("//") &&
          !line.trimStart().startsWith("/*") &&
          !line.trimStart().startsWith("*"),
      );
    expect(codeLines.join("\n")).not.toMatch(/[\u4e00-\u9fff]/);
    expect(searchEverywhereSource).not.toMatch(/#[0-9A-Fa-f]{6}/);
    expect(searchEverywhereSource).not.toContain("localStorage");
    expect(searchEverywhereSource).not.toContain("readFileSync");
  });

  it("main.ts wiring: dirty gate precedes every search-driven openFile; root never shrinks", () => {
    expect(mainSource).toContain('from "./search_everywhere"');
    expect(mainSource).not.toContain("@tauri-apps/api");
    expect(mainSource).not.toContain("import { invoke");
    const fnStart = mainSource.indexOf("async function openSearchResult");
    expect(fnStart).toBeGreaterThan(0);
    const fnEnd = mainSource.indexOf("\n}", fnStart);
    expect(fnEnd).toBeGreaterThan(fnStart);
    const fn = mainSource.slice(fnStart, fnEnd);
    // S0 (DD-1): isDirty → saveFile (exact Ctrl+S path) → abort on failure.
    expect(fn).toContain("dirtyTracker.isDirty()");
    expect(fn.indexOf("dirtyTracker.isDirty()")).toBeLessThan(fn.indexOf("openFile("));
    expect(fn).toContain("bridge.saveFile()");
    expect(fn).toContain("return false");
    // DD-2/DD-3: the popup's open always passes update_root=false.
    expect(fn).toContain("openFile(entry.hit.absolute_path, false)");
  });

  it("main.ts handleEvents feeds SearchEverywhereResults to the popup and DirtyTracker anchors", () => {
    expect(mainSource).toContain('searchPopup?.onResults(event.SearchEverywhereResults)');
    expect(mainSource).toContain("dirtyTracker.onTextChanged(");
    expect(mainSource).toContain("dirtyTracker.onFileSaved()");
    expect(mainSource).toContain("dirtyTracker.onFileLoaded()");
  });
});
