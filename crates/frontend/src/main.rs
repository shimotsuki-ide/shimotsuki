//! Plan-B spike frontend (native Rust GPU-backed rendering via egui/eframe).
//!
//! Minimal edit loop per design.md: viewport line rendering + preedit overlay
//! + folding gutter + output panel (`LatencyStatsReport`) + degradation banner.
//! All business state stays in core; the app caches only viewport snapshots
//! and UI-local state (scroll position, banner text, composition visibility).
//! Every rendered frame reports `ReportRenderSubmitted`; idle frames run
//! `Document::run_idle_step()`.

#[cfg(test)]
mod bridge_tests;
mod editor_input;
mod search_everywhere;

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui;
use shimotsuki_core::{
    CoreEvent, CoreCommand, Document, ExternalChangeChoice, FileIoError, HighlightSpanWire,
    InputOrigin, LatencyStats, ThemeMode, ThemePalette, ThemeSlot, ViewportLine,
};

use editor_input::FrontendInputBridge;

/// Compile-time embedded read-only theme resource (sub-1 final, shared with Plan A).
const UI_THEME_JSON: &str = include_str!("../../../resources/ui_theme.json");

/// Pull cached highlight spans every 6 frames (~100ms @60fps).
/// The viewport/degraded tier does not emit push-model deltas,
/// so the frontend must poll `QueryHighlightSpans` explicitly.
const HIGHLIGHT_POLL_INTERVAL_FRAMES: u32 = 6;
/// Must match the `viewport_slice(self.first_line, VISIBLE_LINES)` call.
const VISIBLE_LINES: usize = 40;

const CHROME_KEYS: [&str; 12] = [
    "background",
    "foreground",
    "gutter_background",
    "gutter_foreground",
    "border",
    "selection",
    "button_background",
    "button_foreground",
    "banner_foreground",
    "notice_foreground",
    "preedit_background",
    "preedit_border",
];

#[derive(Debug, Clone, Copy)]
struct ChromeColors {
    background: egui::Color32,
    foreground: egui::Color32,
    gutter_background: egui::Color32,
    gutter_foreground: egui::Color32,
    border: egui::Color32,
    selection: egui::Color32,
    button_background: egui::Color32,
    button_foreground: egui::Color32,
    banner_foreground: egui::Color32,
    notice_foreground: egui::Color32,
    preedit_background: egui::Color32,
    preedit_border: egui::Color32,
}

