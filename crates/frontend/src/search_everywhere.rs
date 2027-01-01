//! Search Everywhere popup (NAV-01, sub-4-plan-b): state machine + egui draw
//! layer for the plan-B (egui/eframe) frontend.
//!
//! Layout rule (design.md SC-6): everything above the draw section — popup
//! state, dirty tracking and every pure helper — must stay free of `egui`
//! types so `bridge_tests.rs` can exercise it without a rendering context.
//! The draw section at the bottom only renders `SearchPopupState`; it holds
//! no state authority of its own and routes interactions back to `EditorApp`.
//!
//! Zero hard-coded chrome colors and zero hard-coded UI strings: all colors
//! come from the existing 12-key `ChromeColors` mapping (main.rs visuals),
//! all text from `resources/ui_theme.json` via `resources.tr(...)`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;
use shimotsuki_core::io::{SearchFileHit, SearchSymbolHit};

use crate::EditorApp;

// —— frozen constants (design.md DD-2 / DD-4) ——
/// Maximum hits per lane sent to core (`SearchEverywhere.limit`).
pub const LIMIT: u32 = 20;
/// Query debounce: the `SearchEverywhere` command goes out at most 100ms
/// after the last keystroke.
pub const DEBOUNCE_MS: u64 = 100;
/// Double-Shift detection window.
pub const DOUBLE_SHIFT_WINDOW_MS: u64 = 300;

// ===================================================================
// State machine section — no `egui` types allowed in this section
// (structural proof that the popup logic is testable without egui).
// ===================================================================

/// Dirty tracker (DD-1, same contract as sub-3 DD-1): revision save
/// fingerprint over `TextChanged.revision` (content fingerprint — every
/// content operation bumps it, including undo/redo/IME phase changes) +
/// `FileSaved` save anchor + `FileLoaded` clean-baseline reset. The
/// `can_undo` boolean was explicitly rejected (it is always true after a
/// save, per the sub-3 undo-stack reading).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DirtyTracker {
    last_revision: Option<u64>,
    saved_revision: Option<u64>,
}

impl DirtyTracker {
    /// Clean-baseline reset anchor.
    pub fn on_file_loaded(&mut self) {
        self.last_revision = None;
        self.saved_revision = None;
    }

    /// Content fingerprint of the latest edit.
    pub fn on_text_changed(&mut self, revision: u64) {
        self.last_revision = Some(revision);
    }

    /// Anchor the save point. `FileSaved` carries `path + fingerprint` but no
    /// revision, so the anchor is the last revision seen at save completion
    /// (DD-1: at the time the `FileSaved` event arrives, `last_revision`
    /// already holds that value).
    pub fn on_file_saved(&mut self) {
        self.saved_revision = self.last_revision;
    }

    /// Conservative direction (S0): a pure IME cancel / undo back to the save
    /// point may report dirty (one harmless extra save via the same-fingerprint
    /// `SaveFile` path); content is never silently dropped.
    pub fn is_dirty(&self) -> bool {
        self.last_revision.is_some() && self.last_revision != self.saved_revision
    }
}

/// Flattened result row: files first, then symbols (DD-5), with the popup
/// selection index numbering across the group boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchRow {
    File(SearchFileHit),
    Symbol(SearchSymbolHit),
}

/// Popup display-state cache: query, result lanes (frozen protocol payloads
/// passed through verbatim), selected index, debounce deadline, dirty gate
/// state and the workspace-root snapshot taken at open time. Core stays
/// authoritative; this never caches text content or computes offsets (the
/// symbol line display adds +1 and the byte offset is forwarded as-is).
#[derive(Debug, Default)]
pub struct SearchPopupState {
    pub open: bool,
    pub query: String,
    pub results_files: Vec<SearchFileHit>,
    pub results_symbols: Vec<SearchSymbolHit>,
    pub selected: usize,
    pub dirty: DirtyTracker,
    debounce_deadline: Option<Instant>,
    /// Workspace root snapshot taken when the popup opens (DD-2): startup
    /// record only, popup jumps never shrink it.
    pub workspace_root: Option<PathBuf>,
}

