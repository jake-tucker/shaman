//! View state for the Context Breakdown a reader asked the open Session's Provider for.
//!
//! Model state, row projection, and refusal wording live in
//! `shaman_client_model::context` (ADR-0084); what stays here is the terminal
//! box's scroll position and last-drawn row height.

use std::cell::Cell;

use uuid::Uuid;

use crate::protocol::{ContextBreakdown, ContextFill};

pub use shaman_client_model::context::{
    ContextBreakdownDialog, ContextBreakdownRefusal, ContextBreakdownView as ContextOverlayView,
    ContextRow, READING_TEXT, unsupported_sentence,
};

#[derive(Clone, Debug, Default)]
pub(super) struct ContextOverlay {
    dialog: ContextBreakdownDialog<Uuid>,
    scroll: usize,
    /// How many rows the last draw showed, which a page scrolls by and the
    /// scroll is held within.
    viewport: Cell<usize>,
}

impl ContextOverlay {
    pub(super) fn open(
        &mut self,
        request_id: Uuid,
        fill: Option<ContextFill>,
        provider: Option<String>,
    ) {
        self.dialog.open(None, request_id, fill, provider);
        self.scroll = 0;
    }

    pub(super) fn close(&mut self) {
        self.dialog.close();
    }

    pub(super) fn is_open(&self) -> bool {
        self.dialog.is_open()
    }

    /// Takes the Provider's answer, unless the reader has since closed the
    /// overlay or asked again.
    pub(super) fn receive(
        &mut self,
        request_id: Uuid,
        result: Result<ContextBreakdown, ContextBreakdownRefusal>,
    ) {
        self.dialog.receive(request_id, result);
    }

    pub(super) fn scroll_by(&mut self, rows: isize) {
        self.scroll = self.scroll.saturating_add_signed(rows);
    }

    pub(super) fn page_by(&mut self, pages: isize) {
        let page = isize::try_from(self.viewport.get().max(1)).unwrap_or(isize::MAX);
        self.scroll_by(pages.saturating_mul(page));
    }

    /// The first row a draw `viewport` rows tall shows of `rows`, keeping the
    /// last page full however far the reader scrolled.
    pub(super) fn first_row(&self, rows: usize, viewport: usize) -> usize {
        self.viewport.set(viewport);
        self.scroll.min(rows.saturating_sub(viewport))
    }

    pub(super) fn view(&self) -> ContextOverlayView<'_> {
        self.dialog.view()
    }
}
