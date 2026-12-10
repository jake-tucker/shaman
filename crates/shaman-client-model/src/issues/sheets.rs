//! What stands over the browser, one at a time, and the few acts every sheet
//! answers to: moving, choosing, typing into the field that takes text,
//! submitting and stepping back out.
//!
//! A sheet that changes the issue holds the ask it made until that ask is
//! answered, and only that answer closes it or says in it why not, so a
//! sheet opened since is never settled by another's.

use std::collections::BTreeSet;

use shaman_protocol::{
    CommentOnIssueRequest, IssueAssigneeCandidate, IssueCandidates, IssueCandidatesRequest,
    IssueCommentAudience, IssueLabel, IssueReactionKind, IssueReactionRequest, IssueScopeRef,
    IssueStateOption, Outlook, SetIssueStateRequest, WorkspaceId,
};

use super::{
    CreateSheet, FilterChoice, InboxFilter, IssueAt, IssueChange, IssueFailure, IssuesBrowser,
    IssuesOutcome, IssuesRequest, IssuesResponse, LinkSheet, Pending, ViewsSheet,
    creating::CreateField, plain, reaction_glyph,
};
use crate::{
    checkouts_and_paths::workspace_name, forge_guidance::MutationGuard, status::StatusRole,
};

/// What is asked before something typed is let go of.
const DISCARD: &str = "What you typed isn't saved. Press Esc again to discard it";

/// The sheet standing over the browser.
#[derive(Clone, Debug, PartialEq)]
pub enum IssuesSheet {
    Views(ViewsSheet),
    Filters(FiltersSheet),
    State(StateSheet),
    /// The labels or assignees the issue is to hold.
    Choices(ChoicesSheet),
    Reactions(ReactionsSheet),
    Comment(CommentSheet),
    Edit(EditSheet),
    Link(LinkSheet),
    Create(Box<CreateSheet>),
}

impl IssuesSheet {
    /// Whether it waits on the ask numbered `id`.
    pub(super) fn awaits(&self, id: u64) -> bool {
        let saving = match self {
            Self::State(sheet) => sheet.saving,
            Self::Choices(sheet) => sheet.saving,
            Self::Reactions(sheet) => sheet.saving,
            Self::Comment(sheet) => sheet.saving,
            Self::Edit(sheet) => sheet.saving,
            Self::Create(sheet) => sheet.filing,
            Self::Views(_) | Self::Filters(_) | Self::Link(_) => None,
        };
        saving == Some(id)
    }

    /// The Server it changes something on, where it is open on one.
    pub(super) fn origin(&self) -> Option<&Outlook> {
        match self {
            Self::State(sheet) => Some(&sheet.at.origin),
            Self::Choices(sheet) => Some(&sheet.origin),
            Self::Reactions(sheet) => Some(&sheet.at.origin),
            Self::Comment(sheet) => Some(&sheet.at.origin),
            Self::Edit(sheet) => Some(&sheet.at.origin),
            Self::Create(sheet) => sheet.target.as_ref().map(|target| &target.origin),
            Self::Link(sheet) => Some(&sheet.at.origin),
            Self::Views(_) | Self::Filters(_) => None,
        }
    }

    /// The issue it is of, where it is one's.
    pub(super) fn at(&self) -> Option<&IssueAt> {
        match self {
            Self::State(sheet) => Some(&sheet.at),
            Self::Choices(sheet) => sheet.at.as_ref(),
            Self::Reactions(sheet) => Some(&sheet.at),
            Self::Comment(sheet) => Some(&sheet.at),
            Self::Edit(sheet) => Some(&sheet.at),
            Self::Link(sheet) => Some(&sheet.at),
            Self::Create(_) | Self::Views(_) | Self::Filters(_) => None,
        }
    }

    /// Whether it holds words typed for what `other` does too: no two issues
    /// being filed are one, so each is kept.
    pub(super) fn is_for_the_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Comment(_), Self::Comment(_)) | (Self::Edit(_), Self::Edit(_)) => {
                self.at() == other.at()
            }
            _ => false,
        }
    }

    /// The ask it waits on, where what is typed in it would be lost were it
    /// closed and the ask then failed.
    pub(super) fn sends(&self) -> Option<u64> {
        match self {
            Self::Comment(sheet) => sheet.saving,
            Self::Edit(sheet) => sheet.saving,
            Self::Create(sheet) => sheet.filing,
            _ => None,
        }
    }

    /// Says why what it asked was not done, what was typed kept.
    pub(super) fn fail(&mut self, why: String) {
        let (saving, failure) = match self {
            Self::State(sheet) => (&mut sheet.saving, &mut sheet.failure),
            Self::Choices(sheet) => (&mut sheet.saving, &mut sheet.failure),
            Self::Reactions(sheet) => (&mut sheet.saving, &mut sheet.failure),
            Self::Comment(sheet) => (&mut sheet.saving, &mut sheet.failure),
            Self::Edit(sheet) => (&mut sheet.saving, &mut sheet.failure),
            Self::Create(sheet) => (&mut sheet.filing, &mut sheet.failure),
            Self::Views(ViewsSheet { failure, .. }) | Self::Link(LinkSheet { failure, .. }) => {
                *failure = Some(why);
                return;
            }
            Self::Filters(_) => return,
        };
        *saving = None;
        *failure = Some(why);
    }
}

/// The states the issue may be moved to.
#[derive(Clone, Debug, PartialEq)]
pub struct StateSheet {
    at: IssueAt,
    pub states: Vec<IssueStateOption>,
    pub cursor: usize,
    saving: Option<u64>,
    pub failure: Option<String>,
}

impl StateSheet {
    /// Offers only `candidates`, one of which must be named, where the
    /// tracker said more than one fits.
    pub(super) fn narrow_to(&mut self, candidates: &[String]) {
        if candidates.is_empty() {
            return;
        }
        self.states = candidates
            .iter()
            .map(|name| {
                self.states
                    .iter()
                    .find(|state| state.name == *name)
                    .cloned()
                    .unwrap_or_else(|| IssueStateOption {
                        name: name.clone(),
                        category: shaman_protocol::IssueStateCategory::Unknown,
                        close_reason: None,
                        current: false,
                    })
            })
            .collect();
        self.cursor = 0;
    }

    pub const fn is_saving(&self) -> bool {
        self.saving.is_some()
    }
}

/// Which of an issue's two sets a [`ChoicesSheet`] chooses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PickerKind {
    Labels,
    Assignees,
}

impl PickerKind {
    pub const fn title(self) -> &'static str {
        match self {
            Self::Labels => "Labels",
            Self::Assignees => "Assignees",
        }
    }
}

/// Labels or assignees being chosen, for an issue or for one being filed.
#[derive(Clone, Debug, PartialEq)]
pub struct ChoicesSheet {
    pub kind: PickerKind,
    origin: Outlook,
    scope: IssueScopeRef,
    /// The issue to change: none for the one being filed, whose form takes
    /// what is chosen.
    at: Option<IssueAt>,
    /// What was held when it opened, and what is chosen since: a change sends
    /// only their difference over what the issue holds by then.
    held: BTreeSet<String>,
    pub chosen: BTreeSet<String>,
    pub query: String,
    pub cursor: usize,
    labels: Vec<IssueLabel>,
    people: Vec<IssueAssigneeCandidate>,
    /// Whether the tracker searches its people, rather than listing them.
    searches: bool,
    reading: Option<u64>,
    /// The query what is offered was read for.
    answered: String,
    saving: Option<u64>,
    pub failure: Option<String>,
}

