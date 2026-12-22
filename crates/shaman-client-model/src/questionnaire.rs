//! Client-local Questionnaire panel state, Question drafts, and the shared
//! words used by a Questionnaire's panel and Transcript row (ADR-0084).

use std::collections::HashMap;

use shaman_protocol::{
    Activity, Answer, Author, Outlook, Question, QuestionAnswer, Questionnaire, QuestionnaireId,
    QuestionnaireOutcome, QuestionnaireSubmission, SessionReference, SessionSnapshot, TurnStatus,
};

use crate::remotes::RemoteRenames;

/// Written freeform text for a [`Question`] whose [`Debug`] formatting is
/// always redacted so secret answers never appear in logs or diagnostic output.
#[derive(Clone, Default, Eq, PartialEq)]
pub struct QuestionText(String);

impl QuestionText {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    pub fn into_inner(self) -> String {
        self.0
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for QuestionText {
    fn from(text: String) -> Self {
        Self(text)
    }
}

impl From<&str> for QuestionText {
    fn from(text: &str) -> Self {
        Self(text.to_owned())
    }
}

impl std::fmt::Debug for QuestionText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("QuestionText(<redacted>)")
    }
}

/// Client-local staged draft for a single [`Question`].
#[derive(Clone, Default, Eq, PartialEq)]
pub struct QuestionDraft {
    cursor: usize,
    choices: Vec<String>,
    text: String,
    error: Option<String>,
}

// Secret answers must never appear in diagnostic formatting.
impl std::fmt::Debug for QuestionDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("QuestionDraft(<redacted>)")
    }
}

impl QuestionDraft {
    /// Highlighted choice index (`0..question.choices.len()`).
    pub const fn cursor(&self) -> usize {
        self.cursor
    }

    /// Selected choice IDs in selection order.
    pub fn choices(&self) -> &[String] {
        &self.choices
    }

    /// Whether `choice_id` is currently selected.
    pub fn is_selected(&self, choice_id: &str) -> bool {
        self.choices.iter().any(|id| id == choice_id)
    }

    /// Current freeform written answer text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Validation error currently shown on this Question, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The protocol [`QuestionAnswer`] represented by this staged draft.
    pub fn answer(&self) -> QuestionAnswer {
        match (self.choices.is_empty(), self.text.is_empty()) {
            (false, false) => QuestionAnswer::SelectedWithFreeform {
                choices: self.choices.clone(),
                text: self.text.clone(),
            },
            (false, true) => QuestionAnswer::Selected {
                choices: self.choices.clone(),
            },
            (true, false) => QuestionAnswer::Freeform {
                text: self.text.clone(),
            },
            (true, true) => QuestionAnswer::Omitted,
        }
    }
}

/// Client-local staged state for one open [`Questionnaire`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct QuestionnaireDraft {
    questions: Vec<QuestionDraft>,
    current: usize,
    submitting: bool,
    awaiting_confirmation: bool,
    submission_rejected: bool,
}

impl QuestionnaireDraft {
    fn for_questionnaire(questionnaire: &Questionnaire) -> Self {
        Self {
            questions: vec![QuestionDraft::default(); questionnaire.questions.len()],
            ..Self::default()
        }
    }

    /// Index of the Question currently on screen (`0..questions.len()`).
    pub const fn current(&self) -> usize {
        self.current
    }

    /// Whether an Answer or Decline is currently in flight.
    pub const fn is_submitting(&self) -> bool {
        self.submitting
    }

    /// Whether this Client has sent a submission it has not seen confirmed by
    /// an authoritative read.
    pub const fn awaits_confirmation(&self) -> bool {
        self.awaiting_confirmation
    }

    /// Whether the Server previously rejected delivery so the reader may review
    /// and retry.
    pub const fn submission_rejected(&self) -> bool {
        self.submission_rejected
    }

    /// Draft for Question at `index`.
    pub fn question(&self, index: usize) -> Option<&QuestionDraft> {
        self.questions.get(index)
    }