impl ChromeColors {
    fn get(&self, key: &str) -> Option<egui::Color32> {
        Some(match key {
            "background" => self.background,
            "foreground" => self.foreground,
            "gutter_background" => self.gutter_background,
            "gutter_foreground" => self.gutter_foreground,
            "border" => self.border,
            "selection" => self.selection,
            "button_background" => self.button_background,
            "button_foreground" => self.button_foreground,
            "banner_foreground" => self.banner_foreground,
            "notice_foreground" => self.notice_foreground,
            "preedit_background" => self.preedit_background,
            "preedit_border" => self.preedit_border,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct ChromePair {
    light: ChromeColors,
    dark: ChromeColors,
}

struct UiThemeResources {
    chrome: ChromePair,
    strings: std::collections::HashMap<String, String>,
}

/// Strict 7-byte RGB hex color (a leading `#` plus six ASCII hex digits).
fn parse_hex_color(s: &str) -> Option<egui::Color32> {
    let bytes = s.as_bytes();
    if bytes.len() != 7 || bytes[0] != b'#' || !bytes[1..].iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let r = u8::from_str_radix(&s[1..3], 16).ok()?;
    let g = u8::from_str_radix(&s[3..5], 16).ok()?;
    let b = u8::from_str_radix(&s[5..7], 16).ok()?;
    Some(egui::Color32::from_rgb(r, g, b))
}

/// `serde_json::Value` silently overwrites repeated object keys; reject them
/// before parsing so the strict resource check catches key duplication.
fn reject_duplicate_json_keys(input: &str) -> Result<(), String> {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    // (is_object, keys seen so far) for each open container.
    let mut stack: Vec<(bool, std::collections::HashSet<String>)> = Vec::new();
    let mut expect_key = false;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let start = i;
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                if expect_key {
                    let token = input.get(start..i).ok_or("invalid JSON string literal")?;
                    let key: String = serde_json::from_str(token)
                        .map_err(|e| format!("invalid JSON object key: {e}"))?;
                    let (_, seen) = stack.last_mut().expect("object scope");
                    if !seen.insert(key.clone()) {
                        return Err(format!("duplicate JSON object key: {key}"));
                    }
                    expect_key = false;
                }
            }
            b'{' => {
                stack.push((true, std::collections::HashSet::new()));
                expect_key = true;
                i += 1;
            }
            b'[' => {
                stack.push((false, std::collections::HashSet::new()));
                expect_key = false;
                i += 1;
            }
            b'}' | b']' => {
                stack.pop();
                expect_key = false;
                i += 1;
            }
            b',' => {
                expect_key = matches!(stack.last(), Some((true, _)));
                i += 1;
            }
            _ => i += 1,
        }
    }
    Ok(())
}

fn parse_chrome(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<ChromeColors, String> {
    if obj.len() != CHROME_KEYS.len() {
        return Err(format!(
            "chrome palette must have exactly {} keys, got {}",
            CHROME_KEYS.len(),
            obj.len()
        ));
    }
    let mut map = std::collections::HashMap::with_capacity(CHROME_KEYS.len());
    for key in CHROME_KEYS {
        let raw = obj
            .get(key)
            .ok_or_else(|| format!("missing chrome key: {key}"))?;
        let s = raw
            .as_str()
            .ok_or_else(|| format!("chrome.{key} must be a string"))?;
        let color = parse_hex_color(s)
            .ok_or_else(|| format!("chrome.{key} is not a 6-digit RGB hex string: {s}"))?;
        map.insert(key, color);
    }
    Ok(ChromeColors {
        background: map["background"],
        foreground: map["foreground"],
        gutter_background: map["gutter_background"],
        gutter_foreground: map["gutter_foreground"],
        border: map["border"],
        selection: map["selection"],
        button_background: map["button_background"],
        button_foreground: map["button_foreground"],
        banner_foreground: map["banner_foreground"],
        notice_foreground: map["notice_foreground"],
        preedit_background: map["preedit_background"],
        preedit_border: map["preedit_border"],
    })
}

fn parse_ui_theme(input: &str) -> Result<UiThemeResources, String> {
    reject_duplicate_json_keys(input)?;
    let root: serde_json::Value =
        serde_json::from_str(input).map_err(|e| format!("invalid ui_theme resource: {e}"))?;
    let obj = root.as_object().ok_or("root must be an object")?;
    if obj.len() != 2 || !obj.contains_key("chrome") || !obj.contains_key("strings") {
        return Err("root must contain exactly chrome and strings".to_string());
    }
    let chrome = obj["chrome"].as_object().ok_or("chrome must be an object")?;
    if chrome.len() != 2 || !chrome.contains_key("light") || !chrome.contains_key("dark") {
        return Err("chrome must contain exactly light and dark".to_string());
    }
    let light = parse_chrome(
        chrome["light"]
            .as_object()
            .ok_or("chrome.light must be an object")?,
    )?;
    let dark = parse_chrome(
        chrome["dark"]
            .as_object()
            .ok_or("chrome.dark must be an object")?,
    )?;
    for key in CHROME_KEYS {
        if light.get(key) == dark.get(key) {
            return Err(format!("chrome.{key} must differ between light and dark"));
        }
    }
    let strings = obj["strings"].as_object().ok_or("strings must be an object")?;
    if strings.len() != 1 || !strings.contains_key("zh_cn") {
        return Err("strings must contain exactly zh_cn".to_string());
    }
    let zh_cn = strings["zh_cn"]
        .as_object()
        .ok_or("strings.zh_cn must be an object")?;
    if zh_cn.len() != 24 {
        return Err(format!(
            "strings.zh_cn must have exactly 24 keys, got {}",
            zh_cn.len()
        ));
    }
    let mut table = std::collections::HashMap::with_capacity(zh_cn.len());
    for (key, value) in zh_cn {
        let text = value
            .as_str()
            .ok_or_else(|| format!("strings.zh_cn.{key} must be a string"))?;
        if text.is_empty() {
            return Err(format!("strings.zh_cn.{key} must not be empty"));
        }
        table.insert(key.clone(), text.to_string());
    }
    Ok(UiThemeResources {
        chrome: ChromePair { light, dark },
        strings: table,
    })
}

fn now_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default()
}

/// Whether a typed char is fullwidth punctuation (，。！？（）) per AC-2.
fn is_fullwidth_punctuation(text: &str) -> bool {
    text.chars().count() == 1
        && matches!(text, "，" | "。" | "！" | "？" | "（" | "）")
}

/// Snap a relative byte offset into a valid UTF-8 char boundary of `text`.
/// Prefers the nearest boundary at or below `rel`, then the one above.
fn snap_to_char_boundary(text: &str, rel: usize) -> usize {
    let len = text.len();
    let mut rel = rel.min(len);
    while rel > 0 && !text.is_char_boundary(rel) {
        rel -= 1;
    }
    while rel < len && !text.is_char_boundary(rel) {
        rel += 1;
    }
    rel
}

/// Intersect a highlight span with the line's absolute UTF-8 byte range.
/// Returns `None` for empty intersections; cross-line spans are clipped
/// per line by the caller.
fn clamp_span_to_line(
    span: &HighlightSpanWire,
    line: &ViewportLine,
) -> Option<(usize, usize)> {
    let start = span.start_byte.max(line.start_byte);
    let end = span.end_byte.min(line.end_byte);
    if start < end {
        Some((start, end))
    } else {
        None
    }
}

/// Among spans covering `seg`, pick the innermost (shortest) span.
/// Ties go to the larger `start_byte`, then to the earlier array element.
fn pick_innermost_span(
    seg: (usize, usize),
    spans: &[HighlightSpanWire],
) -> Option<&HighlightSpanWire> {
    spans
        .iter()
        .filter(|s| s.start_byte <= seg.0 && s.end_byte >= seg.1)
        .min_by_key(|s| {
            (
                s.end_byte.saturating_sub(s.start_byte),
                std::cmp::Reverse(s.start_byte),
            )
        })
}

/// Split one viewport line into `(piece, slot)` segments using cut points
/// derived from all clamped spans. Every cut is verified with
/// `is_char_boundary()` so slicing never panics, and the concatenated
/// pieces always equal `line.text`.
fn line_segments(
    line: &ViewportLine,
    spans: &[HighlightSpanWire],
) -> Vec<(String, Option<ThemeSlot>)> {
    let text_len = line.text.len();
    let mut cuts = vec![line.start_byte, line.end_byte];
    for span in spans {
        if let Some((start, end)) = clamp_span_to_line(span, line) {
            cuts.push(start);
            cuts.push(end);
        }
    }
    cuts = cuts
        .into_iter()
        .map(|abs| {
            let rel = abs.saturating_sub(line.start_byte).min(text_len);
            snap_to_char_boundary(&line.text, rel)
        })
        .collect();
    cuts.sort_unstable();
    cuts.dedup();

    let mut out = Vec::new();
    for pair in cuts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a >= b || !line.text.is_char_boundary(a) || !line.text.is_char_boundary(b) {
            continue;
        }
        let piece = line.text[a..b].to_string();
        let seg = (line.start_byte + a, line.start_byte + b);
        let slot = pick_innermost_span(seg, spans).map(|s| s.slot);
        out.push((piece, slot));
    }
    out
}