/// One thing that may be chosen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChoiceRow {
    /// Its name as the tracker spells it: a label's, or a login.
    pub name: String,
    pub about: Option<String>,
    /// A label's colour, six hex digits.
    pub color: Option<String>,
    pub chosen: bool,
    pub focused: bool,
}

impl ChoicesSheet {
    fn new(
        kind: PickerKind,
        origin: Outlook,
        scope: IssueScopeRef,
        at: Option<IssueAt>,
        held: impl IntoIterator<Item = String>,
    ) -> Self {
        let held = held.into_iter().collect::<BTreeSet<_>>();
        Self {
            kind,
            origin,
            scope,
            at,
            chosen: held.clone(),
            held,
            query: String::new(),
            cursor: 0,
            labels: Vec::new(),
            people: Vec::new(),
            searches: false,
            reading: None,
            answered: String::new(),
            saving: None,
            failure: None,
        }
    }

    /// What may be chosen, as the query narrows it: what is chosen already
    /// first, offered by the tracker or not, then the rest.
    pub fn rows(&self) -> Vec<ChoiceRow> {
        let offered = match self.kind {
            PickerKind::Labels => self
                .labels
                .iter()
                .map(|label| {
                    (
                        label.name.clone(),
                        label.description.clone(),
                        label.color.clone(),
                    )
                })
                .collect::<Vec<_>>(),
            PickerKind::Assignees => self
                .people
                .iter()
                .map(|person| (person.login.clone(), person.name.clone(), None))
                .collect(),
        };
        let query = self.query.trim().to_lowercase();
        let unlisted = self
            .held
            .iter()
            .filter(|held| !offered.iter().any(|(name, ..)| name == *held))
            .map(|held| (held.clone(), None, None));
        let mut rows = unlisted
            .chain(offered.iter().cloned())
            .filter(|(name, about, _)| {
                name.to_lowercase().contains(&query)
                    || about
                        .as_ref()
                        .is_some_and(|about| about.to_lowercase().contains(&query))
            })
            .map(|(name, about, color)| ChoiceRow {
                chosen: self.chosen.contains(&name),
                about: about
                    .map(|about| plain::one_line(&about))
                    .filter(|about| !about.is_empty()),
                color: color.filter(|color| {
                    color.len() == 6 && color.bytes().all(|byte| byte.is_ascii_hexdigit())
                }),
                focused: false,
                name,
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| !self.held.contains(&row.name));
        let focused = self.cursor.min(rows.len().saturating_sub(1));
        if let Some(row) = rows.get_mut(focused) {
            row.focused = true;
        }
        rows
    }

    pub const fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    pub const fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    fn toggle(&mut self) {
        if let Some(row) = self.rows().into_iter().find(|row| row.focused)
            && !self.chosen.remove(&row.name)
        {
            self.chosen.insert(row.name);
        }
    }

    /// `now` with what was chosen since the sheet opened added and what was
    /// let go of taken out, so what another hand changed meanwhile stands.
    fn over(&self, now: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut over = now
            .into_iter()
            .filter(|name| self.chosen.contains(name) || !self.held.contains(name))
            .collect::<Vec<_>>();
        for chosen in &self.chosen {
            if !over.contains(chosen) {
                over.push(chosen.clone());
            }
        }
        over
    }
}

/// The reactions the issue, or one of its comments, may be given.
#[derive(Clone, Debug, PartialEq)]
pub struct ReactionsSheet {
    at: IssueAt,
    /// The comment reacted to, and none for the issue itself.
    pub comment: Option<String>,
    pub cursor: usize,
    saving: Option<u64>,
    pub failure: Option<String>,
}

impl ReactionsSheet {
    pub const fn is_saving(&self) -> bool {
        self.saving.is_some()
    }
}

/// Every reaction offered, in order.
pub const REACTIONS: [IssueReactionKind; 8] = [
    IssueReactionKind::ThumbsUp,
    IssueReactionKind::ThumbsDown,
    IssueReactionKind::Laugh,
    IssueReactionKind::Hooray,
    IssueReactionKind::Confused,
    IssueReactionKind::Heart,
    IssueReactionKind::Rocket,
    IssueReactionKind::Eyes,
];

/// A comment being written.
#[derive(Clone, Debug, PartialEq)]
pub struct CommentSheet {
    at: IssueAt,
    pub draft: String,
    /// The audiences it may be written for, and the one it is, where the
    /// tracker tells them apart.
    pub audiences: Vec<IssueCommentAudience>,
    pub audience: Option<IssueCommentAudience>,
    saving: Option<u64>,
    pub failure: Option<String>,
    discarding: bool,
}

impl CommentSheet {
    /// The issue it is written for.
    pub const fn at(&self) -> &IssueAt {
        &self.at
    }

    pub const fn is_saving(&self) -> bool {
        self.saving.is_some()
    }
}

/// An issue's title and body being edited.
#[derive(Clone, Debug, PartialEq)]
pub struct EditSheet {
    at: IssueAt,
    /// What was edited from, by which what changed is known.
    base: (String, String),
    pub title: String,
    pub body: String,
    /// Why the body may not be edited here, where it may not.
    pub body_withheld: Option<String>,
    pub on_body: bool,
    saving: Option<u64>,
    pub failure: Option<String>,
    discarding: bool,
}

impl EditSheet {
    /// The issue it edits.
    pub const fn at(&self) -> &IssueAt {
        &self.at
    }

    pub const fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    /// Whether letting go of what was typed was asked for once, and is asked
    /// again.
    pub const fn is_discarding(&self) -> bool {
        self.discarding
    }

    fn is_changed(&self) -> bool {
        self.title != self.base.0 || self.body != self.base.1
    }
}

/// The filters being changed, shown once the sheet is left.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FiltersSheet {
    pub draft: InboxFilter,
    pub scope: super::OriginScope,
    pub cursor: usize,
    /// The label or login being typed, where one is.
    pub typing: Option<String>,
}

/// One row of the filters sheet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FilterRow {
    pub kind: FilterKind,
    pub label: String,
    pub value: String,
    pub focused: bool,
}

/// A Workspace the inbox may leave out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceFilter {
    pub origin: Outlook,
    pub id: WorkspaceId,
    /// Its name, and its Server's where that is a Remote.
    pub label: String,
    pub shown: bool,
}

/// What a row of the filters sheet sets.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FilterKind {
    State,
    Involvement,
    Origin,
    Label,
    Assignee,
    Sort,
    /// Whether one Workspace's issues are shown.
    Workspace(Outlook, WorkspaceId),
}

/// The field that takes what is typed.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TextField {
    Search,
    ViewName,
    FilterValue,
    ChoicesQuery,
    LinkQuery,
    Comment,
    EditTitle,
    EditBody,
    CreateTitle,
    CreateBody,
}

impl TextField {
    /// Whether it holds lines rather than one.
    pub const fn is_multiline(self) -> bool {
        matches!(self, Self::Comment | Self::EditBody | Self::CreateBody)
    }
}

impl IssuesBrowser {
    pub fn sheet(&self) -> Option<&IssuesSheet> {
        self.sheet.as_ref()
    }

