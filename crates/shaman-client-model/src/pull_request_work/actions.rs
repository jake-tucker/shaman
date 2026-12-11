//! Stacked git actions: what one is to do, the words written for it, and one
//! as it runs.
//!
//! What a reader sets out is kept for each Worktree, so closing it, turning
//! elsewhere and an action that fails all leave it as it was written. An
//! action runs whether or not anyone looks on: at most one in a Worktree, and
//! what each of its phases did stands whatever became of those after, so one
//! that stopped part way is tried again from where it stopped.

use std::{collections::BTreeSet, sync::Arc};

use shaman_protocol::{
    GenerateCommitMessageRequest, GeneratePullRequestDraftRequest, GitActionPhase,
    GitStackedAction, StackedGitActionRequest, WorkingTreeChange,
};

mod output;
mod plan;
mod run;
mod running;

pub use output::{HookOutput, OUTPUT_BYTES, OUTPUT_LINES, OutputKind, OutputLine};
pub use plan::{ActionPlan, CONFIRMS_AFTER_MS, NextTry};
pub use run::{ActionRun, PhaseStanding, PhaseStep, RunStanding};

use run::fallback_words;

use super::{
    Pending, PullRequestWork, WorkFailure, WorkField, WorkOutcome, WorkRequest, WorkResponse,
    WorkSheet, Workplace, WorktreeAt, branches::ChangedFile,
};
use crate::{issues::plain, status::StatusRole};

/// What the actions are called.
pub const GIT_ACTIONS: &str = "Git actions";
/// What words not written yet are said to be.
pub const WRITTEN_AS_IT_RUNS: &str = "Left blank, it's written as the action runs";
/// What words being written say meanwhile.
pub const WRITING: &str = "Writing…";
/// How many branches are suggested to merge into at a time.
const BASES_SUGGESTED: usize = 5;
const MOVED_SINCE: &str = "The changes have moved since this was written";
/// How many of the Sessions working in a Worktree are named.
const BUSY_NAMED: usize = 2;
/// What words a reader wrote are said to follow.
const YOURS: &str = "yours";
const NOTHING_CHANGED: &str = "Nothing is changed to commit";
const ALREADY_RUNNING: &str = "A git action is already running in this worktree";

/// Every action, in the order a Client offers them.
pub const ACTIONS: [GitStackedAction; 5] = [
    GitStackedAction::Commit,
    GitStackedAction::Push,
    GitStackedAction::CreatePr,
    GitStackedAction::CommitPush,
    GitStackedAction::CommitPushPr,
];

/// What `action` is called.
pub const fn action_label(action: GitStackedAction) -> &'static str {
    match action {
        GitStackedAction::Commit => "Commit",
        GitStackedAction::Push => "Push",
        GitStackedAction::CreatePr => "Create PR",
        GitStackedAction::CommitPush => "Commit & push",
        GitStackedAction::CommitPushPr => "Commit, push & PR",
        GitStackedAction::Unknown => "Git action",
    }
}

/// `action` as something to be done: "push", "create PR".
pub const fn action_verb(action: GitStackedAction) -> &'static str {
    match action {
        GitStackedAction::Commit => "commit",
        GitStackedAction::Push => "push",
        GitStackedAction::CreatePr => "create PR",
        GitStackedAction::CommitPush => "commit & push",
        GitStackedAction::CommitPushPr => "commit, push & PR",
        GitStackedAction::Unknown => "run it",
    }
}

/// The action the command `id` opens the git actions on: none for the command
/// that opens them on what the branch most wants, and for every other.
pub const fn action_of(id: crate::commands::SemanticCommandId) -> Option<GitStackedAction> {
    use crate::commands::SemanticCommandId as Id;
    match id {
        Id::GitCommit => Some(GitStackedAction::Commit),
        Id::GitPush => Some(GitStackedAction::Push),
        Id::GitPullRequest => Some(GitStackedAction::CreatePr),
        Id::GitCommitPush => Some(GitStackedAction::CommitPush),
        Id::GitCommitPushPullRequest => Some(GitStackedAction::CommitPushPr),
        _ => None,
    }
}

/// What `phase` is called.
pub const fn phase_label(phase: GitActionPhase) -> &'static str {
    match phase {
        GitActionPhase::Branch => "Branch",
        GitActionPhase::Commit => "Commit",
        GitActionPhase::Push => "Push",
        GitActionPhase::Pr => "Create PR",
        GitActionPhase::Unknown => "Git",
    }
}

/// What `action` is to go through, in order. A push before a pull request
/// runs only where one proves needed.
fn phases_of(action: GitStackedAction, feature_branch: bool) -> Vec<GitActionPhase> {
    [
        (feature_branch, GitActionPhase::Branch),
        (action.commits(), GitActionPhase::Commit),
        (
            action.pushes() || action.creates_pull_request(),
            GitActionPhase::Push,
        ),
        (action.creates_pull_request(), GitActionPhase::Pr),
    ]
    .into_iter()
    .filter_map(|(runs, phase)| runs.then_some(phase))
    .collect()
}

