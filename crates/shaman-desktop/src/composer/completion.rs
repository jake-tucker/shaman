//! Composer completions for Slash Commands, Skills and issue or pull request references, plus
//! atomic Skill Invocation pill bookkeeping and Skill Catalog state (spec E4,
//! E10, E11, E16).
//!
//! Matching and ranking live in `shaman_client_model::completion` (ADR-0084):
//! - `/word` as the whole draft (single line, no whitespace, caret at end)
//!   offers every matching Slash Command via
//!   [`command_matches_for_on`] for [`ClientKind::Desktop`], omitting the seven
//!   TUI-only commands.
//! - `$word` at the start of a token offers every matching
//!   Skill via [`skill_completion`], alongside disabled (at provider limit),
//!   stale, and catalog status rows.
//!
//! The list renders inside a zero-height holder directly above `composer-box`,
//! pinned flush to its top edge and exact width, squaring the corners the two
//! share and fading in where it stands (`Transition::opacity().enter_in_instant()`),
//! so the Transcript, the field, the agent reading, and the button never move.
//! It shows at most [`COMPLETION_ROWS`] rows, fewer in a short window where its
//! height clamps below the band, and scrolls to the rest.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use rune::{Cursor, El, GrowthSpec, Mark, MarkRange, Transition, Tx, col, el, row, text};
use rune_kit::popover::fit_scroll;
use rune_kit::{Kit, PopupRowMetrics};
use shaman_client_model::attachments::PasteId;
use shaman_client_model::chord::Platform as ChordPlatform;
use shaman_client_model::commands::{
    SemanticCommandId, descriptor, slash_command_invocation_on, tui_command_unavailable_message,
};
use shaman_client_model::completion::{
    COMPLETION_ROWS, SkillCompletion, command_matches_for_on, reference_trigger, skill_completion,
    skill_trigger, slash_trigger,
};
use shaman_client_model::text_binding::BindingKind;
use shaman_client_model::{
    client::ClientModel,
    model_mention::{self, MentionCandidate},
};
use shaman_protocol::{
    AttachmentId, ClientKind, ComposerReference, Origin, SkillCatalog, SkillCatalogCapabilities,
    SkillCatalogRequest, SkillCatalogStatus, SkillDescriptor, SkillId, SkillInvocation, TextSpan,
};

use crate::chords::command_label;
use crate::window::{BAND, Window};

/// Element keys for the completion list overlay and its parts.
pub(crate) const COMPLETION_HOLDER_KEY: &str = "composer-completion-holder";
pub(crate) const COMPLETION_PANEL_KEY: &str = "composer-completion-panel";
pub(crate) const COMPLETION_LIST_KEY: &str = "composer-completion-list";
pub(crate) const COMPLETION_MESSAGE_KEY: &str = "composer-completion-message";

/// Top clearance below the window band when clamping the completion list in a
/// short window, in points.
const TOP_CLEARANCE: f32 = BAND + 8.0;

/// Vertical padding inside the completion list container, in points (top + bottom).
const LIST_PAD: f32 = 4.0;

/// Prefix for Skill Invocation pill IDs carried by Rune's `Mark::Pill`.
const SKILL_PILL_PREFIX: &str = "skill:";
const MODEL_PILL_PREFIX: &str = "model:";
/// Prefix for Attachment pill IDs carried by Rune's `Mark::Pill`.
const ATTACHMENT_PILL_PREFIX: &str = "attach:";
/// Prefix for Collapsed Paste pill IDs carried by Rune's `Mark::Pill`.
const PASTE_PILL_PREFIX: &str = "paste:";

fn model_pill_id(start: usize) -> String {
    format!("{MODEL_PILL_PREFIX}{start}")
}

fn model_mark(span: &Range<usize>) -> MarkRange {
    MarkRange {
        start: span.start,
        end: span.end,
        mark: Mark::Pill(model_pill_id(span.start)),
    }
}

/// Rune keeps the other pills by identity through undo. A model mention
/// is recoverable from text alone, including on paste and typed edits.
pub(crate) fn sync_model_marks(
    edit: &mut rune::TextEdit,
    draft: &shaman_client_model::draft::Draft,
) {
    let mentions = || {
        draft
            .bindings()
            .iter()
            .filter(|b| b.kind == BindingKind::ModelMention)
            .map(|b| &b.span)
    };
    let is_model =
        |m: &MarkRange| matches!(&m.mark, Mark::Pill(id) if id.starts_with(MODEL_PILL_PREFIX));
    let present = edit.marks().iter().filter(|m| is_model(m));
    if present.cloned().eq(mentions().map(model_mark)) {
        return;
    }
    let mut marks = edit.marks().to_vec();
    marks.retain(|m| !is_model(m));
    marks.extend(mentions().map(model_mark));
    marks.sort_by_key(|m| m.start);
    edit.set_marks(marks);
}

/// Element key for a Slash Command completion row.
pub(crate) fn command_row_key(id: SemanticCommandId) -> String {
    format!("composer-completion-cmd-{}", id.as_str())
}

/// Element key for a Skill completion row (offered, disabled, or stale).
pub(crate) fn skill_row_key(id: &SkillId) -> String {
    format!("composer-completion-skill-{}", id.as_str())
}

/// Which kind of completion list is active or dismissed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CompletionKind {
    Commands,
    Skills,
    References,
    Models,
}

/// The matched token being completed and the byte span a chosen item replaces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompletionTrigger {
    pub(crate) query: String,
    pub(crate) replacement: Range<usize>,
}

/// One selectable candidate in the completion list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CompletionCandidate {
    Command(SemanticCommandId),
    Skill(SkillDescriptor),
    Reference(ComposerReference),
    Model(MentionCandidate),
}

/// What confirming the selected completion asks the window to do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CompletionConfirmation {
    InvokeCommand(SemanticCommandId),
    InsertReference {
        replacement: Range<usize>,
        target: ComposerReference,
    },
    InsertModel {
        replacement: Range<usize>,
        reference: String,
    },
    InsertSkill {
        replacement: Range<usize>,
        skill: SkillDescriptor,
    },
}

/// Active completion list state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompletionMode {
    pub(crate) kind: CompletionKind,
    pub(crate) trigger: CompletionTrigger,
    pub(crate) candidates: Vec<CompletionCandidate>,
    pub(crate) selected: usize,
    navigated: bool,
    pub(crate) disabled: Vec<SkillDescriptor>,
    pub(crate) stale: Vec<SkillDescriptor>,
    pub(crate) message: Option<String>,
}

impl CompletionCandidate {
    fn row_key(&self) -> String {
        match self {
            Self::Command(id) => command_row_key(*id),
            Self::Model(item) => model_row_key(item),
            Self::Skill(skill) => skill_row_key(&skill.id),
            Self::Reference(target) => reference_row_key(target),
        }
    }
}

impl CompletionMode {
    fn has_list(&self) -> bool {
        self.row_count() > 0
    }

    fn has_rows(&self) -> bool {
        self.has_list() || self.message.is_some()
    }

