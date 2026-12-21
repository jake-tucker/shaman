//! The drafts a Client keeps: what a reader has written in each composer and
//! not yet submitted, with the things bound into its text, the Prompt history
//! that composer recalls, and what it keeps of the Prompts it sent so one
//! given back returns as it was written.
//!
//! Editing a draft key by key, with a caret and a selection, is each
//! Client's (ADR-0084). A Client edits a draft through its acts here, each
//! naming the span of text it changes, and places its own caret from what the
//! act answers. Where the model replaces a draft whole itself — recalling an
//! earlier Prompt, handing a Prompt back, submitting — the draft takes a new
//! [`DraftGeneration`], and a Client's caret for the draft it held before
//! stands at the new draft's end.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use shaman_protocol::{
    AttachmentBinding, AttachmentDescriptor, AttachmentId, InitialPrompt, Outlook, PromptId,
    SessionReference, SkillCatalog, SkillDescriptor, SkillId, SkillInvocation,
    session_projection::describe_attachments, skill_marker_matches,
};

use crate::text_binding::{BoundAttachment, ReferenceScope, SkillIssue, TextBindings, image_label};

#[cfg(test)]
mod tests;

/// The composer a draft is kept under: the Landing's, or a Session's.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum DraftKey {
    Landing,
    Session(SessionReference),
    /// The line of commands typed where the composer of this Session, or the
    /// Landing's where it is none, takes no Prompt: apart from the draft kept
    /// there, which it leaves as it was.
    Commands(Option<SessionReference>),
}

impl DraftKey {
    /// The line of commands typed in the place of the composer it names.
    #[must_use]
    pub fn commands(self) -> Self {
        match self {
            Self::Landing => Self::Commands(None),
            Self::Session(session) => Self::Commands(Some(session)),
            commands @ Self::Commands(_) => commands,
        }
    }

    /// The Session whose composer it is, where it is one's.
    pub const fn session(&self) -> Option<&SessionReference> {
        match self {
            Self::Session(session) | Self::Commands(Some(session)) => Some(session),
            Self::Landing | Self::Commands(None) => None,
        }
    }

    /// The Server what is written there is for, the Landing's being
    /// `outlook`'s.
    pub fn origin<'a>(&'a self, outlook: &'a Outlook) -> &'a Outlook {
        self.session().map_or(outlook, |session| &session.origin)
    }
}

/// Which content a draft holds: renewed whenever the draft is replaced or
/// reset whole — a history walk, a clear, a submission, a Prompt handed back
/// — and kept through the reader's edits. Work begun for one content, such as
/// a check of a recall's Attachments, answers only the content it was begun
/// for, and never one a draft under the same key holds later. A Client's
/// caret is the caret of one generation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DraftGeneration(u64);

impl DraftGeneration {
    fn fresh() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Where a Prompt given back to a composer landed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReturnedTo {
    /// Placed into the composer's empty draft.
    Draft,
    /// Placed into the composer's Prompt history because a draft was already
    /// being written.
    History,
}

const ATTACHMENT_WARNING: &str = ". Attachments became labels. Reattach them to use them.";

/// What composer history keeps of a Prompt, or of a draft set aside for one:
/// its text with everything bound to spans of it, so recalling it brings its
/// Skill Invocations and Attachments back with its words.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct HistoryEntry {
    recovery: Option<String>,
    text: String,
    bindings: TextBindings,
}

/// The Attachments a draft no longer binds once they are left behind, their
/// labels standing as plain text: those its text bound, in text order, and
/// those its history and the draft set aside for a walk bound.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LeftBehind {
    pub in_draft: Vec<BoundAttachment>,
    pub elsewhere: Vec<BoundAttachment>,
}

/// One composer's draft.
#[derive(Clone, Debug)]
pub struct Draft {
    text: String,
    history: Vec<HistoryEntry>,
    history_position: Option<usize>,
    /// The draft set aside when the history walk began, bound as it was.
    history_scratch: Option<HistoryEntry>,
    /// The rejected Prompt this draft was restored from, whose id it is sent
    /// again under for as long as its text and bindings are unchanged.
    retry: Option<InitialPrompt>,
    bindings: TextBindings,
    skill_issues: Vec<SkillIssue>,
    /// The highest `N` any `[Image N]` label in this draft has used, so a
    /// label deleted is never reused before the draft is submitted or cleared.
    highest_image_number: u32,
    /// The highest `N` any `[Paste N: …]` label in this draft has used, kept
    /// as the image labels' is.
    highest_paste_number: u32,
    generation: DraftGeneration,
    /// How many times the model has handed the draft something back without
    /// replacing it, as a Prompt set in its history is: a Client's caret
    /// gives up its preferences of where to stand when this moves, as it
    /// does at any edit, and keeps its place.
    handed_back: u64,
    /// The Execution Directory of the Session this draft belongs to, as last
    /// consulted: a draft is kept across Sessions being opened and left, so a
    /// Move is known by the Session no longer standing here, however the
    /// Client came to hear of it. `None` on the Landing, or until consulted.
    session_directory: Option<PathBuf>,
    /// Where each Prompt this Client sent from this draft's Session stood when
    /// it went, so one coming back is carried only if the Session has left
    /// there. Read by identity rather than held with the Prompt, because a
    /// withdrawn Prompt comes back rebuilt from the Session's own snapshot.
    sent_from: HashMap<PromptId, PathBuf>,
    /// Each draft this Client sent with a Collapsed Paste in it, as it stood
    /// when it went, so the Prompt it became comes back folded as it was
    /// written rather than as the full text it was sent as. A Prompt can
    /// come back more than once — refused, and then found admitted after all
    /// — so one is kept until its Session delivers the Prompt.
    sent_folded: HashMap<PromptId, HistoryEntry>,
}