impl SearchPopupState {
    /// Toggle open/closed (double-Shift entry, DD-4). Opening snapshots the
    /// workspace root (DD-2) with a fresh empty state; closing clears the
    /// full query state so the next open starts fresh.
    pub fn toggle(&mut self, workspace_root: Option<PathBuf>) {
        if self.open {
            self.reset();
        } else {
            self.open = true;
            self.workspace_root = workspace_root;
        }
    }

    /// Close and clear query/results/selection/debounce/root (DD-4).
    pub fn reset(&mut self) {
        self.open = false;
        self.query.clear();
        self.results_files.clear();
        self.results_symbols.clear();
        self.selected = 0;
        self.debounce_deadline = None;
        self.workspace_root = None;
    }

    /// Total selectable rows across both groups.
    pub fn total_rows(&self) -> usize {
        self.results_files.len() + self.results_symbols.len()
    }

    /// Record a query edit: reset the selection and restart the debounce
    /// deadline (a new keystroke always re-arms the 100ms window).
    pub fn on_query_changed(&mut self, query: String, now: Instant) {
        self.query = query;
        self.selected = 0;
        self.debounce_deadline = Some(now + Duration::from_millis(DEBOUNCE_MS));
    }

    /// When the debounce deadline elapses, capture (and clear) it and return
    /// the query to send. An empty query keeps the empty-hint state and must
    /// not hit the workspace index, so only non-empty queries are dispatched.
    pub fn take_due_query(&mut self, now: Instant) -> Option<String> {
        if !self.debounce_deadline.is_some_and(|deadline| now >= deadline) {
            return None;
        }
        self.debounce_deadline = None;
        if self.query.is_empty() {
            None
        } else {
            Some(self.query.clone())
        }
    }
}

/// Boolean frame-edge detection of `ctx.input(|i| i.modifiers).shift` (DD-4):
/// egui-winit 0.29.1 emits no `Event::Key` for Shift (ModifiersChanged only
/// updates the modifier bit flags), so the double-Shift entry must watch the
/// frame-to-frame `false -> true` transition of the boolean. Returns
/// `(toggle, last)`:
/// - first edge ever (or after a reset) → record the timestamp only;
/// - second edge within `window` → toggle and reset, so a third edge in a row
///   restarts the pair from scratch (triple-press never toggles twice);
/// - edge after the window elapsed → restart the window without toggling.
pub fn register_shift_press(
    last: Option<Instant>,
    now: Instant,
    window: Duration,
) -> (bool, Option<Instant>) {
    match last {
        None => (false, Some(now)),
        Some(prev) if now.duration_since(prev) <= window => (true, None),
        Some(_) => (false, Some(now)),
    }
}

/// Wrap-around selection move (DD-4/DD-5): first row + up → last row, last
/// row + down → first row; empty lists clamp to 0.
pub fn move_selection(index: usize, total: usize, delta: isize) -> usize {
    if total == 0 {
        return 0;
    }
    let total = total as isize;
    (index as isize + delta).rem_euclid(total) as usize
}

/// Stale-response check (DD-5): results whose echoed query differs from the
/// current popup query are dropped whole (background thread reordering is
/// absorbed by the query echo, the sub-2 frozen contract).
pub fn is_stale_response(current_query: &str, echoed_query: &str) -> bool {
    echoed_query != current_query
}

/// Symbol row text (DD-5): `{name} · {kind} · {relative_path}:{line}` — the
/// display line is 1-based (`start_line + 1`, protocol is 0-based) and the
/// kind is the raw protocol enum name (a protocol value, not a UI string key,
/// so no new string entry is introduced).
pub fn format_symbol_row(hit: &SearchSymbolHit) -> String {
    format!(
        "{} · {:?} · {}:{}",
        hit.name,
        hit.kind,
        hit.relative_path,
        hit.start_line + 1
    )
}

/// Flatten the result lanes into rows for the cross-group continuous
/// selection index (DD-5): files group first, symbols group after.
pub fn flatten(files: &[SearchFileHit], symbols: &[SearchSymbolHit]) -> Vec<SearchRow> {
    files
        .iter()
        .cloned()
        .map(SearchRow::File)
        .chain(symbols.iter().cloned().map(SearchRow::Symbol))
        .collect()
}