    fn confirmation(&self) -> Option<CompletionConfirmation> {
        match self.candidates.get(self.selected)? {
            CompletionCandidate::Model(item) => Some(CompletionConfirmation::InsertModel {
                replacement: self.trigger.replacement.clone(),
                reference: item.reference(),
            }),
            CompletionCandidate::Command(id) => Some(CompletionConfirmation::InvokeCommand(*id)),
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

    fn active_row_key(&self) -> Option<String> {
        self.candidates
            .get(self.selected)
            .map(CompletionCandidate::row_key)
    }

    /// Every row of the list: the candidates, then the Skills out of reach.
    fn row_count(&self) -> usize {
        self.candidates.len() + self.disabled.len() + self.stale.len()
    }

    /// The Skill out of reach on row `index`, which stands after the
    /// candidates, and how it is drawn.
    fn passive_skill(&self, index: usize) -> Option<(&SkillDescriptor, SkillRowKind)> {
        let index = index.checked_sub(self.candidates.len())?;
        match index.checked_sub(self.disabled.len()) {
            None => Some((&self.disabled[index], SkillRowKind::Disabled)),
            Some(index) => Some((self.stale.get(index)?, SkillRowKind::Stale)),
        }
    }

    fn row_key(&self, index: usize) -> String {
        match self.candidates.get(index) {
            Some(candidate) => candidate.row_key(),
            None => self
                .passive_skill(index)
                .map_or_else(String::new, |(skill, _)| skill_row_key(&skill.id)),
        }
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
}

/// A dismissed completion token: stays shut while the caret stays inside it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DismissedToken {
    kind: CompletionKind,
    start: usize,
}

/// One list shared by Slash Commands, Skills and references.
#[derive(Clone, Debug, Default)]
pub(crate) struct ComposerCompletion {
    mode: Option<CompletionMode>,
    dismissed: Option<DismissedToken>,
}

impl ComposerCompletion {
    /// Whether the completion list is currently visible over the composer.
    pub(crate) fn is_visible(&self) -> bool {
        self.mode.as_ref().is_some_and(CompletionMode::has_rows)
    }

    /// Whether the open completion panel mounts the `listbox` element
    /// (`COMPLETION_LIST_KEY`) rather than only a status message row.
    pub(crate) fn has_list(&self) -> bool {
        self.mode.as_ref().is_some_and(CompletionMode::has_list)
    }

    /// Whether a Skill completion list is currently open.
    pub(crate) fn is_skill_completion(&self) -> bool {
        self.mode
            .as_ref()
            .is_some_and(|mode| mode.kind == CompletionKind::Skills)
    }

    pub(crate) fn completing_model(&self) -> bool {
        self.mode
            .as_ref()
            .is_some_and(|mode| mode.kind == CompletionKind::Models)
    }

    fn sync_model(&mut self, model: &ClientModel, text: &str, cursor: usize) -> bool {
        let Some((query, replacement)) = model_mention::trigger(text, cursor) else {
            return false;
        };
        if self.dismissed
            == Some(DismissedToken {
                kind: CompletionKind::Models,
                start: replacement.start,
            })
        {
            self.mode = None;
            return true;
        }
        self.dismissed = None;
        let trigger = CompletionTrigger {
            query: query.to_owned(),
            replacement,
        };
        let highlighted = self
            .mode
            .as_ref()
            .filter(|m| m.trigger == trigger)
            .and_then(|m| match m.candidates.get(m.selected)? {
                CompletionCandidate::Model(item) => Some(&item.key),
                _ => None,
            });
        let rows = model.model_mentions(query, highlighted);
        self.mode = Some(CompletionMode {
            kind: CompletionKind::Models,
            navigated: false,
            trigger,
            selected: rows.selected,
            candidates: rows
                .offered
                .into_iter()
                .map(CompletionCandidate::Model)
                .collect(),
            disabled: vec![],
            stale: vec![],
            message: None,
        });
        true
    }

    /// The currently active completion mode, if visible.
    pub(crate) fn mode(&self) -> Option<&CompletionMode> {
        self.mode.as_ref().filter(|mode| mode.has_rows())
    }

    /// The active candidate row's element key for `aria-activedescendant`.
    pub(crate) fn active_row_key(&self) -> Option<String> {
        self.mode()?.active_row_key()
    }

    /// An unconfirmed number can always be sent as written, even with one exact suggestion.
    pub(crate) fn accepts_enter(&self) -> bool {
        self.mode()
            .is_some_and(|mode| mode.kind != CompletionKind::References || mode.navigated)
    }

    /// The confirmation for the currently highlighted candidate, if any.
    pub(crate) fn selected_confirmation(&self) -> Option<CompletionConfirmation> {
        self.mode()?.confirmation()
    }

    /// Moves the highlight to the previous selectable candidate, wrapping.
    pub(crate) fn select_previous(&mut self) {
        if let Some(mode) = self.mode.as_mut() {
            mode.select_previous();
            mode.navigated = true;
        }
    }

    /// Moves the highlight to the next selectable candidate, wrapping.
    pub(crate) fn select_next(&mut self) {
        if let Some(mode) = self.mode.as_mut() {
            mode.select_next();
            mode.navigated = true;
        }
    }

    /// Highlights candidate `index` directly (e.g. on pointer motion),
    /// returning whether the selection changed.
    pub(crate) fn select_index(&mut self, index: usize) -> bool {
        if let Some(mode) = self.mode.as_mut()
            && index < mode.candidates.len()
            && mode.selected != index
        {
            mode.selected = index;
            true
        } else {
            false
        }
    }

    /// Shuts the active list and remembers its token so it stays shut while
    /// the caret remains inside that token.
    pub(crate) fn dismiss_active(&mut self) {
        if let Some(mode) = self.mode.take() {
            self.dismissed = Some(DismissedToken {
                kind: mode.kind,
                start: mode.trigger.replacement.start,
            });
        }
    }

    /// Clears both the open list and any dismissal memory (used when switching
    /// drafts, recalling history, or clearing after a command runs).
    pub(crate) fn reset(&mut self) {
        self.mode = None;
        self.dismissed = None;
    }

    fn sync_references(
        &mut self,
        query: &str,
        replacement: Range<usize>,
        model: &mut shaman_client_model::client::ClientModel,
    ) {
        if self.dismissed
            == Some(DismissedToken {
                kind: CompletionKind::References,
                start: replacement.start,
            })
        {
            self.mode = None;
            return;
        }
        self.dismissed = None;
        let trigger = CompletionTrigger {
            query: query.to_owned(),
            replacement,
        };
        let candidates: Vec<_> = model
            .reference_completions(query)
            .into_iter()
            .map(CompletionCandidate::Reference)
            .collect();
        let previous = self.mode.as_ref().filter(|mode| {
            mode.kind == CompletionKind::References
                && mode.trigger == trigger
                && mode.candidates == candidates
        });
        self.mode = Some(CompletionMode {
            kind: CompletionKind::References,
            trigger,
            selected: previous.map_or(0, |mode| mode.selected),
            navigated: previous.is_some_and(|mode| mode.navigated),
            candidates,
            disabled: Vec::new(),
            stale: Vec::new(),
            message: None,
        });
    }

    /// Recomputes the completion state for the composer's current text,
    /// caret/selection, existing pill spans, Skill Catalog, and bound Skills.
    pub(crate) fn sync(
        &mut self,
        text: &str,
        selection: (usize, usize),
        pill_ranges: &[Range<usize>],
        catalog: Option<&SkillCatalog>,
        bound_skills: &HashSet<SkillId>,
        platform: ChordPlatform,
    ) {
        let (anchor, focus) = selection;
        // With a non-empty text selection, never show completions.
        if anchor != focus {
            self.mode = None;
            return;
        }
        let cursor = focus;

        // 1. Skill trigger (`$word` at the start of a token), ignoring `$`
        //    hard against or overlapping an existing inline pill.
        if let Some((query, replacement)) = skill_trigger(text, cursor).filter(|(_, range)| {
            !pill_ranges.iter().any(|pill| {
                pill.end == range.start || (pill.start < range.end && range.start < pill.end)
            })
        }) {
            if self.dismissed
                == Some(DismissedToken {
                    kind: CompletionKind::Skills,
                    start: replacement.start,
                })
            {
                self.mode = None;
                return;
            }
            self.dismissed = None;
            let trigger = CompletionTrigger {
                query: query.to_owned(),
                replacement,
            };
            let selected = self
                .mode
                .as_ref()
                .filter(|mode| mode.kind == CompletionKind::Skills && mode.trigger == trigger)
                .map_or(0, |mode| mode.selected);
            let SkillCompletion {
                offered,
                stale,
                disabled,
                message,
            } = skill_completion(&trigger.query, catalog, bound_skills);
            let selected = selected.min(offered.len().saturating_sub(1));
            self.mode = Some(CompletionMode {
                kind: CompletionKind::Skills,
                navigated: false,
                trigger,
                candidates: offered
                    .into_iter()
                    .map(CompletionCandidate::Skill)
                    .collect(),
                selected,
                disabled,
                stale,
                message,
            });
            return;
        }

        // 2. If a Slash Command list was dismissed, keep it shut while the
        //    caret stays anywhere inside the same `/word` token (even if the
        //    user arrows left into the middle of `/word` and back to the end).
        if self.dismissed
            == Some(DismissedToken {
                kind: CompletionKind::Commands,
                start: 0,
            })
        {
            let still_in_slash_token = !text.contains('\n')
                && text
                    .strip_prefix('/')
                    .is_some_and(|rest| !rest.chars().any(char::is_whitespace))
                && cursor >= 1
                && cursor <= text.len();
            if still_in_slash_token {
                self.mode = None;
                return;
            }
            self.dismissed = None;
        }

        // 3. Slash Command trigger (`/word` as the whole draft, caret at end).
        let Some((query, replacement)) = slash_trigger(text, cursor) else {
            self.dismissed = None;
            self.mode = None;
            return;
        };

        // Never pop up unrelated fuzzy matches when the reader has spelled a
        // TUI-only command in full (e.g. `/themes`), so Return
        // answers it cleanly on the composer line with the draft kept.
        if slash_command_invocation_on(text, platform)
            .and_then(tui_command_unavailable_message)
            .is_some()
        {
            self.mode = None;
            return;
        }

        let matches = command_matches_for_on(ClientKind::Desktop, platform, query);
        if matches.is_empty() {
            self.mode = None;
            return;
        }
        let trigger = CompletionTrigger {
            query: query.to_owned(),
            replacement,
        };
        let selected = self
            .mode
            .as_ref()
            .filter(|mode| mode.kind == CompletionKind::Commands && mode.trigger == trigger)
            .map_or(0, |mode| mode.selected)
            .min(matches.len().saturating_sub(1));
        self.mode = Some(CompletionMode {
            kind: CompletionKind::Commands,
            navigated: false,
            trigger,
            candidates: matches
                .into_iter()
                .map(CompletionCandidate::Command)
                .collect(),
            selected,
            disabled: Vec::new(),
            stale: Vec::new(),
            message: None,
        });
    }
}

/// The Skill Catalog loaded for the Origin in view and the request made of it, if any.
#[derive(Clone, Debug, Default)]
pub(crate) struct SkillCatalogState {
    loaded: Option<(Origin, SkillCatalogRequest, SkillCatalog)>,
}

impl SkillCatalogState {
    /// Returns the loaded catalog if it matches `origin` and `request`.
    pub(crate) fn get(
        &self,
        origin: &Origin,
        request: &SkillCatalogRequest,
    ) -> Option<&SkillCatalog> {
        self.loaded
            .as_ref()
            .filter(|(loaded_origin, loaded_request, _)| {
                loaded_origin == origin && loaded_request == request
            })
            .map(|(_, _, catalog)| catalog)
    }

    /// Whether a catalog is already loaded for `(origin, request)`.
    pub(crate) fn has(&self, origin: &Origin, request: &SkillCatalogRequest) -> bool {
        self.get(origin, request).is_some()
    }

    /// Stores `catalog` for `(origin, request)`.
    pub(crate) fn store(
        &mut self,
        origin: Origin,
        request: SkillCatalogRequest,
        catalog: SkillCatalog,
    ) {
        self.loaded = Some((origin, request, catalog));
    }

    /// Records a listing failure as an `Unavailable` catalog so `Wants::skills`
    /// stops re-requesting automatically while explicit retry still sees it.
    pub(crate) fn store_failed(
        &mut self,
        origin: Origin,
        request: SkillCatalogRequest,
        error: String,
    ) {
        let catalog = SkillCatalog {
            provider: request.provider.clone(),
            execution_directory: request.execution_directory.clone(),
            skills: Vec::new(),
            capabilities: SkillCatalogCapabilities {
                max_distinct_invocations: None,
                supported_deliveries: Vec::new(),
            },
            status: SkillCatalogStatus::Unavailable { message: error },
        };
        self.store(origin, request, catalog);
    }

    /// Clears the stored catalog, as a run ends.
    pub(crate) fn clear(&mut self) {
        self.loaded = None;
    }

    /// Clears the stored catalog if it belongs to `origin` (e.g. when a Remote
    /// is removed or recovers from unreachable).
    pub(crate) fn clear_origin(&mut self, origin: &Origin) {
        if self
            .loaded
            .as_ref()
            .is_some_and(|(loaded_origin, _, _)| loaded_origin == origin)
        {
            self.loaded = None;
        }
    }

    /// Re-keys the stored catalog across a pushed Remote rename.
    pub(crate) fn rename_origins(&mut self, renames: &shaman_client_model::remotes::RemoteRenames) {
        if let Some((origin, _, _)) = &mut self.loaded {
            renames.apply_origin(origin);
        }
    }
}

/// Whether an Attachment pill in the composer is still uploading, already held
/// by its Server, or failed/abandoned.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AttachmentPillState {
    Uploading {
        paste: PasteId,
    },
    Uploaded {
        attachment_id: AttachmentId,
    },
    /// Upload failed or was abandoned; must never remain in the composer if
    /// resurrected by Undo/Redo.
    Failed,
}

/// Metadata remembered for one inline Attachment pill in the composer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PillAttachment {
    /// Final label (`[Image 1]`) once the Server holds it.
    pub(crate) label: String,
    pub(crate) state: AttachmentPillState,
}