impl Default for Draft {
    fn default() -> Self {
        Self {
            text: String::new(),
            history: Vec::new(),
            history_position: None,
            history_scratch: None,
            retry: None,
            bindings: TextBindings::default(),
            skill_issues: Vec::new(),
            highest_image_number: 0,
            highest_paste_number: 0,
            // Every draft begins under a generation of its own, never shared
            // with another: a Client keys its caret by generation, so two
            // drafts sharing one would share a caret.
            generation: DraftGeneration::fresh(),
            handed_back: 0,
            session_directory: None,
            sent_from: HashMap::new(),
            sent_folded: HashMap::new(),
        }
    }
}

impl Draft {
    /// The draft's text as it is written, a Collapsed Paste as its label.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// What is bound to spans of the draft's text.
    pub fn bindings(&self) -> &TextBindings {
        &self.bindings
    }

    /// Which content the draft holds.
    pub fn generation(&self) -> DraftGeneration {
        self.generation
    }

    /// How many times the model has handed the draft something back without
    /// replacing it.
    pub fn handed_back(&self) -> u64 {
        self.handed_back
    }

    /// Every span a Skill issue stands against, in text order.
    pub fn skill_issues(&self) -> &[SkillIssue] {
        &self.skill_issues
    }

    /// What keeps the draft from being submitted, in words, where a Skill it
    /// binds does.
    pub fn skill_issue(&self) -> Option<&str> {
        self.skill_issues
            .first()
            .map(|issue| issue.message.as_str())
    }

    /// The Skills the draft binds that no issue stands against.
    pub fn valid_skill_ids(&self) -> HashSet<SkillId> {
        self.bindings.valid_skill_ids(&self.skill_issues)
    }

    /// The draft as its Prompt would carry it, every Collapsed Paste put
    /// back where its label stands.
    pub fn expanded_text(&self) -> String {
        self.bindings.expanded(&self.text, 0..self.text.len())
    }

    /// Whether the draft is walking its Prompt history.
    pub fn is_recalling(&self) -> bool {
        self.history_position.is_some()
    }

    /// Writes `replacement` in place of `range`, which bindings follow: one
    /// wholly after the edit moves with it, one it reaches into is dropped.
    /// Answers where the edit ends, or `None` where `range` is no span of the
    /// text, which leaves the draft as it was.
    pub fn replace(&mut self, range: Range<usize>, replacement: &str) -> Option<usize> {
        if range.start > range.end
            || range.end > self.text.len()
            || !self.text.is_char_boundary(range.start)
            || !self.text.is_char_boundary(range.end)
        {
            return None;
        }
        self.leave_history_navigation();
        self.bindings.follow_edit(range.clone(), replacement.len());
        let end = range.start + replacement.len();
        self.text.replace_range(range, replacement);
        self.bindings.read_model_mentions(&self.text);
        self.invalidate_retry_after_edit();
        Some(end)
    }

    pub fn insert_reference(
        &mut self,
        range: Range<usize>,
        target: &shaman_protocol::ComposerReference,
        label: &str,
    ) -> Option<usize> {
        if !target.matches_marker(label) {
            return None;
        }
        let start = range.start;
        let end = self.replace(range, &format!("{label} "))?;
        self.bindings
            .bind_reference(&shaman_protocol::ReferenceBinding {
                span: (start..start + label.len()).into(),
                target: target.clone(),
            });
        Some(end)
    }

    pub fn bind_reference(&mut self, reference: &shaman_protocol::ReferenceBinding) -> bool {
        if self
            .text
            .get(reference.span.range())
            .is_some_and(|s| reference.target.matches_marker(s))
            && self.bindings.bind_reference(reference)
        {
            self.invalidate_retry_after_edit();
            return true;
        }
        false
    }

    pub fn retain_references(&mut self, keep: impl FnMut(&Range<usize>) -> bool) {
        if self.bindings.retain_references(keep) {
            self.invalidate_retry_after_edit()
        }
    }

    pub fn paste_text(
        &mut self,
        range: Range<usize>,
        text: &str,
        scope: &ReferenceScope,
    ) -> Option<usize> {
        let (written, references) = crate::text_binding::reference_paste(text, scope);
        let start = range.start;
        let end = self.replace(range, &written)?;
        self.bindings.insert_references(start, references);
        Some(end)
    }