    /// The change `change` would make to the issue selected, its sheet to
    /// open, or the reason it may not said aloud.
    fn open_to(&mut self, change: &IssueChange) -> Option<IssueAt> {
        self.opening = None;
        self.notice = None;
        match self.withheld(change) {
            Some(why) => {
                self.say(why, StatusRole::Info);
                None
            }
            None => {
                self.stay();
                self.selected()
            }
        }
    }

    pub fn open_state_sheet(&mut self) {
        if let Some(at) = self.open_to(&IssueChange::State)
            && let Some(detail) = self.details.get(&at).and_then(|held| held.detail())
        {
            let states = detail.states.clone();
            self.set_aside_writing();
            self.sheet = Some(IssuesSheet::State(StateSheet {
                cursor: states.iter().position(|state| state.current).unwrap_or(0),
                at,
                states,
                saving: None,
                failure: None,
            }));
        }
    }

    pub fn open_labels_sheet(&mut self) {
        self.open_choices(PickerKind::Labels);
    }

    pub fn open_assignees_sheet(&mut self) {
        self.open_choices(PickerKind::Assignees);
    }

    /// What the issue `at` holds of the set `kind` names.
    fn held_choices(&self, at: &IssueAt, kind: PickerKind) -> Vec<String> {
        self.details
            .get(at)
            .and_then(|held| held.detail())
            .map(|detail| match kind {
                PickerKind::Labels => detail
                    .summary
                    .labels
                    .iter()
                    .map(|label| label.name.clone())
                    .collect(),
                PickerKind::Assignees => detail
                    .summary
                    .assignees
                    .iter()
                    .map(|person| person.login.clone())
                    .collect(),
            })
            .unwrap_or_default()
    }

    fn open_choices(&mut self, kind: PickerKind) {
        let change = match kind {
            PickerKind::Labels => IssueChange::Labels,
            PickerKind::Assignees => IssueChange::Assignees,
        };
        if let Some(at) = self.open_to(&change) {
            let held = self.held_choices(&at, kind);
            let sheet = ChoicesSheet::new(
                kind,
                at.origin.clone(),
                at.issue.scope_ref(),
                Some(at),
                held,
            );
            self.set_aside_writing();
            self.sheet = Some(IssuesSheet::Choices(sheet));
            self.read_candidates();
        }
    }

    /// Opens the labels or assignees of the issue being filed over its form.
    pub(super) fn open_draft_choices(&mut self, kind: PickerKind) {
        if let Some(IssuesSheet::Create(sheet)) = &mut self.sheet
            && let Some(target) = sheet.target.clone()
        {
            let held = match kind {
                PickerKind::Labels => sheet.labels.clone(),
                PickerKind::Assignees => sheet.assignees.clone(),
            };
            sheet.picking = Some(ChoicesSheet::new(
                kind,
                target.origin,
                target.scope,
                None,
                held,
            ));
            self.read_candidates();
        }
    }

    /// The labels or assignees being chosen, whether for an issue or for one
    /// being filed.
    pub fn choices(&self) -> Option<&ChoicesSheet> {
        match self.sheet.as_ref()? {
            IssuesSheet::Choices(sheet) => Some(sheet),
            IssuesSheet::Create(sheet) => sheet.picking.as_ref(),
            _ => None,
        }
    }

    fn choices_mut(&mut self) -> Option<&mut ChoicesSheet> {
        match self.sheet.as_mut()? {
            IssuesSheet::Choices(sheet) => Some(sheet),
            IssuesSheet::Create(sheet) => sheet.picking.as_mut(),
            _ => None,
        }
    }

    /// Reads what may be chosen, for the query typed where the tracker
    /// searches. One read is under way at a time: what is typed meanwhile is
    /// read for once it is answered.
    fn read_candidates(&mut self) {
        let Some(sheet) = self.choices().filter(|sheet| sheet.reading.is_none()) else {
            return;
        };
        let query = sheet.query.trim().to_owned();
        let origin = sheet.origin.clone();
        let request = IssueCandidatesRequest {
            scope: sheet.scope.clone(),
            query: (!query.is_empty()).then(|| query.clone()),
        };
        let id = self.ask(
            &origin,
            Pending::Candidates,
            IssuesRequest::Candidates(request),
        );
        if let Some(sheet) = self.choices_mut() {
            sheet.reading = Some(id);
            sheet.answered = query;
        }
    }

    pub(super) fn take_candidates(
        &mut self,
        id: u64,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        let now = self.now();
        if let Some(IssuesSheet::Create(sheet)) = &mut self.sheet {
            let mine = sheet.read_labels_with(id);
            if let Ok(IssuesResponse::Candidates(read)) = &result
                && (mine
                    || sheet
                        .picking
                        .as_ref()
                        .is_some_and(|picking| picking.reading == Some(id)))
            {
                sheet.know_labels(&read.labels);
            }
            if mine {
                return;
            }
        }
        let Some(sheet) = self.choices_mut().filter(|sheet| sheet.reading == Some(id)) else {
            return;
        };
        sheet.reading = None;
        match answered!(result, Candidates) {
            Ok(IssueCandidates {
                assignees,
                labels,
                assignee_search,
            }) => {
                sheet.labels = labels;
                sheet.people = assignees;
                sheet.searches = assignee_search;
                if sheet.kind == PickerKind::Assignees
                    && sheet.searches
                    && sheet.query.trim() != sheet.answered
                {
                    self.read_candidates();
                }
            }
            Err(failure) => {
                let guidance = failure.guidance(&sheet.origin, Some(&sheet.scope.host), now, false);
                sheet.failure = Some(guidance.message);
            }
        }
    }

    pub fn open_reactions_sheet(&mut self) {
        self.open_reactions_on(None);
    }

    /// Opens the reactions the selected issue may be given, or its comment
    /// `comment` where one is named.
    pub fn open_reactions_on(&mut self, comment: Option<String>) {
        if let Some(at) = self.open_to(&IssueChange::Reaction(None)) {
            self.set_aside_writing();
            self.sheet = Some(IssuesSheet::Reactions(ReactionsSheet {
                at,
                comment,
                cursor: 0,
                saving: None,
                failure: None,
            }));
        }
    }

    /// The reactions offered, each with whether the viewer gave it to what
    /// the sheet reacts to, and which focus stands on.
    pub fn reaction_rows(&self) -> Vec<(IssueReactionKind, bool, bool)> {
        let Some(IssuesSheet::Reactions(sheet)) = &self.sheet else {
            return Vec::new();
        };
        let given = self.reactions_of(&sheet.at, sheet.comment.as_deref());
        REACTIONS
            .into_iter()
            .enumerate()
            .map(|(place, kind)| {
                let given = given
                    .iter()
                    .any(|group| group.kind == kind && group.viewer_reacted);
                (kind, given, place == sheet.cursor)
            })
            .collect()
    }

    /// What the reactions sheet reacts to, in words.
    pub fn reacting_to(&self) -> Option<String> {
        let Some(IssuesSheet::Reactions(sheet)) = &self.sheet else {
            return None;
        };
        let Some(id) = &sheet.comment else {
            return Some("This issue".to_owned());
        };
        let comment = self
            .details
            .get(&sheet.at)
            .and_then(|held| held.detail())
            .and_then(|detail| detail.comments.iter().find(|comment| comment.id == *id))?;
        let author = comment.author.as_ref().map_or_else(
            || "someone".to_owned(),
            |author| plain::one_line(&author.login),
        );
        let words = plain::one_line(&comment.body);
        let opening = words.chars().take(40).collect::<String>();
        Some(format!("{author}: {opening}"))
    }