/// Metadata remembered for one inline Collapsed Paste pill in the composer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PillPaste {
    pub(crate) scope: shaman_client_model::text_binding::ReferenceScope,
    pub(crate) label: String,
    pub(crate) text: String,
}

/// Coarse classification of a Rune `Mark::Pill` in the composer, used for
/// styling and secondary-press menus.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PillKind {
    Skill,
    Reference,
    Model,
    AttachmentUploading,
    AttachmentUploaded,
    Paste,
}

/// Maps Rune `Mark::Pill` IDs in the composer back to their Skill Invocation,
/// reference, Attachment, or Collapsed Paste metadata so Undo, Copy/Cut, tray rendering,
/// and editor sync preserve exact identity across edits.
#[derive(Clone, Debug, Default)]
pub(crate) struct ComposerPills {
    next_id: u64,
    skills: HashMap<String, SkillInvocation>,
    references: HashMap<String, ComposerReference>,
    attachments: HashMap<String, PillAttachment>,
    pastes: HashMap<String, PillPaste>,
}

impl ComposerPills {
    /// Drops all remembered pill metadata (used when `hand_draft_over` replaces
    /// the composer with a fresh `TextEdit` whose undo stack is empty). Keeps
    /// `next_id` monotonic so IDs are never reused.
    pub(crate) fn clear(&mut self) {
        self.skills.clear();
        self.references.clear();
        self.attachments.clear();
        self.pastes.clear();
    }