    /// Writes `$name` and a space in place of `range`, bound to `skill`, and
    /// answers where the edit ends.
    pub fn insert_skill(&mut self, range: Range<usize>, skill: &SkillDescriptor) -> Option<usize> {
        let written = format!("${}", skill.name);
        let replacement = format!("{written} ");
        let start = range.start;
        let end = self.replace(range, &replacement)?;
        self.bindings
            .bind_skill(start..start + written.len(), skill);
        Some(end)
    }

    /// Binds an explicit Skill Invocation at its span in the draft's text (as a
    /// toolkit editor's inline pill syncs back into the draft, e.g. on
    /// insertion or undo), where the text at that span reads as `$name`.
    /// Answers whether a new binding was added.
    pub fn bind_skill_invocation(&mut self, invocation: &SkillInvocation) -> bool {
        let span = invocation.span.range();
        let Some(written) = self.text.get(span) else {
            return false;
        };
        if !skill_marker_matches(written, &invocation.name) {
            return false;
        }
        if self.bindings.bind_skill_invocation(invocation) {
            self.invalidate_retry_after_edit();
            true
        } else {
            false
        }
    }

    /// Drops any explicit Skill Invocation binding whose span `keep` rejects,
    /// leaving inferred Skills and other binding kinds intact.
    pub fn retain_explicit_skills(&mut self, keep: impl FnMut(&Range<usize>) -> bool) {
        if self.bindings.retain_explicit_skills(keep) {
            self.invalidate_retry_after_edit();
        }
    }

    /// Allocates the next monotonic `[Image N]` number for this draft, so a
    /// label removed before submission is never reused until the draft is
    /// submitted or cleared.
    pub fn allocate_image_number(&mut self) -> u32 {
        let number = self
            .highest_image_number
            .max(self.bindings.highest_image_number())
            + 1;
        self.highest_image_number = number;
        number
    }

    /// Allocates the next monotonic `[Paste N: …]` number for this draft,
    /// kept monotonic as image numbers are.
    pub fn allocate_paste_number(&mut self) -> u32 {
        let number = self
            .highest_paste_number
            .max(self.bindings.highest_paste_number())
            + 1;
        self.highest_paste_number = number;
        number
    }

    /// Binds an uploaded Attachment at `span` in the draft's text (as a
    /// toolkit editor's inline pill syncs back into the draft, e.g. on upload
    /// completion or undo), where the text at `span` reads exactly as `label`.
    /// Answers whether a new binding was added.
    pub fn bind_attachment(
        &mut self,
        span: Range<usize>,
        attachment_id: AttachmentId,
        label: String,
    ) -> bool {
        if self.text.get(span.clone()) != Some(label.as_str()) {
            return false;
        }
        if self
            .bindings
            .bind_attachment_if_absent(span, attachment_id, label)
        {
            self.highest_image_number = self
                .highest_image_number
                .max(self.bindings.highest_image_number());
            self.invalidate_retry_after_edit();
            true
        } else {
            false
        }
    }

    /// Drops any Attachment binding rejected by `keep`, leaving Skills and
    /// Collapsed Pastes intact.
    pub fn retain_attachments(
        &mut self,
        keep: impl FnMut(&Range<usize>, &BoundAttachment) -> bool,
    ) {
        if self.bindings.retain_attachments(keep) {
            self.invalidate_retry_after_edit();
        }
    }

    /// Binds a Collapsed Paste at `span` in the draft's text (as a toolkit
    /// editor's inline pill syncs back into the draft, e.g. on paste or undo),
    /// where the text at `span` reads exactly as `label`. Answers whether a
    /// new binding was added.
    pub fn bind_paste(&mut self, span: Range<usize>, label: String, text: String) -> bool {
        self.bind_paste_in(span, label, text, ReferenceScope::default())
    }

    pub fn bind_paste_in(
        &mut self,
        span: Range<usize>,
        label: String,
        text: String,
        scope: ReferenceScope,
    ) -> bool {
        if self.text.get(span.clone()) != Some(label.as_str()) {
            return false;
        }
        if self.bindings.bind_paste_if_absent(span, label, text, scope) {
            self.highest_paste_number = self
                .highest_paste_number
                .max(self.bindings.highest_paste_number());
            self.invalidate_retry_after_edit();
            true
        } else {
            false
        }
    }

    /// Drops any Collapsed Paste binding whose span `keep` rejects, leaving
    /// Skills and Attachments intact.
    pub fn retain_pastes(&mut self, keep: impl FnMut(&Range<usize>) -> bool) {
        if self.bindings.retain_pastes(keep) {
            self.invalidate_retry_after_edit();
        }
    }

    /// Writes the next `[Image N]` label and a space in place of `range`,
    /// bound to `attachment_id`, and answers where the edit ends.
    pub fn insert_attachment(
        &mut self,
        range: Range<usize>,
        attachment_id: AttachmentId,
    ) -> Option<usize> {
        let number = self.allocate_image_number();
        let label = image_label(number);
        let start = range.start;
        let end = self.replace(range, &format!("{label} "))?;
        let span = start..start + label.len();
        self.bindings.bind_attachment(span, attachment_id, label);
        Some(end)
    }

