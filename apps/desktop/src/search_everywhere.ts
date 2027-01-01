/**
 * Search Everywhere popup (nav-01 sub-3, plan A).
 *
 * Pure-function layer (state machine + DirtyTracker + render helpers) is
 * import-safe under vitest; the DOM controller is only mounted from main.ts
 * bootstrap inside a real document. Red lines carried over from the spike:
 * - no local text buffer: only display-state caches of core-authoritative
 *   payloads (query, result lists, selected index, dirty fingerprint);
 * - protocol types come exclusively from the generated bindings
 *   (crates/protocol/bindings/ed01) — never hand-written;
 * - every command goes through the existing FrontendInputBridge instance —
 *   this module never imports `invoke` directly;
 * - all popup copy comes from ui_theme.json `search_everywhere_*` keys and
 *   all colors reuse the existing `--chrome-*` CSS variables (DD-6).
 */
import type {
  CoreCommand,
  CoreEvent,
  SearchFileHit,
  SearchSymbolHit,
} from "../../../crates/protocol/bindings/ed01";
import type { FrontendInputBridge } from "./editor_input";
import uiTheme from "../../../resources/ui_theme.json";

// —— constants (design.md DD-2/DD-4 定稿值) ——

/** AC-1 upper bound: input debounce (trailing edge). */
export const DEBOUNCE_MS = 100;
/** Per-lane hit limit sent with every SearchEverywhere command (sub-2 corpus parity). */
export const LIMIT = 20;
/** Double-Shift detection window (DD-4). */
export const SHIFT_DOUBLE_WINDOW_MS = 300;

// —— externalized strings (same read-only source as main.ts; module-local to
// avoid a main.ts ↔ search_everywhere.ts import cycle) ——

type StringKey = keyof typeof uiTheme.strings.zh_cn;
const strings: Record<StringKey, string> = uiTheme.strings.zh_cn;

/** Looks up an externalized string and fills `{param}` placeholders. */
export function tr(key: StringKey, params?: Record<string, string | number>): string {
  const raw = strings[key];
  if (!params) return raw;
  return raw.replace(/\{(\w+)\}/g, (match, name: string) =>
    Object.prototype.hasOwnProperty.call(params, name) ? String(params[name]) : match,
  );
}

// —— protocol-derived types (no hand-written protocol shapes) ——

/** Payload of the frozen `CoreEvent::SearchEverywhereResults` variant. */
export type SearchEverywhereResultsPayload = Extract<
  CoreEvent,
  { SearchEverywhereResults: unknown }
>["SearchEverywhereResults"];

/** One flattened result row: files group first, symbols group second (DD-5). */
export type FlatResult =
  | { kind: "file"; index: number; hit: SearchFileHit }
  | { kind: "symbol"; index: number; hit: SearchSymbolHit };

// —— DirtyTracker (DD-1: revision 保存指纹口径, pure class, no DOM) ——

/**
 * Approximate dirty tracking for the S0 gate. `TextChanged.revision` is the
 * content fingerprint (every content mutation bumps it, incl. undo/redo/IME
 * phases); `FileSaved` anchors the saved revision; `FileLoaded` resets to a
 * clean baseline. Known approximation (DD-1, fail-safe direction): pure IME
 * cancel and undo-back-to-savepoint both read as dirty → one harmless
 * no-op save — never "save less / drop changes".
 */
export class DirtyTracker {
  private lastRevision: number | null = null;
  private savedRevision: number | null = null;

  /** `FileLoaded` → clean baseline (new document, nothing edited yet). */
  onFileLoaded(): void {
    this.lastRevision = null;
    this.savedRevision = null;
  }

  /** `TextChanged` → newest content fingerprint (wire u64 number, appendix). */
  onTextChanged(revision: number): void {
    this.lastRevision = revision;
  }

  /** `FileSaved` → anchor the saved fingerprint. */
  onFileSaved(): void {
    this.savedRevision = this.lastRevision;
  }

  /** True only when edited beyond the last save/load anchor. */
  isDirty(): boolean {
    return this.lastRevision !== null && this.lastRevision !== this.savedRevision;
  }
}

// —— keyboard / state-machine pure functions (DD-4/DD-5) ——

/**
 * Consumes one Shift keydown timestamp; two presses inside the window toggle
 * the popup. The accumulator resets after a toggle so a third press starts a
 * fresh pair (no triple-press double-toggle).
 */
export function registerShiftPress(
  last: number | null,
  now: number,
): { toggle: boolean; last: number } {
  if (last !== null && now - last <= SHIFT_DOUBLE_WINDOW_MS) {
    return { toggle: true, last: 0 };
  }
  return { toggle: false, last: now };
}

/**
 * Wrapping selection move over `total` entries: first + ↑ → last, last + ↓ →
 * first, single entry stays put, empty list returns 0 (nothing selectable).
 * Out-of-range indices are clamped first (selection survives result swaps).
 */
export function moveSelection(index: number, total: number, delta: number): number {
  if (total <= 0) return 0;
  const clamped = Math.min(Math.max(index, 0), total - 1);
  // + total first keeps the sum non-negative for negative deltas (no -0).
  return (clamped + delta + total) % total;
}