    /// Draft for the Question currently on screen.
    pub fn current_question(&self) -> Option<&QuestionDraft> {
        self.questions.get(self.current)
    }

    /// Full [`Answer`] across every Question in this Questionnaire.
    pub fn answer(&self) -> Answer {
        Answer {
            questions: self.questions.iter().map(QuestionDraft::answer).collect(),
        }
    }

    fn validate_question(&mut self, questionnaire: &Questionnaire, index: usize) -> bool {
        let Some(question) = questionnaire.questions.get(index) else {
            return false;
        };
        let Some(draft) = self.questions.get_mut(index) else {
            return false;
        };
        if question.accepts(&draft.answer()) {
            draft.error = None;
            true
        } else {
            draft.error = Some(format!(
                "Question {} requires a supported answer",
                index + 1
            ));
            self.current = index;
            false
        }
    }
}

/// Client-local state for Questionnaire panels: staged per-Questionnaire drafts
/// (kept across dismissal and Unreachable Remote holds) and whichever
/// Questionnaire is currently visible.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct QuestionnairePanel {
    drafts: HashMap<(SessionReference, QuestionnaireId), QuestionnaireDraft>,
    visible: Option<(SessionReference, QuestionnaireId)>,
}

impl QuestionnairePanel {
    /// Opens `questionnaire` for `session` (reusing any staged draft). Returns
    /// `true` if a different Questionnaire became visible.
    pub fn open(&mut self, session: SessionReference, questionnaire: &Questionnaire) -> bool {
        let key = (session, questionnaire.id);
        self.drafts
            .entry(key.clone())
            .or_insert_with(|| QuestionnaireDraft::for_questionnaire(questionnaire));
        let changed = self.visible.as_ref() != Some(&key);
        self.visible = Some(key);
        changed
    }

    /// Presents `questionnaire` unasked (same draft semantics as [`Self::open`];
    /// a Questionnaire always opens with nothing chosen, and the Client applies
    /// the arming guard).
    pub fn present(&mut self, session: SessionReference, questionnaire: &Questionnaire) -> bool {
        self.open(session, questionnaire)
    }

    /// Hides the panel while keeping any staged drafts so reopening (or a
    /// Remote answering again) restores the reader's in-progress answers.
    pub fn hide(&mut self) {
        self.visible = None;
    }

    /// Whether a Questionnaire panel is open for `session`.
    pub fn is_open(&self, session: Option<&SessionReference>) -> bool {
        self.visible
            .as_ref()
            .is_some_and(|(owner, _)| Some(owner) == session)
    }

    /// The Questionnaire currently shown, if any.
    pub fn id(&self) -> Option<QuestionnaireId> {
        self.visible.as_ref().map(|(_, id)| *id)
    }

    /// The Session owning the currently shown Questionnaire, if any.
    pub fn owner(&self) -> Option<&SessionReference> {
        self.visible.as_ref().map(|(owner, _)| owner)
    }

    /// Staged draft for the currently visible Questionnaire, if any.
    pub fn active_draft(&self) -> Option<&QuestionnaireDraft> {
        self.visible.as_ref().and_then(|key| self.drafts.get(key))
    }

    /// Staged draft for `(session, id)`, even if currently hidden.
    pub fn draft(
        &self,
        session: &SessionReference,
        id: QuestionnaireId,
    ) -> Option<&QuestionnaireDraft> {
        self.drafts.get(&(session.clone(), id))
    }

    /// Whether the visible Questionnaire has a submission in flight awaiting
    /// confirmation.
    pub fn awaits_confirmation(&self) -> bool {
        self.active_draft()
            .is_some_and(QuestionnaireDraft::awaits_confirmation)
    }

    /// Whether the visible Questionnaire is currently submitting.
    pub fn is_submitting(&self) -> bool {
        self.active_draft()
            .is_some_and(QuestionnaireDraft::is_submitting)
    }