    /// Gives `kind` to the selected issue, or to its comment `comment` where
    /// one is named, or takes back one the viewer gave: at once, over no
    /// sheet, why not said aloud.
    pub fn react(&mut self, comment: Option<String>, kind: IssueReactionKind) {
        let Some(at) = self.open_to(&IssueChange::Reaction(comment.clone())) else {
            return;
        };
        if reaction_glyph(kind).is_none() {
            return;
        }
        let given = self
            .reactions_of(&at, comment.as_deref())
            .iter()
            .any(|group| group.kind == kind && group.viewer_reacted);
        let asked = self.change(
            &at,
            IssueChange::Reaction(comment.clone()),
            IssuesRequest::React(IssueReactionRequest {
                issue: at.issue.clone(),
                comment_id: comment,
                reaction: kind,
                add: !given,
            }),
        );
        if let Err(why) = asked {
            self.say(why, StatusRole::Warning);
        }
    }

    /// The reactions given to `at`, or to its comment `comment`.
    fn reactions_of(
        &self,
        at: &IssueAt,
        comment: Option<&str>,
    ) -> &[shaman_protocol::IssueReactionGroup] {
        self.details
            .get(at)
            .and_then(|held| held.detail())
            .map(|detail| match comment {
                None => detail.reactions.as_slice(),
                Some(id) => detail
                    .comments
                    .iter()
                    .find(|comment| comment.id == id)
                    .map(|comment| comment.reactions.as_slice())
                    .unwrap_or_default(),
            })
            .unwrap_or_default()
    }

    /// Keeps what a comment or an edit holds as another sheet opens over it,
    /// or as another issue is turned to: one sent goes on, and one not is
    /// opened again as it was when its writer comes back to it.
    pub fn set_aside_writing(&mut self) {
        let Some(sheet) = self
            .sheet
            .take_if(|sheet| matches!(sheet, IssuesSheet::Comment(_) | IssuesSheet::Edit(_)))
        else {
            return;
        };
        if let Some(id) = sheet.sends() {
            self.sent.insert(id, sheet);
            return;
        }
        let written = match &sheet {
            IssuesSheet::Comment(sheet) => !sheet.draft.trim().is_empty(),
            IssuesSheet::Edit(sheet) => sheet.is_changed(),
            _ => false,
        };
        if written {
            let mut sheet = sheet;
            match &mut sheet {
                IssuesSheet::Comment(sheet) => sheet.disarm(),
                IssuesSheet::Edit(sheet) => sheet.disarm(),
                _ => {}
            }
            self.given_back.retain(|held| !held.is_for_the_same(&sheet));
            self.given_back.push(sheet);
        }
    }

    /// Has a comment or an edit of an issue no longer the one shown set
    /// aside, as [`Self::set_aside_writing`] does.
    pub fn settle_writing(&mut self) {
        let selected = self.selected();
        if self
            .sheet
            .as_ref()
            .and_then(IssuesSheet::at)
            .is_some_and(|at| Some(at) != selected.as_ref())
        {
            self.set_aside_writing();
        }
    }

    /// Every sheet writing of the selected issue, as it stands: open, set
    /// aside, or on its way.
    fn writing(&self) -> impl Iterator<Item = &IssuesSheet> {
        let selected = self.selected();
        self.sheet
            .iter()
            .chain(&self.given_back)
            .chain(self.sent.values())
            .filter(move |sheet| sheet.at().is_some() && sheet.at() == selected.as_ref())
    }

    /// The comment written for the selected issue, wherever it is held: a
    /// Client drawing its field beneath the thread shows it there whether or
    /// not it holds the keys.
    pub fn comment_written(&self) -> Option<&CommentSheet> {
        self.writing().find_map(|sheet| match sheet {
            IssuesSheet::Comment(sheet) => Some(sheet),
            _ => None,
        })
    }

    /// The edit made of the selected issue, as [`Self::comment_written`] has
    /// its comment.
    pub fn edit_written(&self) -> Option<&EditSheet> {
        self.writing().find_map(|sheet| match sheet {
            IssuesSheet::Edit(sheet) => Some(sheet),
            _ => None,
        })
    }

    /// Lets go of the selected issue's edit, as its writer says to: one on
    /// its way goes on.
    pub fn discard_edit(&mut self) {
        let Some(at) = self.selected() else {
            return;
        };
        let dropped = |sheet: &IssuesSheet| {
            sheet.sends().is_none()
                && matches!(sheet, IssuesSheet::Edit(_))
                && sheet.at() == Some(&at)
        };
        self.sheet.take_if(|sheet| dropped(sheet));
        self.given_back.retain(|sheet| !dropped(sheet));
    }

    /// Has the sheet writing a comment on the selected issue be the open one,
    /// as it was left, where another now is.
    pub fn open_comment_sheet_again(&mut self) {
        let selected = self.selected();
        if !matches!(&self.sheet, Some(IssuesSheet::Comment(sheet)) if Some(&sheet.at) == selected.as_ref())
        {
            self.open_comment_sheet();
        }
    }

    /// Has the sheet editing the selected issue be the open one, as
    /// [`Self::open_comment_sheet_again`] does.
    pub fn open_edit_sheet_again(&mut self) {
        let selected = self.selected();
        if !matches!(&self.sheet, Some(IssuesSheet::Edit(sheet)) if Some(&sheet.at) == selected.as_ref())
        {
            self.open_edit_sheet();
        }
    }

    /// Types `text` into the search, over no sheet: what is being written is
    /// set aside.
    pub fn type_search(&mut self, text: String) {
        self.set_aside_writing();
        if self.sheet.is_some() {
            return;
        }
        if !self.is_searching() {
            self.begin_search();
        }
        self.set_text(text);
    }

    /// Types `text` into `field` of the open sheet, focus moving to it: what
    /// a Client showing every field of a sheet at once does.
    pub fn type_into(&mut self, field: TextField, text: String) {
        match (&mut self.sheet, field) {
            (Some(IssuesSheet::Edit(sheet)), TextField::EditTitle) => sheet.on_body = false,
            (Some(IssuesSheet::Edit(sheet)), TextField::EditBody) => sheet.on_body = true,
            (Some(IssuesSheet::Create(sheet)), TextField::CreateTitle) => {
                sheet.field = CreateField::Title;
            }
            (Some(IssuesSheet::Create(sheet)), TextField::CreateBody) => {
                sheet.field = CreateField::Body;
            }
            _ => {}
        }
        if self.text_field().is_some_and(|(takes, _)| takes == field) {
            self.set_text(text);
        }
    }

    /// Opens again a sheet given back that `is` picks out, answering whether
    /// there was one.
    pub(super) fn open_given_back(&mut self, is: impl Fn(&IssuesSheet) -> bool) -> bool {
        let Some(place) = self.given_back.iter().position(is) else {
            return false;
        };
        self.sheet = Some(self.given_back.remove(place));
        true
    }