/// How words written for an action were come by.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Wording {
    /// The ask writing it, which editing it lets go of.
    writing: Option<u64>,
    edited: bool,
    /// What it was written for, or last asked to be.
    of: Option<String>,
    /// Why it was not written, or was not written by an Agent.
    note: Option<String>,
}

/// What an action in one Worktree is to do, as its reader has set it out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Draft {
    action: GitStackedAction,
    feature_branch: bool,
    draft: bool,
    /// The branch to merge into, or blank for the one its branch was made
    /// from.
    base: String,
    /// The only files to commit, where not everything changed.
    only: Option<Arc<BTreeSet<String>>>,
    message: String,
    message_copy: Wording,
    title: String,
    body: String,
    /// Which of the two its reader wrote, each kept whatever is written
    /// again.
    title_edited: bool,
    body_edited: bool,
    pull_request_copy: Wording,
    template: Option<String>,
    /// The base a pull request was last written against, which says what a
    /// blank one comes to.
    known_base: Option<String>,
}

impl Draft {
    fn of(action: GitStackedAction) -> Self {
        Self {
            action,
            feature_branch: false,
            draft: false,
            base: String::new(),
            only: None,
            message: String::new(),
            message_copy: Wording::default(),
            title: String::new(),
            body: String::new(),
            title_edited: false,
            body_edited: false,
            pull_request_copy: Wording::default(),
            template: None,
            known_base: None,
        }
    }

    /// Whether a new branch is to be made, which only a commit is put on.
    fn makes_branch(&self) -> bool {
        self.feature_branch && self.action.commits()
    }

    fn named_base(&self) -> Option<String> {
        Some(self.base.trim().to_owned()).filter(|base| !base.is_empty())
    }
}

/// The actions as they stand open over one Worktree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActionsSheet {
    pub place: Workplace,
    /// The field being written in.
    editing: Option<WorkField>,
    /// The file the list of them stands on.
    file: Option<String>,
    /// The last ask made before it was opened, or before something done here
    /// moved the Worktree: only what is read later says how that now stands.
    after: u64,
    /// Whether that has been read.
    settled: bool,
    /// Whether the action is still to be chosen by how the Worktree stands.
    undecided: bool,
    /// Whether words wanted were not asked for, as a Session was working
    /// there: they are once none is.
    held_back: bool,
    /// The plan its reader was last shown.
    shown: Option<plan::Shown>,
    /// When a key was last pressed to carry one out.
    pressed: Option<shaman_protocol::SessionTimestamp>,
}

impl ActionsSheet {
    /// Nothing is begun until the Worktree is read past the ask `after`, and
    /// its reader is shown what is to be done anew.
    fn settle_after(&mut self, after: u64) {
        self.after = after;
        self.settled = false;
        self.shown = None;
    }
}

/// One file of those an action may commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileRow {
    /// Its path as its Server spells it, which names it.
    pub path: String,
    /// Its path, safe to draw.
    pub shown: String,
    pub change: WorkingTreeChange,
    pub selected: bool,
    pub focused: bool,
}

/// What an action is to commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FilesReading {
    pub total: usize,
    /// Everything changed, by what was done to it.
    pub changed: Arc<[ChangedFile]>,
    /// The files to choose among, where not all are committed.
    pub chosen: Option<ChosenFiles>,
}

/// The files to choose among, and which are chosen: shared with what holds
/// them, so a Client draws of however many only those it shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChosenFiles {
    files: Arc<[ChangedFile]>,
    only: Arc<BTreeSet<String>>,
    focused: usize,
    /// How many are chosen.
    pub count: usize,
}

impl ChosenFiles {
    /// The row `at` this place in the list.
    pub fn row(&self, at: usize) -> Option<FileRow> {
        let file = self.files.get(at)?;
        Some(FileRow {
            path: file.path.clone(),
            shown: file.shown(),
            change: file.change,
            selected: self.only.contains(&file.path),
            focused: at == self.focused,
        })
    }

    /// Which file stands `at` this place in the list.
    pub fn path(&self, at: usize) -> Option<&str> {
        self.files.get(at).map(|file| file.path.as_str())
    }

    pub fn rows(&self) -> impl Iterator<Item = FileRow> + '_ {
        (0..self.files.len()).filter_map(|at| self.row(at))
    }
}

/// How many of `files` are to be committed, `only` those or, with none named,
/// all.
fn count_chosen(files: &[ChangedFile], only: Option<&BTreeSet<String>>) -> usize {
    only.map_or(files.len(), |only| {
        files
            .iter()
            .filter(|file| only.contains(&file.path))
            .count()
    })
}

/// Words written for an action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CopyReading<'a> {
    pub text: &'a str,
    pub editing: bool,
}

/// How words written for an action stand.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CopyStanding {
    pub writing: bool,
    /// What the words follow: the writing style in force, or that they are the
    /// reader's. None where no Agent wrote them, and on a Server whose
    /// Settings are not this Client's to read.
    pub follows: Option<&'static str>,
    /// What its reader is told of how it was come by.
    pub note: Option<String>,
}