/** Symbol row format (DD-5): `name · kind · relative_path:line` with the
 * protocol's 0-based `start_line` shifted to 1-based for display only. */
export function formatSymbolRow(hit: SearchSymbolHit): string {
  return `${hit.name} · ${hit.kind} · ${hit.relative_path}:${hit.start_line + 1}`;
}

/** Stale-response discard (DD-5): any `SearchEverywhereResults` whose echoed
 * query differs from the current query is dropped without rendering. */
export function isStaleResponse(responseQuery: string, currentQuery: string): boolean {
  return responseQuery !== currentQuery;
}

/** Flattens the two lanes into one continuous index (DD-5): files first with
 * the group header offset taken into account by the renderer, symbols after. */
export function flattenResults(results: {
  files: SearchFileHit[];
  symbols: SearchSymbolHit[];
}): FlatResult[] {
  const flat: FlatResult[] = [];
  for (const hit of results.files) {
    flat.push({ kind: "file", index: flat.length, hit });
  }
  for (const hit of results.symbols) {
    flat.push({ kind: "symbol", index: flat.length, hit });
  }
  return flat;
}

// —— popup state machine (display-state cache only; core stays authoritative) ——

/** Popup state, kept separate from the DOM controller for testability. */
export class SearchPopupState {
  open = false;
  query = "";
  files: SearchFileHit[] = [];
  symbols: SearchSymbolHit[] = [];
  truncated = false;
  selectedIndex = -1;
  /** Workspace root cached once per open (DD-2); forwarded verbatim to core. */
  root: string | null = null;
  /** Pending debounce timer id (cleared on close / new input). */
  debounceTimer: ReturnType<typeof setTimeout> | null = null;

  flat(): FlatResult[] {
    return flattenResults({ files: this.files, symbols: this.symbols });
  }
}

/** Full reset (close semantics, DD-4): query, results, selection, debounce. */
export function resetPopupState(state: SearchPopupState): void {
  if (state.debounceTimer !== null) {
    clearTimeout(state.debounceTimer);
    state.debounceTimer = null;
  }
  state.query = "";
  state.files = [];
  state.symbols = [];
  state.truncated = false;
  state.selectedIndex = -1;
  state.root = null;
}

/** Opens the popup into a fresh empty state and caches the workspace root. */
export function openPopupState(state: SearchPopupState, root: string | null): void {
  resetPopupState(state);
  state.open = true;
  state.root = root;
}

/** Schedules a debounced query dispatch (100ms trailing edge, DD-4). */
export function scheduleQuery(
  state: SearchPopupState,
  query: string,
  send: (query: string) => void,
): void {
  if (state.debounceTimer !== null) clearTimeout(state.debounceTimer);
  state.query = query;
  state.debounceTimer = setTimeout(() => {
    state.debounceTimer = null;
    send(state.query);
  }, DEBOUNCE_MS);
}

/** Applies a results payload unless it is stale (query echo mismatch, DD-5). */
export function applyResults(
  state: SearchPopupState,
  payload: SearchEverywhereResultsPayload,
): boolean {
  if (isStaleResponse(payload.query, state.query)) return false;
  state.files = payload.files;
  state.symbols = payload.symbols;
  state.truncated = payload.truncated;
  // Default selection: first hit of the flattened list (Enter opens it).
  state.selectedIndex = state.flat().length > 0 ? 0 : -1;
  return true;
}

/** Builds the `SearchEverywhere` command from popup state (root verbatim). */
export function searchCommand(query: string, root: string | null): CoreCommand {
  return { SearchEverywhere: { query, limit: LIMIT, root } };
}

// —— DOM controller (mounted only from main.ts bootstrap inside a document) ——

/** Collaboration surface between the popup and main.ts wiring (DD-1/DD-3). */
export interface SearchPopupHooks {
  /** Opens one entry through the dirty gate + open + locate sequence (DD-3);
   * resolves true when the popup may close, false to keep it open. */
  openResult: (entry: FlatResult) => Promise<boolean>;
  /** True while an IME composition is active (DD-4 double-Shift mutex). */
  isComposing: () => boolean;
  /** Called after close so main.ts can move focus back to the editor. */
  onClosed?: () => void;
}

export interface SearchPopupController {
  toggle(): void;
  close(): void;
  isOpen(): boolean;
  /** Feeds one `SearchEverywhereResults` payload from the handleEvents branch. */
  onResults(payload: SearchEverywhereResultsPayload): void;
}