    /// Opens again what was written of the selected issue, where it was kept
    /// and may no longer be sent: to be read and copied, saying why.
    fn open_kept(&mut self, change: &IssueChange) -> bool {
        let Some(why) = self.withheld(change) else {
            return false;
        };
        let Some(at) = self.selected() else {
            return false;
        };
        let kept = |sheet: &IssuesSheet| match change {
            IssueChange::Comment => matches!(sheet, IssuesSheet::Comment(_)),
            _ => matches!(sheet, IssuesSheet::Edit(_)),
        };
        if !self
            .given_back
            .iter()
            .any(|sheet| kept(sheet) && sheet.at() == Some(&at))
        {
            return false;
        }
        self.opening = None;
        self.notice = None;
        self.stay();
        self.set_aside_writing();
        self.open_given_back(|sheet| kept(sheet) && sheet.at() == Some(&at));
        if let Some(sheet) = &mut self.sheet {
            sheet.fail(format!("{why}. What you wrote is kept here to copy"));
        }
        true
    }

    /// Why the open comment or edit may not be sent now.
    fn refuse_writing(&mut self, change: &IssueChange) -> bool {
        let Some(why) = self.withheld(change) else {
            return false;
        };
        if let Some(sheet) = &mut self.sheet {
            sheet.fail(why);
        }
        true
    }

    pub fn open_comment_sheet(&mut self) {
        if self.open_kept(&IssueChange::Comment) {
            return;
        }
        if let Some(at) = self.open_to(&IssueChange::Comment) {
            self.set_aside_writing();
            if self.open_given_back(
                |sheet| matches!(sheet, IssuesSheet::Comment(sheet) if sheet.at == at),
            ) {
                return;
            }
            let audiences = self
                .details
                .get(&at)
                .and_then(|held| held.detail())
                .map(|detail| detail.comment_audiences.clone())
                .unwrap_or_default();
            // Told apart, a comment is the team's alone until its writer says
            // otherwise.
            let audience = audiences
                .iter()
                .find(|audience| **audience == IssueCommentAudience::Internal)
                .or(audiences.first())
                .copied();
            self.sheet = Some(IssuesSheet::Comment(CommentSheet {
                at,
                draft: String::new(),
                audiences,
                audience,
                saving: None,
                failure: None,
                discarding: false,
            }));
        }
    }

    pub fn open_edit_sheet(&mut self) {
        if self.open_kept(&IssueChange::Edit) {
            return;
        }
        let at = self.open_to(&IssueChange::Edit);
        if at.is_some() {
            self.set_aside_writing();
        }
        if let Some(at) = at
            && !self.open_given_back(
                |sheet| matches!(sheet, IssuesSheet::Edit(sheet) if sheet.at == at),
            )
            && let Some(detail) = self.details.get(&at).and_then(|held| held.detail())
        {
            let title = detail.summary.title.clone();
            let body = detail.body.clone();
            let body_withheld = (!detail.capabilities.rich_text_edit).then(|| {
                use crate::forge_guidance::ErrorGuidance;
                MutationGuard::UnsupportedRichTextEdit
                    .guidance(&super::asks::context(
                        &at.origin,
                        Some(&at.issue.host),
                        self.now(),
                    ))
                    .message
            });
            self.sheet = Some(IssuesSheet::Edit(EditSheet {
                at,
                base: (title.clone(), body.clone()),
                title,
                body,
                body_withheld,
                on_body: false,
                saving: None,
                failure: None,
                discarding: false,
            }));
        }
    }

    pub fn open_filters_sheet(&mut self) {
        self.opening = None;
        self.notice = None;
        self.set_aside_writing();
        self.sheet = Some(IssuesSheet::Filters(FiltersSheet {
            draft: self.filter.clone(),
            scope: self.scope.clone(),
            cursor: 0,
            typing: None,
        }));
    }

    /// The filters sheet's rows: the filters, then every Workspace of every
    /// Server with an Issue Scope, and whether its issues show.
    pub fn filter_rows(&self) -> Vec<FilterRow> {
        let Some(IssuesSheet::Filters(sheet)) = &self.sheet else {
            return Vec::new();
        };
        let draft = &sheet.draft;
        let any = |value: String| {
            if value.is_empty() {
                "Any".to_owned()
            } else {
                plain::one_line(&value)
            }
        };
        let mut rows = vec![
            (
                FilterKind::State,
                "State".to_owned(),
                draft.state_label().to_owned(),
            ),
            (
                FilterKind::Involvement,
                "Involvement".to_owned(),
                draft.involvement().label().to_owned(),
            ),
            (
                FilterKind::Origin,
                "Machine".to_owned(),
                sheet.scope.label(),
            ),
            (
                FilterKind::Label,
                "Label".to_owned(),
                any(draft.wire.labels.join(", ")),
            ),
            (
                FilterKind::Assignee,
                "Assignee".to_owned(),
                any(draft.assignee().unwrap_or_default().to_owned()),
            ),
            (
                FilterKind::Sort,
                "Sort".to_owned(),
                draft.sort_label().to_owned(),
            ),
        ];
        rows.extend(self.workspaces_under(draft).into_iter().map(|workspace| {
            (
                FilterKind::Workspace(workspace.origin, workspace.id),
                workspace.label,
                if workspace.shown { "Shown" } else { "Hidden" }.to_owned(),
            )
        }));
        let focused = sheet.cursor.min(rows.len() - 1);
        rows.into_iter()
            .enumerate()
            .map(|(place, (kind, label, value))| FilterRow {
                focused: place == focused,
                kind,
                label,
                value,
            })
            .collect()
    }

    /// Every Workspace of every Server with an Issue Scope, and whether the
    /// inbox shows its issues.
    pub fn workspace_filters(&self) -> Vec<WorkspaceFilter> {
        self.workspaces_under(&self.filter)
    }

    fn workspaces_under(&self, filter: &InboxFilter) -> Vec<WorkspaceFilter> {
        let mut rows = Vec::new();
        for (origin, server) in &self.servers {
            let mut listed = BTreeSet::new();
            for entry in server.scopes.iter().flat_map(|scopes| &scopes.scopes) {
                let Some(workspace) = server
                    .workspace(&entry.workspace_id)
                    .filter(|workspace| listed.insert(workspace.id.clone()))
                else {
                    continue;
                };
                let name = workspace_name(&workspace.path);
                rows.push(WorkspaceFilter {
                    label: match origin.remote_name() {
                        Some(remote) => format!("{name} on {remote}"),
                        None => name,
                    },
                    shown: !filter
                        .hide_workspaces
                        .contains(&(origin.clone(), workspace.id.clone())),
                    origin: origin.clone(),
                    id: workspace.id.clone(),
                });
            }
        }
        rows
    }

    /// Sets one filter outright, and shows what the inbox then holds.
    pub fn choose_filter(&mut self, choice: FilterChoice) {
        let mut filter = self.filter.clone();
        filter.choose(choice);
        self.notice = None;
        self.set_filter(filter);
    }

    /// Takes every filter off what the inbox shows, the words searched for
    /// and the Servers read standing.
    pub fn reset_filters(&mut self) {
        let mut filter = InboxFilter::default();
        filter.wire.text.clone_from(&self.filter.wire.text);
        self.notice = None;
        self.set_filter(filter);
    }