impl UiThemeResources {
    fn embedded() -> Self {
        parse_ui_theme(UI_THEME_JSON).expect("embedded ui_theme resource must stay valid")
    }

    fn chrome_for(&self, mode: ThemeMode) -> ChromeColors {
        match mode {
            ThemeMode::Light => self.chrome.light,
            ThemeMode::Dark => self.chrome.dark,
        }
    }

    fn tr(&self, key: &str, params: &[(&str, &str)]) -> String {
        let mut out = self
            .strings
            .get(key)
            .unwrap_or_else(|| panic!("missing ui_theme string key: {key}"))
            .clone();
        for (name, value) in params {
            out = out.replace(&format!("{{{name}}}"), value);
        }
        out
    }
}

fn visuals_for(mode: ThemeMode, res: &UiThemeResources) -> egui::Visuals {
    let c = res.chrome_for(mode);
    let mut visuals = if matches!(mode, ThemeMode::Dark) {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.dark_mode = matches!(mode, ThemeMode::Dark);
    // Never set override_text_color: it would clobber button_foreground.
    visuals.override_text_color = None;
    visuals.window_fill = c.background;
    visuals.panel_fill = c.background;
    visuals.faint_bg_color = c.gutter_background;
    visuals.extreme_bg_color = c.gutter_background;
    visuals.code_bg_color = c.gutter_background;
    visuals.window_stroke = egui::Stroke::new(1.0_f32, c.border);
    visuals.selection = egui::style::Selection {
        bg_fill: c.selection,
        stroke: egui::Stroke::new(1.0_f32, c.selection),
    };
    visuals.warn_fg_color = c.banner_foreground;
    visuals.error_fg_color = c.notice_foreground;
    visuals.text_cursor = egui::style::TextCursorStyle {
        stroke: egui::Stroke::new(2.0_f32, c.preedit_border),
        ..visuals.text_cursor
    };
    visuals.button_frame = true;
    visuals.widgets.noninteractive.bg_fill = c.background;
    visuals.widgets.noninteractive.weak_bg_fill = c.background;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, c.border);
    visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, c.foreground);
    for w in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        w.bg_fill = c.button_background;
        w.weak_bg_fill = c.button_background;
        w.fg_stroke = egui::Stroke::new(1.0_f32, c.button_foreground);
    }
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, c.border);
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, c.preedit_border);
    visuals
}

fn apply_chrome(ctx: &egui::Context, mode: ThemeMode, res: &UiThemeResources) {
    ctx.set_visuals(visuals_for(mode, res));
}

struct EditorApp {
    bridge: FrontendInputBridge,
    composition: Option<String>,
    pending_seq: Option<u64>,
    stats: Option<LatencyStats>,
    degraded_banner: Option<String>,
    notice: Option<(String, Option<u64>)>, // hint + optional detection_id
    first_line: usize,
    theme_mode: ThemeMode,
    palette: ThemePalette,
    spans: Vec<HighlightSpanWire>,
    frame_count: u32,
    /// Local mirror for the button label and plain-text fallback only;
    /// core's highlight tier remains authoritative.
    highlight_enabled: bool,
    resources: UiThemeResources,
    applied_chrome: Option<ThemeMode>,
    /// Search Everywhere popup display state (NAV-01; module search_everywhere).
    search_popup: search_everywhere::SearchPopupState,
    /// Workspace root recorded exactly once at startup (DD-2); popup jumps
    /// never touch it, so opening a subdirectory file cannot shrink the root.
    workspace_root: Option<PathBuf>,
    /// Async core event channel receiver (DD-7): drained every frame; only
    /// `SearchEverywhereResults` is consumed here.
    event_rx: std::sync::mpsc::Receiver<CoreEvent>,
    /// Previous frame `modifiers.shift` for the double-Shift edge detection.
    prev_shift: bool,
    /// Time of the last `false -> true` Shift edge (DD-4 window base).
    last_shift_press: Option<Instant>,
}