// ===================================================================
// egui draw section — draw-only, no state authority.
// The only place `egui` types may appear in this module (SC-6): it
// renders `SearchPopupState` and routes row clicks back to main.rs;
// keyboard interaction is owned by the process_input guard there.
// Colors: existing 12-key ChromeColors channels only. Text: the six
// frozen `search_everywhere_*` string keys only.
// ===================================================================

/// Draw the popup overlay when open (DD-5/DD-6): foreground `Area` + frame,
/// a focused query input, grouped result rows with the chrome selection token
/// for the selected row, empty-state/no-results hints and the key-hints
/// footer. Returns the row the user clicked (if any) so main.rs owns the open
/// sequence through `FrontendInputBridge::execute`.
pub fn draw_search_popup(app: &mut EditorApp, ctx: &egui::Context) -> Option<SearchRow> {
    if !app.search_popup.open {
        return None;
    }
    let c = app.resources.chrome_for(app.theme_mode);
    let mut clicked: Option<SearchRow> = None;
    let rows = flatten(
        &app.search_popup.results_files,
        &app.search_popup.results_symbols,
    );
    let files_len = app.search_popup.results_files.len();
    let has_files = files_len > 0;
    let has_symbols = !app.search_popup.results_symbols.is_empty();

    egui::Area::new(egui::Id::new("search-everywhere-popup"))
        .order(egui::Order::Foreground)
        .fixed_pos(egui::pos2(120.0, 48.0))
        .show(ctx, |ui| {
            egui::Frame::default()
                .fill(c.background)
                .stroke(egui::Stroke::new(1.0_f32, c.border))
                .show(ui, |ui| {
                    ui.set_min_width(480.0);
                    // Query input: egui-winit feeds the TextEdit directly (IME
                    // included) even though Text/Ime events are isolated from
                    // the editor path in main.rs (DD-4). Focus every frame so
                    // Enter cannot strand typing in the singleline editor.
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut app.search_popup.query)
                            .hint_text(app.resources.tr("search_everywhere_placeholder", &[]))
                            .desired_width(460.0),
                    );
                    response.request_focus();
                    if response.changed() {
                        app.search_popup.on_query_changed(
                            app.search_popup.query.clone(),
                            Instant::now(),
                        );
                    }

                    if app.search_popup.query.is_empty() {
                        ui.label(
                            egui::RichText::new(
                                app.resources.tr("search_everywhere_empty_hint", &[]),
                            )
                            .color(c.gutter_foreground),
                        );
                    } else if rows.is_empty() {
                        ui.label(
                            egui::RichText::new(
                                app.resources.tr("search_everywhere_no_results", &[]),
                            )
                            .color(c.gutter_foreground),
                        );
                    } else {
                        egui::ScrollArea::vertical()
                            .max_height(320.0)
                            .show(ui, |ui| {
                                for (i, row) in rows.iter().enumerate() {
                                    if i == 0 && has_files {
                                        let header =
                                            app.resources.tr("search_everywhere_files_group", &[]);
                                        ui.label(
                                            egui::RichText::new(header)
                                                .color(c.gutter_foreground),
                                        );
                                    }
                                    if i == files_len && has_symbols {
                                        let header = app
                                            .resources
                                            .tr("search_everywhere_symbols_group", &[]);
                                        ui.label(
                                            egui::RichText::new(header)
                                                .color(c.gutter_foreground),
                                        );
                                    }
                                    let selected = i == app.search_popup.selected;
                                    let text = match row {
                                        SearchRow::File(hit) => hit.relative_path.clone(),
                                        SearchRow::Symbol(hit) => format_symbol_row(hit),
                                    };
                                    // Selected row uses the visuals selection
                                    // token (bg_fill = chrome `selection`,
                                    // DD-6 same-source as sub-3).
                                    if ui
                                        .selectable_label(
                                            selected,
                                            egui::RichText::new(text).color(c.foreground),
                                        )
                                        .clicked()
                                    {
                                        app.search_popup.selected = i;
                                        clicked = Some(row.clone());
                                    }
                                }
                            });
                    }
                    ui.label(
                        egui::RichText::new(app.resources.tr("search_everywhere_key_hints", &[]))
                            .color(c.gutter_foreground),
                    );
                });
        });
    clicked
}