    /// Sets the filter focused to its next value.
    fn cycle_filter(&mut self) {
        let Some(kind) = self
            .filter_rows()
            .into_iter()
            .find(|row| row.focused)
            .map(|row| row.kind)
        else {
            return;
        };
        let origins = self.origins.clone();
        let next = match kind {
            FilterKind::Label => self.next_seen(|entry| {
                entry
                    .labels
                    .iter()
                    .map(|label| label.name.clone())
                    .collect()
            }),
            FilterKind::Assignee => self.next_seen(|entry| {
                entry
                    .assignees
                    .iter()
                    .map(|person| person.login.clone())
                    .collect()
            }),
            _ => Vec::new(),
        };
        let Some(IssuesSheet::Filters(sheet)) = &mut self.sheet else {
            return;
        };
        let draft = &mut sheet.draft;
        // After the one named, or the first; past the last, none.
        let after = |now: Option<&str>| {
            let place = now.map_or(0, |now| {
                next.iter()
                    .position(|seen| seen == now)
                    .map_or(next.len(), |at| at + 1)
            });
            next.get(place).cloned()
        };
        match kind {
            FilterKind::State => draft.cycle_state(),
            FilterKind::Involvement => draft.cycle_involvement(),
            FilterKind::Origin => sheet.scope = sheet.scope.next(&origins),
            FilterKind::Label => {
                let label = after(draft.wire.labels.first().map(String::as_str));
                draft.wire.labels = label.into_iter().collect();
            }
            FilterKind::Assignee => {
                let login = after(draft.assignee());
                draft.set_assignee(&login.unwrap_or_default());
            }
            FilterKind::Sort => draft.cycle_sort(),
            FilterKind::Workspace(origin, workspace) => {
                let workspace = (origin, workspace);
                if !draft.hide_workspaces.remove(&workspace) {
                    draft.hide_workspaces.insert(workspace);
                }
            }
        }
    }