    /// Allocates a unique pill ID for `skill` and remembers its metadata.
    pub(crate) fn register_skill(&mut self, skill: &SkillDescriptor) -> String {
        self.next_id += 1;
        let id = format!("{SKILL_PILL_PREFIX}{}", self.next_id);
        self.skills.insert(
            id.clone(),
            SkillInvocation {
                skill_id: skill.id.clone(),
                name: skill.name.clone(),
                scope: skill.scope.clone(),
                span: TextSpan::from(0..0),
            },
        );
        id
    }

    /// Allocates a unique pill ID for an existing `SkillInvocation` (used when
    /// handing a draft over from the model into Rune's editor).
    pub(crate) fn register_invocation(&mut self, invocation: &SkillInvocation) -> String {
        self.next_id += 1;
        let id = format!("{SKILL_PILL_PREFIX}{}", self.next_id);
        self.skills.insert(id.clone(), invocation.clone());
        id
    }

    pub(crate) fn register_reference(&mut self, target: ComposerReference) -> String {
        self.next_id += 1;
        let id = format!("reference:{}", self.next_id);
        self.references.insert(id.clone(), target);
        id
    }

    pub(crate) fn reference(&self, id: &str) -> Option<&ComposerReference> {
        self.references.get(id)
    }

    /// Allocates a unique pill ID for an Attachment whose upload is in flight.
    pub(crate) fn register_uploading_attachment(
        &mut self,
        paste: PasteId,
        label: String,
    ) -> String {
        self.next_id += 1;
        let id = format!("{ATTACHMENT_PILL_PREFIX}{}", self.next_id);
        self.attachments.insert(
            id.clone(),
            PillAttachment {
                label,
                state: AttachmentPillState::Uploading { paste },
            },
        );
        id
    }

    /// Allocates a unique pill ID for an uploaded Attachment already held by
    /// its Server.
    pub(crate) fn register_uploaded_attachment(
        &mut self,
        attachment_id: AttachmentId,
        label: String,
    ) -> String {
        self.next_id += 1;
        let id = format!("{ATTACHMENT_PILL_PREFIX}{}", self.next_id);
        self.attachments.insert(
            id.clone(),
            PillAttachment {
                label,
                state: AttachmentPillState::Uploaded { attachment_id },
            },
        );
        id
    }

    /// Promotes the pill tracking `paste` from uploading to held under
    /// `attachment_id`, returning `(pill_id, final_label)` if present.
    pub(crate) fn mark_attachment_uploaded(
        &mut self,
        paste: PasteId,
        attachment_id: AttachmentId,
    ) -> Option<(String, String)> {
        let (id, entry) = self.attachments.iter_mut().find(|(_, entry)| {
            matches!(entry.state, AttachmentPillState::Uploading { paste: p } if p == paste)
        })?;
        entry.state = AttachmentPillState::Uploaded { attachment_id };
        Some((id.clone(), entry.label.clone()))
    }

    /// Marks the pill tracking `paste` as failed/abandoned so it can never be
    /// resurrected as a live uploading pill by Undo/Redo, returning its pill ID
    /// if present.
    pub(crate) fn mark_attachment_failed(&mut self, paste: PasteId) -> Option<String> {
        let (id, entry) = self.attachments.iter_mut().find(|(_, entry)| {
            matches!(entry.state, AttachmentPillState::Uploading { paste: p } if p == paste)
        })?;
        entry.state = AttachmentPillState::Failed;
        Some(id.clone())
    }

    /// Allocates a unique pill ID for a Collapsed Paste and remembers its label
    /// and expanded text.
    pub(crate) fn register_paste(
        &mut self,
        label: String,
        text: String,
        scope: shaman_client_model::text_binding::ReferenceScope,
    ) -> String {
        self.next_id += 1;
        let id = format!("{PASTE_PILL_PREFIX}{}", self.next_id);
        self.pastes
            .insert(id.clone(), PillPaste { label, text, scope });
        id
    }

    /// Returns the `SkillInvocation` for pill `id` placed at `span`, if `id`
    /// belongs to a Skill Invocation pill.
    pub(crate) fn skill_invocation_at(
        &self,
        id: &str,
        span: Range<usize>,
    ) -> Option<SkillInvocation> {
        let base = self.skills.get(id)?;
        Some(SkillInvocation {
            skill_id: base.skill_id.clone(),
            name: base.name.clone(),
            scope: base.scope.clone(),
            span: TextSpan::from(span),
        })
    }

    /// Returns the Attachment metadata for pill `id`, if it is an Attachment.
    pub(crate) fn attachment(&self, id: &str) -> Option<&PillAttachment> {
        self.attachments.get(id)
    }

    /// Returns the Collapsed Paste metadata for pill `id`, if it is one.
    pub(crate) fn paste(&self, id: &str) -> Option<&PillPaste> {
        self.pastes.get(id)
    }