    /// Writes `pasted` in place of `range` as a Collapsed Paste — the next
    /// `[Paste N: …]` label and a space, bound to the text — and answers
    /// where the edit ends.
    pub fn insert_paste(&mut self, range: Range<usize>, pasted: &str) -> Option<usize> {
        self.insert_paste_in(range, pasted, ReferenceScope::default())
    }

    pub fn insert_paste_in(
        &mut self,
        range: Range<usize>,
        pasted: &str,
        scope: ReferenceScope,
    ) -> Option<usize> {
        let number = self.allocate_paste_number();
        let label = scope.paste_label(number, pasted);
        let start = range.start;
        let end = self.replace(range, &format!("{label} "))?;
        let span = start..start + label.len();
        self.bindings
            .bind_paste_in(span, label, pasted.to_owned(), scope);
        Some(end)
    }

    /// Puts the words of the Collapsed Paste at `span` back in place of its
    /// label, as ordinary text, and answers where they end.
    pub fn expand_paste(&mut self, span: Range<usize>) -> Option<usize> {
        let pasted = self.bindings.paste_at(&span)?.clone();
        self.paste_text(span, pasted.text(), pasted.scope())
    }

    /// Provenance is presentation only and never part of a submitted prompt.
    pub fn recovery_label(&self) -> Option<&str> {
        self.history
            .get(self.history_position?)?
            .recovery
            .as_deref()
    }

    /// Recalls the Prompt before the one recalled, or the latest where no walk
    /// has begun, setting the draft aside at the walk's end. Answers the
    /// Attachments the recalled Prompt brings into the draft, or `None` where
    /// there is no history to walk.
    pub fn recall_previous(&mut self) -> Option<Vec<BoundAttachment>> {
        if self.history.is_empty() {
            return None;
        }
        let position = self.history_position.map_or_else(
            || {
                self.history_scratch = Some(HistoryEntry {
                    recovery: None,
                    text: self.text.clone(),
                    bindings: self.bindings.clone(),
                });
                self.history.len() - 1
            },
            |position| position.saturating_sub(1),
        );
        self.history_position = Some(position);
        Some(self.restore(self.history[position].clone()))
    }

    /// Recalls the Prompt after the one recalled, or the draft set aside where
    /// the walk is at its end, which is not a recall. Answers the Attachments
    /// a recalled Prompt brings into the draft, or `None` where no walk is
    /// under way.
    pub fn recall_next(&mut self) -> Option<Vec<BoundAttachment>> {
        let position = self.history_position?;
        if position + 1 < self.history.len() {
            let next = position + 1;
            self.history_position = Some(next);
            Some(self.restore(self.history[next].clone()))
        } else {
            self.history_position = None;
            let scratch = self.history_scratch.take().unwrap_or_default();
            self.restore(scratch);
            Some(Vec::new())
        }
    }

    /// Puts `entry` in the draft's place and answers the Attachments it
    /// binds. A label number it uses is never reused by a later paste into
    /// the draft.
    fn restore(&mut self, entry: HistoryEntry) -> Vec<BoundAttachment> {
        self.generation = DraftGeneration::fresh();
        self.text = entry.text;
        self.bindings = entry.bindings;
        self.highest_image_number = self
            .highest_image_number
            .max(self.bindings.highest_image_number());
        self.highest_paste_number = self
            .highest_paste_number
            .max(self.bindings.highest_paste_number());
        self.bindings
            .attachments()
            .map(|(_, attachment)| attachment.clone())
            .collect()
    }

    /// Notes where the Session the draft belongs to stands, carrying what the
    /// draft binds when that is no longer where it stood.
    pub fn note_session_directory(&mut self, directory: &Path) {
        // A Move is inferred from the path the Server stores, which has one
        // spelling, so a difference here is never the same directory re-spelled.
        if self
            .session_directory
            .as_deref()
            .is_some_and(|stood| stood != directory)
        {
            self.bindings.carry_skills();
            for entry in self.history.iter_mut().chain(self.history_scratch.as_mut()) {
                entry.bindings.carry_skills();
            }
        }
        self.session_directory = Some(directory.to_owned());
    }

    /// Whether the draft binds a Skill carried over a Move and not yet found
    /// in the destination.
    pub fn has_carried_skills(&self) -> bool {
        self.bindings.has_carried_skills()
    }

    /// Settles the draft's Skill Invocations against `catalog`.
    pub fn resolve_skills(&mut self, catalog: Option<&SkillCatalog>) {
        self.bindings.retain_recognized(&self.text);
        self.skill_issues = self.bindings.resolve_skills(&self.text, catalog);
    }

