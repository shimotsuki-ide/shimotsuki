//! Plan-A spike host (Tauri 2 + WebView2): the single `Mutex<Document>` lives
//! here; typed commands call core's public API directly (design.md 方案 A).
//! `CoreEvent`s are pushed to the frontend over Tauri's event system from the
//! core mpsc receiver thread. No core protocol variant is modified here.

use std::sync::{mpsc, Mutex};

use shimotsuki_core::{
    CoreCommand, CoreEvent, Document, ExternalChangeChoice, InputOrigin, LatencyStats,
    LargeFileMode, LargeFilePolicy, MemoryBudgetReport, ReadOnlyReason, ViewportSlice,
};
use tauri::Emitter;

pub struct AppState {
    document: Mutex<Document>,
    /// Startup events from `Document::open_file` held until the first
    /// `execute_command` (WebView has attached by then), so the persisted
    /// `ThemeChanged` is never lost to a too-early `handle.emit`.
    startup_events: Mutex<Vec<CoreEvent>>,
}

impl AppState {
    fn with_document<T>(
        &self,
        f: impl FnOnce(&mut Document) -> Result<T, shimotsuki_core::FileIoError>,
    ) -> Result<T, String> {
        let mut guard = self
            .document
            .lock()
            .map_err(|_| "document mutex poisoned".to_string())?;
        f(&mut guard).map_err(|err| err.to_string())
    }
}

fn open_document(path: &str) -> Result<(Document, Vec<CoreEvent>), String> {
    Document::open_file(path).map_err(|err| err.to_string())
}

/// Host command mirroring `CoreCommand::OpenFile` (kept typed: opening swaps
/// the whole document, which is host state, not a per-buffer edit).
#[tauri::command]
fn open_file(state: tauri::State<'_, AppState>, path: String) -> Result<Vec<CoreEvent>, String> {
    let (document, events) = open_document(&path)?;
    *state
        .document
        .lock()
        .map_err(|_| "document mutex poisoned".to_string())? = document;
    Ok(events)
}

/// Forward a frozen `CoreCommand` to `Document::execute` verbatim.
#[tauri::command]
fn execute_command(
    state: tauri::State<'_, AppState>,
    command: CoreCommand,
) -> Result<Vec<CoreEvent>, String> {
    // take_once: startup events go ahead of this command's events and are
    // never pushed into `tx`, so they cannot be emitted twice.
    let mut events = {
        let mut startup = state
            .startup_events
            .lock()
            .map_err(|_| "startup events mutex poisoned".to_string())?;
        std::mem::take(&mut *startup)
    };
    events.extend(state.with_document(|doc| doc.execute(command))?);
    Ok(events)
}

/// Double-clock step 1 (must precede `execute_command` for the same input).
#[tauri::command]
fn begin_input(state: tauri::State<'_, AppState>, origin: InputOrigin) -> Result<u64, String> {
    state.with_document(|doc| Ok(doc.begin_input(origin)))
}

/// Pull a bounded viewport slice with line text — this closes the known gap
/// that `CoreEvent::ViewportSliceReady` carries no line text (design.md 风险 2).
/// The slice is bounded by `viewport_max_bytes` (default 512 KiB); no full-file
/// serialization ever crosses the IPC boundary.
#[tauri::command]
fn viewport_slice(
    state: tauri::State<'_, AppState>,
    first_visible_line: usize,
    visible_lines: usize,
) -> Result<ViewportSlice, String> {
    state.with_document(|doc| doc.viewport_slice(first_visible_line, visible_lines))
}

/// Idle-frame work (never runs inside `execute`).
#[tauri::command]
fn run_idle_step(state: tauri::State<'_, AppState>) -> Result<usize, String> {
    state.with_document(|doc| doc.run_idle_step())
}

/// §6.1 memory budget cross-check for the frontend idle-memory measurement.
#[tauri::command]
fn memory_budget_report(
    state: tauri::State<'_, AppState>,
) -> Result<MemoryBudgetReport, String> {
    state.with_document(|doc| Ok(doc.memory_budget_report()))
}

#[tauri::command]
fn latency_stats(
    state: tauri::State<'_, AppState>,
    origin_filter: Option<InputOrigin>,
) -> Result<LatencyStats, String> {
    state.with_document(|doc| Ok(doc.latency_stats(origin_filter)))
}

/// Strong re-verification before save (read-only & external-change gates).
#[tauri::command]
fn save_file(state: tauri::State<'_, AppState>) -> Result<Vec<CoreEvent>, String> {
    state.with_document(|doc| doc.execute(CoreCommand::SaveFile))
}

/// Resolve an external-change conflict from the frontend hint bar.
#[tauri::command]
fn resolve_external_change(
    state: tauri::State<'_, AppState>,
    detection_id: u64,
    choice: ExternalChangeChoice,
) -> Result<Vec<CoreEvent>, String> {
    state.with_document(|doc| {
        doc.execute(CoreCommand::ResolveExternalChange {
            detection_id,
            choice,
        })
    })
}

// The following are only used inside commands above but must stay referenced
// for the protocol re-export contract; keep them visible for the linker.
#[allow(dead_code)]
fn _protocol_touch(_: Option<(LargeFileMode, LargeFilePolicy, ReadOnlyReason)>) {}

pub fn run() {
    let (tx, rx) = mpsc::channel::<CoreEvent>();
    let (document, startup_events) = match std::env::args().nth(1) {
        Some(path) => match open_document(&path) {
            Ok((doc, events)) => (doc, events),
            Err(err) => {
                eprintln!("failed to open '{path}': {err}; starting with scratch document");
                scratch_document()
            }
        },
        None => scratch_document(),
    };
    // Document::with_event_sender keeps the receiver side in the host.
    let document = document.with_event_sender(tx);

    tauri::Builder::default()
        .manage(AppState {
            document: Mutex::new(document),
            startup_events: Mutex::new(startup_events),
        })
        .setup(|app| {
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                for event in rx {
                    // Best-effort push; a closed WebView is not fatal.
                    let _ = handle.emit("core-event", &event);
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            open_file,
            execute_command,
            begin_input,
            viewport_slice,
            run_idle_step,
            memory_budget_report,
            latency_stats,
            save_file,
            resolve_external_change,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

fn scratch_document() -> (Document, Vec<CoreEvent>) {
    let fallback = std::env::temp_dir().join("shimotsuki-spike-untitled.cs");
    std::fs::write(&fallback, "class Spike {\r\n    // 你好，世界！\r\n}\r\n")
        .expect("write fallback fixture");
    Document::open_file(&fallback).expect("open scratch document")
}