    /// Returns the pill kind for `id`, if known.
    pub(crate) fn kind_of(&self, id: &str) -> Option<PillKind> {
        if id.starts_with(MODEL_PILL_PREFIX) {
            Some(PillKind::Model)
        } else if self.skills.contains_key(id) {
            Some(PillKind::Skill)
        } else if self.references.contains_key(id) {
            Some(PillKind::Reference)
        } else if let Some(attachment) = self.attachments.get(id) {
            match attachment.state {
                AttachmentPillState::Uploading { .. } => Some(PillKind::AttachmentUploading),
                AttachmentPillState::Uploaded { .. } => Some(PillKind::AttachmentUploaded),
                AttachmentPillState::Failed => None,
            }
        } else if self.pastes.contains_key(id) {
            Some(PillKind::Paste)
        } else {
            None
        }
    }

    /// Builds Rune `MarkRange`s for every reference, explicit Skill Invocation, uploaded
    /// Attachment, Collapsed Paste, and still-uploading Attachment placeholder
    /// in `draft`, registering each in this table.
    pub(crate) fn marks_for_draft(
        &mut self,
        draft: &shaman_client_model::draft::Draft,
        pending_uploads: &[(PasteId, String, String)],
    ) -> Vec<MarkRange> {
        let mut marks = Vec::new();
        for binding in draft.bindings().recognized_in(draft.text()) {
            match &binding.kind {
                BindingKind::Skill(skill) if !skill.is_inferred() => {
                    let invocation = skill.invocation(&binding.span);
                    let pill_id = self.register_invocation(&invocation);
                    marks.push(MarkRange {
                        start: binding.span.start,
                        end: binding.span.end,
                        mark: Mark::Pill(pill_id),
                    });
                }
                BindingKind::Reference(target) => {
                    marks.push(MarkRange {
                        start: binding.span.start,
                        end: binding.span.end,
                        mark: Mark::Pill(self.register_reference(target.clone())),
                    });
                }
                BindingKind::Attachment(attachment) => {
                    let pill_id = self.register_uploaded_attachment(
                        attachment.attachment_id().clone(),
                        attachment.label().to_owned(),
                    );
                    marks.push(MarkRange {
                        start: binding.span.start,
                        end: binding.span.end,
                        mark: Mark::Pill(pill_id),
                    });
                }
                BindingKind::Paste(paste) => {
                    let pill_id = self.register_paste(
                        paste.label().to_owned(),
                        paste.text().to_owned(),
                        paste.scope().clone(),
                    );
                    marks.push(MarkRange {
                        start: binding.span.start,
                        end: binding.span.end,
                        mark: Mark::Pill(pill_id),
                    });
                }
                BindingKind::ModelMention => marks.push(model_mark(&binding.span)),
                BindingKind::Skill(_) => {}
            }
        }
        let text = draft.text();
        for (paste, uploading_label, final_label) in pending_uploads {
            let mut search_from = 0;
            while let Some(rel) = text
                .get(search_from..)
                .and_then(|s| s.find(uploading_label))
            {
                let start = search_from + rel;
                let end = start + uploading_label.len();
                let overlaps = marks.iter().any(|m| m.start < end && start < m.end);
                if !overlaps {
                    let pill_id = self.register_uploading_attachment(*paste, final_label.clone());
                    marks.push(MarkRange {
                        start,
                        end,
                        mark: Mark::Pill(pill_id),
                    });
                    break;
                }
                search_from = end;
            }
        }
        marks.sort_by_key(|m| m.start);
        marks
    }
}

/// Scrolls the completion listbox so the active candidate row stands in view.
///
/// Workaround over Rune at rev `07bf8c5`: companion to dropping
/// `El::reveal_selected(true)` in [`panel`] (because `reveal_selected` only
/// suppresses auto-scroll on `Action::Hover`, not `Action::PointerMove`); goes
/// away together with that workaround.
pub(crate) fn reveal_active(window: &Window, tx: &mut Tx) {
    if let Some(key) = window.composer_completion.active_row_key() {
        tx.scroll_into_view_in(COMPLETION_LIST_KEY, key);
    }
}

/// Draws the zero-height holder directly above `composer-box`, carrying the
/// completion list panel when open so nothing on screen moves as it opens.
pub(crate) fn holder(window: &Window, kit: &Kit) -> El {
    let mut slot = el().key(COMPLETION_HOLDER_KEY).w_full().min_w(0.0).h(0.0);
    if let Some(mode) = window.composer_completion.mode() {
        slot = slot.child(panel(window, mode, kit));
    }
    slot
}

/// Geometry and ARIA set position shared by completion rows.
#[derive(Clone, Copy)]
struct RowLayout {
    position: usize,
    total: usize,
    height: f32,
    radius: f32,
}