    /// Re-keys all staged drafts and visibility when Remotes are renamed.
    pub fn rename_origins(&mut self, renames: &RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        self.drafts = std::mem::take(&mut self.drafts)
            .into_iter()
            .map(|((mut session, id), draft)| {
                renames.apply_reference(&mut session);
                ((session, id), draft)
            })
            .collect();
        if let Some((session, _)) = &mut self.visible {
            renames.apply_reference(session);
        }
    }

    /// Drops drafts and closes the panel if owned by `origin`, returning
    /// whether the visible panel closed.
    pub fn forget_origin(&mut self, origin: &Outlook) -> bool {
        self.drafts
            .retain(|(session, _), _| &session.origin != origin);
        if self
            .visible
            .as_ref()
            .is_some_and(|(session, _)| &session.origin == origin)
        {
            self.visible = None;
            true
        } else {
            false
        }
    }

    /// Drops drafts and hides the panel for `session`.
    pub fn discard_session(&mut self, session: &SessionReference) {
        self.drafts.retain(|(owner, _), _| owner != session);
        if self
            .visible
            .as_ref()
            .is_some_and(|(owner, _)| owner == session)
        {
            self.visible = None;
        }
    }

    /// Reconciles staged drafts and visibility for `session` against a
    /// snapshot from the Session stream.
    pub fn reconcile(&mut self, session: &SessionReference, snapshot: &SessionSnapshot) {
        self.drafts
            .retain(|(owner, id), _| owner != session || is_live_in(snapshot, *id));
        for activity in &snapshot.activities {
            let Activity::Questionnaire {
                questionnaire,
                outcome,
                ..
            } = activity
            else {
                continue;
            };
            if let Some(draft) = self.drafts.get_mut(&(session.clone(), questionnaire.id)) {
                if *outcome == QuestionnaireOutcome::SubmissionRejected {
                    draft.awaiting_confirmation = false;
                    draft.submitting = false;
                    draft.submission_rejected = true;
                } else {
                    draft.submitting =
                        draft.awaiting_confirmation || *outcome == QuestionnaireOutcome::Submitting;
                    if outcome.is_answerable() {
                        draft.submission_rejected = false;
                    }
                }
            }
        }
        if self
            .visible
            .as_ref()
            .is_some_and(|(owner, id)| owner == session && !is_live_in(snapshot, *id))
        {
            self.visible = None;
        }
    }

    /// Reconciles an authoritative Session snapshot (attach or full-snapshot
    /// landing): any Questionnaire that the authoritative snapshot reports as
    /// still answerable clears `awaiting_confirmation` and `submitting` so a
    /// previously unconfirmed submission never wedges after reconnecting.
    pub fn reconcile_authoritative_snapshot(
        &mut self,
        session: &SessionReference,
        snapshot: &SessionSnapshot,
    ) {
        self.reconcile(session, snapshot);
        for activity in pending(snapshot) {
            if let Activity::Questionnaire { questionnaire, .. } = activity
                && let Some(draft) = self.drafts.get_mut(&(session.clone(), questionnaire.id))
            {
                draft.awaiting_confirmation = false;
                draft.submitting = false;
            }
        }
    }

    /// Reconciles an authoritative read performed after this Client submitted
    /// an Answer or Decline. Unlike a stream snapshot, an answerable outcome
    /// here conclusively permits a retry.
    pub fn reconcile_submission(
        &mut self,
        session: &SessionReference,
        id: QuestionnaireId,
        snapshot: &SessionSnapshot,
    ) {
        self.reconcile(session, snapshot);
        if is_answerable_in(snapshot, id)
            && let Some(draft) = self.drafts.get_mut(&(session.clone(), id))
        {
            draft.awaiting_confirmation = false;
            draft.submitting = false;
        }
    }

