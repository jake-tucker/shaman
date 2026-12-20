//! The TUI's half of each composer: the caret and selection it edits a draft
//! with, key by key, and where the last frame drew the draft. The draft
//! itself — its text, what is bound into it, its Prompt history — is the
//! model's ([`shaman_client_model::draft`]); the TUI edits it through the
//! draft's own acts and places its caret from what each answers.

use std::{cell::RefCell, collections::HashMap, ops::Range, path::Path};

use ratatui::layout::{Position, Rect};

use shaman_client_model::draft::{Draft, Drafts};

use super::{
    attachment_preview::{AttachmentPreviews, AttachmentRows},
    text_binding::{BindingKind, BoundAttachment, MarkedText, TextBinding, UnitEdge, collapses},
    text_layout::{CursorTarget, RowDirection, TextLayout},
};

use crate::protocol::{AttachmentDescriptor, AttachmentId, ComposerReference, SkillDescriptor};

pub(super) use shaman_client_model::draft::{DraftGeneration, DraftKey};

#[derive(Clone, Copy, Debug)]
pub(super) enum SelectionMotion {
    Left,
    Right,
    Up,
    Down,
    LineStart,
    LineEnd,
}

/// Where the TUI's caret stands in each draft, and where the latest frame
/// drew the draft in view.
///
/// A caret belongs to one content of a draft, its [`DraftGeneration`]: where
/// the model replaces a draft whole, the caret for the new content stands at
/// its end unless an act places it at the start (as recalling backwards
/// through history does), and one following a draft carried to another
/// composer goes with it.
#[derive(Clone, Debug, Default)]
pub(super) struct ComposerCarets {
    carets: HashMap<DraftGeneration, Caret>,
    frame: RefCell<Option<ComposerFrame>>,
}

/// The TUI's caret in one draft.
#[derive(Clone, Copy, Debug)]
struct Caret {
    cursor: usize,
    selection_anchor: Option<usize>,
    // Pointer placement may choose the end of the row before a wrap;
    // ordinary editing and navigation return to the default wrap side.
    prefer_previous_row: bool,
    // Vertical movement preserves the painted terminal column even when an
    // intervening Row is too short to reach it.
    preferred_display_column: Option<u16>,
    /// How many times the model had handed the draft something back when the
    /// caret last stood in it: once that moves, the caret's preferences of
    /// where to stand are given up, as an edit gives them up.
    handed_back: u64,
}

impl Caret {
    /// The caret of a draft recalled backwards through history: at its start,
    /// so another Up continues walking history without stepping across the
    /// recalled Prompt.
    fn at_start_of(draft: &Draft) -> Self {
        Self {
            cursor: 0,
            selection_anchor: None,
            prefer_previous_row: false,
            preferred_display_column: None,
            handed_back: draft.handed_back(),
        }
    }

    /// The caret of a draft the TUI has not edited: at its end.
    fn at_end_of(draft: &Draft) -> Self {
        Self {
            cursor: draft.text().len(),
            selection_anchor: None,
            prefer_previous_row: false,
            preferred_display_column: None,
            handed_back: draft.handed_back(),
        }
    }

    /// The selected text, taking whole any unit either end reaches into.
    fn selected_range(&self, draft: &Draft) -> Option<Range<usize>> {
        let anchor = self.selection_anchor?;
        let range = draft
            .bindings()
            .covering_units(anchor.min(self.cursor)..anchor.max(self.cursor));
        (!range.is_empty() && draft.text().get(range.clone()).is_some()).then_some(range)
    }

    /// Where an edit lands: over the selection, or at the cursor.
    fn edited_range(&self, draft: &Draft) -> Range<usize> {
        self.selected_range(draft)
            .unwrap_or(self.cursor..self.cursor)
    }

    /// Follows an edit that ended at `end`, where it landed.
    fn follow_edit(&mut self, end: Option<usize>) -> bool {
        let Some(end) = end else {
            return false;
        };
        self.cursor = end;
        self.selection_anchor = None;
        true
    }