/// The completion list panel: flush above `composer-box`, exact same width,
/// bottom corners squared, fading in in place, clamped below the band in a
/// short window.
fn panel(window: &Window, mode: &CompletionMode, kit: &Kit) -> El {
    let c = &kit.c;
    // Workaround over Rune at rev `07bf8c5`: `rune_kit::PopupList::build_list`
    // marks disabled items `.disabled(true)` rather than `.aria_disabled(true)`
    // and provides no slot for an attached status footer strip beneath the
    // listbox, whereas E4/E16 require stale/limit-reached Skill rows announced
    // via `aria_disabled` and a status footer row inside the same box head.
    // Building the virtualized list directly over `PopupRowMetrics`,
    // `fit_scroll`, and `scroll_bar` goes away once `PopupList` supports
    // `aria_disabled` option rows and an optional footer strip.
    let row_m = kit
        .metrics
        .popup_row
        .unwrap_or_else(|| PopupRowMetrics::kit(kit));
    let row_h = row_m.height;
    let row_r = row_m.radius;

    let list_label = match mode.kind {
        CompletionKind::Commands => "Slash commands",
        CompletionKind::Models => "Models",
        CompletionKind::Skills => "Skills",
        CompletionKind::References => "Issues and pull requests",
    };

    let row_count = mode.row_count();
    let has_message = mode.message.is_some();
    let message_h = if has_message { row_h } else { 0.0 };

    // Workaround over Rune at rev `07bf8c5`: `El::anchored_fit` positions a
    // floating popup relative to an anchor key and may flip below it, without
    // matching the anchor's width or letting the two join flush along a squared
    // border seam in-tree. Measuring `composer-box`'s top Y via `.on_layout` to
    // clamp this zero-height `.pin(...)` holder's height below `BAND` goes away
    // once `El::anchored_fit` supports matching an anchor's width, constraining
    // placement to one side without flipping below, and joining flush against
    // the anchor's edge.
    let available_panel_h = if window.composer_box_top > TOP_CLEARANCE {
        (window.composer_box_top - TOP_CLEARANCE).max(row_h + LIST_PAD * 2.0 + message_h)
    } else {
        (window.viewport[1] - BAND - 120.0).max(row_h + LIST_PAD * 2.0 + message_h)
    };
    let max_natural_list_h = COMPLETION_ROWS as f32 * row_h;
    let available_list_h = (available_panel_h - LIST_PAD * 2.0 - message_h)
        .min(max_natural_list_h)
        .max(row_h);

    let mut content = col()
        .key(COMPLETION_PANEL_KEY)
        .w_full()
        .min_w(0.0)
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .corners([10.0, 10.0, 0.0, 0.0])
        .fill(c.layer_01)
        .border_sides([1.0, 1.0, 0.0, 1.0], c.border_base)
        .transition(Transition::opacity())
        .enter_in_instant()
        .preserve_focus_on_press(true);

    if row_count > 0 {
        // Workaround over Rune at rev `07bf8c5`: rows use `on_pointer_move_local`
        // rather than `on_hover` so a stationary pointer never steals selection
        // when the list opens or refilters, and Rune's `El::reveal_selected(true)`
        // only suppresses auto-scroll on `Action::Hover`, not `Action::PointerMove`.
        // Keyboard and edit paths reveal the active row explicitly via
        // `Tx::scroll_into_view_in` instead; goes away once Rune suppresses
        // `reveal_selected` on pointer-motion selection (or distinguishes
        // pointer-moved hover from layout-induced hover).
        let (keyed, row_kit) = (Rc::new(mode.clone()), kit.clone());
        let listed = Rc::clone(&keyed);
        let virtual_rows = col()
            .key("composer-completion-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                row_count,
                row_h,
                move |_: &Window, index| Cow::Owned(keyed.row_key(index)),
                move |window: &Window, index| {
                    let layout = RowLayout {
                        position: index + 1,
                        total: row_count,
                        height: row_h,
                        radius: row_r,
                    };
                    list_row(window, &listed, index, layout, &row_kit)
                },
            );

        let natural_list_h = row_count as f32 * row_h;
        let viewport_h = natural_list_h.min(available_list_h);
        let viewport = fit_scroll(virtual_rows)
            .key(COMPLETION_LIST_KEY)
            .role("listbox")
            .label(list_label)
            .h(viewport_h)
            .min_h(row_h.min(natural_list_h))
            .clip_soft(0.0);
        let scrolled = rune_kit::scroll_bar(
            kit,
            "composer-completion-scroll",
            COMPLETION_LIST_KEY,
            viewport,
        )
        .w_full()
        .shrink()
        .min_h(0.0);

        content = content.child(
            col()
                .w_full()
                .padding(LIST_PAD)
                .shrink()
                .min_h(0.0)
                .instant_changes()
                .child(scrolled),
        );
    }

    if let Some(message) = &mode.message {
        let mut footer = row()
            .key(COMPLETION_MESSAGE_KEY)
            .role("status")
            .w_full()
            .min_w(0.0)
            .h(row_h)
            .px(12.0)
            .center_y()
            .child(
                text(message.clone())
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .truncate()
                    .min_w(0.0),
            );
        if row_count > 0 {
            footer = footer.border_sides([1.0, 0.0, 0.0, 0.0], c.border_base);
        }
        content = content.child(footer);
    }

    content
}

/// Draws row `index` of the list `mode` holds.
fn list_row(
    window: &Window,
    mode: &CompletionMode,
    index: usize,
    layout: RowLayout,
    kit: &Kit,
) -> El {
    let is_active = index == mode.selected;
    match mode.candidates.get(index) {
        Some(CompletionCandidate::Command(id)) => {
            command_row(window, *id, index, is_active, layout, kit)
        }
        Some(CompletionCandidate::Reference(target)) => {
            reference_row(target, index, is_active, layout, kit)
        }
        Some(CompletionCandidate::Model(item)) => model_row(item, index, is_active, layout, kit),
        Some(CompletionCandidate::Skill(skill)) => skill_row(
            skill,
            SkillRowKind::Offered { index, is_active },
            layout,
            kit,
        ),
        None => mode
            .passive_skill(index)
            .map_or_else(el, |(skill, kind)| skill_row(skill, kind, layout, kit)),
    }
}

/// Binds pointer selection and activation for a selectable completion row.
///
/// Workaround over Rune at rev `07bf8c5`: `El::on_hover` fires on frame builds
/// whenever rows mount or shift under a stationary pointer, stealing selection
/// from the top match. `on_pointer_move_local` fires only on actual pointer
/// motion; goes away once Rune distinguishes pointer-moved hover from
/// layout-induced hover.
fn bind_candidate_row(item: El, index: usize) -> El {
    item.on_pointer_move_local(move |window: &mut Window, _, tx: &mut Tx| {
        if !window.composer_completion.select_index(index) {
            tx.live_only();
        }
    })
    .on_press(move |window: &mut Window, tx: &mut Tx| {
        window.composer_completion.select_index(index);
        window.accept_completion(tx);
    })
}

fn model_row_key(item: &MentionCandidate) -> String {
    format!("composer-completion-{}", item.reference())
}

fn model_row(
    item: &MentionCandidate,
    index: usize,
    is_active: bool,
    layout: RowLayout,
    kit: &Kit,
) -> El {
    let title = item.title();
    let detail = item.detail();
    let mut el = row()
        .key(model_row_key(item))
        .role("option")
        .label(title.clone())
        .description(detail.clone())
        .position_in_set(layout.position, layout.total)
        .focus_selected(is_active)
        .w_full()
        .h(layout.height)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(layout.radius)
        .cursor(Cursor::Pointer)
        .preserve_focus_on_press(true)
        .children(
            item.provider_glyph
                .map(|glyph| crate::icons::glyph(glyph, 12.0, kit.c.icon_muted)),
        )
        .child(
            text(title)
                .font(kit.ty.ui_compact)
                .color(kit.c.text_base)
                .min_w(0.0)
                .shrink()
                .truncate()
                .a11y_hidden(),
        )
        .child(
            text(detail)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .grow(1.0)
                .shrink()
                .truncate()
                .min_w(0.0)
                .a11y_hidden(),
        );
    if is_active {
        el = el.fill(kit.c.hover);
    }
    bind_candidate_row(el, index)
}

fn command_row(
    window: &Window,
    id: SemanticCommandId,
    index: usize,
    is_active: bool,
    layout: RowLayout,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let desc = descriptor(id);
    let slash_name = desc.slash.map_or("", |slash| slash.name);
    let written = format!("/{slash_name}");
    let title = window
        .model
        .command_title(id, ClientKind::Desktop, window.pane_visibility());

    let mut item = row()
        .key(command_row_key(id))
        .role("option")
        .label(format!("{written} {title}"))
        .description(desc.description)
        .position_in_set(layout.position, layout.total)
        .focus_selected(is_active)
        .w_full()
        .h(layout.height)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(layout.radius)
        .cursor(Cursor::Pointer)
        .preserve_focus_on_press(true);
    if is_active {
        item = item.fill(c.hover);
    }
    item = item
        .child(
            text(written)
                .font(kit.ty.ui_compact)
                .color(c.text_base)
                .nowrap()
                .a11y_hidden(),
        )
        .child(
            text(title)
                .font(kit.ty.small)
                .color(c.text_muted)
                .grow(1.0)
                .shrink()
                .truncate()
                .min_w(0.0)
                .a11y_hidden(),
        );
    if let Some(chord) = command_label(window.platform, id) {
        item = item.child(
            text(chord)
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap()
                .a11y_hidden(),
        );
    }
    bind_candidate_row(item, index)
}

