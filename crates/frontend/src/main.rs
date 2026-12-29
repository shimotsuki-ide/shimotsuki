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

use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui;
use shimotsuki_core::{
    CoreEvent, CoreCommand, Document, ExternalChangeChoice, HighlightSpanWire, InputOrigin,
    LatencyStats, ThemeMode, ThemePalette, ThemeSlot, ViewportLine,
};

use editor_input::FrontendInputBridge;

/// Pull cached highlight spans every 6 frames (~100ms @60fps).
/// The viewport/degraded tier does not emit push-model deltas,
/// so the frontend must poll `QueryHighlightSpans` explicitly.
const HIGHLIGHT_POLL_INTERVAL_FRAMES: u32 = 6;
/// Must match the `viewport_slice(self.first_line, VISIBLE_LINES)` call.
const VISIBLE_LINES: usize = 40;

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
}

impl EditorApp {
    fn new(doc: Document) -> Self {
        let theme_mode = doc.theme_mode();
        let palette = doc.active_palette();
        Self {
            bridge: FrontendInputBridge::new(doc),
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
        }
    }

    fn apply_events(&mut self, events: &[CoreEvent]) {
        for event in events {
            match event {
                CoreEvent::LatencyStatsReport { stats, .. } => self.stats = Some(*stats),
                CoreEvent::LargeFileModeChanged { reason, .. } => {
                    // The reason distinguishes a large-file degradation from a
                    // highlight-tier override; never promise "full highlight".
                    self.degraded_banner = Some(if reason.contains("highlight user") {
                        format!(
                            "{reason}；高亮已关闭 / 已回到自动档（大文件仍为视口范围高亮）"
                        )
                    } else {
                        reason.clone()
                    });
                }
                CoreEvent::ThemeChanged { theme, palette } => {
                    // Only swap the palette; cached spans are redrawn on the
                    // next frame without re-parsing, re-pulling or commands.
                    self.theme_mode = *theme;
                    self.palette = palette.clone();
                }
                CoreEvent::HighlightSpansReady { spans, .. } => {
                    // Cache spans only; emitting commands here would loop.
                    self.spans = spans.clone();
                }
                CoreEvent::ReadOnlyWriteRejected { path, reason } => {
                    self.notice =
                        Some((format!("只读禁止写入: {} ({reason})", path.display()), None));
                }
                CoreEvent::ExternalChangeDetected {
                    detection_id, ..
                } => {
                    self.notice =
                        Some((format!("外部修改已检测 (id={detection_id})"), Some(*detection_id)));
                }
                _ => {}
            }
        }
    }