/** Mounts the popup onto the `#search-popup` DOM defined in index.html. */
export function mountSearchPopup(
  bridge: FrontendInputBridge,
  hooks: SearchPopupHooks,
): SearchPopupController {
  const container = document.getElementById("search-popup") as HTMLDivElement;
  const inputEl = document.getElementById("search-input") as HTMLInputElement;
  const resultsEl = document.getElementById("search-results") as HTMLDivElement;
  const hintsEl = document.getElementById("search-hints") as HTMLDivElement;
  hintsEl.textContent = tr("search_everywhere_key_hints");
  inputEl.placeholder = tr("search_everywhere_placeholder");

  const state = new SearchPopupState();
  let rows = new Map<number, HTMLDivElement>();
  // Root fetch is started once per open; every dispatch awaits the same
  // promise so a fast first query can never race the root round-trip (DD-2).
  let rootPromise: Promise<string | null> = Promise.resolve(null);

  function appendHintRow(parent: HTMLDivElement, text: string): void {
    const row = document.createElement("div");
    row.className = "search-hint-row";
    row.textContent = text;
    parent.appendChild(row);
  }

  function groupHeader(text: string): HTMLDivElement {
    const row = document.createElement("div");
    row.className = "search-group-header";
    row.textContent = text;
    return row;
  }

  function resultRow(entry: FlatResult): HTMLDivElement {
    const row = document.createElement("div");
    row.className = "search-result-row";
    row.textContent = entry.kind === "file" ? entry.hit.relative_path : formatSymbolRow(entry.hit);
    rows.set(entry.index, row);
    row.onclick = () => {
      state.selectedIndex = entry.index;
      updateSelectionView();
      void hooks.openResult(entry).then((mayClose) => {
        if (mayClose) controller.close();
      });
    };
    return row;
  }

  function updateSelectionView(): void {
    for (const [index, row] of rows) {
      const selected = index === state.selectedIndex;
      row.classList.toggle("selected", selected);
      if (selected) row.scrollIntoView({ block: "nearest" });
    }
  }

  function render(): void {
    rows = new Map();
    resultsEl.textContent = "";
    if (state.query === "") {
      appendHintRow(resultsEl, tr("search_everywhere_empty_hint"));
      return;
    }
    if (state.flat().length === 0) {
      appendHintRow(resultsEl, tr("search_everywhere_no_results"));
      return;
    }
    if (state.files.length > 0) {
      resultsEl.appendChild(groupHeader(tr("search_everywhere_files_group")));
      for (const entry of state.flat()) {
        if (entry.kind === "file") resultsEl.appendChild(resultRow(entry));
      }
    }
    if (state.symbols.length > 0) {
      // DD-5: truncated → append the symbol count to the group title only.
      const title = state.truncated
        ? `${tr("search_everywhere_symbols_group")} (${state.symbols.length})`
        : tr("search_everywhere_symbols_group");
      resultsEl.appendChild(groupHeader(title));
      for (const entry of state.flat()) {
        if (entry.kind === "symbol") resultsEl.appendChild(resultRow(entry));
      }
    }
    updateSelectionView();
  }

  function sendQuery(query: string): void {
    if (!state.open || query !== state.query) return; // closed or superseded
    if (query.length === 0) {
      state.files = [];
      state.symbols = [];
      state.truncated = false;
      state.selectedIndex = -1;
      render();
      return;
    }
    rootPromise.then((root) => {
      if (!state.open || query !== state.query) return;
      state.root = root;
      bridge.executeCommand(searchCommand(query, root)).catch(() => {});
    });
  }

  const controller: SearchPopupController = {
    isOpen: () => state.open,
    toggle() {
      if (state.open) controller.close();
      else {
        openPopupState(state, null);
        rootPromise = bridge.workspaceRoot().catch(() => null);
        container.style.display = "block";
        inputEl.value = "";
        inputEl.focus();
        render();
      }
    },
    close() {
      const wasOpen = state.open;
      resetPopupState(state);
      state.open = false;
      container.style.display = "none";
      inputEl.value = "";
      if (wasOpen) hooks.onClosed?.();
    },
    onResults(payload: SearchEverywhereResultsPayload) {
      if (!state.open) return; // closed popups never render late responses
      if (applyResults(state, payload)) render();
    },
  };

  // Popup-scope input: 100ms trailing-edge debounce → SearchEverywhere (DD-4).
  inputEl.addEventListener("input", () => {
    scheduleQuery(state, inputEl.value, (query) => sendQuery(query));
  });

  // Document-level interception: double-Shift toggle + popup key handling.
  let lastShiftAt: number | null = null;
  document.addEventListener("keydown", (ev) => {
    if (ev.key === "Shift" && !ev.repeat) {
      if (hooks.isComposing()) return; // DD-4: IME owns Shift while composing
      const press = registerShiftPress(lastShiftAt, performance.now());
      lastShiftAt = press.last;
      if (press.toggle) {
        ev.preventDefault();
        controller.toggle();
      }
      return;
    }
    if (!state.open || hooks.isComposing()) return;
    if (ev.key === "Escape") {
      ev.preventDefault();
      controller.close();
    } else if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
      ev.preventDefault();
      state.selectedIndex = moveSelection(
        state.selectedIndex,
        state.flat().length,
        ev.key === "ArrowDown" ? 1 : -1,
      );
      updateSelectionView();
    } else if (ev.key === "Enter") {
      ev.preventDefault();
      const entry = state.flat()[state.selectedIndex];
      if (entry === undefined) return;
      void hooks.openResult(entry).then((mayClose) => {
        if (mayClose) controller.close();
      });
    }
  });

  return controller;
}