fn reference_row_key(target: &ComposerReference) -> String {
    format!("composer-completion-reference-{}", target.display_key)
}

fn reference_row(
    target: &ComposerReference,
    index: usize,
    is_active: bool,
    layout: RowLayout,
    kit: &Kit,
) -> El {
    use shaman_client_model::issues::plain::one_line;
    let title = one_line(target.title.as_deref().unwrap_or_default());
    let state = one_line(target.state.as_deref().unwrap_or_default());
    let kind = target.kind();
    let number = target.display_key.clone();
    let mut item = row()
        .key(reference_row_key(target))
        .role("option")
        .label(format!("{kind} {number}, {title}, {state}"))
        .position_in_set(layout.position, layout.total)
        .focus_selected(is_active)
        .w_full()
        .h(layout.height)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(layout.radius)
        .cursor(Cursor::Pointer)
        .preserve_focus_on_press(true)
        .child(
            rune::icon(super::reference_icon(target), 14.0)
                .color(kit.c.icon_base)
                .a11y_hidden(),
        )
        .child(
            text(number)
                .font(kit.ty.ui_compact)
                .color(kit.c.text_base)
                .nowrap()
                .a11y_hidden(),
        )
        .child(
            text(title)
                .font(kit.ty.small)
                .color(kit.c.text_base)
                .grow(1.0)
                .shrink()
                .truncate()
                .min_w(0.0)
                .a11y_hidden(),
        )
        .child(
            text(state)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .nowrap()
                .a11y_hidden(),
        );
    if is_active {
        item = item.fill(kit.c.hover);
    }
    bind_candidate_row(item, index)
}

enum SkillRowKind {
    Offered { index: usize, is_active: bool },
    Disabled,
    Stale,
}

fn skill_row(skill: &SkillDescriptor, kind: SkillRowKind, layout: RowLayout, kit: &Kit) -> El {
    let c = &kit.c;
    let written = format!("${}", skill.name);
    let (is_active, dimmed, tag) = match kind {
        SkillRowKind::Offered { is_active, .. } => (is_active, false, None),
        SkillRowKind::Disabled => (false, true, Some("limit reached")),
        SkillRowKind::Stale => (false, true, Some("stale")),
    };
    let name_color = if dimmed { c.text_muted } else { c.text_base };
    let desc_color = if dimmed { c.text_faint } else { c.text_muted };

    let mut spoken = written.clone();
    if let Some(scope) = &skill.scope {
        spoken.push_str(", ");
        spoken.push_str(scope);
    }
    let a11y_desc = match (skill.description.is_empty(), tag) {
        (false, Some(tag)) => format!("{} ({tag})", skill.description),
        (false, None) => skill.description.clone(),
        (true, Some(tag)) => tag.to_owned(),
        (true, None) => String::new(),
    };

    let mut item = row()
        .key(skill_row_key(&skill.id))
        .role("option")
        .label(spoken)
        .position_in_set(layout.position, layout.total)
        .focus_selected(is_active)
        .w_full()
        .h(layout.height)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(layout.radius)
        .preserve_focus_on_press(true);
    if !a11y_desc.is_empty() {
        item = item.description(a11y_desc);
    }
    if is_active {
        item = item.fill(c.hover);
    }
    if dimmed {
        item = item.aria_disabled(true);
    }

    item = item.child(
        text(written)
            .font(kit.ty.ui_compact)
            .color(name_color)
            .nowrap()
            .a11y_hidden(),
    );
    if let Some(scope) = &skill.scope {
        item = item.child(
            text(scope.clone())
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap()
                .a11y_hidden(),
        );
    }
    item = item.child(
        text(skill.description.clone())
            .font(kit.ty.small)
            .color(desc_color)
            .grow(1.0)
            .shrink()
            .truncate()
            .min_w(0.0)
            .a11y_hidden(),
    );
    if let Some(tag) = tag {
        item = item.child(
            text(tag)
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap()
                .a11y_hidden(),
        );
    }

    match kind {
        SkillRowKind::Offered { index, .. } => {
            bind_candidate_row(item.cursor(Cursor::Pointer), index)
        }
        SkillRowKind::Disabled | SkillRowKind::Stale => item.on_press(|_: &mut Window| {}),
    }
}

impl Window {
    /// The Skill Catalog request for the Session or Landing currently in view,
    /// or `None` while an open Session is still loading or the Landing still
    /// waits on its Server to say where it stands.
    pub(crate) fn skill_catalog_request(&self) -> Option<SkillCatalogRequest> {
        if self.model.open().is_loading() {
            return None;
        }
        if self.model.landing_is_resolving() {
            return None;
        }
        let shaman_client_model::client::AgentInView::Selected(selection) =
            self.model.agent_in_view()
        else {
            return None;
        };
        let execution_directory = self
            .model
            .open()
            .snapshot()
            .map(|snapshot| snapshot.session.execution_directory.path.clone())
            .or_else(|| {
                self.model
                    .landing()
                    .execution_directory()
                    .map(std::path::Path::to_path_buf)
            })?;
        Some(SkillCatalogRequest {
            provider: selection.provider.clone(),
            execution_directory: shaman_protocol::ExecutionDirectory {
                path: execution_directory,
            },
        })
    }

    /// Whether the Skill Catalog for `request` on the Server in view is
    /// already loaded.
    pub(crate) fn has_skill_catalog_for(&self, request: &SkillCatalogRequest) -> bool {
        self.skill_catalog.has(self.model.open_origin(), request)
    }

    /// The loaded Skill Catalog for the Session or Landing in view, if any.
    pub(crate) fn current_skill_catalog(&self) -> Option<&SkillCatalog> {
        let request = self.skill_catalog_request()?;
        self.skill_catalog.get(self.model.open_origin(), &request)
    }

    /// Returns a refresh request if the current Skill Catalog is stale or
    /// unavailable and Skill completion is currently open.
    pub(crate) fn skill_catalog_retry_request(&self) -> Option<SkillCatalogRequest> {
        if !self.composer_completion.is_skill_completion() {
            return None;
        }
        self.failed_skill_catalog_request()
    }

    /// Returns a refresh request if the draft carries Skills across a Move and
    /// the destination Skill Catalog failed to load.
    pub(crate) fn carried_skills_retry_request(&self) -> Option<SkillCatalogRequest> {
        let key = self.model.draft_in_view();
        if !self
            .model
            .drafts()
            .get(&key)
            .is_some_and(|draft| draft.has_carried_skills())
        {
            return None;
        }
        self.failed_skill_catalog_request()
    }

    fn failed_skill_catalog_request(&self) -> Option<SkillCatalogRequest> {
        matches!(
            self.current_skill_catalog()?.status,
            SkillCatalogStatus::Stale { .. } | SkillCatalogStatus::Unavailable { .. }
        )
        .then(|| self.skill_catalog_request())
        .flatten()
    }

