//! Typed composer completion modes and their shared interaction state.
//!
//! What a draft offers to complete, and the candidates it offers, are the
//! model's ([`shaman_client_model::completion`]); which is selected, what
//! was dismissed, and the window the rows are shown through are the TUI's.

use std::{cell::Cell, collections::HashSet, ops::Range};

use shaman_client_model::completion::{SkillCompletion, skill_completion, skill_trigger};

use crate::protocol::{ComposerReference, SkillCatalog, SkillDescriptor, SkillId};
use shaman_client_model::{
    client::ClientModel,
    model_mention::{self, MentionCandidate},
};

use super::commands::{
    SemanticCommandDescriptor, SemanticCommandId, command_matches_for_on, descriptor, slash_trigger,
};
use ratatui::layout::{Position, Rect};

use super::{
    list_window::{ListWindow, WindowEntry},
    pointer_targets::PointerTargets,
    state::ScrollDirection,
};

#[derive(Clone, Debug, Eq, PartialEq)]
struct CompletionTrigger {
    query: String,
    replacement: Range<usize>,
}

impl CompletionTrigger {
    fn new(query: impl Into<String>, replacement: Range<usize>) -> Self {
        Self {
            query: query.into(),
            replacement,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CompletionKind {
    Commands,
    Insertion,
    Skills,
    References,
    Models,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum CompletionCandidate {
    Command(SemanticCommandId),
    Insert(String),
    Skill(SkillDescriptor),
    Reference(ComposerReference),
    Model(MentionCandidate),
}

/// The trigger, typed candidates, and selection belonging to one active
/// composer completion surface.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompletionMode {
    kind: CompletionKind,
    trigger: CompletionTrigger,
    candidates: Vec<CompletionCandidate>,
    selected: usize,
    presentations: Vec<SkillDescriptor>,
    disabled: Vec<SkillDescriptor>,
    message: Option<String>,
}

impl CompletionMode {
    /// Builds an inert insertion mode for a trigger already identified by a
    /// caller. Production Skill completion will supply the same data from its
    /// catalog-backed matcher.
    pub fn insertion(
        query: impl Into<String>,
        replacement: Range<usize>,
        canonical: impl Into<String>,
    ) -> Self {
        Self {
            kind: CompletionKind::Insertion,
            trigger: CompletionTrigger::new(query, replacement),
            candidates: vec![CompletionCandidate::Insert(canonical.into())],
            selected: 0,
            presentations: Vec::new(),
            disabled: Vec::new(),
            message: None,
        }
    }

    fn commands(
        trigger: CompletionTrigger,
        matches: Vec<SemanticCommandId>,
        selected: usize,
    ) -> Self {
        Self {
            kind: CompletionKind::Commands,
            trigger,
            candidates: matches
                .into_iter()
                .map(CompletionCandidate::Command)
                .collect(),
            selected,
            presentations: Vec::new(),
            disabled: Vec::new(),
            message: None,
        }
    }

    fn skills(
        trigger: CompletionTrigger,
        catalog: Option<&SkillCatalog>,
        bound_skills: &HashSet<SkillId>,
        selected: usize,
    ) -> Self {
        let SkillCompletion {
            offered: matches,
            stale: presentations,
            disabled,
            message,
        } = skill_completion(&trigger.query, catalog, bound_skills);
        let selected = selected.min(matches.len().saturating_sub(1));
        Self {
            kind: CompletionKind::Skills,
            trigger,
            candidates: matches
                .into_iter()
                .map(CompletionCandidate::Skill)
                .collect(),
            selected,
            presentations,
            disabled,
            message,
        }
    }

    fn is_commands_for(&self, trigger: &CompletionTrigger) -> bool {
        self.kind == CompletionKind::Commands && self.trigger == *trigger
    }

    fn is_skills_for(&self, trigger: &CompletionTrigger) -> bool {
        self.kind == CompletionKind::Skills && self.trigger == *trigger
    }

    fn select_previous(&mut self) {
        if !self.candidates.is_empty() {
            self.selected = self
                .selected
                .checked_sub(1)
                .unwrap_or(self.candidates.len() - 1);
        }
    }

    fn select_next(&mut self) {
        if !self.candidates.is_empty() {
            self.selected = (self.selected + 1) % self.candidates.len();
        }
    }

    fn confirmation(&self) -> Option<CompletionConfirmation> {
        match self.candidates.get(self.selected)? {
            CompletionCandidate::Command(command) => {
                Some(CompletionConfirmation::InvokeSemantic(*command))
            }
            CompletionCandidate::Model(item) => Some(CompletionConfirmation::Insert {
                replacement: self.trigger.replacement.clone(),
                canonical: item.reference(),
            }),
            CompletionCandidate::Insert(canonical) => Some(CompletionConfirmation::Insert {
                replacement: self.trigger.replacement.clone(),
                canonical: canonical.clone(),
            }),
            CompletionCandidate::Reference(target) => {
                Some(CompletionConfirmation::InsertReference {
                    replacement: self.trigger.replacement.clone(),
                    target: target.clone(),
                })
            }
            CompletionCandidate::Skill(skill) => Some(CompletionConfirmation::InsertSkill {
                replacement: self.trigger.replacement.clone(),
                skill: skill.clone(),
            }),
        }
    }

    fn name(&self) -> &'static str {
        match self.kind {
            CompletionKind::Commands => "Commands",
            CompletionKind::Insertion => "Completion",
            CompletionKind::Skills => "Skills",
            CompletionKind::References => "Issues and pull requests",
            CompletionKind::Models => "Models",
        }
    }

    /// Every row of the list, which is not what the catalog has to say beside
    /// it: that is [`Self::message`].
    fn rows(&self) -> Vec<(bool, CompletionRow<'_>)> {
        let mut rows = self
            .candidates
            .iter()
            .enumerate()
            .map(|(index, candidate)| {
                let row = match candidate {
                    CompletionCandidate::Command(command) => {
                        CompletionRow::Command(descriptor(*command))
                    }
                    CompletionCandidate::Insert(canonical) => CompletionRow::Insertion(canonical),
                    CompletionCandidate::Skill(skill) => CompletionRow::Skill(skill),
                    CompletionCandidate::Reference(target) => CompletionRow::Reference(target),
                    CompletionCandidate::Model(item) => CompletionRow::Model(item),
                };
                (index == self.selected, row)
            })
            .collect::<Vec<_>>();
        rows.extend(
            self.disabled
                .iter()
                .map(|skill| (false, CompletionRow::DisabledSkill(skill))),
        );
        rows.extend(
            self.presentations
                .iter()
                .map(|skill| (false, CompletionRow::StaleSkill(skill))),
        );
        rows
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum CompletionConfirmation {
    InvokeSemantic(SemanticCommandId),
    Insert {
        replacement: Range<usize>,
        canonical: String,
    },
    InsertReference {
        replacement: Range<usize>,
        target: ComposerReference,
    },
    InsertSkill {
        replacement: Range<usize>,
        skill: SkillDescriptor,
    },
}

#[derive(Clone, Copy, Debug)]
pub(super) enum CompletionRow<'a> {
    Command(&'static SemanticCommandDescriptor),
    Insertion(&'a str),
    Skill(&'a SkillDescriptor),
    Reference(&'a ComposerReference),
    Model(&'a MentionCandidate),
    StaleSkill(&'a SkillDescriptor),
    DisabledSkill(&'a SkillDescriptor),
    Message(&'a str),
}

/// One row the popup's window shows.
#[derive(Clone, Copy, Debug)]
pub(super) struct ShownCompletion<'a> {
    /// The candidate's place among them, for a row that is one.
    pub(super) candidate: Option<usize>,
    pub(super) selected: bool,
    pub(super) row: CompletionRow<'a>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ComposerCompletion {
    mode: Option<CompletionMode>,
    /// Enter submits shorthand until an explicit keystroke navigates the list.
    navigated: bool,
    dismissed: Option<(CompletionKind, usize)>,
    /// The window over the rows, which opens afresh whenever what the reader
    /// typed makes them another list.
    window: ListWindow,
    /// Where the last frame drew each candidate's row, by its place among
    /// the candidates.
    targets: PointerTargets<usize>,
    /// The box the last frame drew the list in, empty where it drew none.
    area: Cell<Rect>,
}

impl ComposerCompletion {
    pub(super) fn references(
        &mut self,
        query: String,
        replacement: Range<usize>,
        candidates: impl FnOnce(&str) -> Vec<ComposerReference>,
    ) {
        if self.dismissed == Some((CompletionKind::References, replacement.start)) {
            self.hide();
            return;
        }
        self.dismissed = None;
        let trigger = CompletionTrigger::new(query, replacement);
        let candidates = candidates(&trigger.query)
            .into_iter()
            .map(CompletionCandidate::Reference)
            .collect::<Vec<_>>();
        if self.mode.as_ref().is_some_and(|mode| {
            mode.kind == CompletionKind::References
                && mode.trigger == trigger
                && mode.candidates == candidates
        }) {
            return;
        }
        self.window.open();
        self.targets.forget();
        self.navigated = false;
        self.mode = Some(CompletionMode {
            kind: CompletionKind::References,
            trigger,
            candidates,
            selected: 0,
            presentations: Vec::new(),
            disabled: Vec::new(),
            message: None,
        });
    }

    pub(super) fn is_reference_completion(&self) -> bool {
        self.mode
            .as_ref()
            .is_some_and(|mode| mode.kind == CompletionKind::References)
    }

    pub(super) fn enter_submits(&self) -> bool {
        self.is_reference_completion() && !self.navigated
    }

    pub(super) fn completing_model(&self) -> bool {
        self.mode
            .as_ref()
            .is_some_and(|mode| mode.kind == CompletionKind::Models)
    }

    pub(super) fn sync_model(&mut self, model: &ClientModel, text: &str, cursor: usize) -> bool {
        let Some((query, replacement)) = model_mention::trigger(text, cursor) else {
            return false;
        };
        if self.dismissed == Some((CompletionKind::Models, replacement.start)) {
            self.hide();
            return true;
        }
        self.dismissed = None;
        let trigger = CompletionTrigger::new(query, replacement);
        let previous = self
            .mode
            .as_ref()
            .filter(|m| m.kind == CompletionKind::Models && m.trigger == trigger);
        let highlighted = previous.and_then(|m| match m.candidates.get(m.selected)? {
            CompletionCandidate::Model(item) => Some(&item.key),
            _ => None,
        });
        let matches = model.model_mentions(query, highlighted);
        if previous.is_none() {
            self.window.open()
        } else if previous.is_some_and(|m| m.selected != matches.selected) {
            self.window.reveal()
        }
        self.mode = Some(CompletionMode {
            kind: CompletionKind::Models,
            trigger,
            candidates: matches
                .offered
                .into_iter()
                .map(CompletionCandidate::Model)
                .collect(),
            selected: matches.selected,
            presentations: Vec::new(),
            disabled: Vec::new(),
            message: None,
        });
        true
    }

    pub(super) fn sync(
        &mut self,
        text: &str,
        cursor: usize,
        platform: shaman_client_model::chord::Platform,
        catalog: Option<&SkillCatalog>,
        bound_skills: &HashSet<SkillId>,
        against_label: impl Fn(usize) -> bool,
    ) {
        // A `$` written hard against a label offers nothing: the label is the
        // reader's Attachment or paste, not the start of a Skill's name.
        if let Some((query, replacement)) =
            skill_trigger(text, cursor).filter(|(_, replacement)| !against_label(replacement.start))
        {
            if self.dismissed == Some((CompletionKind::Skills, replacement.start)) {
                self.hide();
                return;
            }
            self.dismissed = None;
            let trigger = CompletionTrigger::new(query, replacement);
            let selected = self
                .mode
                .as_ref()
                .filter(|mode| mode.is_skills_for(&trigger))
                .map(|mode| mode.selected);
            if selected.is_none() {
                self.window.open();
            }
            let selected = selected.unwrap_or(0);
            self.mode = Some(CompletionMode::skills(
                trigger,
                catalog,
                bound_skills,
                selected,
            ));
            return;
        }
        let Some((query, replacement)) = slash_trigger(text, cursor) else {
            self.dismissed = None;
            self.hide();
            return;
        };
        if self.dismissed == Some((CompletionKind::Commands, replacement.start)) {
            self.hide();
            return;
        }
        self.dismissed = None;
        let trigger = CompletionTrigger::new(query, replacement);
        let selected = self
            .mode
            .as_ref()
            .filter(|mode| mode.is_commands_for(&trigger))
            .map(|mode| mode.selected);
        if selected.is_none() {
            self.window.open();
        }
        let selected = selected.unwrap_or(0);
        let matches =
            command_matches_for_on(crate::protocol::ClientKind::Tui, platform, &trigger.query);
        let selected = selected.min(matches.len().saturating_sub(1));
        self.mode = Some(CompletionMode::commands(trigger, matches, selected));
    }

    pub(super) fn activate(&mut self, mode: CompletionMode) {
        self.dismissed = None;
        self.mode = Some(mode);
        self.window.open();
    }

    pub(super) fn dismiss_active(&mut self) {
        if let Some(mode) = &self.mode {
            self.dismissed = Some((mode.kind, mode.trigger.replacement.start));
        }
        self.hide();
    }

    pub(super) fn is_visible(&self) -> bool {
        self.mode
            .as_ref()
            .is_some_and(|mode| mode.message.is_some() || !mode.rows().is_empty())
    }

    pub(super) fn is_skill_completion(&self) -> bool {
        self.mode
            .as_ref()
            .is_some_and(|mode| mode.kind == CompletionKind::Skills)
    }

    pub(super) fn selected_confirmation(&self) -> Option<CompletionConfirmation> {
        self.mode.as_ref()?.confirmation()
    }

    pub(super) fn select_previous(&mut self) {
        if let Some(mode) = self.mode.as_mut() {
            self.navigated = true;
            mode.select_previous();
            self.window.reveal();
        }
    }

    pub(super) fn select_next(&mut self) {
        if let Some(mode) = self.mode.as_mut() {
            self.navigated = true;
            mode.select_next();
            self.window.reveal();
        }
    }

    /// Gives up where the last frame drew the list.
    pub(super) fn forget_frame(&self) {
        self.targets.forget();
        self.area.set(Rect::default());
    }

    /// Notes the box this frame draws the list in.
    pub(super) fn record_area(&self, area: Rect) {
        self.area.set(area);
    }

    /// Answers one step of the wheel over the list, saying whether it was over
    /// it. The wheel moves the window alone: what is selected stays selected
    /// until the pointer moves onto a row or the keys move on.
    pub(super) fn wheel_at(
        &mut self,
        position: Position,
        direction: ScrollDirection,
        lines: usize,
    ) -> bool {
        if !self.area.get().contains(position) {
            return false;
        }
        let furthest = self.rows().len().saturating_sub(self.window.capacity());
        let first = self.window.first();
        let moved = match direction {
            ScrollDirection::Up => first.saturating_sub(lines),
            ScrollDirection::Down => first.saturating_add(lines).min(furthest),
        };
        if moved != first {
            self.window.scroll_to(moved);
        }
        true
    }

    /// Where the last frame drew each candidate's row.
    pub(super) fn targets(&self) -> &PointerTargets<usize> {
        &self.targets
    }

    /// Moves focus onto the candidate drawn under the pointer, as the keys
    /// would, and answers whether it moved. What was pointed at is in view
    /// already, so the window holds.
    pub(super) fn point_at(&mut self, position: Position) -> bool {
        let Some(mode) = self.mode.as_mut() else {
            return false;
        };
        match self.targets.at(position) {
            Some(index) if index != mode.selected && index < mode.candidates.len() => {
                mode.selected = index;
                self.window.hold();
                true
            }
            _ => false,
        }
    }

    /// The title of a popup showing `capacity` rows at once, which says how
    /// far down the candidates the selection stands where there are more of
    /// them than that.
    pub(super) fn title(&self, capacity: usize) -> String {
        let Some(mode) = self.mode.as_ref() else {
            return String::new();
        };
        let mut title = format!(" {} ", mode.name());
        let candidates = mode.candidates.len();
        if candidates > capacity {
            title.push_str(&format!("{}/{candidates} ", mode.selected + 1));
        }
        if mode.kind == CompletionKind::References {
            title.push_str("· Tab to insert ");
        }
        title
    }

    /// Every row of the list, shown or not.
    pub(super) fn rows(&self) -> Vec<(bool, CompletionRow<'_>)> {
        self.mode
            .as_ref()
            .map_or_else(Vec::new, CompletionMode::rows)
    }

    /// The rows the popup's window shows, each a candidate's by its place
    /// among them. Only a candidate can be chosen, so the rows standing after
    /// them — Skills out of reach — are ones the keys never stand on.
    pub(super) fn visible_rows(&self, capacity: usize) -> Vec<ShownCompletion<'_>> {
        let rows = self.rows();
        let candidates = self.mode.as_ref().map_or(0, |mode| mode.candidates.len());
        let entries = (0..rows.len())
            .map(|index| {
                if index < candidates {
                    WindowEntry::ROW
                } else {
                    WindowEntry::passive(1)
                }
            })
            .collect::<Vec<_>>();
        let focus = rows.iter().position(|(selected, _)| *selected);
        let shown = self.window.settle(&entries, capacity, focus);
        rows.into_iter()
            .enumerate()
            .skip(shown.start)
            .take(shown.len())
            .map(|(index, (selected, row))| ShownCompletion {
                candidate: (index < candidates).then_some(index),
                selected,
                row,
            })
            .collect()
    }

    /// What the catalog has to say beside the rows: that it is loading or
    /// refreshing, or why it could not be read.
    pub(super) fn message(&self) -> Option<&str> {
        self.mode.as_ref()?.message.as_deref()
    }

    fn hide(&mut self) {
        self.mode = None;
    }
}