    /// Every name `of` finds in the issues listed, once each, in order.
    fn next_seen(&self, of: impl Fn(&shaman_protocol::IssueSummary) -> Vec<String>) -> Vec<String> {
        self.rows()
            .iter()
            .flat_map(|row| of(&row.summary))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Takes every filter off, in the sheet.
    pub fn clear_filters(&mut self) {
        if let Some(IssuesSheet::Filters(sheet)) = &mut self.sheet {
            let text = std::mem::take(&mut sheet.draft.wire.text);
            sheet.draft = InboxFilter::default();
            sheet.draft.wire.text = text;
            sheet.scope = super::OriginScope::Everywhere;
            sheet.typing = None;
        }
    }

    /// The field that takes what is typed, and what it holds, where one
    /// does.
    pub fn text_field(&self) -> Option<(TextField, &str)> {
        let Some(sheet) = &self.sheet else {
            return self
                .search
                .as_deref()
                .map(|search| (TextField::Search, search));
        };
        if let Some(choices) = self.choices() {
            return Some((TextField::ChoicesQuery, &choices.query));
        }
        match sheet {
            IssuesSheet::Views(sheet) => sheet
                .naming
                .as_ref()
                .filter(|naming| !naming.saving)
                .map(|naming| (TextField::ViewName, naming.name.as_str())),
            IssuesSheet::Filters(sheet) => sheet
                .typing
                .as_deref()
                .map(|typing| (TextField::FilterValue, typing)),
            IssuesSheet::Link(sheet) => Some((TextField::LinkQuery, &sheet.query)),
            IssuesSheet::Comment(sheet) => sheet
                .saving
                .is_none()
                .then_some((TextField::Comment, sheet.draft.as_str())),
            IssuesSheet::Edit(sheet) if sheet.saving.is_some() => None,
            IssuesSheet::Edit(sheet) if sheet.on_body => sheet
                .body_withheld
                .is_none()
                .then_some((TextField::EditBody, sheet.body.as_str())),
            IssuesSheet::Edit(sheet) => Some((TextField::EditTitle, &sheet.title)),
            IssuesSheet::Create(sheet) => sheet.text_field(),
            IssuesSheet::State(_) | IssuesSheet::Choices(_) | IssuesSheet::Reactions(_) => None,
        }
    }

    /// Has the field that takes what is typed hold `text`.
    pub fn set_text(&mut self, text: String) {
        let Some((field, _)) = self.text_field() else {
            return;
        };
        let text = if field.is_multiline() {
            plain::prose(&text)
        } else {
            plain::drawn(&text).into_owned()
        };
        if field == TextField::Search {
            self.set_search(text);
            return;
        }
        if field == TextField::ChoicesQuery {
            let Some(sheet) = self.choices_mut() else {
                return;
            };
            sheet.query = text;
            sheet.cursor = 0;
            if sheet.kind == PickerKind::Assignees && sheet.searches {
                self.read_candidates();
            }
            return;
        }
        match &mut self.sheet {
            Some(IssuesSheet::Views(sheet)) => {
                if let Some(naming) = &mut sheet.naming {
                    naming.name = text;
                }
            }
            Some(IssuesSheet::Filters(sheet)) => sheet.typing = Some(text),
            Some(IssuesSheet::Link(sheet)) => {
                sheet.query = text;
                sheet.cursor = 0;
            }
            Some(IssuesSheet::Comment(sheet)) => {
                sheet.draft = text;
                sheet.disarm();
            }
            Some(IssuesSheet::Edit(sheet)) => {
                if sheet.on_body {
                    sheet.body = text;
                } else {
                    sheet.title = text;
                }
                sheet.disarm();
            }
            Some(IssuesSheet::Create(sheet)) => sheet.set_text(text),
            _ => {}
        }
    }

    /// Moves focus within the sheet by `by` rows.
    pub fn sheet_move(&mut self, by: isize) {
        let moved = |cursor: usize, rows: usize| {
            cursor
                .min(rows.saturating_sub(1))
                .saturating_add_signed(by)
                .min(rows.saturating_sub(1))
        };
        if let Some(rows) = self.choices().map(|sheet| sheet.rows().len()) {
            if let Some(sheet) = self.choices_mut() {
                sheet.cursor = moved(sheet.cursor, rows);
            }
            return;
        }
        let rows = match &self.sheet {
            Some(IssuesSheet::Views(_)) => self.view_rows().len(),
            Some(IssuesSheet::Filters(_)) => self.filter_rows().len(),
            Some(IssuesSheet::Link(_)) => self.link_rows().len(),
            Some(IssuesSheet::Create(_)) => self.template_rows().len(),
            _ => 0,
        };
        match &mut self.sheet {
            Some(IssuesSheet::Views(sheet)) if sheet.naming.is_none() => {
                sheet.cursor = moved(sheet.cursor, rows);
                sheet.removing = None;
                sheet.failure = None;
            }
            Some(IssuesSheet::Filters(sheet)) if sheet.typing.is_none() => {
                sheet.cursor = moved(sheet.cursor, rows);
            }
            Some(IssuesSheet::Link(sheet)) => sheet.cursor = moved(sheet.cursor, rows),
            Some(IssuesSheet::State(sheet)) => {
                sheet.cursor = moved(sheet.cursor, sheet.states.len());
            }
            Some(IssuesSheet::Reactions(sheet)) => {
                sheet.cursor = moved(sheet.cursor, REACTIONS.len());
            }
            Some(IssuesSheet::Create(sheet)) => sheet.move_by(by, rows),
            _ => {}
        }
    }

    /// Focuses the sheet's row at `place`, as pointing at it does.
    pub fn sheet_point(&mut self, place: usize) {
        let now = if let Some(sheet) = self.choices() {
            sheet.cursor.min(sheet.rows().len().saturating_sub(1))
        } else {
            match &self.sheet {
                Some(IssuesSheet::Views(sheet)) => sheet.cursor,
                Some(IssuesSheet::Filters(sheet)) => sheet.cursor,
                Some(IssuesSheet::Link(sheet)) => sheet.cursor,
                Some(IssuesSheet::State(sheet)) => sheet.cursor,
                Some(IssuesSheet::Reactions(sheet)) => sheet.cursor,
                Some(IssuesSheet::Create(sheet)) => sheet.cursor,
                _ => return,
            }
        };
        let by = isize::try_from(place)
            .unwrap_or(isize::MAX)
            .saturating_sub_unsigned(now);
        self.sheet_move(by);
    }

    /// Moves to the sheet's next field, or its next subject: between an
    /// issue's title and body, a comment's audiences, what is reacted to, the
    /// repository an issue is filed in.
    pub fn sheet_next(&mut self, forward: bool) {
        let comments = match &self.sheet {
            Some(IssuesSheet::Reactions(sheet)) => self
                .details
                .get(&sheet.at)
                .and_then(|held| held.detail())
                .map(|detail| {
                    detail
                        .comments
                        .iter()
                        .rev()
                        .map(|comment| comment.id.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        match &mut self.sheet {
            Some(IssuesSheet::Edit(sheet)) => sheet.on_body = !sheet.on_body,
            Some(IssuesSheet::Comment(sheet)) if sheet.saving.is_none() => {
                if let Some(at) = sheet
                    .audiences
                    .iter()
                    .position(|audience| Some(*audience) == sheet.audience)
                {
                    sheet.audience = Some(sheet.audiences[(at + 1) % sheet.audiences.len()]);
                }
            }
            // The issue, then its comments, the latest first.
            Some(IssuesSheet::Reactions(sheet)) if sheet.saving.is_none() => {
                let subjects = std::iter::once(None)
                    .chain(comments.into_iter().map(Some))
                    .collect::<Vec<_>>();
                let at = subjects
                    .iter()
                    .position(|subject| *subject == sheet.comment)
                    .unwrap_or(0);
                let by = if forward { 1 } else { subjects.len() - 1 };
                sheet.comment = subjects[(at + by) % subjects.len()].clone();
                sheet.failure = None;
            }
            Some(IssuesSheet::Create(sheet)) if sheet.picking.is_none() => {
                self.next_create_field(forward);
            }
            _ => {}
        }
    }

    /// Carries out what focus stands on in the sheet: applies a view, turns
    /// a filter, chooses, links, reacts, moves on. A field of many lines
    /// takes a line break instead.
    pub fn sheet_activate(&mut self) -> IssuesOutcome {
        if self.choices().is_some() {
            self.confirm_choices();
            return IssuesOutcome::Nothing;
        }
        match &mut self.sheet {
            Some(IssuesSheet::Views(sheet)) if sheet.naming.is_some() => self.confirm_view_name(),
            Some(IssuesSheet::Views(_)) => {
                if let Some(row) = self.view_rows().into_iter().find(|row| row.focused) {
                    self.sheet = None;
                    self.apply_view(&row.view.id);
                }
            }
            Some(IssuesSheet::Filters(sheet)) => match sheet.typing.take() {
                Some(typed) => self.take_filter_value(&typed),
                None => self.activate_filter(),
            },
            Some(IssuesSheet::State(_)) => self.confirm_state(),
            Some(IssuesSheet::Reactions(_)) => self.toggle_reaction(),
            Some(IssuesSheet::Link(_)) => self.toggle_link(),
            Some(IssuesSheet::Edit(sheet)) if !sheet.on_body => sheet.on_body = true,
            Some(IssuesSheet::Create(_)) => return self.activate_create(),
            _ => {}
        }
        IssuesOutcome::Nothing
    }

    /// Turns what focus stands on over, without leaving: a choice, a filter's
    /// next value, a link.
    pub fn sheet_toggle(&mut self) {
        if let Some(sheet) = self.choices_mut() {
            if sheet.saving.is_none() {
                sheet.toggle();
            }
            return;
        }
        match &self.sheet {
            Some(IssuesSheet::Filters(_)) => self.cycle_filter(),
            Some(IssuesSheet::Link(_)) => self.toggle_link(),
            Some(IssuesSheet::Reactions(_)) => self.toggle_reaction(),
            Some(IssuesSheet::Create(_)) => self.toggle_create_link(),
            _ => {}
        }
    }

    /// A label or a person is typed; every other filter turns to its next
    /// value.
    fn activate_filter(&mut self) {
        let kind = self
            .filter_rows()
            .into_iter()
            .find(|row| row.focused)
            .map(|row| row.kind);
        let Some(IssuesSheet::Filters(sheet)) = &mut self.sheet else {
            return;
        };
        match kind {
            Some(FilterKind::Label) => sheet.typing = Some(sheet.draft.wire.labels.join(", ")),
            Some(FilterKind::Assignee) => {
                sheet.typing = Some(sheet.draft.assignee().unwrap_or_default().to_owned());
            }
            _ => self.cycle_filter(),
        }
    }

    fn take_filter_value(&mut self, typed: &str) {
        let kind = self
            .filter_rows()
            .into_iter()
            .find(|row| row.focused)
            .map(|row| row.kind);
        let Some(IssuesSheet::Filters(sheet)) = &mut self.sheet else {
            return;
        };
        match kind {
            Some(FilterKind::Label) => sheet.draft.set_labels(typed),
            Some(FilterKind::Assignee) => sheet.draft.set_assignee(typed),
            _ => {}
        }
    }

    fn confirm_state(&mut self) {
        let Some(IssuesSheet::State(sheet)) = &self.sheet else {
            return;
        };
        let Some(state) = sheet
            .states
            .get(sheet.cursor)
            .filter(|_| sheet.saving.is_none())
            .cloned()
        else {
            return;
        };
        if state.current {
            self.sheet = None;
            return;
        }
        let at = sheet.at.clone();
        let asked = self.change(
            &at,
            IssueChange::State,
            IssuesRequest::SetState(SetIssueStateRequest {
                issue: at.issue.clone(),
                state: state.name,
            }),
        );
        self.await_change(asked);
    }

    /// Has the sheet wait on the change it asked for, or say why it may not
    /// be asked now.
    fn await_change(&mut self, asked: Result<u64, String>) {
        let Some(sheet) = &mut self.sheet else {
            return;
        };
        match asked {
            Ok(id) => {
                let (saving, failure) = match sheet {
                    IssuesSheet::State(sheet) => (&mut sheet.saving, &mut sheet.failure),
                    IssuesSheet::Choices(sheet) => (&mut sheet.saving, &mut sheet.failure),
                    IssuesSheet::Reactions(sheet) => (&mut sheet.saving, &mut sheet.failure),
                    IssuesSheet::Comment(sheet) => (&mut sheet.saving, &mut sheet.failure),
                    IssuesSheet::Edit(sheet) => (&mut sheet.saving, &mut sheet.failure),
                    _ => return,
                };
                *saving = Some(id);
                *failure = None;
            }
            Err(why) => sheet.fail(why),
        }
    }

    /// Has the issue, or the one being filed, hold what is chosen.
    fn confirm_choices(&mut self) {
        let Some(sheet) = self.choices().filter(|sheet| sheet.saving.is_none()) else {
            return;
        };
        let Some(at) = sheet.at.clone() else {
            let (kind, chosen) = (sheet.kind, sheet.chosen.iter().cloned().collect());
            if let Some(IssuesSheet::Create(create)) = &mut self.sheet {
                match kind {
                    PickerKind::Labels => create.labels = chosen,
                    PickerKind::Assignees => create.assignees = chosen,
                }
                create.picking = None;
            }
            return;
        };
        if sheet.chosen == sheet.held {
            self.sheet = None;
            return;
        }
        let names = sheet.over(self.held_choices(&at, sheet.kind));
        let mut request = Self::update_of(&at);
        let change = match sheet.kind {
            PickerKind::Labels => {
                request.labels = Some(names);
                IssueChange::Labels
            }
            PickerKind::Assignees => {
                request.assignees = Some(names);
                IssueChange::Assignees
            }
        };
        let asked = self.change(&at, change, IssuesRequest::Update(Box::new(request)));
        self.await_change(asked);
    }

    /// Gives the reaction focused to what the sheet reacts to, or takes it
    /// back.
    fn toggle_reaction(&mut self) {
        let Some((kind, given, _)) = self
            .reaction_rows()
            .into_iter()
            .find(|(_, _, focused)| *focused)
        else {
            return;
        };
        let Some(IssuesSheet::Reactions(sheet)) = &self.sheet else {
            return;
        };
        if sheet.saving.is_some() || reaction_glyph(kind).is_none() {
            return;
        }
        let at = sheet.at.clone();
        let comment = sheet.comment.clone();
        let asked = self.change(
            &at,
            IssueChange::Reaction(comment.clone()),
            IssuesRequest::React(IssueReactionRequest {
                issue: at.issue.clone(),
                comment_id: comment,
                reaction: kind,
                add: !given,
            }),
        );
        self.await_change(asked);
    }

    /// Sends what the sheet holds: the comment, the edit, the issue.
    pub fn sheet_submit(&mut self) {
        if self.choices().is_some() {
            self.confirm_choices();
            return;
        }
        let writes = match &self.sheet {
            Some(IssuesSheet::Comment(sheet)) if sheet.saving.is_none() => {
                Some(IssueChange::Comment)
            }
            Some(IssuesSheet::Edit(sheet)) if sheet.saving.is_none() => Some(IssueChange::Edit),
            _ => None,
        };
        if writes.is_some_and(|change| self.refuse_writing(&change)) {
            return;
        }
        match &mut self.sheet {
            Some(IssuesSheet::Comment(sheet)) if sheet.saving.is_none() => {
                if sheet.draft.trim().is_empty() {
                    sheet.failure = Some("A comment needs words".to_owned());
                    return;
                }
                let at = sheet.at.clone();
                let request = CommentOnIssueRequest {
                    issue: at.issue.clone(),
                    body: sheet.draft.clone(),
                    audience: sheet.audience,
                };
                let asked = self.change(&at, IssueChange::Comment, IssuesRequest::Comment(request));
                self.await_change(asked);
            }
            Some(IssuesSheet::Edit(sheet)) if sheet.saving.is_none() => self.submit_edit(),
            Some(IssuesSheet::Create(_)) => self.file_issue(),
            _ => {}
        }
    }

    fn submit_edit(&mut self) {
        let Some(IssuesSheet::Edit(sheet)) = &mut self.sheet else {
            return;
        };
        let title = plain::one_line(&sheet.title);
        if title.is_empty() {
            sheet.failure = Some("An issue needs a title".to_owned());
            return;
        }
        if !sheet.is_changed() {
            self.sheet = None;
            return;
        }
        // Someone changed it as it was edited: saving would put what was
        // edited from back over theirs, so the reader is told once and what
        // is theirs to lose is named, and a second save means it.
        let now = self
            .details
            .get(&sheet.at)
            .and_then(|held| held.detail())
            .map(|detail| (detail.summary.title.clone(), detail.body.clone()));
        if let Some(now) = now
            && now != sheet.base
        {
            let edits_changed = (sheet.title != sheet.base.0 && now.0 != sheet.base.0)
                || (sheet.body != sheet.base.1 && now.1 != sheet.base.1);
            // What was not edited here stands as it now is.
            if sheet.title == sheet.base.0 {
                sheet.title.clone_from(&now.0);
            }
            if sheet.body == sheet.base.1 {
                sheet.body.clone_from(&now.1);
            }
            sheet.base = now;
            if edits_changed {
                sheet.failure = Some(
                    "This issue changed while you were editing it. Save again to replace what \
                     it says now"
                        .to_owned(),
                );
                return;
            }
        }
        let title = plain::one_line(&sheet.title);
        let at = sheet.at.clone();
        let mut request = Self::update_of(&at);
        request.title = (title != sheet.base.0).then_some(title);
        request.body = (sheet.body != sheet.base.1).then(|| sheet.body.clone());
        let asked = self.change(
            &at,
            IssueChange::Edit,
            IssuesRequest::Update(Box::new(request)),
        );
        self.await_change(asked);
    }

    /// Steps back out of the sheet: out of a field or a picker within it
    /// first, and where something typed would be lost, only once asked twice.
    /// Leaving the filters shows them.
    pub fn sheet_back(&mut self) {
        // What was sent goes on, and is held to be given back should it fail.
        if let Some(id) = self.sheet.as_ref().and_then(IssuesSheet::sends)
            && let Some(sheet) = self.sheet.take()
        {
            self.sent.insert(id, sheet);
            return;
        }
        match &mut self.sheet {
            Some(IssuesSheet::Views(sheet)) if sheet.naming.is_some() => {
                sheet.naming = None;
                sheet.failure = None;
            }
            Some(IssuesSheet::Filters(sheet)) if sheet.typing.is_some() => sheet.typing = None,
            Some(IssuesSheet::Filters(sheet)) => {
                let (filter, scope) = (sheet.draft.clone(), sheet.scope.clone());
                self.sheet = None;
                self.set_origin_scope(scope);
                self.set_filter(filter);
            }
            Some(IssuesSheet::Comment(sheet))
                if sheet.saving.is_none()
                    && !sheet.draft.trim().is_empty()
                    && !sheet.discarding =>
            {
                sheet.discarding = true;
                sheet.failure = Some(DISCARD.to_owned());
            }
            Some(IssuesSheet::Edit(sheet))
                if sheet.saving.is_none() && sheet.is_changed() && !sheet.discarding =>
            {
                sheet.discarding = true;
                sheet.failure = Some(DISCARD.to_owned());
            }
            Some(IssuesSheet::Create(_)) => self.leave_create(),
            _ => self.sheet = None,
        }
    }
}

impl CommentSheet {
    fn disarm(&mut self) {
        if std::mem::take(&mut self.discarding) {
            self.failure = None;
        }
    }
}

impl EditSheet {
    fn disarm(&mut self) {
        if std::mem::take(&mut self.discarding) {
            self.failure = None;
        }
    }
}

/// What is asked before an issue being filed is let go of.
pub(super) const fn discard_words() -> &'static str {
    DISCARD
}

/// Whether `field` is one a person types into.
pub(super) const fn takes_text(field: CreateField) -> bool {
    matches!(field, CreateField::Title | CreateField::Body)
}