    /// Drops the binding of each Attachment `demote` picks, leaving its label
    /// standing as plain text, and answers the bindings dropped in text order.
    pub fn demote_attachments(
        &mut self,
        demote: impl Fn(&BoundAttachment) -> bool,
    ) -> Vec<BoundAttachment> {
        let demoted = self.bindings.drop_attachments(demote);
        if !demoted.is_empty() {
            self.invalidate_retry_after_edit();
        }
        demoted
    }

    /// Drops every Attachment binding the draft keeps — in its text, in the
    /// draft set aside for a history walk, and in each history entry —
    /// leaving their labels as plain text. Skill Invocations stay bound.
    pub(crate) fn leave_attachments_behind(&mut self) -> LeftBehind {
        let in_draft = self.demote_attachments(|_| true);
        let mut elsewhere = Vec::new();
        for entry in self.history.iter_mut().chain(self.history_scratch.as_mut()) {
            let lost = entry.bindings.drop_attachments(|_| true);
            if !lost.is_empty()
                && let Some(label) = &mut entry.recovery
            {
                label.push_str(ATTACHMENT_WARNING);
            }
            elsewhere.extend(lost);
        }
        LeftBehind {
            in_draft,
            elsewhere,
        }
    }

    /// Empties the draft, which forgets the walk and the Prompt it was a
    /// retry of.
    pub fn clear(&mut self) {
        self.generation = DraftGeneration::fresh();
        self.text.clear();
        self.history_position = None;
        self.history_scratch = None;
        self.retry = None;
        self.bindings.clear();
        self.skill_issues.clear();
        self.highest_image_number = 0;
        self.highest_paste_number = 0;
    }