impl EditorApp {
    fn new(doc: Document, workspace_root: Option<PathBuf>) -> Self {
        let theme_mode = doc.theme_mode();
        let palette = doc.active_palette();
        // DD-7: mount the mpsc event channel on the core document so the
        // background search thread can deliver results. `CoreCommand::OpenFile`
        // replaces the document in-place and inherits the channel, so it
        // survives every popup jump.
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let mut bridge = FrontendInputBridge::new(doc);
        bridge.document().set_event_sender(event_tx);
        Self {
            bridge,
            composition: None,
            pending_seq: None,
            stats: None,
            degraded_banner: None,
            notice: None,
            first_line: 0,
            theme_mode,
            palette,
            spans: Vec::new(),
            frame_count: 0,
            highlight_enabled: true,
            resources: UiThemeResources::embedded(),
            applied_chrome: None,
            search_popup: search_everywhere::SearchPopupState::default(),
            workspace_root,
            event_rx,
            prev_shift: false,
            last_shift_press: None,
        }
    }

    /// Every failure branch of the open sequence must surface explicitly
    /// (S0 / sub-3 main.ts:456 MUST-FIX lesson): apply the error-path events
    /// through the existing notice arms (ReadOnlyWriteRejected /
    /// ExternalChangeDetected), then **unconditionally** fall back to a plain
    /// notice with the error text — same pattern as the other Err branches
    /// above. The notice must not be gated on `events.is_empty()`: an
    /// io-class save failure (disk full / write-permission denied) surfaces
    /// as `CoreEvent::IoError`, which has no dedicated arm, so the plain
    /// notice is the last visible defense line and must always be set.
    fn surface_error(&mut self, ctx: &egui::Context, err: &FileIoError) {
        let events = err.events();
        self.apply_events(ctx, events);
        self.notice = Some((err.to_string(), None));
    }

    /// Open the currently selected popup row (DD-3).
    fn open_selected_result(&mut self, ctx: &egui::Context) {
        let rows = search_everywhere::flatten(
            &self.search_popup.results_files,
            &self.search_popup.results_symbols,
        );
        if let Some(row) = rows.get(self.search_popup.selected) {
            self.open_result_row(ctx, row);
        }
    }

    /// Open one result (DD-3, MUST-FIX same-type rule): dirty gate (S0) →
    /// `CoreCommand::OpenFile` protocol path → for symbol rows
    /// `SetSelection(start_byte..start_byte)` + `SetViewport` in order, each
    /// step checked; every Err branch aborts, keeps the popup open and
    /// surfaces the reason via `surface_error` — no silent error swallowing.
    fn open_result_row(&mut self, ctx: &egui::Context, row: &search_everywhere::SearchRow) {
        // S0 dirty gate (DD-1): never silently drop unsaved edits — save first
        // (same core path as the strong validation: read-only / external
        // change rejections surface here).
        if self.search_popup.dirty.is_dirty() {
            match self.bridge.execute(CoreCommand::SaveFile) {
                Ok(evs) => self.apply_events(ctx, &evs),
                Err(err) => {
                    // Abort the open; popup stays; reason is visible (S0).
                    self.surface_error(ctx, &err);
                    return;
                }
            }
        }
        let path = match row {
            search_everywhere::SearchRow::File(hit) => hit.absolute_path.clone(),
            search_everywhere::SearchRow::Symbol(hit) => hit.absolute_path.clone(),
        };
        // Protocol open path (DD-3): core replaces the document in-place and
        // inherits theme / search cache / event channel state; the startup
        // `Document::open_file` constructor path is startup-only.
        match self.bridge.execute(CoreCommand::OpenFile { path }) {
            Ok(evs) => self.apply_events(ctx, &evs),
            Err(err) => {
                self.surface_error(ctx, &err);
                return;
            }
        }
        if let search_everywhere::SearchRow::Symbol(hit) = row {
            // Cursor to the symbol start byte (empty range), then scroll the
            // symbol line to the viewport top; 0-based start_line goes to
            // SetViewport as-is (DD-3 frozen contract). The single-element
            // `Vec<Range>` is the frozen wire shape (core carries the same
            // baseline clippy note), so the lint is silenced here only.
            #[allow(clippy::single_range_in_vec_init)]
            match self.bridge.execute(CoreCommand::SetSelection {
                ranges: vec![hit.start_byte..hit.start_byte],
            }) {
                Ok(evs) => self.apply_events(ctx, &evs),
                Err(err) => {
                    self.surface_error(ctx, &err);
                    return;
                }
            }
            match self.bridge.execute(CoreCommand::SetViewport {
                first_visible_line: hit.start_line,
                visible_lines: VISIBLE_LINES,
            }) {
                Ok(evs) => self.apply_events(ctx, &evs),
                Err(err) => {
                    self.surface_error(ctx, &err);
                    return;
                }
            }
        }
        // Success: close the popup; the next open starts fresh (DD-3).
        self.search_popup.reset();
    }