/// What an action is to do, as a Client lays it out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActionsReading<'a> {
    pub action: GitStackedAction,
    pub branch: Option<String>,
    pub makes_branch: bool,
    pub draft: bool,
    /// The branch to merge into, as written, or what a blank one comes to.
    pub base: String,
    /// The branch to merge into as its reader wrote it, blank where they have
    /// named none.
    pub written_base: &'a str,
    pub editing_base: Option<&'a str>,
    /// Branches it may be, as far as it is written: what is known to be there
    /// to merge into, for its reader to take one of.
    pub base_suggestions: Vec<String>,
    /// What is changed, where the action commits and it has been read.
    pub files: Option<FilesReading>,
    pub message: Option<(CopyReading<'a>, CopyStanding)>,
    /// A pull request's title and description.
    pub pull_request: Option<(CopyReading<'a>, CopyReading<'a>, CopyStanding)>,
    /// The template the description follows.
    pub template: Option<String>,
    pub phases: Vec<GitActionPhase>,
    /// What the Worktree's own status could not say, or that it is being
    /// read.
    pub standing: Option<(String, StatusRole)>,
    /// Why it cannot be begun as it stands.
    pub refusal: Option<String>,
    /// How many commits would be pushed.
    pub unpushed: u64,
}

impl PullRequestWork {
    /// Opens the actions over `place`, on `preset`, or else on what its branch
    /// most wants done. `busy` names the Sessions working there.
    pub fn open_actions(
        &mut self,
        place: Workplace,
        preset: Option<GitStackedAction>,
        busy: &[String],
    ) {
        self.put_away_sheet();
        let at = place.at.clone();
        // One that ended well has said all it had to; one that stopped waits
        // to be tried again, unless something else is asked for.
        if self.runs.get(&at).is_some_and(|run| {
            !run.is_under_way() && (preset.is_some() || run.standing == RunStanding::Finished)
        }) {
            self.runs.remove(&at);
        }
        // One that stopped is tried again as it was set out.
        let held_run = self.runs.contains_key(&at);
        let smart = self.smart_action(&at).filter(|_| !held_run);
        let held = self.drafts.contains_key(&at);
        let draft = self
            .drafts
            .entry(at.clone())
            .or_insert_with(|| Draft::of(GitStackedAction::Commit));
        // What its reader wrote is kept; which action it is for follows what
        // is wanted now.
        if let Some(action) = preset.or(smart) {
            draft.action = action;
        } else if !held {
            draft.action = GitStackedAction::CommitPush;
        }
        let after = self.asked;
        self.sheet = Some(WorkSheet::Actions(ActionsSheet {
            place: place.clone(),
            editing: None,
            file: None,
            after,
            settled: false,
            undecided: preset.is_none() && !held_run,
            held_back: false,
            shown: None,
            pressed: None,
        }));
        self.busy = busy.to_vec();
        self.read_tree(&at, place.root.clone());
        self.read_branch(&place, true);
    }

    fn actions_sheet(&mut self) -> Option<&mut ActionsSheet> {
        match &mut self.sheet {
            Some(WorkSheet::Actions(sheet)) => Some(sheet),
            _ => None,
        }
    }

    fn open_place(&self) -> Option<Workplace> {
        match &self.sheet {
            Some(WorkSheet::Actions(sheet)) => Some(sheet.place.clone()),
            _ => None,
        }
    }

    /// The action running in the Worktree `at`, or that last ran there and is
    /// still to be seen to.
    pub fn run(&self, at: &WorktreeAt) -> Option<&ActionRun> {
        self.runs.get(at)
    }

    /// The Sessions working in the Worktree the actions are open over are
    /// `busy`, by title: none is committed from under, or switched. Once none
    /// is, the words held back for them are written of how it then stands,
    /// which is read again: what was being read may have been read before they
    /// were done.
    pub fn set_busy(&mut self, busy: Vec<String>) {
        let were_busy = !self.busy.is_empty();
        self.busy = busy;
        if !were_busy || !self.busy.is_empty() {
            return;
        }
        let Some(place) = self.open_place() else {
            return;
        };
        let commits = self
            .drafts
            .get(&place.at)
            .is_some_and(|draft| draft.action.commits());
        if !commits || self.runs.contains_key(&place.at) {
            return;
        }
        let after = self.asked;
        if let Some(sheet) = self.actions_sheet().filter(|sheet| sheet.held_back) {
            sheet.settle_after(after);
            self.read_tree(&place.at, place.root);
        }
    }

    /// What the ask `id` has just read of the Worktree `at` settles what its
    /// actions, opened before, were waiting to know.
    pub(super) fn settle_drafts(&mut self, id: u64, at: &WorktreeAt) {
        if self.tree_failure(at).is_some() {
            return;
        }
        let smart = self.smart_action(at);
        let busy = !self.busy.is_empty();
        let Some(sheet) = self
            .actions_sheet()
            .filter(|sheet| sheet.place.at == *at && id > sheet.after)
        else {
            return;
        };
        let first = !std::mem::replace(&mut sheet.settled, true);
        let chosen = smart.filter(|_| sheet.undecided);
        // A Session at work may yet leave something to be done.
        sheet.undecided &= busy && chosen.is_none();
        if let Some(action) = chosen
            && let Some(draft) = self.drafts.get_mut(at)
        {
            draft.action = action;
        }
        if first || chosen.is_some() {
            self.write_wanted_copy(true);
        }
    }

