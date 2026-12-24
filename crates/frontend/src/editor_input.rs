//! `FrontendInputBridge` — plan B (native Rust, in-process direct core access).
//!
//! Maps physical/UI input to the fixed core call sequence defined by the
//! unified mapping table in design.md. Red lines enforced here:
//! - the bridge never parses or rewrites text content,
//! - it never computes offset/selection mappings (core owns selection mapping),
//! - it caches only the `ViewportSlice` render snapshot (no authoritative text
//!   copy, no undo stack, no buffer implementation).

use shimotsuki_core::{CoreCommand, CoreEvent, Document, FileIoError, InputOrigin, ViewportSlice};

/// Plan-B input bridge: wraps the `Document` in-process (no IPC).
// Public mapping-table surface: some entries are exercised by the bridge
// unit tests / future window wiring rather than the minimal spike window.
#[allow(dead_code)]
pub struct FrontendInputBridge {
    doc: Document,
    /// Render snapshot only — explicitly not business editing state.
    last_viewport: Option<ViewportSlice>,
}

impl FrontendInputBridge {
    // Public mapping-table surface: some entries are exercised by the bridge
    // unit tests / future window wiring rather than the minimal spike window.
    #[allow(dead_code)]
    pub fn new(doc: Document) -> Self {
        Self {
            doc,
            last_viewport: None,
        }
    }

    /// Double-clock step 1: must be called before `execute` for the same input.
    #[allow(dead_code)]
    pub fn begin_input(&mut self, origin: InputOrigin) -> u64 {
        self.doc.begin_input(origin)
    }

    /// Forward any command verbatim; core owns all semantics.
    pub fn execute(&mut self, command: CoreCommand) -> Result<Vec<CoreEvent>, FileIoError> {
        self.doc.execute(command)
    }

    /// Direct in-process core access for plan-B rendering (viewport slices,
    /// idle steps, latency queries). Not available to plan A (IPC boundary).
    pub fn document(&mut self) -> &mut Document {
        &mut self.doc
    }

    // —— unified mapping table (design.md) ——

    /// Printable ASCII / fullwidth punctuation keypress.
    pub fn type_text(
        &mut self,
        text: impl Into<String>,
        origin: InputOrigin,
    ) -> Result<(u64, Vec<CoreEvent>), FileIoError> {
        let seq = self.doc.begin_input(origin);
        let events = self.doc.execute(CoreCommand::InsertText { text: text.into() })?;
        Ok((seq, events))
    }

    /// Enter key.
    pub fn press_enter(&mut self) -> Result<(u64, Vec<CoreEvent>), FileIoError> {
        let seq = self.doc.begin_input(InputOrigin::Newline);
        let events = self.doc.execute(CoreCommand::InsertNewline)?;
        Ok((seq, events))
    }

    /// Backspace key.
    pub fn press_backspace(&mut self) -> Result<(u64, Vec<CoreEvent>), FileIoError> {
        let seq = self.doc.begin_input(InputOrigin::Ascii);
        let events = self.doc.execute(CoreCommand::Backspace)?;
        Ok((seq, events))
    }

    /// Delete key.
    pub fn press_delete_forward(&mut self) -> Result<(u64, Vec<CoreEvent>), FileIoError> {
        let seq = self.doc.begin_input(InputOrigin::Ascii);
        let events = self.doc.execute(CoreCommand::DeleteForward)?;
        Ok((seq, events))
    }

    /// IME `compositionstart` → preedit transaction begins in core.
    pub fn ime_composition_start(
        &mut self,
        preedit_text: impl Into<String>,
    ) -> Result<(u64, Vec<CoreEvent>), FileIoError> {
        let seq = self.doc.begin_input(InputOrigin::ImePreedit);
        let events = self
            .doc
            .execute(CoreCommand::CompositionStart { preedit_text: preedit_text.into() })?;
        Ok((seq, events))
    }

    /// IME `compositionupdate` — MUST report the full preedit text (non-incremental,
    /// sub-2 contract). No `begin_input`: the transaction opened at `compositionstart`
    /// stays active, and other commands arriving mid-composition are flushed by core.
    pub fn ime_composition_update(
        &mut self,
        preedit_text: impl Into<String>,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        self.doc
            .execute(CoreCommand::CompositionUpdate { preedit_text: preedit_text.into() })
    }

    /// IME commit (`compositionend` and not cancelled).
    pub fn ime_composition_commit(
        &mut self,
        final_text: impl Into<String>,
    ) -> Result<(u64, Vec<CoreEvent>), FileIoError> {
        let seq = self.doc.begin_input(InputOrigin::ImeCommit);
        let events = self
            .doc
            .execute(CoreCommand::CompositionCommit { final_text: Some(final_text.into()) })?;
        Ok((seq, events))
    }

    /// IME cancel (Esc during composition / compositionend-cancel path).
    /// The bridge must not auto-commit; core rolls back byte-exact.
    pub fn ime_composition_cancel(&mut self) -> Result<Vec<CoreEvent>, FileIoError> {
        self.doc.execute(CoreCommand::CompositionCancel)
    }

    /// Ctrl+Z.
    pub fn undo_shortcut(&mut self) -> Result<Vec<CoreEvent>, FileIoError> {
        self.doc.execute(CoreCommand::Undo)
    }

    /// Ctrl+Y (or Ctrl+Shift+Z).
    pub fn redo_shortcut(&mut self) -> Result<Vec<CoreEvent>, FileIoError> {
        self.doc.execute(CoreCommand::Redo)
    }

    /// Alt+Click → secondary cursor at `offset` (offset comes from the renderer's
    /// position→line/col lookup; mapping to byte offset stays in core).
    pub fn alt_click(&mut self, offset: usize) -> Result<Vec<CoreEvent>, FileIoError> {
        self.doc.execute(CoreCommand::AddCursor { offset })
    }

    /// Esc outside composition → clear secondary cursors.
    pub fn escape_cursors(&mut self) -> Result<Vec<CoreEvent>, FileIoError> {
        self.doc.execute(CoreCommand::ClearSecondaryCursors)
    }

    /// Scroll / resize / cursor motion → re-anchor the viewport window.
    #[allow(dead_code)]
    pub fn viewport_changed(
        &mut self,
        first_visible_line: usize,
        visible_lines: usize,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        self.doc.execute(CoreCommand::SetViewport {
            first_visible_line,
            visible_lines,
        })
    }

    /// rAF/frame callback: report the render submission for the input being
    /// rendered. `None` (no pending input) sends nothing — missing receipts
    /// never panic; core marks such samples `core_only`.
    pub fn render_frame_submitted(
        &mut self,
        input_seq: Option<u64>,
        timestamp_ns: u128,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        match input_seq {
            Some(seq) => self.doc.execute(CoreCommand::ReportRenderSubmitted {
                input_seq: seq,
                timestamp_ns,
            }),
            None => Ok(Vec::new()),
        }
    }

    /// Cache the latest render snapshot (plan B pulls it in-process via
    /// `Document::viewport_slice`).
    pub fn cache_viewport(&mut self, slice: ViewportSlice) {
        self.last_viewport = Some(slice);
    }

    pub fn viewport_snapshot(&self) -> Option<&ViewportSlice> {
        self.last_viewport.as_ref()
    }
}