    fn apply_events(&mut self, ctx: &egui::Context, events: &[CoreEvent]) {
        for event in events {
            match event {
                CoreEvent::LatencyStatsReport { stats, .. } => self.stats = Some(*stats),
                CoreEvent::LargeFileModeChanged { reason, .. } => {
                    // The reason distinguishes a large-file degradation from a
                    // highlight-tier override; never promise "full highlight".
                    self.degraded_banner = Some(if reason.contains("highlight user") {
                        format!("{reason}{}", self.resources.tr("degrade_reason_suffix", &[]))
                    } else {
                        reason.clone()
                    });
                }
                CoreEvent::ThemeChanged { theme, palette } => {
                    // Only swap palette + chrome; cached spans are redrawn on the
                    // next frame without re-parsing, re-pulling or commands.
                    self.theme_mode = *theme;
                    self.palette = palette.clone();
                    apply_chrome(ctx, *theme, &self.resources);
                    self.applied_chrome = Some(*theme);
                }
                CoreEvent::HighlightSpansReady { spans, .. } => {
                    // Cache spans only; emitting commands here would loop.
                    self.spans = spans.clone();
                }
                CoreEvent::ReadOnlyWriteRejected { path, reason } => {
                    self.notice = Some((
                        self.resources.tr(
                            "readonly_write_rejected",
                            &[
                                ("path", &path.display().to_string()),
                                ("reason", &reason.to_string()),
                            ],
                        ),
                        None,
                    ));
                }
                CoreEvent::ExternalChangeDetected {
                    detection_id, ..
                } => {
                    let id = detection_id.to_string();
                    self.notice = Some((
                        self.resources.tr("external_change_detected", &[("id", &id)]),
                        Some(*detection_id),
                    ));
                }
                // —— NAV-01: Search Everywhere popup (DD-1 dirty feed) ——
                CoreEvent::FileLoaded { .. } => {
                    // Clean-baseline reset: covers both startup and popup
                    // jumps (OpenFile re-emits FileLoaded).
                    self.search_popup.dirty.on_file_loaded();
                }
                CoreEvent::TextChanged { revision, .. } => {
                    self.search_popup.dirty.on_text_changed(*revision);
                }
                CoreEvent::FileSaved { .. } => {
                    self.search_popup.dirty.on_file_saved();
                }
                // Async search results (via the event channel drain): closed
                // popup and stale query echoes are dropped whole (DD-5).
                CoreEvent::SearchEverywhereResults {
                    query,
                    files,
                    symbols,
                    truncated: _,
                }
                    if self.search_popup.open
                        && !search_everywhere::is_stale_response(
                            &self.search_popup.query,
                            query,
                        ) =>
                {
                    self.search_popup.results_files = files.clone();
                    self.search_popup.results_symbols = symbols.clone();
                    self.search_popup.selected = 0;
                }
                _ => {}
            }
        }
    }