    fn line_start(&self, draft: &Draft) -> usize {
        draft.text()[..self.cursor]
            .rfind('\n')
            .map_or(0, |index| index + 1)
    }

    fn line_end(&self, draft: &Draft) -> usize {
        let text = draft.text();
        text[self.cursor..]
            .find('\n')
            .map_or(text.len(), |offset| self.cursor + offset)
    }

    fn move_left(&mut self, draft: &Draft) {
        if self.cursor == 0 {
            return;
        }
        if let Some(unit) = draft.bindings().unit_before(self.cursor) {
            self.cursor = unit.start;
            return;
        }
        self.cursor = draft.text()[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
    }

    fn move_right(&mut self, draft: &Draft) {
        let text = draft.text();
        if self.cursor == text.len() {
            return;
        }
        if let Some(unit) = draft.bindings().unit_after(self.cursor) {
            self.cursor = unit.end;
            return;
        }
        self.cursor = text[self.cursor..]
            .char_indices()
            .nth(1)
            .map_or(text.len(), |(offset, _)| self.cursor + offset);
    }

    fn vertical_target(
        &self,
        draft: &Draft,
        width: u16,
        direction: RowDirection,
    ) -> Option<(CursorTarget, u16)> {
        let marked = MarkedText::new(draft.text(), draft.bindings());
        let layout = TextLayout::new(&marked.text, width);
        let cursor = marked.displayed(self.cursor);
        let column = self.preferred_display_column.unwrap_or_else(|| {
            layout
                .cursor_position_with_affinity(cursor, self.prefer_previous_row)
                .1
        });
        layout
            .adjacent_cursor_target(cursor, self.prefer_previous_row, column, direction)
            .map(|mut target| {
                target.offset = marked.written(target.offset);
                (target, column)
            })
    }

    fn move_vertical(&mut self, draft: &Draft, width: u16, direction: RowDirection) -> bool {
        let Some((target, column)) = self.vertical_target(draft, width, direction) else {
            return false;
        };
        let edge = match direction {
            RowDirection::Previous => UnitEdge::Start,
            RowDirection::Next => UnitEdge::End,
        };
        self.cursor = draft.bindings().unit_boundary(target.offset, edge);
        self.prefer_previous_row = target.prefer_previous_row && self.cursor == target.offset;
        self.preferred_display_column = Some(column);
        true
    }
}

/// The editable rectangle and scroll drawn by the latest frame.
#[derive(Clone, Debug)]
struct ComposerFrame {
    key: DraftKey,
    area: Rect,
    scroll: u16,
}

/// What a composer draws over its text: each binding without an issue in its
/// kind's style, and every span a Skill issue stands against as an error.
#[derive(Clone, Debug, Default)]
pub(super) struct ComposerBindings {
    pub(super) bound: Vec<TextBinding>,
    pub(super) invalid: Vec<Range<usize>>,
}

impl ComposerCarets {
    pub(super) fn forget_frame(&self) {
        self.frame.replace(None);
    }

    pub(super) fn record_frame(&self, key: DraftKey, area: Rect, scroll: u16) {
        self.frame
            .replace(Some(ComposerFrame { key, area, scroll }));
    }

    fn caret(&self, draft: &Draft) -> Caret {
        let Some(mut caret) = self.carets.get(&draft.generation()).copied() else {
            return Caret::at_end_of(draft);
        };
        if caret.handed_back != draft.handed_back() {
            caret.prefer_previous_row = false;
            caret.preferred_display_column = None;
            caret.handed_back = draft.handed_back();
        }
        caret
    }

    fn layout_width(&self, key: &DraftKey) -> u16 {
        self.frame
            .borrow()
            .as_ref()
            .filter(|frame| &frame.key == key)
            .map_or(u16::MAX, |frame| frame.area.width.max(1))
    }
}

/// The composers as the TUI reads them: the model's drafts beside its own
/// carets.
#[derive(Clone, Copy)]
pub(super) struct Composers<'a> {
    pub(super) drafts: &'a Drafts,
    pub(super) carets: &'a ComposerCarets,
}

/// The composers as the TUI edits them.
pub(super) struct ComposersMut<'a> {
    pub(super) drafts: &'a mut Drafts,
    pub(super) carets: &'a mut ComposerCarets,
}