    /// Moves the highlighted choice on the current Question by `delta` (`-1` or `+1`).
    pub fn step_choice(&mut self, questionnaire: &Questionnaire, delta: isize) {
        let Some(panel) = self.active_draft_mut() else {
            return;
        };
        if panel.submitting {
            return;
        }
        let Some(question) = questionnaire.questions.get(panel.current) else {
            return;
        };
        if question.choices.is_empty() {
            return;
        }
        let Some(draft) = panel.questions.get_mut(panel.current) else {
            return;
        };
        let last = question.choices.len().saturating_sub(1);
        draft.cursor = if delta < 0 {
            draft.cursor.saturating_sub(delta.unsigned_abs())
        } else {
            draft.cursor.saturating_add(delta as usize).min(last)
        };
    }

    /// Moves the highlighted choice cursor directly to `index` (e.g. when Tab
    /// focuses a choice).
    pub fn focus_choice(&mut self, questionnaire: &Questionnaire, index: usize) {
        let Some(panel) = self.active_draft_mut() else {
            return;
        };
        let Some(question) = questionnaire.questions.get(panel.current) else {
            return;
        };
        if index >= question.choices.len() {
            return;
        }
        if let Some(draft) = panel.questions.get_mut(panel.current) {
            draft.cursor = index;
        }
    }

    /// Toggles/selects choice `index` (or the current cursor if `None`) on the
    /// current Question.
    pub fn toggle_choice(&mut self, questionnaire: &Questionnaire, index: Option<usize>) {
        let Some(panel) = self.active_draft_mut() else {
            return;
        };
        if panel.submitting {
            return;
        }
        let Some(question) = questionnaire.questions.get(panel.current) else {
            return;
        };
        let Some(draft) = panel.questions.get_mut(panel.current) else {
            return;
        };
        let target = index.unwrap_or(draft.cursor);
        let Some(choice) = question.choices.get(target) else {
            return;
        };
        draft.cursor = target;
        if !question.combine_freeform {
            draft.text.clear();
        }
        if let Some(pos) = draft.choices.iter().position(|id| id == &choice.id) {
            draft.choices.remove(pos);
        } else {
            if !question.multiple {
                draft.choices.clear();
            }
            draft.choices.push(choice.id.clone());
        }
        draft.error = None;
    }

    /// Updates the written freeform answer text for the current Question.
    pub fn set_text(&mut self, questionnaire: &Questionnaire, text: String) {
        let Some(panel) = self.active_draft_mut() else {
            return;
        };
        if panel.submitting {
            return;
        }
        let Some(question) = questionnaire.questions.get(panel.current) else {
            return;
        };
        if !question.freeform {
            return;
        }
        let Some(draft) = panel.questions.get_mut(panel.current) else {
            return;
        };
        if !question.combine_freeform && !text.is_empty() {
            draft.choices.clear();
        }
        draft.text = text;
        draft.error = None;
    }

    /// Omits the current Question (clearing its selection and text) when the
    /// Provider permits leaving it unanswered (`!question.required`). Returns
    /// whether it was omitted.
    pub fn omit_current(&mut self, questionnaire: &Questionnaire) -> bool {
        let Some(panel) = self.active_draft_mut() else {
            return false;
        };
        if panel.submitting {
            return false;
        }
        let Some(question) = questionnaire.questions.get(panel.current) else {
            return false;
        };
        if question.required {
            return false;
        }
        if let Some(draft) = panel.questions.get_mut(panel.current) {
            *draft = QuestionDraft::default();
            return true;
        }
        false
    }

    /// Steps back to the previous Question (`Shift+Return`).
    pub fn back(&mut self) {
        let Some(panel) = self.active_draft_mut() else {
            return;
        };
        if panel.submitting {
            return;
        }
        panel.current = panel.current.saturating_sub(1);
    }