    pub(crate) fn clear_private(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.text);
        self.clear();
    }

    /// Spends the draft as the Prompt it becomes: under the identity of the
    /// Prompt it is a retry of while it still reads as that one, and a new
    /// one otherwise.
    pub(crate) fn begin_submission(&mut self) -> InitialPrompt {
        self.generation = DraftGeneration::fresh();
        let text = std::mem::take(&mut self.text);
        let bindings = std::mem::take(&mut self.bindings);
        self.highest_image_number = 0;
        self.highest_paste_number = 0;
        let id = self
            .retry
            .as_ref()
            .filter(|retry| bindings.lowers_to(&text, retry))
            .map_or_else(PromptId::new, |retry| retry.id);
        if let Some(directory) = &self.session_directory {
            self.sent_from.insert(id, directory.clone());
        }
        if bindings.has_pastes() {
            self.sent_folded.insert(
                id,
                HistoryEntry {
                    recovery: None,
                    text: text.clone(),
                    bindings: bindings.clone(),
                },
            );
        }
        self.skill_issues.clear();
        self.history_position = None;
        self.history_scratch = None;
        bindings.into_prompt(id, text)
    }

    /// Restores `prompt` as a draft the reader may send again under the same
    /// identity, which a Server reads as a retry of the admission it may
    /// already have made rather than a second Prompt.
    pub(crate) fn admission_failed(&mut self, prompt: &InitialPrompt) {
        self.restore_prompt(prompt);
        self.retry = Some(prompt.clone());
    }

    /// Hands a Prompt back, ready to be sent again as the very Prompt it was.
    ///
    /// A draft the reader has since written in keeps what they wrote: work
    /// coming back to them is never worth a draft they are in the middle of, so
    /// the returned text waits in the composer's history instead.
    pub(crate) fn return_prompt(&mut self, prompt: &InitialPrompt) {
        self.handed_back += 1;
        if self.text.is_empty() {
            self.admission_failed(prompt);
        } else {
            self.push_returned_prompt(prompt);
        }
    }

    /// Hands a Prompt its Session withdrew back, as [`Self::return_prompt`]
    /// does, but to be sent again as a new Prompt. The one it was is withdrawn
    /// for good, and a Session answers its identity with that withdrawal, so
    /// sending it under that identity again would ask for nothing (ADR 0024).
    pub(crate) fn return_withdrawn_prompt(&mut self, prompt: &InitialPrompt) -> ReturnedTo {
        self.handed_back += 1;
        if self.text.is_empty() {
            self.restore_prompt(prompt);
            ReturnedTo::Draft
        } else {
            self.push_returned_prompt(prompt);
            ReturnedTo::History
        }
    }

    /// Puts a queued Prompt or refused steer the reader chose to edit back
    /// into the draft, pushing whatever was being typed into Prompt history.
    /// Sent again, it is a new Prompt because the old one is being cancelled.
    pub(crate) fn edit_queued_prompt(&mut self, prompt: &InitialPrompt) {
        self.handed_back += 1;
        self.restore_prompt(prompt);
    }

    /// Puts `prompt`'s text and what is bound to it back as the draft,
    /// setting aside whatever draft stood there in history. Sent again, it is
    /// a new Prompt.
    fn restore_prompt(&mut self, prompt: &InitialPrompt) {
        if !self.text.is_empty() {
            self.push_history(HistoryEntry {
                recovery: None,
                text: self.text.clone(),
                bindings: self.bindings.clone(),
            });
        }
        let returned = self.returned(prompt);
        self.generation = DraftGeneration::fresh();
        self.text = returned.text;
        self.bindings = returned.bindings;
        self.highest_image_number = self.bindings.highest_image_number();
        self.highest_paste_number = self.bindings.highest_paste_number();
        self.skill_issues.clear();
        self.history_position = None;
        self.history_scratch = None;
        self.retry = None;
    }

    fn admission_reconciled(&mut self, prompt: &InitialPrompt) {
        self.push_returned_prompt(prompt);
        if self
            .retry
            .as_ref()
            .is_some_and(|retry| retry.id == prompt.id)
        {
            self.retry = None;
        }
    }

    fn late_admission_reconciled(&mut self, prompt: &InitialPrompt) -> bool {
        self.push_returned_prompt(prompt);
        let restored_was_current = self
            .retry
            .as_ref()
            .is_some_and(|retry| retry.id == prompt.id && self.reads_as(retry));
        if restored_was_current {
            self.generation = DraftGeneration::fresh();
            self.text.clear();
            self.bindings.clear();
            self.highest_image_number = 0;
            self.highest_paste_number = 0;
            self.skill_issues.clear();
            self.history_position = None;
            self.history_scratch = None;
        }
        if self
            .retry
            .as_ref()
            .is_some_and(|retry| retry.id == prompt.id)
        {
            self.retry = None;
        }
        restored_was_current
    }

    /// Whether the draft would be sent as the words `prompt` carries.
    fn reads_as(&self, prompt: &InitialPrompt) -> bool {
        self.bindings.prompt_text(&self.text) == prompt.text
    }

    /// Forgets the Session, for a draft handed to the Landing: there a binding
    /// is judged by the Landing's rule alone.
    fn leave_session(&mut self) {
        self.session_directory = None;
        self.sent_from.clear();
        self.bindings.settle_carried_skills();
        for entry in self.history.iter_mut().chain(self.history_scratch.as_mut()) {
            entry.bindings.settle_carried_skills();
        }
    }

    /// `prompt` as the draft it comes back as, with what it binds: carried
    /// where this Client sent it from a directory the Session has since left.
    /// Bound anywhere else — here, or by another Client — it is judged as any
    /// binding is.
    ///
    /// A Prompt this Client sent with Collapsed Pastes in it comes back as
    /// the draft it was, labels and all, for as long as it still reads as
    /// that draft did; any other comes back as the text it carries.
    fn returned(&self, prompt: &InitialPrompt) -> HistoryEntry {
        let folded = self.sent_folded.get(&prompt.id).and_then(|sent| {
            let bindings = sent.bindings.folded_over(&sent.text, prompt)?;
            Some(HistoryEntry {
                recovery: None,
                text: sent.text.clone(),
                bindings,
            })
        });
        let mut returned = folded.unwrap_or_else(|| HistoryEntry {
            recovery: None,
            text: prompt.text.clone(),
            bindings: TextBindings::from_prompt(prompt),
        });
        if self
            .sent_from
            .get(&prompt.id)
            .is_some_and(|sent_from| self.session_directory.as_ref() != Some(sent_from))
        {
            returned.bindings.carry_skills();
        }
        returned
    }

    fn push_returned_prompt(&mut self, prompt: &InitialPrompt) {
        self.push_history(self.returned(prompt));
    }

    fn leave_history_navigation(&mut self) {
        self.history_position = None;
        self.history_scratch = None;
    }

    fn invalidate_retry_after_edit(&mut self) {
        if self
            .retry
            .as_ref()
            .is_some_and(|retry| !self.bindings.lowers_to(&self.text, retry))
        {
            self.retry = None;
        }
    }

    fn push_history(&mut self, entry: HistoryEntry) {
        if !entry.text.is_empty() && self.history.last() != Some(&entry) {
            self.history.push(entry);
        }
    }
}

/// Every draft a Client keeps, by the composer it was written in, with what
/// each Attachment this Client uploaded was stored as.
#[derive(Clone, Debug, Default)]
pub struct Drafts {
    drafts: HashMap<DraftKey, Draft>,
    /// What each Attachment this client uploaded was stored as, for the line
    /// that describes it beneath any draft whose text binds it. An id names
    /// the same bytes wherever it is bound, so one record serves every draft.
    attachments: HashMap<AttachmentId, AttachmentDescriptor>,
}

impl Drafts {
    /// The draft kept under `key`, where one is.
    pub fn get(&self, key: &DraftKey) -> Option<&Draft> {
        self.drafts.get(key)
    }

    /// The draft kept under `key`, an empty one kept there where none was.
    pub fn draft_mut(&mut self, key: DraftKey) -> &mut Draft {
        self.drafts.entry(key).or_default()
    }

    /// The draft's text under `key`, empty where none is kept.
    pub fn text(&self, key: &DraftKey) -> &str {
        self.get(key).map_or("", Draft::text)
    }

    /// Whether the draft under `key` holds no text.
    pub fn is_empty(&self, key: &DraftKey) -> bool {
        self.text(key).is_empty()
    }