impl<'a> Composers<'a> {
    fn draft(&self, key: &DraftKey) -> Option<&'a Draft> {
        self.drafts.get(key)
    }

    pub(super) fn record_frame(&self, key: DraftKey, area: Rect, scroll: u16) {
        self.carets.record_frame(key, area, scroll);
    }

    fn caret(&self, key: &DraftKey) -> Option<Caret> {
        Some(self.carets.caret(self.draft(key)?))
    }

    pub(super) fn selection_frame(&self) -> Option<super::selection::SelectionFrame> {
        let frame = self.carets.frame.borrow();
        let frame = frame.as_ref()?;
        let text = self.marked(&frame.key).text;
        let layout = TextLayout::new(&text, frame.area.width);
        Some(super::selection::SelectionFrame {
            surface: super::selection::SelectionSurface::Composer,
            area: frame.area,
            scroll: usize::from(frame.scroll),
            rows: layout
                .rows()
                .map(|row| {
                    super::selection::SelectionRow::flush(row.start..row.start + row.text.len())
                })
                .collect(),
            text: text.into_owned(),
        })
    }

    /// Selection offsets belong to this draft; its cursor is the focus.
    pub(super) fn selection_range(&self, key: DraftKey) -> Option<Range<usize>> {
        let draft = self.draft(&key)?;
        self.carets.caret(draft).selected_range(draft)
    }

    pub(super) fn highlight_selection(&self, buffer: &mut ratatui::buffer::Buffer) {
        let recorded = self.carets.frame.borrow();
        let Some(recorded) = recorded.as_ref() else {
            return;
        };
        let Some(range) = self.selection_range(recorded.key.clone()) else {
            return;
        };
        if let Some(frame) = self.selection_frame() {
            frame.highlight_range(self.marked(&recorded.key).span(&range), buffer);
        }
    }

    /// The selected text as it is copied, a Collapsed Paste in it as the
    /// words it stands for rather than its label.
    pub(super) fn copy_selection(&self, key: DraftKey) -> Option<String> {
        let draft = self.draft(&key)?;
        let range = self.carets.caret(draft).selected_range(draft)?;
        Some(super::selection::copy_text(
            &draft.bindings().expanded(draft.text(), range),
        ))
    }

    /// The draft as its Prompt would carry it, every Collapsed Paste put
    /// back where its label stands.
    pub(super) fn expanded_text(&self, key: DraftKey) -> String {
        self.draft(&key)
            .map_or_else(String::new, Draft::expanded_text)
    }

    /// The Collapsed Paste the pointer at `position` is on, where the draft
    /// under `key` is the one drawn there.
    pub(super) fn paste_under(&self, key: DraftKey, position: Position) -> Option<Range<usize>> {
        let target = self.hit(key.clone(), position)?;
        let draft = self.draft(&key)?;
        draft
            .bindings()
            .unit_after(target.offset)
            .filter(|unit| draft.bindings().pasted_text(unit).is_some())
    }

    /// Whether the draft's cursor stands on a Collapsed Paste, or just after
    /// one.
    pub(super) fn cursor_is_beside_paste(&self, key: DraftKey) -> bool {
        self.draft(&key).is_some_and(|draft| {
            let cursor = self.carets.caret(draft).cursor;
            draft
                .bindings()
                .paste_beside(draft.text(), cursor)
                .is_some()
        })
    }

    pub(super) fn hit(&self, key: DraftKey, position: Position) -> Option<CursorTarget> {
        let frame = self.carets.frame.borrow();
        let frame = frame.as_ref()?;
        if frame.key != key || !frame.area.contains(position) {
            return None;
        }
        let marked = self.marked(&key);
        let mut target = TextLayout::new(&marked.text, frame.area.width).cursor_target(
            frame.scroll.saturating_add(position.y - frame.area.y),
            position.x - frame.area.x,
        );
        target.offset = marked.written(target.offset);
        Some(target)
    }

    pub(super) fn prefers_previous_row(&self, key: DraftKey) -> bool {
        self.caret(&key)
            .is_some_and(|caret| caret.prefer_previous_row)
    }

    pub(super) fn text(&self, key: DraftKey) -> &'a str {
        self.drafts.text(&key)
    }

    pub(super) fn cursor(&self, key: DraftKey) -> usize {
        self.caret(&key).map_or(0, |caret| caret.cursor)
    }

    pub(super) fn skill_issue(&self, key: DraftKey) -> Option<&'a str> {
        self.draft(&key).and_then(Draft::skill_issue)
    }

    /// Only a token in ordinary text may start a search. The same words
    /// might be an issue already chosen, including after history recall.
    pub(super) fn reference_trigger(&self, key: &DraftKey) -> Option<(String, Range<usize>)> {
        let draft = self.draft(key)?;
        let (token, range) = shaman_client_model::completion::reference_trigger(
            draft.text(),
            self.carets.caret(draft).cursor,
        )?;
        if draft
            .bindings()
            .iter()
            .any(|binding| binding.span.start < range.end && binding.span.end > range.start)
        {
            return None;
        }
        Some((token.to_owned(), range))
    }

    pub(super) fn references(
        &self,
        key: &DraftKey,
    ) -> impl Iterator<Item = (&'a Range<usize>, &'a ComposerReference)> {
        self.draft(key)
            .into_iter()
            .flat_map(|draft| draft.bindings().iter())
            .filter_map(|binding| match &binding.kind {
                BindingKind::Reference(target) => Some((&binding.span, target)),
                _ => None,
            })
    }

    pub(super) fn marked(&self, key: &DraftKey) -> MarkedText<'a> {
        self.draft(key)
            .map(|draft| MarkedText::new(draft.text(), draft.bindings()))
            .unwrap_or_default()
    }

    pub(super) fn presentation(
        &self,
        key: &DraftKey,
    ) -> (std::borrow::Cow<'a, str>, usize, ComposerBindings) {
        let marked = self.marked(key);
        let cursor = marked.displayed(self.cursor(key.clone()));
        let mut bindings = self.bindings(key.clone());
        for binding in &mut bindings.bound {
            binding.span = marked.span(&binding.span);
        }
        for error in &mut bindings.invalid {
            *error = marked.span(error);
        }
        (marked.text, cursor, bindings)
    }

    fn bindings(&self, key: DraftKey) -> ComposerBindings {
        let Some(draft) = self.draft(&key) else {
            return ComposerBindings::default();
        };
        let invalid = draft
            .skill_issues()
            .iter()
            .map(|issue| issue.span.clone())
            .collect::<Vec<_>>();
        let bound = draft
            .bindings()
            .iter()
            .filter(|binding| !invalid.contains(&binding.span))
            .cloned()
            .collect();
        ComposerBindings { bound, invalid }
    }

    pub(super) fn valid_skill_ids(
        &self,
        key: DraftKey,
    ) -> std::collections::HashSet<crate::protocol::SkillId> {
        self.draft(&key)
            .map(Draft::valid_skill_ids)
            .unwrap_or_default()
    }

    pub(super) fn is_empty(&self, key: DraftKey) -> bool {
        self.drafts.is_empty(&key)
    }

    /// Whether a draft is still kept under `key`.
    pub(super) fn has_draft(&self, key: &DraftKey) -> bool {
        self.drafts.holds(key)
    }

    /// How many Attachments the draft's text binds.
    pub(super) fn attachment_count(&self, key: DraftKey) -> usize {
        self.draft(&key)
            .map_or(0, |draft| draft.bindings().attachments().count())
    }

    /// Every Attachment the draft under `key` binds.
    pub(super) fn bound_attachments(&self, key: &DraftKey) -> Vec<AttachmentId> {
        self.drafts.bound_attachments(key)
    }

    /// How the Attachments the draft binds present beside its text: one line
    /// per Attachment, in text order, describing what its label stands for,
    /// or a strip of their thumbnails where `previews` may draw one.
    pub(super) fn attachment_rows(
        &self,
        key: DraftKey,
        previews: &AttachmentPreviews,
    ) -> AttachmentRows {
        let Some(draft) = self.draft(&key) else {
            return AttachmentRows::Lines(Vec::new());
        };
        previews.rows(draft.bindings(), |id| self.drafts.uploaded_attachment(id))
    }

    /// Whether the draft binds a Skill carried over a Move and not yet found
    /// in the destination.
    pub(super) fn has_carried_skills(&self, key: DraftKey) -> bool {
        self.draft(&key).is_some_and(Draft::has_carried_skills)
    }

    /// Which content the draft under `key` holds, where one is kept.
    pub(super) fn generation(&self, key: &DraftKey) -> Option<DraftGeneration> {
        self.drafts.generation(key)
    }

    /// Whether Down would do nothing in this composer: no selection is active,
    /// the caret already rests at the draft's very end, and no history walk is
    /// in progress. That one free meaning is the only one another surface may
    /// take, so caret movement and history navigation always keep theirs.
    pub(super) fn down_is_inert(&self, key: DraftKey) -> bool {
        self.draft(&key).is_none_or(|draft| {
            let caret = self.carets.caret(draft);
            caret.selected_range(draft).is_none()
                && caret.cursor == draft.text().len()
                && !draft.is_recalling()
        })
    }

    /// Whether a label — an Attachment's, or a Collapsed Paste's — ends at
    /// `offset` of the draft under `key`, so that what is written there
    /// stands hard against it.
    pub(super) fn label_ends_at(&self, key: DraftKey, offset: usize) -> bool {
        self.draft(&key).is_some_and(|draft| {
            draft
                .bindings()
                .unit_before(offset)
                .is_some_and(|unit| unit.end == offset)
        })
    }
}