    fn process_input(&mut self, ctx: &egui::Context) {
        // Search Everywhere popup guard (DD-4): while the popup is open the
        // editor Text/IME transaction path is fully isolated — the popup's
        // TextEdit consumes the raw events itself (IME included), so nothing
        // here may reach `bridge.type_text` / the IME phases — and the popup
        // owns ArrowUp/ArrowDown/Enter/Escape instead of the editor mappings.
        if self.search_popup.open {
            let events: Vec<egui::Event> = ctx.input(|i| i.events.clone());
            for event in events {
                match event {
                    // Query typing (incl. IME) belongs to the popup TextEdit.
                    egui::Event::Text(_) | egui::Event::Ime(_) => {}
                    egui::Event::Key { key, pressed, .. } if pressed => match key {
                        egui::Key::ArrowUp => {
                            let total = self.search_popup.total_rows();
                            self.search_popup.selected = search_everywhere::move_selection(
                                self.search_popup.selected,
                                total,
                                -1,
                            );
                        }
                        egui::Key::ArrowDown => {
                            let total = self.search_popup.total_rows();
                            self.search_popup.selected = search_everywhere::move_selection(
                                self.search_popup.selected,
                                total,
                                1,
                            );
                        }
                        egui::Key::Enter => self.open_selected_result(ctx),
                        // Close with a full query-state clear; the editor's
                        // escape_cursors / IME-cancel branches must NOT run.
                        egui::Key::Escape => self.search_popup.reset(),
                        _ => {}
                    },
                    _ => {}
                }
            }
            return;
        }
        let events: Vec<egui::Event> =
            ctx.input(|i| i.events.clone());
        for event in events {
            match event {
                egui::Event::Text(text) => {
                    let origin = if is_fullwidth_punctuation(&text) {
                        InputOrigin::FullwidthPunctuation
                    } else {
                        InputOrigin::Ascii
                    };
                    match self.bridge.type_text(text, origin) {
                        Ok((seq, evs)) => {
                            self.pending_seq = Some(seq);
                            self.apply_events(ctx, &evs);
                        }
                        Err(err) => self.notice = Some((err.to_string(), None)),
                    }
                }
                egui::Event::Ime(ime) => match ime {
                    egui::ImeEvent::Enabled => {}
                    egui::ImeEvent::Preedit(text) => {
                        if self.composition.is_none() {
                            let (seq, evs) = self
                                .bridge
                                .ime_composition_start(text.clone())
                                .expect("composition start");
                            self.pending_seq = Some(seq);
                            self.apply_events(ctx, &evs);
                        } else if let Ok(evs) = self.bridge.ime_composition_update(text.clone()) {
                            self.apply_events(ctx, &evs);
                        }
                        self.composition = Some(text);
                    }
                    egui::ImeEvent::Commit(text) => {
                        match self.bridge.ime_composition_commit(text.clone()) {
                            Ok((seq, evs)) => {
                                self.pending_seq = Some(seq);
                                self.apply_events(ctx, &evs);
                            }
                            Err(err) => self.notice = Some((err.to_string(), None)),
                        }
                        self.composition = None;
                    }
                    // egui has no dedicated cancel event; IME disabled mid-
                    // composition is treated as cancel (Esc also maps to
                    // CompositionCancel below, per the mapping table).
                    egui::ImeEvent::Disabled => {
                        if let Ok(evs) = self.bridge.ime_composition_cancel() {
                            self.apply_events(ctx, &evs);
                        }
                        self.composition = None;
                    }
                },
                egui::Event::Key { key, pressed, modifiers, .. } if pressed => {
                    match key {
                        egui::Key::Enter => {
                            if let Ok((seq, evs)) = self.bridge.press_enter() {
                                self.pending_seq = Some(seq);
                                self.apply_events(ctx, &evs);
                            }
                        }
                        egui::Key::Backspace => {
                            if let Ok((seq, evs)) = self.bridge.press_backspace() {
                                self.pending_seq = Some(seq);
                                self.apply_events(ctx, &evs);
                            }
                        }
                        egui::Key::Delete => {
                            if let Ok((seq, evs)) = self.bridge.press_delete_forward() {
                                self.pending_seq = Some(seq);
                                self.apply_events(ctx, &evs);
                            }
                        }
                        egui::Key::Z if modifiers.ctrl => {
                            let result = if modifiers.shift {
                                self.bridge.redo_shortcut()
                            } else {
                                self.bridge.undo_shortcut()
                            };
                            if let Ok(evs) = result {
                                self.apply_events(ctx, &evs);
                            }
                        }
                        egui::Key::Y if modifiers.ctrl => {
                            if let Ok(evs) = self.bridge.redo_shortcut() {
                                self.apply_events(ctx, &evs);
                            }
                        }
                        egui::Key::Escape => {
                            let evs = if self.composition.is_some() {
                                self.composition = None;
                                self.bridge.ime_composition_cancel()
                            } else {
                                self.bridge.escape_cursors()
                            };
                            if let Ok(evs) = evs {
                                self.apply_events(ctx, &evs);
                            }
                        }
                        _ => {}
                    }
                }
                egui::Event::PointerButton { button, modifiers, .. } => {
                    if button == egui::PointerButton::Secondary && modifiers.alt {
                        // Spike-simplified click target: the start byte of the
                        // first snapshot line (provided by core's ViewportLine;
                        // the frontend computes no byte-offset mapping itself).
                        let offset = self
                            .bridge
                            .viewport_snapshot()
                            .and_then(|s| s.lines.first())
                            .map(|l| l.start_byte);
                        if let Some(offset) = offset {
                            if let Ok(evs) = self.bridge.alt_click(offset) {
                                self.apply_events(ctx, &evs);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn render_ui(&mut self, ctx: &egui::Context) {
        let c = self.resources.chrome_for(self.theme_mode);
        egui::TopBottomPanel::top("banners")
            .frame(
                egui::Frame::default()
                    .fill(c.gutter_background)
                    .stroke(egui::Stroke::new(1.0_f32, c.border)),
            )
            .show(ctx, |ui| {
                if let Some(banner) = &self.degraded_banner {
                    let text = format!(
                        "{}{}",
                        self.resources.tr("degrade_banner_prefix", &[]),
                        banner
                    );
                    ui.colored_label(c.banner_foreground, text);
                }
                if let Some((text, detection_id)) = &self.notice.clone() {
                    ui.horizontal(|ui| {
                        ui.colored_label(c.notice_foreground, text);
                        if let Some(id) = detection_id {
                            let reload = self.resources.tr("reload_button", &[]);
                            if ui.button(reload).clicked() {
                                let evs = self
                                    .bridge
                                    .execute(CoreCommand::ResolveExternalChange {
                                        detection_id: *id,
                                        choice: ExternalChangeChoice::Reload,
                                    })
                                    .expect("resolve");
                                self.apply_events(ctx, &evs);
                                self.notice = None;
                            }
                            let keep_editing = self.resources.tr("keep_editing_button", &[]);
                            if ui.button(keep_editing).clicked() {
                                let evs = self
                                    .bridge
                                    .execute(CoreCommand::ResolveExternalChange {
                                        detection_id: *id,
                                        choice: ExternalChangeChoice::KeepEditing,
                                    })
                                    .expect("resolve");
                                self.apply_events(ctx, &evs);
                                self.notice = None;
                            }
                        }
                    });
                }
                ui.horizontal(|ui| {
                    let theme_key = match self.theme_mode {
                        ThemeMode::Light => "theme_switch_to_dark",
                        ThemeMode::Dark => "theme_switch_to_light",
                    };
                    let theme_label = self.resources.tr(theme_key, &[]);
                    if ui.button(theme_label).clicked() {
                        let theme = match self.theme_mode {
                            ThemeMode::Light => ThemeMode::Dark,
                            ThemeMode::Dark => ThemeMode::Light,
                        };
                        if let Ok(evs) = self.bridge.execute(CoreCommand::SetTheme { theme }) {
                            self.apply_events(ctx, &evs);
                        }
                    }
                    let highlight_key = if self.highlight_enabled {
                        "highlight_disable_button"
                    } else {
                        "highlight_enable_button"
                    };
                    let highlight_label = self.resources.tr(highlight_key, &[]);
                    if ui.button(highlight_label).clicked() {
                        let enabled = !self.highlight_enabled;
                        if let Ok(evs) = self
                            .bridge
                            .execute(CoreCommand::SetHighlightEnabled { enabled })
                        {
                            self.apply_events(ctx, &evs);
                            // Only the button mirror flips; core owns the tier.
                            self.highlight_enabled = enabled;
                        }
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::default()
                    .fill(c.background)
                    .stroke(egui::Stroke::new(1.0_f32, c.border)),
            )
            .show(ctx, |ui| {
            let slice = self
                .bridge
                .document()
                .viewport_slice(self.first_line, VISIBLE_LINES)
                .expect("viewport slice");
            self.bridge.cache_viewport(slice.clone());
            ui.spacing_mut().item_spacing.y = 0.0;
            // horizontal_top allocates the full available height; plain
            // horizontal only allocates interact_size.y and clips the editor.
            ui.horizontal_top(|ui| {
                // Folding gutter: one marker per fold range in the slice.
                ui.vertical(|ui| {
                    for fold in &slice.folds {
                        let marker = if fold.collapsed { "▸" } else { "▾" };
                        let start = fold.start_line;
                        if ui
                            .selectable_label(
                                false,
                                egui::RichText::new(format!("{:>3} {marker}", start + 1))
                                    .color(c.gutter_foreground),
                            )
                            .clicked()
                        {
                            let evs = self
                                .bridge
                                .execute(CoreCommand::ToggleFold { line: start })
                                .expect("toggle fold");
                            self.apply_events(ctx, &evs);
                        }
                    }
                });
                // Text layer: monospace, one row per viewport line, colored by
                // cached highlight spans (plain-text fallback when disabled).
                egui::ScrollArea::vertical().show(ui, |ui| {
                    // ScrollArea's content_ui inherits the parent horizontal layout;
                    // force top_down so each viewport line occupies its own row.
                    ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                        for line in &slice.lines {
                            if self.highlight_enabled {
                                ui.horizontal(|ui| {
                                    // Zero spacing keeps monospace columns aligned.
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    for (piece, slot) in line_segments(line, &self.spans) {
                                        let mut rt = egui::RichText::new(piece).monospace();
                                        if let Some(slot) = slot {
                                            if let Some(color) = self.palette.slots.get(&slot) {
                                                rt = rt.color(egui::Color32::from_rgb(
                                                    color.r, color.g, color.b,
                                                ));
                                            }
                                        }
                                        ui.label(rt);
                                    }
                                });
                            } else {
                                ui.monospace(&line.text);
                            }
                        }
                    });
                });
            });
            // Preedit overlay: separate layer above the text.
            if let Some(preedit) = &self.composition.clone() {
                egui::Area::new(egui::Id::new("preedit-overlay"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(egui::pos2(80.0, 24.0))
                    .show(ctx, |ui| {
                        egui::Frame::default()
                            .fill(c.preedit_background)
                            .stroke(egui::Stroke::new(1.0_f32, c.preedit_border))
                            .show(ui, |ui| {
                                ui.monospace(egui::RichText::new(preedit).underline());
                            });
                    });
            }
        });

        egui::TopBottomPanel::bottom("output")
            .frame(
                egui::Frame::default()
                    .fill(c.gutter_background)
                    .stroke(egui::Stroke::new(1.0_f32, c.border)),
            )
            .show(ctx, |ui| {
            if let Some(stats) = &self.stats {
                ui.monospace(format!(
                    "LatencyStats p50={}.{:03}ms p95={}.{:03}ms p99={}.{:03}ms count={} over_budget={}",
                    stats.p50_us / 1000, stats.p50_us % 1000,
                    stats.p95_us / 1000, stats.p95_us % 1000,
                    stats.p99_us / 1000, stats.p99_us % 1000,
                    stats.count, stats.over_budget_count
                ));
            } else {
                ui.monospace(self.resources.tr("output_panel_title", &[]));
            }
            let mem = self.bridge.document().memory_budget_report();
            let core_mib = format!("{:.1}", mem.total_core_estimate_bytes as f64 / 1048576.0);
            let rope_mib = format!("{:.1}", mem.rope_bytes as f64 / 1048576.0);
            ui.monospace(format!(
                "{} {}",
                self.resources.tr("core_estimate_label", &[("core", &core_mib)]),
                self.resources.tr("rope_estimate_label", &[("rope", &rope_mib)])
            ));
        });

        // Search Everywhere popup overlay (NAV-01): draw-only here; a clicked
        // row routes back through the same open command sequence as Enter.
        if let Some(row) = search_everywhere::draw_search_popup(self, ctx) {
            self.open_result_row(ctx, &row);
        }
    }
}

impl eframe::App for EditorApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.applied_chrome != Some(self.theme_mode) {
            apply_chrome(ctx, self.theme_mode, &self.resources);
            self.applied_chrome = Some(self.theme_mode);
        }

        // Double-Shift entry (DD-4): Shift produces no egui key event, so the
        // frame-to-frame `modifiers.shift` boolean edge (false -> true) is the
        // only observable signal; the per-frame request_repaint() below keeps
        // edges from being lost.
        let now = Instant::now();
        let shift = ctx.input(|i| i.modifiers.shift);
        if shift && !self.prev_shift {
            let (toggle, last) = search_everywhere::register_shift_press(
                self.last_shift_press,
                now,
                Duration::from_millis(search_everywhere::DOUBLE_SHIFT_WINDOW_MS),
            );
            self.last_shift_press = last;
            if toggle {
                // Opening snapshots the workspace root (DD-2 anti-shrink).
                self.search_popup.toggle(self.workspace_root.clone());
            }
        }
        self.prev_shift = shift;

        // Debounced query dispatch (DD-2/DD-4): one SearchEverywhere at most
        // 100ms after the last keystroke; all commands go through the bridge.
        if let Some(query) = self.search_popup.take_due_query(now) {
            if let Err(err) = self.bridge.execute(CoreCommand::SearchEverywhere {
                query,
                limit: search_everywhere::LIMIT,
                root: self.search_popup.workspace_root.clone(),
            }) {
                // Not silent: surface the failure via the notice path (S0).
                self.surface_error(ctx, &err);
            }
        }

        // Async result drain (DD-7): `SearchEverywhereResults` is the ONLY
        // event consumed from the channel — every other event was already
        // applied synchronously via the execute return values (finish_ok
        // delivers events on both paths; a full apply here would double-post).
        while let Ok(event) = self.event_rx.try_recv() {
            if let CoreEvent::SearchEverywhereResults { .. } = event {
                self.apply_events(ctx, std::slice::from_ref(&event));
            }
        }

        self.process_input(ctx);
        self.render_ui(ctx);
        // Frame committed: report render submission (double-clock step 2).
        let seq = self.pending_seq.take();
        if let Ok(evs) = self.bridge.render_frame_submitted(seq, now_ns()) {
            self.apply_events(ctx, &evs);
        }
        let _ = self.bridge.document().run_idle_step();
        self.frame_count = (self.frame_count + 1) % HIGHLIGHT_POLL_INTERVAL_FRAMES;
        if self.frame_count == 0 {
            if let Ok(evs) = self.bridge.execute(CoreCommand::QueryHighlightSpans {
                first_line: self.first_line,
                line_count: VISIBLE_LINES,
            }) {
                self.apply_events(ctx, &evs);
            }
        }
        ctx.request_repaint();
    }
}

/// Register a CJK fallback font so the 18 Chinese resource labels and CJK
/// source comments render instead of egui's default ProggyClean tofu.
fn install_cjk_font(ctx: &egui::Context) {
    let candidates = [
        "C:/Windows/Fonts/msyh.ttc",
        "C:/Windows/Fonts/Deng.ttf",
        "C:/Windows/Fonts/simhei.ttf",
        "/System/Library/Fonts/PingFang.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    ];
    let Some(bytes) = candidates.iter().find_map(|path| std::fs::read(path).ok()) else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts
        .font_data
        .insert("shimotsuki-cjk".to_owned(), egui::FontData::from_owned(bytes));
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("shimotsuki-cjk".to_owned());
    }
    ctx.set_fonts(fonts);
}

fn main() -> Result<(), eframe::Error> {
    // Open the file passed as argv[1]; fall back to a scratch spike document.
    let cli_path = std::env::args().nth(1);
    let path = cli_path.clone().unwrap_or_else(|| {
        let fallback = std::env::temp_dir().join("shimotsuki-spike-untitled.cs");
        std::fs::write(&fallback, "class Spike {\r\n    // 你好，世界！\r\n}\r\n")
            .expect("write fallback fixture");
        fallback.to_string_lossy().into_owned()
    });
    let (doc, events) = Document::open_file(&path).expect("open document");
    // Workspace root is recorded exactly once at startup (DD-2): a CLI-opened
    // file resolves level-2 (opened-file parent directory) via resolve_root;
    // the scratch temp fallback is never a workspace, so root stays None.
    // Popup jumps must never reset this field (anti-shrink contract).
    let workspace_root = if cli_path.is_some() {
        shimotsuki_core::resolve_root(None, Some(std::path::Path::new(&path)))
    } else {
        None
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Shimotsuki plan-B spike (egui)")
            .with_inner_size([1024.0, 768.0]),
        ..Default::default()
    };
    eframe::run_native(
        "shimotsuki-frontend",
        options,
        Box::new(move |cc| {
            install_cjk_font(&cc.egui_ctx);
            let mut app = EditorApp::new(doc, workspace_root);
            app.apply_events(&cc.egui_ctx, &events);
            Ok(Box::new(app))
        }),
    )
}