    fn process_input(&mut self, ctx: &egui::Context) {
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
                            self.apply_events(&evs);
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
                            self.apply_events(&evs);
                        } else if let Ok(evs) = self.bridge.ime_composition_update(text.clone()) {
                            self.apply_events(&evs);
                        }
                        self.composition = Some(text);
                    }
                    egui::ImeEvent::Commit(text) => {
                        match self.bridge.ime_composition_commit(text.clone()) {
                            Ok((seq, evs)) => {
                                self.pending_seq = Some(seq);
                                self.apply_events(&evs);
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
                            self.apply_events(&evs);
                        }
                        self.composition = None;
                    }
                },
                egui::Event::Key { key, pressed, modifiers, .. } if pressed => {
                    match key {
                        egui::Key::Enter => {
                            if let Ok((seq, evs)) = self.bridge.press_enter() {
                                self.pending_seq = Some(seq);
                                self.apply_events(&evs);
                            }
                        }
                        egui::Key::Backspace => {
                            if let Ok((seq, evs)) = self.bridge.press_backspace() {
                                self.pending_seq = Some(seq);
                                self.apply_events(&evs);
                            }
                        }
                        egui::Key::Delete => {
                            if let Ok((seq, evs)) = self.bridge.press_delete_forward() {
                                self.pending_seq = Some(seq);
                                self.apply_events(&evs);
                            }
                        }
                        egui::Key::Z if modifiers.ctrl => {
                            let result = if modifiers.shift {
                                self.bridge.redo_shortcut()
                            } else {
                                self.bridge.undo_shortcut()
                            };
                            if let Ok(evs) = result {
                                self.apply_events(&evs);
                            }
                        }
                        egui::Key::Y if modifiers.ctrl => {
                            if let Ok(evs) = self.bridge.redo_shortcut() {
                                self.apply_events(&evs);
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
                                self.apply_events(&evs);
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
                                self.apply_events(&evs);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn render_ui(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("banners").show(ctx, |ui| {
            if let Some(banner) = &self.degraded_banner {
                ui.colored_label(egui::Color32::YELLOW, format!("降级模式: {banner}"));
            }
            if let Some((text, detection_id)) = &self.notice.clone() {
                ui.horizontal(|ui| {
                    ui.colored_label(egui::Color32::LIGHT_RED, text);
                    if let Some(id) = detection_id {
                        if ui.button("重新加载").clicked() {
                            let evs = self
                                .bridge
                                .execute(CoreCommand::ResolveExternalChange {
                                    detection_id: *id,
                                    choice: ExternalChangeChoice::Reload,
                                })
                                .expect("resolve");
                            self.apply_events(&evs);
                            self.notice = None;
                        }
                        if ui.button("继续编辑").clicked() {
                            let evs = self
                                .bridge
                                .execute(CoreCommand::ResolveExternalChange {
                                    detection_id: *id,
                                    choice: ExternalChangeChoice::KeepEditing,
                                })
                                .expect("resolve");
                            self.apply_events(&evs);
                            self.notice = None;
                        }
                    }
                });
            }
            ui.horizontal(|ui| {
                let theme_label = match self.theme_mode {
                    ThemeMode::Light => "暗色主题",
                    ThemeMode::Dark => "亮色主题",
                };
                if ui.button(theme_label).clicked() {
                    let theme = match self.theme_mode {
                        ThemeMode::Light => ThemeMode::Dark,
                        ThemeMode::Dark => ThemeMode::Light,
                    };
                    if let Ok(evs) = self.bridge.execute(CoreCommand::SetTheme { theme }) {
                        self.apply_events(&evs);
                    }
                }
                let highlight_label = if self.highlight_enabled {
                    "关闭高亮"
                } else {
                    "开启高亮"
                };
                if ui.button(highlight_label).clicked() {
                    let enabled = !self.highlight_enabled;
                    if let Ok(evs) = self
                        .bridge
                        .execute(CoreCommand::SetHighlightEnabled { enabled })
                    {
                        self.apply_events(&evs);
                        // Only the button mirror flips; core owns the tier.
                        self.highlight_enabled = enabled;
                    }
                }
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            let slice = self
                .bridge
                .document()
                .viewport_slice(self.first_line, VISIBLE_LINES)
                .expect("viewport slice");
            self.bridge.cache_viewport(slice.clone());
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.horizontal(|ui| {
                // Folding gutter: one marker per fold range in the slice.
                ui.vertical(|ui| {
                    for fold in &slice.folds {
                        let marker = if fold.collapsed { "▸" } else { "▾" };
                        let start = fold.start_line;
                        if ui
                            .selectable_label(false, format!("{:>3} {marker}", start + 1))
                            .clicked()
                        {
                            let evs = self
                                .bridge
                                .execute(CoreCommand::ToggleFold { line: start })
                                .expect("toggle fold");
                            self.apply_events(&evs);
                        }
                    }
                });
                // Text layer: monospace, one row per viewport line, colored by
                // cached highlight spans (plain-text fallback when disabled).
                egui::ScrollArea::vertical().show(ui, |ui| {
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
            // Preedit overlay: separate layer above the text.
            if let Some(preedit) = &self.composition.clone() {
                egui::Area::new(egui::Id::new("preedit-overlay"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(egui::pos2(80.0, 24.0))
                    .show(ctx, |ui| {
                        egui::Frame::default()
                            .fill(egui::Color32::from_rgb(40, 40, 60))
                            .show(ui, |ui| {
                                ui.monospace(egui::RichText::new(preedit).underline());
                            });
                    });
            }
        });

        egui::TopBottomPanel::bottom("output").show(ctx, |ui| {
            if let Some(stats) = &self.stats {
                ui.monospace(format!(
                    "LatencyStats p50={}.{:03}ms p95={}.{:03}ms p99={}.{:03}ms count={} over_budget={}",
                    stats.p50_us / 1000, stats.p50_us % 1000,
                    stats.p95_us / 1000, stats.p95_us % 1000,
                    stats.p99_us / 1000, stats.p99_us % 1000,
                    stats.count, stats.over_budget_count
                ));
            } else {
                ui.monospace("输出面板: 键入后显示 LatencyStatsReport (p50/p95/p99)");
            }
            let mem = self.bridge.document().memory_budget_report();
            ui.monospace(format!(
                "core 空闲估算 {:.1} MiB (rope {:.1} MiB)",
                mem.total_core_estimate_bytes as f64 / 1048576.0,
                mem.rope_bytes as f64 / 1048576.0
            ));
        });
    }
}

impl eframe::App for EditorApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.process_input(ctx);
        self.render_ui(ctx);
        // Frame committed: report render submission (double-clock step 2).
        let seq = self.pending_seq.take();
        if let Ok(evs) = self.bridge.render_frame_submitted(seq, now_ns()) {
            self.apply_events(&evs);
        }
        let _ = self.bridge.document().run_idle_step();
        self.frame_count = (self.frame_count + 1) % HIGHLIGHT_POLL_INTERVAL_FRAMES;
        if self.frame_count == 0 {
            if let Ok(evs) = self.bridge.execute(CoreCommand::QueryHighlightSpans {
                first_line: self.first_line,
                line_count: VISIBLE_LINES,
            }) {
                self.apply_events(&evs);
            }
        }
        ctx.request_repaint();
    }
}

fn main() -> Result<(), eframe::Error> {
    // Open the file passed as argv[1]; fall back to a scratch spike document.
    let path = std::env::args().nth(1).unwrap_or_else(|| {
        let fallback = std::env::temp_dir().join("shimotsuki-spike-untitled.cs");
        std::fs::write(&fallback, "class Spike {\r\n    // 你好，世界！\r\n}\r\n")
            .expect("write fallback fixture");
        fallback.to_string_lossy().into_owned()
    });
    let (doc, events) = Document::open_file(&path).expect("open document");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Shimotsuki plan-B spike (egui)")
            .with_inner_size([1024.0, 768.0]),
        ..Default::default()
    };
    eframe::run_native(
        "shimotsuki-frontend",
        options,
        Box::new(move |_cc| {
            let mut app = EditorApp::new(doc);
            app.apply_events(&events);
            Ok(Box::new(app))
        }),
    )
}