    /// Keeps a draft under `key`, empty where nothing was written there yet,
    /// so work begun for it can tell later whether it is still there.
    pub fn keep(&mut self, key: DraftKey) {
        self.drafts.entry(key).or_default();
    }

    /// Whether a draft is still kept under `key`: one discarded with its
    /// Session, or carried to the Session its Prompt began, is gone, and
    /// nothing arriving for it may make it again.
    pub fn holds(&self, key: &DraftKey) -> bool {
        self.drafts.contains_key(key)
    }

    /// Whether any draft kept holds the content `generation` names.
    pub fn holds_generation(&self, generation: DraftGeneration) -> bool {
        self.drafts
            .values()
            .any(|draft| draft.generation == generation)
    }

    /// Which content the draft under `key` holds, where one is kept.
    pub fn generation(&self, key: &DraftKey) -> Option<DraftGeneration> {
        self.get(key).map(Draft::generation)
    }

    /// Records what an Attachment this Client uploaded was stored as.
    pub fn record_upload(&mut self, descriptor: AttachmentDescriptor) {
        self.attachments.insert(descriptor.id.clone(), descriptor);
    }

    /// What the Attachment `id` was stored as, where this Client uploaded it.
    pub fn uploaded_attachment(&self, id: &AttachmentId) -> Option<&AttachmentDescriptor> {
        self.attachments.get(id)
    }

    /// What each Attachment `bindings` name was stored as, where this client
    /// uploaded it, once each and in id order: all a Session this client has
    /// only claimed knows to describe its Prompt's Attachments with.
    pub(crate) fn uploaded(&self, bindings: &[AttachmentBinding]) -> Vec<AttachmentDescriptor> {
        let mut uploaded = Vec::with_capacity(bindings.len());
        describe_attachments(
            &mut uploaded,
            bindings
                .iter()
                .filter_map(|binding| self.attachments.get(&binding.attachment_id))
                .cloned(),
        );
        uploaded
    }

    /// Every Attachment the draft under `key` binds.
    pub fn bound_attachments(&self, key: &DraftKey) -> Vec<AttachmentId> {
        self.get(key).map_or_else(Vec::new, |draft| {
            draft
                .bindings
                .attachments()
                .map(|(_, attachment)| attachment.attachment_id().clone())
                .collect()
        })
    }

    /// Lets go of what the draft under `key` keeps of each Prompt `delivered`
    /// picks: one its Session has delivered never comes back to be written
    /// again.
    pub(crate) fn forget_delivered(
        &mut self,
        key: &DraftKey,
        delivered: impl Fn(&PromptId) -> bool,
    ) {
        if let Some(draft) = self.drafts.get_mut(key) {
            draft.sent_folded.retain(|id, _| !delivered(id));
        }
    }

    /// Lets go of the draft of a Session gone for good.
    pub fn discard_session(&mut self, session: SessionReference) {
        self.drafts.remove(&DraftKey::Session(session));
    }

    /// Spends the draft under `key` as the Prompt it becomes.
    pub(crate) fn begin_submission(&mut self, key: DraftKey) -> InitialPrompt {
        self.draft_mut(key).begin_submission()
    }

    /// Restores a refused Prompt as the draft under `key`, to be sent again
    /// under its identity.
    pub(crate) fn admission_failed(&mut self, key: DraftKey, prompt: &InitialPrompt) {
        self.draft_mut(key).admission_failed(prompt);
    }

    /// Hands a Prompt back to the draft under `key`.
    pub(crate) fn return_prompt(&mut self, key: DraftKey, prompt: &InitialPrompt) {
        self.draft_mut(key).return_prompt(prompt);
    }

    /// Hands a Prompt its Session withdrew back to the draft under `key`.
    pub(crate) fn return_withdrawn_prompt(
        &mut self,
        key: DraftKey,
        prompt: &InitialPrompt,
    ) -> ReturnedTo {
        self.draft_mut(key).return_withdrawn_prompt(prompt)
    }

    /// Puts a queued Prompt or refused steer the reader chose to edit back
    /// into the draft under `key`, pushing any existing draft into Prompt
    /// history.
    pub(crate) fn edit_queued_prompt(&mut self, key: DraftKey, prompt: &InitialPrompt) {
        self.draft_mut(key).edit_queued_prompt(prompt);
    }

    /// A Prompt sent from the draft under `source` was found admitted, and the
    /// draft goes on under `destination`, the Session it was admitted to,
    /// with the Prompt in its history.
    pub(crate) fn admission_reconciled(
        &mut self,
        source: DraftKey,
        destination: DraftKey,
        prompt: &InitialPrompt,
    ) {
        self.with_migrated_draft(source, destination, |draft| {
            draft.admission_reconciled(prompt);
        });
    }