    /// Stores a pushed `SkillCatalogUpdated` event from `origin` if it matches
    /// the active view.
    pub(crate) fn take_skill_catalog_updated(&mut self, origin: Origin, catalog: &SkillCatalog) {
        let request = SkillCatalogRequest {
            provider: catalog.provider.clone(),
            execution_directory: catalog.execution_directory.clone(),
        };
        self.load_skill_catalog(origin, request, catalog.clone());
    }

    /// Builds a runtime ask to refresh the Skill Catalog for `request` on the
    /// Server in view.
    pub(crate) fn refresh_skills_ask(&self, request: SkillCatalogRequest) -> crate::run::Ask {
        crate::run::Ask::Runtime(shaman_client_runtime::RuntimeRequest::RefreshSkills {
            origin: self.model.open_origin().clone(),
            request,
        })
    }

    /// Forward searches queued by the model on local edits and selection changes.
    /// Server events already carry outstanding work in their own reply.
    pub(crate) fn request_completions(&mut self, was_skill_completion: bool) {
        if self.composer_completion.mode.as_ref().is_some_and(|mode| {
            mode.kind == CompletionKind::References && mode.candidates.is_empty()
        }) {
            self.reply(Vec::new());
        } else if !was_skill_completion && let Some(request) = self.skill_catalog_retry_request() {
            self.reply(vec![self.refresh_skills_ask(request)]);
        }
    }

    /// Reacts to a runtime caret or selection move in the composer field
    /// (`El::on_input_selection`) without per-frame polling.
    pub(crate) fn composer_selection_changed(&mut self) {
        let was_skill_completion = self.composer_completion.is_skill_completion();
        self.sync_composer_completion_only();
        self.request_completions(was_skill_completion);
    }

    /// Stores a freshly arrived Skill Catalog if it matches the current view,
    /// resolves the draft's Skills against it, and updates the completion list.
    pub(crate) fn load_skill_catalog(
        &mut self,
        origin: Origin,
        request: SkillCatalogRequest,
        catalog: SkillCatalog,
    ) {
        if origin == *self.model.open_origin()
            && self.skill_catalog_request().as_ref() == Some(&request)
        {
            self.skill_catalog.store(origin, request, catalog);
            self.sync_composer_skills_and_completion();
        }
    }

    /// Records a failed Skill Catalog listing for the current view and updates
    /// completion status.
    pub(crate) fn fail_skill_catalog(
        &mut self,
        origin: Origin,
        request: SkillCatalogRequest,
        error: String,
    ) {
        if origin == *self.model.open_origin()
            && self.skill_catalog_request().as_ref() == Some(&request)
        {
            self.skill_catalog.store_failed(origin, request, error);
            self.sync_composer_skills_and_completion();
        }
    }

    /// Resolves the active draft's Skill Invocations against the current Skill
    /// Catalog and synchronizes the completion list with the composer's caret.
    pub(crate) fn sync_composer_skills_and_completion(&mut self) {
        let key = self.model.draft_in_view();
        if let Some(directory) = self
            .model
            .open()
            .snapshot()
            .map(|snapshot| snapshot.session.execution_directory.path.clone())
        {
            self.model
                .drafts_mut()
                .draft_mut(key.clone())
                .note_session_directory(&directory);
        }
        let catalog = self.current_skill_catalog().cloned();
        let issue_said = self
            .model
            .drafts()
            .get(&key)
            .and_then(|draft| draft.skill_issue())
            .map(str::to_owned);
        self.model
            .drafts_mut()
            .draft_mut(key.clone())
            .resolve_skills(catalog.as_ref());
        if issue_said.is_some() && self.model.composer_line() == issue_said.as_deref() {
            let next_issue = self
                .model
                .drafts()
                .get(&key)
                .and_then(|draft| draft.skill_issue())
                .map(str::to_owned);
            match next_issue {
                Some(message) => self.model.say(message),
                None => self.model.clear_composer_line(),
            }
        }
        self.sync_composer_completion_only();
    }

    /// Synchronizes the completion list from the composer's current text,
    /// caret, pill spans, catalog, and bound Skills without re-running full
    /// draft resolution.
    pub(crate) fn sync_composer_completion_only(&mut self) {
        let key = self.model.draft_in_view();
        let catalog = self.current_skill_catalog().cloned();
        let bound_skills = self
            .model
            .drafts()
            .get(&key)
            .map_or_else(HashSet::new, |draft| draft.valid_skill_ids());
        let pill_ranges: Vec<Range<usize>> =
            self.composer.pills().map(|(range, _)| range).collect();
        self.model.prepare_reference_scope();
        // A session change lands before its editor is swapped. Never send the
        // previous draft's partial query to the newly selected workspace.
        if self.composing.as_ref() == Some(&key)
            && self.model.drafts().text(&key) == self.composer.text
            && self.composer.anchor == self.composer.focus
            && let Some((query, range)) =
                reference_trigger(&self.composer.text, self.composer.focus)
            && !pill_ranges
                .iter()
                .any(|pill| pill.start < range.end && range.start < pill.end)
        {
            self.composer_completion
                .sync_references(query, range, &mut self.model);
            return;
        }
        if self.composer.anchor == self.composer.focus
            && self.composer_completion.sync_model(
                &self.model,
                &self.composer.text,
                self.composer.focus,
            )
        {
            return;
        }
        self.composer_completion.sync(
            &self.composer.text,
            (self.composer.anchor, self.composer.focus),
            &pill_ranges,
            catalog.as_ref(),
            &bound_skills,
            crate::chords::chord_platform(self.platform),
        );
    }

    /// Dismisses the open completion list, keeping it shut while the caret
    /// stays in its token.
    pub(crate) fn dismiss_completion(&mut self) {
        self.composer_completion.dismiss_active();
    }

    /// Runs a Slash Command or inserts one atomic pill and a space in a single undo step.
    pub(crate) fn accept_completion(&mut self, tx: &mut Tx) -> bool {
        let Some(confirmation) = self.composer_completion.selected_confirmation() else {
            return false;
        };
        let (replacement, pill_id, written) = match confirmation {
            CompletionConfirmation::InvokeCommand(command) => {
                self.composer_completion.dismiss_active();
                self.execute_slash_command(command, None, tx);
                return true;
            }
            CompletionConfirmation::InsertReference {
                replacement,
                target,
            } => {
                let written = self.model.reference_label(&target);
                (
                    replacement,
                    self.composer_pills.register_reference(target),
                    written,
                )
            }
            CompletionConfirmation::InsertModel {
                replacement,
                reference,
            } => {
                let pill_id = model_pill_id(replacement.start);
                (replacement, pill_id, reference)
            }
            CompletionConfirmation::InsertSkill { replacement, skill } => {
                let written = format!("${}", skill.name);
                (
                    replacement,
                    self.composer_pills.register_skill(&skill),
                    written,
                )
            }
        };
        self.composer.undo_group(|edit| {
            edit.replace_with_pill(replacement, pill_id, &written);
            edit.insert(" ");
        });
        self.composer_completion.reset();
        self.composed();
        true
    }
}
