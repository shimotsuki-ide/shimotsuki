/**
 * FrontendInputBridge — plan A (TypeScript over the Tauri 2 IPC boundary).
 *
 * Implements the unified input mapping table from design.md. Red lines:
 * - no local text buffer, no undo stack, no offset/selection mapping — the
 *   frontend drives core exclusively through frozen `CoreCommand`s;
 * - the only cached text state is the `ViewportSlice` render snapshot;
 * - IME `compositionupdate` always reports the FULL preedit text (sub-2).
 *
 * Protocol types come exclusively from the generated bindings
 * (crates/protocol/bindings/ed01.d.ts) — never hand-written.
 */
import type {
  CoreCommand,
  CoreEvent,
  InputOrigin,
  ViewportSlice,
} from "../../../crates/protocol/bindings/ed01";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type EventListener = (events: CoreEvent[]) => void;

export class FrontendInputBridge {
  /** Render submission receipt pending for the current input, if any. */
  private pendingSeq: number | null = null;

  constructor(private onEvents: EventListener) {}

  /** Subscribe to core events pushed from the host mpsc thread. */
  async attach(): Promise<void> {
    await listen<CoreEvent>("core-event", (event) => {
      this.onEvents([event.payload]);
    });
  }

  private async execute(command: CoreCommand): Promise<CoreEvent[]> {
    const events = await invoke<CoreEvent[]>("execute_command", { command });
    this.onEvents(events);
    return events;
  }

  /** Forward any frozen command verbatim (e.g. gutter ToggleFold clicks). */
  executeCommand(command: CoreCommand): Promise<CoreEvent[]> {
    return this.execute(command);
  }

  /** Double-clock step 1 — must be called before execute() for the input. */
  async beginInput(origin: InputOrigin): Promise<number> {
    const seq = await invoke<number>("begin_input", { origin });
    this.pendingSeq = seq;
    return seq;
  }

  /** Render committed (rAF): double-clock step 2; u128 → decimal string. */
  async reportRenderSubmitted(timestampNs: string): Promise<void> {
    const seq = this.pendingSeq;
    this.pendingSeq = null;
    if (seq === null) {
      return; // missing receipt — never fabricate one; core marks core_only
    }
    const command: CoreCommand = {
      ReportRenderSubmitted: {
        // ts-rs declares u64 as `bigint`; the wire JSON carries a number
        // (documented ruling in the spike report appendix).
        input_seq: seq as unknown as bigint,
        timestamp_ns: timestampNs,
      },
    };
    await this.execute(command);
  }

  // —— unified mapping table ——

  /** Printable ASCII / fullwidth punctuation keypress. */
  async typeText(text: string, origin: InputOrigin): Promise<void> {
    await this.beginInput(origin);
    await this.execute({ InsertText: { text } });
  }

  /** Enter key. */
  async pressEnter(): Promise<void> {
    await this.beginInput("Newline");
    await this.execute("InsertNewline");
  }

  /** Backspace key. */
  async pressBackspace(): Promise<void> {
    await this.beginInput("Ascii");
    await this.execute("Backspace");
  }

  /** Delete key. */
  async pressDeleteForward(): Promise<void> {
    await this.beginInput("Ascii");
    await this.execute("DeleteForward");
  }

  /** IME compositionstart → transaction begins in core. */
  async compositionStart(preeditText: string): Promise<void> {
    await this.beginInput("ImePreedit");
    await this.execute({ CompositionStart: { preedit_text: preeditText } });
  }

  /** IME compositionupdate — FULL preedit text, non-incremental (sub-2). */
  async compositionUpdate(preeditText: string): Promise<void> {
    await this.execute({ CompositionUpdate: { preedit_text: preeditText } });
  }

  /** IME commit (compositionend, not cancelled). */
  async compositionCommit(finalText: string): Promise<void> {
    await this.beginInput("ImeCommit");
    await this.execute({ CompositionCommit: { final_text: finalText } });
  }

  /** IME cancel (Esc during composition). Core rolls back byte-exact. */
  async compositionCancel(): Promise<void> {
    await this.execute("CompositionCancel");
  }

  /** Ctrl+Z / Ctrl+Shift+Z. */
  async undoShortcut(): Promise<void> {
    await this.execute("Undo");
  }

  /** Ctrl+Y. */
  async redoShortcut(): Promise<void> {
    await this.execute("Redo");
  }

  /** Alt+Click → secondary cursor. offset from the core snapshot, never
   * computed locally. */
  async altClick(offset: number): Promise<void> {
    await this.execute({ AddCursor: { offset } });
  }

  /** Esc outside composition. */
  async escapeCursors(): Promise<void> {
    await this.execute("ClearSecondaryCursors");
  }

  /** Scroll / resize / cursor motion → re-anchor viewport. */
  async viewportChanged(firstVisibleLine: number, visibleLines: number): Promise<void> {
    await this.execute({
      SetViewport: { first_visible_line: firstVisibleLine, visible_lines: visibleLines },
    });
  }

  /** Pull a bounded viewport slice with line text (≤ viewport_max_bytes). */
  async viewportSlice(firstVisibleLine: number, visibleLines: number): Promise<ViewportSlice> {
    return invoke<ViewportSlice>("viewport_slice", {
      firstVisibleLine,
      visibleLines,
    });
  }

  /** External-change hint bar resolution. */
  async resolveExternalChange(detectionId: number, choice: "Reload" | "KeepEditing"): Promise<void> {
    await this.execute({
      ResolveExternalChange: {
        detection_id: detectionId as unknown as bigint,
        choice,
      },
    });
  }

  /** Idle frame work + memory diagnostics. */
  async runIdleStep(): Promise<number> {
    return invoke<number>("run_idle_step");
  }

  async memoryBudgetReport(): Promise<{ total_core_estimate_bytes: number }> {
    return invoke("memory_budget_report");
  }

  async saveFile(): Promise<void> {
    await invoke("save_file");
  }

  // —— nav-01 Search Everywhere (sub-3): thin host-command wrappers ——
  // Same pattern as saveFile: host-level state (not per-buffer edits) that
  // cannot go through execute_command. Events returned by open_file are fed
  // back through onEvents exactly like execute(), so FileLoaded / FileSaved /
  // TextChanged reach the DirtyTracker through the single event path.

  /** Current workspace root (host-recorded, nav-01 DD-2); null = no workspace. */
  async workspaceRoot(): Promise<string | null> {
    return invoke<string | null>("workspace_root");
  }

  /** Host `open_file` (document swap). `updateRoot = false` prevents the
   * workspace root from shrinking to the opened file's parent (DD-2/DD-3). */
  async openFile(path: string, updateRoot?: boolean): Promise<CoreEvent[]> {
    const events = await invoke<CoreEvent[]>("open_file", {
      path,
      updateRoot: updateRoot ?? true,
    });
    this.onEvents(events);
    return events;
  }
}