    /// What a commit message is written of: what is changed, of that which is
    /// to be committed.
    fn message_basis(&self, at: &WorktreeAt) -> Option<String> {
        let tree = self.tree(at)?;
        let draft = self.drafts.get(at)?;
        let files = self
            .files(at)
            .iter()
            .filter(|file| {
                draft
                    .only
                    .as_ref()
                    .is_none_or(|only| only.contains(&file.path))
            })
            .map(|file| format!("{:?} {}", file.change, file.path))
            .collect::<Vec<_>>();
        (!files.is_empty()).then(|| format!("{:?}\n{}", tree.head_sha, files.join("\n")))
    }

    /// What a pull request is written of: its commits and what is still to be
    /// committed, against its base.
    fn pull_request_basis(&self, at: &WorktreeAt) -> Option<String> {
        let tree = self.tree(at)?;
        let draft = self.drafts.get(at)?;
        let files = self
            .files(at)
            .iter()
            .map(|file| format!("{:?} {}", file.change, file.path))
            .collect::<Vec<_>>();
        if files.is_empty() && tree.ahead_of_default_count == 0 {
            return None;
        }
        Some(format!(
            "{:?}\n{}\n{}",
            tree.head_sha,
            draft.base.trim(),
            files.join("\n")
        ))
    }

    /// Has the words the action needs and its reader has not written be
    /// written: those blank, and, as the actions open, those of changes that
    /// have moved since. Nothing is written of what a Session is still
    /// changing: a commit's words, and those of a pull request it is for, are
    /// held back until none is.
    fn write_wanted_copy(&mut self, opening: bool) {
        let Some(place) = self.open_place() else {
            return;
        };
        let at = place.at.clone();
        if self.runs.contains_key(&at) {
            return;
        }
        let Some(commits) = self.drafts.get(&at).map(|draft| draft.action.commits()) else {
            return;
        };
        let busy = !self.busy.is_empty();
        let mut opening = opening;
        if commits && let Some(sheet) = self.actions_sheet() {
            if busy {
                sheet.held_back = true;
                return;
            }
            opening |= std::mem::take(&mut sheet.held_back);
        }
        let message = self.message_basis(&at);
        let pull_request = self.pull_request_basis(&at);
        let Some(draft) = self.drafts.get(&at) else {
            return;
        };
        let own_words = draft.title_edited || draft.body_edited;
        let wants = |copy: &Wording, blank: bool, basis: &Option<String>| {
            basis.is_some()
                && copy.writing.is_none()
                && !copy.edited
                && copy.of != *basis
                && (blank || opening)
        };
        let message = commits && wants(&draft.message_copy, draft.message.is_empty(), &message);
        let pull_request = draft.action.creates_pull_request()
            && !own_words
            && wants(
                &draft.pull_request_copy,
                draft.title.is_empty() && draft.body.is_empty(),
                &pull_request,
            );
        if message {
            self.write_message(&place);
        }
        if pull_request {
            self.write_pull_request(&place);
        }
    }

    fn write_message(&mut self, place: &Workplace) {
        let basis = self.message_basis(&place.at);
        let Some(draft) = self.drafts.get(&place.at) else {
            return;
        };
        let request = GenerateCommitMessageRequest {
            directory: place.root.clone(),
            session_id: place.session,
            file_paths: self.chosen_files(&place.at),
            feature_branch: draft.makes_branch(),
        };
        let id = self.ask(
            &place.at.origin,
            Pending::Message(place.at.clone()),
            WorkRequest::WriteCommitMessage(request),
        );
        if let Some(draft) = self.drafts.get_mut(&place.at) {
            draft.message_copy = Wording {
                writing: Some(id),
                edited: false,
                of: basis,
                note: None,
            };
        }
    }

    fn write_pull_request(&mut self, place: &Workplace) {
        let basis = self.pull_request_basis(&place.at);
        let Some(draft) = self.drafts.get(&place.at) else {
            return;
        };
        let request = GeneratePullRequestDraftRequest {
            directory: place.root.clone(),
            session_id: place.session,
            base_branch: draft.named_base(),
        };
        let id = self.ask(
            &place.at.origin,
            Pending::PullRequestDraft(place.at.clone()),
            WorkRequest::WritePullRequest(request),
        );
        if let Some(draft) = self.drafts.get_mut(&place.at) {
            draft.pull_request_copy = Wording {
                writing: Some(id),
                edited: false,
                of: basis,
                note: None,
            };
        }
    }