    /// A Prompt refused and restored to the draft under `source` was found
    /// admitted after all. The draft goes on under `destination` with the
    /// Prompt in its history, emptied where it still read as that Prompt;
    /// answers whether it did.
    pub(crate) fn late_admission_reconciled(
        &mut self,
        source: DraftKey,
        destination: DraftKey,
        prompt: &InitialPrompt,
    ) -> bool {
        self.with_migrated_draft(source, destination, |draft| {
            draft.late_admission_reconciled(prompt)
        })
    }

    /// Hands the draft of a Session that cannot be reached to the Landing,
    /// with the Landing's own draft set in its history.
    pub(crate) fn recover_session_to_landing(&mut self, session: SessionReference) {
        let Some(mut recovered) = self.drafts.remove(&DraftKey::Session(session.clone())) else {
            return;
        };
        if recovered.text.is_empty() {
            self.drafts.insert(DraftKey::Session(session), recovered);
            return;
        }
        if let Some(mut scratch) = recovered.history_scratch.take() {
            scratch.recovery = Some(format!("Recovered draft · {}", session.session_id));
            recovered.push_history(scratch);
        }
        recovered.leave_history_navigation();
        if let Some(landing) = self.drafts.remove(&DraftKey::Landing) {
            for entry in landing.history.into_iter().chain(landing.history_scratch) {
                recovered.push_history(entry);
            }
            recovered.push_history(HistoryEntry {
                recovery: Some("Recovered landing draft".into()),
                text: landing.text,
                bindings: landing.bindings,
            });
            recovered.sent_folded.extend(landing.sent_folded);
        }
        recovered.leave_session();
        self.drafts.insert(DraftKey::Landing, recovered);
    }

    fn with_migrated_draft<T>(
        &mut self,
        source: DraftKey,
        destination: DraftKey,
        operation: impl FnOnce(&mut Draft) -> T,
    ) -> T {
        if source == destination {
            let draft = self.draft_mut(destination);
            draft.handed_back += 1;
            return operation(draft);
        }
        let mut draft = self.drafts.remove(&source).unwrap_or_default();
        let result = operation(&mut draft);
        self.drafts.insert(destination, draft);
        result
    }

    /// Re-keys every Session draft for renamed Remotes in one atomic pass,
    /// preserving typed text, bindings, and Prompt history.
    pub(crate) fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        if renames.is_empty() || self.drafts.is_empty() {
            return;
        }
        self.drafts = std::mem::take(&mut self.drafts)
            .into_iter()
            .map(|(mut key, draft)| {
                renames.apply_draft_key(&mut key);
                (key, draft)
            })
            .collect();
    }

    /// Salvage unsent work before the name can belong to another machine.
    pub(crate) fn forget_origin(&mut self, origin: &Outlook) {
        let Some(name) = origin.remote_name() else {
            return;
        };
        let mut recovered = Vec::new();
        self.drafts.retain(|key, draft| {
            if key
                .session()
                .is_none_or(|session| session.origin != *origin)
            {
                return true;
            }
            if let DraftKey::Session(session) = key {
                let mut save = |mut entry: HistoryEntry| {
                    if entry.text.is_empty() {
                        return;
                    }
                    let lost = entry.bindings.drop_attachments(|_| true);
                    entry.bindings.settle_carried_skills();
                    let warning = if lost.is_empty() {
                        ""
                    } else {
                        ATTACHMENT_WARNING
                    };
                    entry.recovery = Some(format!(
                        "Recovered from {name} · {}{warning}",
                        session.session_id
                    ));
                    recovered.push(entry);
                };
                if let Some(scratch) = draft.history_scratch.take() {
                    save(scratch);
                }
                save(HistoryEntry {
                    text: std::mem::take(&mut draft.text),
                    bindings: std::mem::take(&mut draft.bindings),
                    recovery: None,
                });
            }
            false
        });
        recovered.sort_by(|a, b| a.recovery.cmp(&b.recovery));
        for entry in recovered {
            self.draft_mut(DraftKey::Landing).push_history(entry);
        }
    }
}

#[cfg(test)]
mod model_mention_tests {
    use super::*;

    #[test]
    fn model_mentions_are_atomic_in_prose_and_travel_as_plain_text() {
        let mut draft = Draft::default();
        let text = "Ask model:acp/org/opus[1m], then `model:a/b`.\n~~~\nmodel:c/d\n~~~\n";
        draft.replace(0..0, text);
        let end = text.find(',').unwrap();
        assert_eq!(draft.bindings().unit_after(4), Some(4..end));
        assert_eq!(draft.bindings().unit_before(end), Some(4..end));
        assert_eq!(draft.bindings().iter().count(), 1);
        let prompt = draft
            .bindings()
            .clone()
            .into_prompt(PromptId::new(), text.to_owned());
        assert_eq!(prompt.text, text);
        assert!(prompt.skill_invocations.is_empty() && prompt.attachments.is_empty());
        assert_eq!(
            TextBindings::from_prompt(&prompt).unit_before(end),
            Some(4..end)
        );
        draft.replace(4..4, "`");
        draft.replace(end + 1..end + 1, "`");
        assert_eq!(draft.bindings().unit_after(5), None);
    }
}