    /// Advances to the next Question on `Return`, or validates every Question
    /// and begins submitting the Answer on the last Question.
    pub fn advance_or_submit(
        &mut self,
        questionnaire: &Questionnaire,
    ) -> Option<(QuestionnaireId, QuestionnaireSubmission)> {
        let id = self.id()?;
        let panel = self.active_draft_mut()?;
        if panel.submitting || questionnaire.questions.is_empty() {
            return None;
        }
        if !panel.validate_question(questionnaire, panel.current) {
            return None;
        }
        if panel.current + 1 < questionnaire.questions.len() {
            panel.current += 1;
            return None;
        }
        for index in 0..questionnaire.questions.len() {
            if !panel.validate_question(questionnaire, index) {
                return None;
            }
        }
        let answer = panel.answer();
        if questionnaire.validate(&answer).is_ok() {
            panel.submitting = true;
            panel.awaiting_confirmation = true;
            Some((id, QuestionnaireSubmission::Answer { answer }))
        } else {
            None
        }
    }

    /// Begins declining the visible Questionnaire (`⌘D` / `Ctrl+D`).
    pub fn begin_decline(&mut self) -> Option<(QuestionnaireId, QuestionnaireSubmission)> {
        let id = self.id()?;
        let panel = self.active_draft_mut()?;
        if panel.submitting {
            return None;
        }
        panel.submitting = true;
        panel.awaiting_confirmation = true;
        Some((id, QuestionnaireSubmission::Decline))
    }

    fn active_draft_mut(&mut self) -> Option<&mut QuestionnaireDraft> {
        let key = self.visible.as_ref()?;
        self.drafts.get_mut(key)
    }
}

/// Every pending, answerable Questionnaire Activity on an active Turn in
/// `snapshot`, in Transcript order.
pub fn pending(snapshot: &SessionSnapshot) -> impl Iterator<Item = &Activity> {
    snapshot.activities.iter().filter(|activity| {
        matches!(
            activity,
            Activity::Questionnaire {
                outcome,
                turn_id,
                ..
            } if outcome.is_answerable()
                && snapshot
                    .turns
                    .iter()
                    .any(|turn| turn.id == *turn_id && turn.status == TurnStatus::Active)
        )
    })
}

/// Whether Questionnaire `id` in `snapshot` is currently answerable on an
/// active Turn.
pub fn is_answerable_in(snapshot: &SessionSnapshot, id: QuestionnaireId) -> bool {
    pending(snapshot).any(|activity| {
        matches!(
            activity,
            Activity::Questionnaire { questionnaire, .. } if questionnaire.id == id
        )
    })
}

/// Whether Questionnaire `id` in `snapshot` is still live (answerable on an
/// active Turn, or `Submitting`).
pub fn is_live_in(snapshot: &SessionSnapshot, id: QuestionnaireId) -> bool {
    snapshot.activities.iter().any(|activity| {
        matches!(
            activity,
            Activity::Questionnaire {
                questionnaire,
                outcome,
                turn_id,
                ..
            } if questionnaire.id == id
                && (*outcome == QuestionnaireOutcome::Submitting
                    || (outcome.is_answerable()
                        && snapshot
                            .turns
                            .iter()
                            .any(|turn| turn.id == *turn_id && turn.status == TurnStatus::Active)))
        )
    })
}