    /// Has the words of the action shown written afresh, in place of those an
    /// Agent wrote: what its reader wrote is kept, which is said.
    pub fn write_copy_again(&mut self) {
        self.notice = None;
        let Some(place) = self.open_place() else {
            return;
        };
        if self.runs.contains_key(&place.at) {
            return;
        }
        let Some(draft) = self.drafts.get(&place.at) else {
            return;
        };
        let (commits, opens) = (draft.action.commits(), draft.action.creates_pull_request());
        if !commits && !opens {
            self.say("Pushing needs no message", StatusRole::Info);
            return;
        }
        if commits && let Some(refusal) = self.busy_refusal() {
            self.say(refusal, StatusRole::Warning);
            return;
        }
        let edited = [
            ("message", commits, draft.message_copy.edited),
            ("title", opens, draft.title_edited),
            ("description", opens, draft.body_edited),
        ];
        let of = |wanted: bool| {
            edited
                .iter()
                .filter(|(_, has, edited)| *has && *edited == wanted)
                .map(|(field, ..)| *field)
                .collect::<Vec<_>>()
        };
        let (kept, again) = (of(true), of(false));
        if again.contains(&"message") {
            self.write_message(&place);
        }
        if again.iter().any(|field| *field != "message") {
            self.write_pull_request(&place);
        }
        if !kept.is_empty() {
            let them = if kept.len() == 1 { "it" } else { "them" };
            self.say(
                format!(
                    "Kept the {} you wrote — clear {them} to have {them} regenerated",
                    kept.join(" and ")
                ),
                StatusRole::Info,
            );
        }
    }

    pub(super) fn take_message(
        &mut self,
        id: u64,
        at: &WorktreeAt,
        result: Result<WorkResponse, WorkFailure>,
    ) {
        let now = self.now();
        let Some(draft) = self
            .drafts
            .get_mut(at)
            .filter(|draft| draft.message_copy.writing == Some(id))
        else {
            return;
        };
        draft.message_copy.writing = None;
        match answered!(result, CommitMessage) {
            Ok(written) => {
                let subject = plain::one_line(&written.subject);
                let body = plain::prose(written.body.trim());
                draft.message = if body.is_empty() {
                    subject
                } else {
                    format!("{subject}\n\n{body}")
                };
                draft.message_copy.note = (!written.provenance.generated_by_errand)
                    .then(|| fallback_words("This", written.provenance.fallback_reason.as_deref()));
            }
            Err(failure) => {
                draft.message_copy.note = Some(failure.guidance(&at.origin, None, now).message);
            }
        }
    }

    pub(super) fn take_pull_request_draft(
        &mut self,
        id: u64,
        at: &WorktreeAt,
        result: Result<WorkResponse, WorkFailure>,
    ) {
        let now = self.now();
        let Some(draft) = self
            .drafts
            .get_mut(at)
            .filter(|draft| draft.pull_request_copy.writing == Some(id))
        else {
            return;
        };
        draft.pull_request_copy.writing = None;
        match answered!(result, PullRequestDraft) {
            Ok(written) => {
                if !draft.title_edited {
                    draft.title = plain::one_line(&written.title);
                }
                if !draft.body_edited {
                    draft.body = plain::prose(written.body.trim());
                    draft.template = written.template.as_deref().map(plain::one_line);
                }
                if draft.named_base().is_none() {
                    draft.known_base = Some(plain::one_line(&written.base_branch));
                }
                draft.pull_request_copy.note = (!written.provenance.generated_by_errand)
                    .then(|| fallback_words("This", written.provenance.fallback_reason.as_deref()));
            }
            Err(failure) => {
                draft.pull_request_copy.note =
                    Some(failure.guidance(&at.origin, None, now).message);
            }
        }
    }