impl ComposersMut<'_> {
    pub(super) fn read(&self) -> Composers<'_> {
        Composers {
            drafts: self.drafts,
            carets: self.carets,
        }
    }

    /// The draft under `key`, kept where none was, with the TUI's caret in
    /// it as it stands.
    fn draft_and_caret(&mut self, key: DraftKey) -> (&mut Draft, Caret) {
        let draft = self.drafts.draft_mut(key);
        let caret = self.carets.caret(draft);
        (draft, caret)
    }

    /// Keeps `caret` as the caret of the content `draft` holds now, letting go
    /// of the carets of contents no draft holds any longer.
    fn keep_caret(
        carets: &mut ComposerCarets,
        drafts: &Drafts,
        generation: DraftGeneration,
        caret: Caret,
    ) {
        carets.carets.insert(generation, caret);
        carets
            .carets
            .retain(|generation, _| drafts.holds_generation(*generation));
    }

    /// Edits the draft under `key` with the caret in it, the way every edit
    /// and navigation does: the pointer's wrap-side preference and the column
    /// a vertical walk keeps are given up first.
    fn edit<T>(&mut self, key: DraftKey, act: impl FnOnce(&mut Draft, &mut Caret) -> T) -> T {
        self.edit_keeping_column(key, |draft, caret| {
            caret.prefer_previous_row = false;
            caret.preferred_display_column = None;
            act(draft, caret)
        })
    }

    /// Edits as [`Self::edit`] does, keeping the caret's preferences, as a
    /// vertical walk does.
    fn edit_keeping_column<T>(
        &mut self,
        key: DraftKey,
        act: impl FnOnce(&mut Draft, &mut Caret) -> T,
    ) -> T {
        let (draft, mut caret) = self.draft_and_caret(key.clone());
        let generation = draft.generation();
        let answer = act(draft, &mut caret);
        // An act that replaced the draft whole leaves the caret of the content
        // it replaced behind: the new one's stands at its end.
        if self.drafts.generation(&key) == Some(generation) {
            Self::keep_caret(self.carets, self.drafts, generation, caret);
        }
        answer
    }

    pub(super) fn select(&mut self, key: DraftKey, anchor: usize, focus: usize) {
        self.edit(key, |draft, caret| {
            let text = draft.text();
            if text.is_char_boundary(anchor) && text.is_char_boundary(focus) {
                let anchor = draft.bindings().unit_boundary(anchor, UnitEdge::Nearer);
                let focus = draft.bindings().unit_boundary(focus, UnitEdge::Nearer);
                caret.selection_anchor = (anchor != focus).then_some(anchor);
                caret.cursor = focus;
                caret.prefer_previous_row = false;
            }
        });
    }

    pub(super) fn clear_selections(&mut self) {
        for caret in self.carets.carets.values_mut() {
            caret.selection_anchor = None;
        }
    }

    /// Preserve the focus of an already whole selection, including reverse selections.
    pub(super) fn select_all(&mut self, key: DraftKey) -> bool {
        let text_len = self.read().text(key.clone()).len();
        if text_len == 0 || self.read().selection_range(key.clone()) == Some(0..text_len) {
            return false;
        }
        self.select(key, 0, text_len);
        true
    }

    /// Removes the selected text and answers it, a Collapsed Paste in it as
    /// the words it stands for rather than its label.
    pub(super) fn cut_selection(&mut self, key: DraftKey) -> Option<String> {
        let draft = self.drafts.get(&key)?;
        let range = self.carets.caret(draft).selected_range(draft)?;
        let text = draft.bindings().expanded(draft.text(), range);
        self.insert(key, "");
        Some(text)
    }

    /// Puts the words of the Collapsed Paste the cursor stands beside back in
    /// place of its label, as ordinary text, answering whether one stood
    /// there.
    pub(super) fn expand_paste(&mut self, key: DraftKey) -> bool {
        self.edit(key, |draft, caret| {
            let Some(span) = draft.bindings().paste_beside(draft.text(), caret.cursor) else {
                return false;
            };
            caret.follow_edit(draft.expand_paste(span))
        })
    }

    pub(super) fn place_cursor(&mut self, key: DraftKey, target: CursorTarget) {
        self.edit(key, |draft, caret| {
            if draft.text().is_char_boundary(target.offset) {
                let offset = draft
                    .bindings()
                    .unit_boundary(target.offset, UnitEdge::Nearer);
                caret.cursor = offset;
                caret.prefer_previous_row = target.prefer_previous_row && offset == target.offset;
            }
        });
    }

    /// Keeps a draft under `key`, empty where nothing was written there yet,
    /// so work begun for it can tell later whether it is still there.
    pub(super) fn keep_draft(&mut self, key: DraftKey) {
        self.drafts.keep(key);
    }

    /// Writes the next `[Image N]` label and a space where the draft's cursor
    /// stands, bound to the Attachment `descriptor` describes.
    pub(super) fn insert_attachment(&mut self, key: DraftKey, descriptor: AttachmentDescriptor) {
        let id = descriptor.id.clone();
        self.edit(key, |draft, caret| {
            let range = caret.edited_range(draft);
            caret.follow_edit(draft.insert_attachment(range, id));
        });
        self.drafts.record_upload(descriptor);
    }

    pub(super) fn insert(&mut self, key: DraftKey, text: &str) {
        self.edit(key, |draft, caret| {
            let range = caret.edited_range(draft);
            caret.follow_edit(draft.replace(range, text));
        });
    }

    /// Pastes `text` where the draft's cursor stands. Where `collapse`
    /// is asked and the text is large, it goes in as a Collapsed
    /// Paste: the next `[Paste N: …]` label and a space, bound to the text.
    pub(super) fn paste(
        &mut self,
        key: DraftKey,
        text: &str,
        collapse: bool,
        scope: shaman_client_model::text_binding::ReferenceScope,
    ) {
        self.edit(key, |draft, caret| {
            let range = caret.edited_range(draft);
            let end = if collapse && collapses(text) {
                draft.insert_paste_in(range, text, scope)
            } else {
                draft.paste_text(range, text, &scope)
            };
            caret.follow_edit(end);
        });
    }

    pub(super) fn replace(&mut self, key: DraftKey, range: Range<usize>, text: &str) -> bool {
        self.edit(key, |draft, caret| {
            caret.follow_edit(draft.replace(range, text))
        })
    }

    pub(super) fn insert_reference(
        &mut self,
        key: DraftKey,
        range: Range<usize>,
        target: &ComposerReference,
        label: &str,
    ) {
        self.edit(key, |draft, caret| {
            caret.follow_edit(draft.insert_reference(range, target, label));
        });
    }

    pub(super) fn insert_skill(
        &mut self,
        key: DraftKey,
        range: Range<usize>,
        skill: &SkillDescriptor,
    ) -> bool {
        self.edit(key, |draft, caret| {
            caret.follow_edit(draft.insert_skill(range, skill))
        })
    }

    /// Notes where the Session a draft belongs to stands, carrying what the
    /// draft binds when that is no longer where it stood.
    pub(super) fn note_session_directory(&mut self, key: DraftKey, directory: &Path) {
        self.drafts.draft_mut(key).note_session_directory(directory);
    }

    pub(super) fn resolve_skills(
        &mut self,
        key: DraftKey,
        catalog: Option<&crate::protocol::SkillCatalog>,
    ) {
        self.drafts.draft_mut(key).resolve_skills(catalog);
    }

    pub(super) fn delete_backward(&mut self, key: DraftKey) {
        self.edit(key, |draft, caret| {
            if let Some(range) = caret.selected_range(draft) {
                caret.follow_edit(draft.replace(range, ""));
                return;
            }
            if caret.cursor == 0 {
                caret.selection_anchor = None;
                return;
            }
            if let Some(unit) = draft.bindings().unit_before(caret.cursor) {
                caret.follow_edit(draft.replace(unit, ""));
                return;
            }
            let previous = draft.text()[..caret.cursor]
                .char_indices()
                .next_back()
                .map_or(0, |(index, _)| index);
            caret.follow_edit(draft.replace(previous..caret.cursor, ""));
        });
    }

    pub(super) fn delete_forward(&mut self, key: DraftKey) {
        self.edit(key, |draft, caret| {
            if let Some(range) = caret.selected_range(draft) {
                caret.follow_edit(draft.replace(range, ""));
                return;
            }
            let text = draft.text();
            if caret.cursor == text.len() {
                caret.selection_anchor = None;
                return;
            }
            if let Some(unit) = draft.bindings().unit_after(caret.cursor) {
                caret.follow_edit(draft.replace(unit, ""));
                return;
            }
            let next = text[caret.cursor..]
                .char_indices()
                .nth(1)
                .map_or(text.len(), |(offset, _)| caret.cursor + offset);
            caret.follow_edit(draft.replace(caret.cursor..next, ""));
        });
    }

    pub(super) fn move_left(&mut self, key: DraftKey) {
        self.edit(key, |draft, caret| {
            let range = caret.selected_range(draft);
            caret.selection_anchor = None;
            if let Some(range) = range {
                caret.cursor = range.start;
            } else {
                caret.move_left(draft);
            }
        });
    }

    pub(super) fn move_right(&mut self, key: DraftKey) {
        self.edit(key, |draft, caret| {
            let range = caret.selected_range(draft);
            caret.selection_anchor = None;
            if let Some(range) = range {
                caret.cursor = range.end;
            } else {
                caret.move_right(draft);
            }
        });
    }

    pub(super) fn move_line_start(&mut self, key: DraftKey) {
        self.edit(key, |draft, caret| {
            caret.selection_anchor = None;
            caret.cursor = caret.line_start(draft);
        });
    }

    pub(super) fn move_line_end(&mut self, key: DraftKey) {
        self.edit(key, |draft, caret| {
            caret.selection_anchor = None;
            caret.cursor = caret.line_end(draft);
        });
    }

    /// Extending vertically uses painted Rows and never enters history or a
    /// picker. Home and End continue to use written Lines.
    pub(super) fn extend_selection(&mut self, key: DraftKey, motion: SelectionMotion) {
        let width = self.carets.layout_width(&key);
        let extend = |draft: &mut Draft, caret: &mut Caret| {
            caret.selection_anchor.get_or_insert(caret.cursor);
            match motion {
                SelectionMotion::Left => caret.move_left(draft),
                SelectionMotion::Right => caret.move_right(draft),
                SelectionMotion::Up
                    if !caret.move_vertical(draft, width, RowDirection::Previous) =>
                {
                    caret.cursor = 0;
                    caret.prefer_previous_row = false;
                }
                SelectionMotion::Up => {}
                SelectionMotion::Down if !caret.move_vertical(draft, width, RowDirection::Next) => {
                    caret.cursor = draft.text().len();
                    caret.prefer_previous_row = false;
                }
                SelectionMotion::Down => {}
                SelectionMotion::LineStart => caret.cursor = caret.line_start(draft),
                SelectionMotion::LineEnd => caret.cursor = caret.line_end(draft),
            }
        };
        match motion {
            SelectionMotion::Up | SelectionMotion::Down => self.edit_keeping_column(key, extend),
            _ => self.edit(key, extend),
        }
    }

    /// Moves up a painted Row, to the draft's very start from its first Row,
    /// or back through history once the caret rests at the very start without
    /// a selection, answering the Attachments a Prompt recalled from history
    /// brings into the draft. A recalled Prompt leaves the caret at its start
    /// so another Up continues the walk.
    pub(super) fn history_previous(&mut self, key: DraftKey) -> Vec<BoundAttachment> {
        let width = self.carets.layout_width(&key);
        let mut recalled = false;
        let attachments = self.edit_keeping_column(key.clone(), |draft, caret| {
            let had_selection = caret.selected_range(draft).is_some();
            caret.selection_anchor = None;
            if caret.move_vertical(draft, width, RowDirection::Previous) {
                return Vec::new();
            }
            if caret.cursor > 0 {
                caret.cursor = 0;
                caret.prefer_previous_row = false;
                caret.preferred_display_column = None;
                return Vec::new();
            }
            if had_selection {
                caret.prefer_previous_row = false;
                caret.preferred_display_column = None;
                return Vec::new();
            }
            match draft.recall_previous() {
                Some(attachments) => {
                    recalled = true;
                    attachments
                }
                None => {
                    caret.prefer_previous_row = false;
                    caret.preferred_display_column = None;
                    Vec::new()
                }
            }
        });
        if recalled && let Some(draft) = self.drafts.get(&key) {
            let generation = draft.generation();
            let caret = Caret::at_start_of(draft);
            Self::keep_caret(self.carets, self.drafts, generation, caret);
        }
        attachments
    }

    /// Moves down a painted Row, to the draft's very end from its last Row, or
    /// forward through history once the caret rests at the very end without a
    /// selection, answering the Attachments a Prompt recalled from history
    /// brings into the draft. The draft set aside when the walk began comes
    /// back as it was, and is not a recall. Either leaves the caret at the
    /// draft's end so another Down continues the walk.
    pub(super) fn history_next(&mut self, key: DraftKey) -> Vec<BoundAttachment> {
        let width = self.carets.layout_width(&key);
        self.edit_keeping_column(key, |draft, caret| {
            let had_selection = caret.selected_range(draft).is_some();
            caret.selection_anchor = None;
            if caret.move_vertical(draft, width, RowDirection::Next) {
                return Vec::new();
            }
            let end = draft.text().len();
            if caret.cursor < end {
                caret.cursor = end;
                caret.prefer_previous_row = false;
                caret.preferred_display_column = None;
                return Vec::new();
            }
            if had_selection {
                caret.prefer_previous_row = false;
                caret.preferred_display_column = None;
                return Vec::new();
            }
            draft.recall_next().unwrap_or_default()
        })
    }

    /// Drops the binding of each Attachment `demote` picks from the draft
    /// under `key`, leaving its label standing as plain text, and answers the
    /// bindings dropped in text order.
    pub(super) fn demote_attachments(
        &mut self,
        key: &DraftKey,
        demote: impl Fn(&BoundAttachment) -> bool,
    ) -> Vec<BoundAttachment> {
        if !self.drafts.holds(key) {
            return Vec::new();
        }
        self.drafts
            .draft_mut(key.clone())
            .demote_attachments(demote)
    }

    pub(super) fn clear(&mut self, key: DraftKey) {
        self.edit(key, |draft, _| draft.clear());
    }
}
