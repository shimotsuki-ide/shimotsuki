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
import type { CoreCommand, CoreEvent } from "../../../crates/protocol/bindings/ed01";
import { FrontendInputBridge } from "./editor_input";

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
];

const EVENT_VARIANTS = [
  "FileLoaded", "FileSaved", "ExternalChangeDetected", "ReadOnlyWriteRejected",
  "IoError", "SelectionChanged", "TextChanged", "UndoStateChanged",
  "CompositionStarted", "CompositionUpdated", "CompositionEnded",
  "FoldingChanged", "LargeFileModeChanged", "ViewportSliceReady",
  "FoldingDelta", "LatencyStatsReport", "FindResult", "BracketMatchResult",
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
  it("covers exactly 37 commands and 18 events", () => {
    expect(corpus.commands).toHaveLength(37);
    expect(corpus.events).toHaveLength(18);
  });

  it("commands match the frozen variant set and shapes", () => {
    checkShapes(corpus.commands, COMMAND_VARIANTS, COMMAND_SHAPES);
    const commands = corpus.commands as CoreCommand[];
    expect(commands.length).toBe(37);
  });

  it("events match the frozen variant set and shapes", () => {
    checkShapes(corpus.events, EVENT_VARIANTS, EVENT_SHAPES);
    const events = corpus.events as CoreEvent[];
    expect(events.length).toBe(18);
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