    /// What an action in the Worktree the actions stand open over is to do.
    pub fn actions_reading(&self) -> Option<ActionsReading<'_>> {
        let Some(WorkSheet::Actions(sheet)) = &self.sheet else {
            return None;
        };
        let at = &sheet.place.at;
        let draft = self.drafts.get(at)?;
        let tree = self.tree(at);
        let now = self.now();
        let copy = |text, field| CopyReading {
            text,
            editing: sheet.editing == Some(field),
        };
        let style = self
            .writing_style
            .filter(|_| at.origin == shaman_protocol::Outlook::Local);
        let standing = |copy: &Wording, edited: bool, basis: Option<String>| CopyStanding {
            writing: copy.writing.is_some(),
            follows: if edited {
                Some(YOURS)
            } else {
                style.filter(|_| copy.note.is_none())
            },
            // What was said of the words when they were written matters less
            // than their not being about what would now be committed.
            note: (copy.writing.is_none()
                && copy.of.is_some()
                && basis.is_some()
                && copy.of != basis)
                .then(|| MOVED_SINCE.to_owned())
                .or_else(|| copy.note.clone()),
        };
        let base = draft.named_base().unwrap_or_else(|| {
            draft
                .known_base
                .clone()
                .map_or_else(|| "default".to_owned(), |base| format!("default ({base})"))
        });
        Some(ActionsReading {
            action: draft.action,
            branch: tree
                .and_then(|tree| tree.branch.as_deref())
                .map(plain::one_line),
            makes_branch: draft.makes_branch(),
            draft: draft.draft,
            base: plain::one_line(&base),
            written_base: &draft.base,
            base_suggestions: self.base_suggestions(at),
            editing_base: (sheet.editing == Some(WorkField::BaseBranch))
                .then_some(draft.base.as_str()),
            files: tree
                .filter(|_| draft.action.commits())
                .map(|_| self.files_reading(sheet, draft)),
            message: draft.action.commits().then(|| {
                (
                    copy(&draft.message, WorkField::CommitMessage),
                    standing(
                        &draft.message_copy,
                        draft.message_copy.edited,
                        self.message_basis(at),
                    ),
                )
            }),
            pull_request: draft.action.creates_pull_request().then(|| {
                (
                    copy(&draft.title, WorkField::PullRequestTitle),
                    copy(&draft.body, WorkField::PullRequestBody),
                    standing(
                        &draft.pull_request_copy,
                        draft.title_edited && draft.body_edited,
                        self.pull_request_basis(at),
                    ),
                )
            }),
            template: draft
                .template
                .clone()
                .filter(|_| draft.action.creates_pull_request()),
            phases: phases_of(draft.action, draft.makes_branch()),
            standing: match (self.tree_failure(at), !sheet.settled) {
                (Some(failure), _) => {
                    let guidance = failure.guidance(&at.origin, None, now);
                    Some((guidance.message, guidance.role))
                }
                (None, true) => Some(("Reading what's changed…".to_owned(), StatusRole::Info)),
                (None, false) => None,
            },
            refusal: self.refusal(at),
            unpushed: tree.map_or(0, super::unpushed),
        })
    }

    fn files_reading(&self, sheet: &ActionsSheet, draft: &Draft) -> FilesReading {
        let files = self.files(&sheet.place.at);
        FilesReading {
            total: files.len(),
            chosen: draft.only.as_ref().map(|only| ChosenFiles {
                count: count_chosen(&files, Some(only)),
                focused: sheet
                    .file
                    .as_ref()
                    .and_then(|path| files.iter().position(|file| file.path == *path))
                    .unwrap_or(0),
                files: files.clone(),
                only: only.clone(),
            }),
            changed: files,
        }
    }

    /// The files chosen that are still changed, where not all are committed.
    fn chosen_files(&self, at: &WorktreeAt) -> Option<Vec<String>> {
        let only = self.drafts.get(at)?.only.as_ref()?;
        Some(
            self.files(at)
                .iter()
                .filter(|file| only.contains(&file.path))
                .map(|file| file.path.clone())
                .collect(),
        )
    }

    /// Why nothing may be committed while Sessions work in the Worktree, where
    /// any do.
    fn busy_refusal(&self) -> Option<String> {
        if self.busy.is_empty() {
            return None;
        }
        let mut names = self
            .busy
            .iter()
            .take(BUSY_NAMED)
            .map(|title| format!("“{}”", plain::one_line_within(title, 60)))
            .collect::<Vec<_>>()
            .join(", ");
        if self.busy.len() > BUSY_NAMED {
            names.push_str(&format!(" and {} more", self.busy.len() - BUSY_NAMED));
        }
        let (are, them) = if self.busy.len() == 1 {
            ("is", "it")
        } else {
            ("are", "them")
        };
        Some(format!(
            "{names} {are} working in this worktree — wait for {them} to finish, or choose Push \
             or Create PR"
        ))
    }

    /// Why the action set out for the Worktree `at` cannot be begun as things
    /// stand. The Server judges it again, and says what this cannot see.
    fn refusal(&self, at: &WorktreeAt) -> Option<String> {
        if self.runs.get(at).is_some_and(ActionRun::is_under_way) {
            return Some(ALREADY_RUNNING.to_owned());
        }
        let draft = self.drafts.get(at)?;
        if draft.action.commits()
            && let Some(refusal) = self.busy_refusal()
        {
            return Some(refusal);
        }
        let tree = self.tree(at)?;
        if tree.branch.is_none() && !draft.makes_branch() {
            return Some(if draft.action.commits() {
                "This worktree is on no branch — have a new one made for the commit".to_owned()
            } else {
                "This worktree is on no branch to push".to_owned()
            });
        }
        if draft.action.commits() {
            let files = self.files(at);
            if files.is_empty() {
                return Some(NOTHING_CHANGED.to_owned());
            }
            if count_chosen(&files, draft.only.as_deref()) == 0 {
                return Some("Choose at least one file to commit".to_owned());
            }
        }
        if draft.action.creates_pull_request() && !draft.makes_branch() {
            let onto_itself = match draft.named_base() {
                Some(base) => tree.branch.as_deref() == Some(base.as_str()),
                None => tree.is_default_branch,
            };
            if onto_itself {
                let branch = plain::one_line(tree.branch.as_deref().unwrap_or_default());
                return Some(if draft.action.commits() {
                    format!(
                        "The pull request would merge into {branch} itself — have a new branch \
                         made for it"
                    )
                } else {
                    format!("The pull request would merge into {branch} itself")
                });
            }
        }
        None
    }

    /// The draft of the Worktree the actions are open over, to change what it
    /// is to do: none while one runs there.
    fn draft_to_change(&mut self) -> Option<&mut Draft> {
        let at = self.open_place()?.at;
        if self.runs.contains_key(&at) {
            return None;
        }
        self.notice = None;
        self.drafts.get_mut(&at)
    }

    pub fn choose_action(&mut self, action: GitStackedAction) {
        if let Some(sheet) = self.actions_sheet() {
            sheet.undecided = false;
            sheet.editing = None;
        }
        if let Some(draft) = self.draft_to_change() {
            draft.action = action;
            self.write_wanted_copy(false);
        }
    }

    /// Turns to the action after the one chosen, or the one before.
    pub fn next_action(&mut self, forward: bool) {
        let Some(chosen) = self.draft_to_change().map(|draft| draft.action) else {
            return;
        };
        let at = ACTIONS
            .iter()
            .position(|action| *action == chosen)
            .unwrap_or(0);
        let by = if forward { 1 } else { ACTIONS.len() - 1 };
        self.choose_action(ACTIONS[(at + by) % ACTIONS.len()]);
    }

    pub fn toggle_feature_branch(&mut self) {
        let Some(draft) = self.draft_to_change() else {
            return;
        };
        if !draft.action.commits() {
            self.say(
                "A new branch is made for a commit, and this action makes none",
                StatusRole::Info,
            );
            return;
        }
        draft.feature_branch = !draft.feature_branch;
    }

    pub fn toggle_draft(&mut self) {
        let Some(draft) = self.draft_to_change() else {
            return;
        };
        if !draft.action.creates_pull_request() {
            self.say("This action opens no pull request", StatusRole::Info);
            return;
        }
        draft.draft = !draft.draft;
    }

    /// Turns between committing everything changed and only the files chosen,
    /// which begin as every one there is now: one changed later is not among
    /// them.
    pub fn toggle_files(&mut self) {
        let Some(at) = self.open_place().map(|place| place.at) else {
            return;
        };
        let files = self.files(&at);
        let Some(draft) = self.draft_to_change() else {
            return;
        };
        if !draft.action.commits() {
            self.say("This action commits no files", StatusRole::Info);
            return;
        }
        draft.only = match draft.only.take() {
            Some(_) => None,
            None => Some(Arc::new(
                files.iter().map(|file| file.path.clone()).collect(),
            )),
        };
    }

    pub fn move_file_focus(&mut self, by: isize) {
        let Some(at) = self.open_place().map(|place| place.at) else {
            return;
        };
        let files = self.files(&at);
        if self
            .drafts
            .get(&at)
            .is_none_or(|draft| draft.only.is_none())
        {
            return;
        }
        if let Some(sheet) = self.actions_sheet() {
            let focused = sheet
                .file
                .as_ref()
                .and_then(|path| files.iter().position(|file| file.path == *path))
                .unwrap_or(0);
            let to = focused
                .saturating_add_signed(by)
                .min(files.len().saturating_sub(1));
            sheet.file = files.get(to).map(|file| file.path.clone());
        }
    }

    /// Takes the file `path` in or out of those to commit, or the one the
    /// list stands on.
    pub fn toggle_file(&mut self, path: Option<&str>) {
        let Some(place) = self.open_place() else {
            return;
        };
        let files = self.files(&place.at);
        let named = path.map(str::to_owned).or_else(|| match &self.sheet {
            Some(WorkSheet::Actions(sheet)) => sheet
                .file
                .clone()
                .filter(|path| files.iter().any(|file| file.path == *path))
                .or_else(|| files.first().map(|file| file.path.clone())),
            _ => None,
        });
        let Some(named) = named else {
            return;
        };
        if let Some(only) = self.draft_to_change().and_then(|draft| draft.only.as_mut()) {
            let only = Arc::make_mut(only);
            if !only.remove(&named) {
                only.insert(named.clone());
            }
        }
        if let Some(sheet) = self.actions_sheet() {
            sheet.file = Some(named);
        }
    }

    /// The fields the action shown has words in, in the order Tab walks them.
    fn copy_fields(&self) -> Vec<WorkField> {
        let Some(draft) = self
            .open_place()
            .and_then(|place| self.drafts.get(&place.at))
        else {
            return Vec::new();
        };
        let mut fields = Vec::new();
        if draft.action.commits() {
            fields.push(WorkField::CommitMessage);
        }
        if draft.action.creates_pull_request() {
            fields.extend([WorkField::PullRequestTitle, WorkField::PullRequestBody]);
        }
        fields
    }

    /// Begins writing in `field`, where the action shown has it: one that
    /// stopped may have its words put right before it is tried again.
    pub fn edit_field(&mut self, field: WorkField) {
        self.notice = None;
        let Some(at) = self.open_place().map(|place| place.at) else {
            return;
        };
        if self.runs.get(&at).is_some_and(ActionRun::is_under_way) {
            return;
        }
        let has = match field {
            WorkField::BaseBranch => self
                .drafts
                .get(&at)
                .is_some_and(|draft| draft.action.creates_pull_request()),
            field => self.copy_fields().contains(&field),
        };
        if !has {
            let why = match field {
                WorkField::CommitMessage => "This action makes no commit",
                _ => "This action opens no pull request",
            };
            self.say(why, StatusRole::Info);
            return;
        }
        if let Some(sheet) = self.actions_sheet() {
            sheet.editing = Some(field);
        }
    }

    /// The branches known to be there to merge into that hold what is written
    /// of one, but for the branch checked out and what is written whole.
    fn base_suggestions(&self, at: &WorktreeAt) -> Vec<String> {
        let (Some(tree), Some(draft)) = (self.tree(at), self.drafts.get(at)) else {
            return Vec::new();
        };
        if !draft.action.creates_pull_request() {
            return Vec::new();
        }
        let written = draft.base.trim().to_lowercase();
        tree.base_branches
            .iter()
            .filter(|branch| tree.branch.as_ref() != Some(branch))
            .filter(|branch| **branch != draft.base.trim())
            .filter(|branch| branch.to_lowercase().contains(&written))
            // One that is not drawn as it is named would be taken for another.
            .filter(|branch| plain::one_line(branch) == **branch)
            .take(BASES_SUGGESTED)
            .cloned()
            .collect()
    }

    /// Writes `branch` as the one to merge into, or, where none is named, the
    /// first of those suggested. Answers whether anything was written.
    pub fn take_base(&mut self, branch: Option<String>) -> bool {
        let Some(at) = self.open_place().map(|place| place.at) else {
            return false;
        };
        // One written whole is turned into no other that holds its name.
        let whole = |branch: &String| {
            self.drafts
                .get(&at)
                .is_some_and(|draft| draft.base.trim() == branch)
        };
        let is_whole = self
            .tree(&at)
            .is_some_and(|tree| tree.base_branches.iter().any(whole));
        let first = || self.base_suggestions(&at).into_iter().next();
        let Some(branch) = branch.or_else(|| (!is_whole).then(first).flatten()) else {
            return false;
        };
        self.edit_field(WorkField::BaseBranch);
        let taken = matches!(self.text_field(), Some((WorkField::BaseBranch, _)));
        if taken {
            self.set_text(branch);
        }
        taken
    }

    /// Turns to the next field of words, or the one before.
    pub fn next_field(&mut self, forward: bool) {
        let fields = self.copy_fields();
        if let Some(sheet) = self.actions_sheet()
            && let Some(editing) = sheet.editing
            && let Some(at) = fields.iter().position(|field| *field == editing)
        {
            let by = if forward { 1 } else { fields.len() - 1 };
            sheet.editing = Some(fields[(at + by) % fields.len()]);
        }
    }

    /// Leaves the field being written in, what is written in it kept.
    pub fn finish_editing(&mut self) -> bool {
        self.actions_sheet()
            .is_some_and(|sheet| sheet.editing.take().is_some())
    }

    pub(super) fn action_field(&self) -> Option<(WorkField, &str)> {
        let Some(WorkSheet::Actions(sheet)) = &self.sheet else {
            return None;
        };
        let draft = self.drafts.get(&sheet.place.at)?;
        let field = sheet.editing?;
        let text = match field {
            WorkField::CommitMessage => &draft.message,
            WorkField::PullRequestTitle => &draft.title,
            WorkField::PullRequestBody => &draft.body,
            WorkField::BaseBranch => &draft.base,
            WorkField::LinkReference | WorkField::CheckoutReference => return None,
        };
        Some((field, text))
    }

    /// What is written in the field changed: it is the reader's from here on,
    /// and what was being written for it is let go of.
    pub(super) fn write_action_text(&mut self, field: WorkField, text: String) {
        let Some(at) = self.open_place().map(|place| place.at) else {
            return;
        };
        let Some(draft) = self.drafts.get_mut(&at) else {
            return;
        };
        // One its reader clears is nobody's again, and may be written for them.
        let theirs = !text.trim().is_empty();
        let by_reader = |copy: &mut Wording| {
            copy.writing = None;
            copy.note = None;
        };
        match field {
            WorkField::CommitMessage => {
                draft.message = plain::prose(&text);
                draft.message_copy.edited = theirs;
                by_reader(&mut draft.message_copy);
            }
            WorkField::PullRequestTitle => {
                draft.title = plain::drawn(&text).into_owned();
                draft.title_edited = theirs;
                by_reader(&mut draft.pull_request_copy);
            }
            WorkField::PullRequestBody => {
                draft.body = plain::prose(&text);
                draft.body_edited = theirs;
                by_reader(&mut draft.pull_request_copy);
            }
            WorkField::BaseBranch => draft.base = plain::drawn(&text).into_owned(),
            WorkField::LinkReference | WorkField::CheckoutReference => {}
        }
    }

    /// What the action set out for `place` asks for: the words shown, and
    /// none where none are. Which files it commits is the plan's to say.
    fn request_of(&self, place: &Workplace) -> Option<StackedGitActionRequest> {
        let draft = self.drafts.get(&place.at)?;
        let said = |text: &str| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
        let commits = draft.action.commits();
        let opens = draft.action.creates_pull_request();
        Some(StackedGitActionRequest {
            directory: place.root.clone(),
            action: draft.action,
            session_id: place.session,
            feature_branch: draft.makes_branch(),
            file_paths: None,
            draft: draft.draft && opens,
            base_branch: draft.named_base().filter(|_| opens),
            commit_message: said(&draft.message).filter(|_| commits),
            pr_title: said(&draft.title).filter(|_| opens),
            pr_body: said(&draft.body).filter(|_| opens),
            // Said of what it is confirmed at: see `ActionPlan::of`.
            expected_branch: None,
            expected_head: None,
            expected_files: None,
        })
    }
}