/// Human-readable wording for a single Question's Answer, matching the TUI and
/// never revealing a secret Question's plaintext.
pub fn answer_text(question: &Question, answer: Option<&QuestionAnswer>) -> String {
    let labels = |choices: &[String]| {
        choices
            .iter()
            .map(|id| {
                question
                    .choices
                    .iter()
                    .find(|choice| &choice.id == id)
                    .map_or(id.as_str(), |choice| choice.label.as_str())
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    match answer {
        Some(QuestionAnswer::SecretAnswered) => "Answered (secret)".into(),
        Some(QuestionAnswer::Omitted) | None => "Not answered".into(),
        Some(_) if question.secret => "••••••••".into(),
        Some(QuestionAnswer::Selected { choices }) => labels(choices),
        Some(QuestionAnswer::SelectedWithFreeform { choices, text }) => {
            format!("{}; {}", labels(choices), text)
        }
        Some(QuestionAnswer::Freeform { text }) => text.clone(),
        Some(QuestionAnswer::Unknown) => "Answered".into(),
    }
}

/// Human-readable wording for a [`QuestionnaireOutcome`].
pub const fn outcome_text(outcome: QuestionnaireOutcome) -> &'static str {
    match outcome {
        QuestionnaireOutcome::Pending => "Pending",
        QuestionnaireOutcome::Submitting => "Submitting",
        QuestionnaireOutcome::SubmissionRejected => "Answer not delivered; review and retry",
        QuestionnaireOutcome::Answered => "Answered",
        QuestionnaireOutcome::Declined => "Declined",
        QuestionnaireOutcome::Withdrawn => "Withdrawn",
        QuestionnaireOutcome::TurnEnded => "Turn ended before an answer",
        QuestionnaireOutcome::Unavailable => {
            "Unavailable; previous provider request is no longer live"
        }
        QuestionnaireOutcome::DeliveryUncertain => "Delivery uncertain; answer will not be resent",
        QuestionnaireOutcome::Unknown => "In a state this Shaman does not know",
    }
}

/// Compact one-line summary of what a Questionnaire asked.
pub fn question_summary(questionnaire: &Questionnaire) -> String {
    const MAX_CHARS: usize = 60;
    let Some(first) = questionnaire.questions.first() else {
        return "Question".to_owned();
    };
    let raw = first.text.split('\n').next().unwrap_or_default().trim();
    let base = if raw.is_empty() {
        first.title.as_deref().unwrap_or("Question").trim()
    } else {
        raw
    };
    let mut kept: String = base.chars().take(MAX_CHARS).collect();
    if first.text.contains('\n') || base.chars().count() > MAX_CHARS {
        kept.push('…');
    }
    let rest = questionnaire.questions.len().saturating_sub(1);
    if rest > 0 {
        format!("{kept} (+{rest} more)")
    } else {
        kept
    }
}

/// One-line summary of a Questionnaire row in the Transcript: what was asked
/// and how it was answered (never echoing secret answers in plaintext).
pub fn transcript_row_text(activity: &Activity) -> String {
    let Activity::Questionnaire {
        questionnaire,
        outcome,
        answer,
        ..
    } = activity
    else {
        return String::new();
    };
    let asked = question_summary(questionnaire);
    let how = if *outcome == QuestionnaireOutcome::Answered
        && questionnaire.questions.len() == 1
        && let Some(question) = questionnaire.questions.first()
    {
        answer_text(
            question,
            answer.as_ref().and_then(|value| value.questions.first()),
        )
    } else {
        outcome_text(*outcome).to_owned()
    };
    format!("{asked} · {how}")
}

/// Question and Answer pairs for an expanded Questionnaire Transcript row,
/// respecting secret Questions.
pub fn detail_entries(
    questionnaire: &Questionnaire,
    answer: Option<&Answer>,
) -> Vec<(String, String)> {
    questionnaire
        .questions
        .iter()
        .enumerate()
        .map(|(index, question)| {
            let value = answer.and_then(|value| value.questions.get(index));
            (question.text.clone(), answer_text(question, value))
        })
        .collect()
}

/// Line naming who answered or declined a Questionnaire on the user's behalf.
pub fn author_text(outcome: QuestionnaireOutcome, author: &Author) -> String {
    let verb = match outcome {
        QuestionnaireOutcome::Declined => "Declined",
        _ => "Answered",
    };
    match author {
        Author::Sidekick { title, .. } if title.trim().is_empty() => {
            format!("{verb} by a sidekick")
        }
        Author::Sidekick { title, .. } => format!("{verb} by sidekick · {title}"),
        Author::PeerSidekick { peer, .. } => format!("{verb} by sidekick on {peer}"),
        Author::Unknown => format!("{verb} on your behalf"),
    }
}
