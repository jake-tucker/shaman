//! Stacked git actions: what one is to do, the words written for it, and one
//! as it runs.
//!
//! What a reader sets out is kept for each Worktree, so closing it, turning
//! elsewhere and an action that fails all leave it as it was written. An
//! action runs whether or not anyone looks on: at most one in a Worktree, and
//! what each of its phases did stands whatever became of those after, so one
//! that stopped part way is tried again from where it stopped.

use std::collections::{BTreeSet, VecDeque};

use shaman_protocol::{
    GenerateCommitMessageRequest, GeneratePullRequestDraftRequest, GitActionError,
    GitActionErrorKind, GitActionEvent, GitActionEventKind, GitActionId, GitActionOutcome,
    GitActionPhase, GitHookStream, GitStackedAction, StackedGitActionRequest, WorkingTreeChange,
};

use super::{
    Pending, PullRequestWork, WorkFailure, WorkField, WorkOutcome, WorkRequest, WorkResponse,
    WorkSheet, Workplace, WorktreeAt, asks::capitalized, changed_files,
};
use crate::{issues::plain, status::StatusRole};

/// The most lines of what hooks write that are kept.
pub const OUTPUT_LINES: usize = 512;
/// The most bytes of it.
pub const OUTPUT_BYTES: usize = 256 * 1024;

/// What the actions are called.
pub const GIT_ACTIONS: &str = "Git actions";
/// What words not written yet are said to be.
pub const WRITTEN_AS_IT_RUNS: &str = "Left blank, it's written as the action runs";
/// What words being written say meanwhile.
pub const WRITING: &str = "Writing…";
const MOVED_SINCE: &str = "The changes have moved since this was written";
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
    only: Option<BTreeSet<String>>,
    message: String,
    message_copy: Wording,
    title: String,
    body: String,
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
    /// Whether what its Worktree has changed has been read since it opened.
    opened: bool,
    /// Whether the action is still to be chosen by how the Worktree stands.
    undecided: bool,
}

/// Which of its outputs a line of an action's output is from, or that it is
/// said of the action itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputKind {
    /// What the action or a hook is doing, in this Client's words.
    Said,
    /// What went wrong, in this Client's words.
    Failed,
    Stdout,
    Stderr,
}

/// One line of an action's output, safe to draw.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutputLine {
    pub kind: OutputKind,
    pub text: String,
}

/// The last of what an action's hooks wrote: no more than [`OUTPUT_LINES`]
/// lines and [`OUTPUT_BYTES`] bytes of it, the earliest let go of first.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HookOutput {
    lines: VecDeque<OutputLine>,
    bytes: usize,
    let_go: usize,
}

impl HookOutput {
    fn push(&mut self, kind: OutputKind, text: &str) {
        let mut text = plain::drawn(&as_a_terminal_leaves(text)).into_owned();
        text.truncate(text.floor_char_boundary(OUTPUT_BYTES));
        self.bytes += text.len();
        self.lines.push_back(OutputLine { kind, text });
        while self.lines.len() > OUTPUT_LINES || self.bytes > OUTPUT_BYTES {
            let Some(gone) = self.lines.pop_front() else {
                return;
            };
            self.bytes -= gone.text.len();
            self.let_go += 1;
        }
    }

    pub fn lines(&self) -> impl ExactSizeIterator<Item = &OutputLine> + DoubleEndedIterator {
        self.lines.iter()
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// How many lines before those kept were let go of, by which a reader
    /// part way up it stays on the line they were reading.
    pub fn let_go(&self) -> usize {
        self.let_go
    }
}

/// What a terminal would be left showing of one line a hook wrote: its colours
/// and its other sequences are no text, and what it returned to the line's
/// start to write over is gone.
fn as_a_terminal_leaves(line: &str) -> String {
    let line = line.trim_end_matches('\r');
    let mut rest = line.rsplit('\r').next().unwrap_or_default();
    let mut left = String::with_capacity(rest.len());
    while let Some(at) = rest.find('\u{1b}') {
        left.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        rest = &rest[sequence_length(rest)..];
    }
    left.push_str(rest);
    left
}

/// How many bytes of `text`, which follows an escape, are of the sequence it
/// begins: none of one that never ends, whose words a reader should still see.
fn sequence_length(text: &str) -> usize {
    match text.as_bytes().first() {
        Some(b'[') => text[1..]
            .find(|character| matches!(character, '@'..='~'))
            .map_or(0, |at| at + 2),
        Some(b']') => match (text.find('\u{7}'), text.find("\u{1b}\\")) {
            (Some(bell), Some(end)) if bell < end => bell + 1,
            (Some(bell), None) => bell + 1,
            (_, Some(end)) => end + 2,
            (None, None) => 0,
        },
        Some(b'(' | b')') => text.char_indices().nth(2).map_or(text.len(), |(at, _)| at),
        _ => 0,
    }
}

/// How one phase of an action stands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PhaseStanding {
    Waiting,
    Running,
    Done,
    Failed,
    Cancelled,
}

/// One phase of an action, as its steps are drawn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhaseStep {
    pub phase: GitActionPhase,
    pub standing: PhaseStanding,
}

/// How an action stands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RunStanding {
    /// Asked for, its Server not having said it began.
    Starting,
    Running {
        /// Whether it has been asked to stop, its hooks given their time to.
        stopping: bool,
    },
    Finished,
    /// Stopped part way, or refused, and why.
    Failed(GitActionError),
    /// Its Server can no longer say what became of it.
    Lost(String),
}

/// A stacked git action, as it runs or as it ended.
#[derive(Clone, Debug)]
pub struct ActionRun {
    place: Workplace,
    /// What it was begun with: what remains of it, once it is tried again.
    request: StackedGitActionRequest,
    /// The action its reader chose, whatever remains of it.
    action: GitStackedAction,
    phases: Vec<PhaseStep>,
    output: HookOutput,
    standing: RunStanding,
    outcome: GitActionOutcome,
    /// The ask it is begun or followed by.
    ask: u64,
    id: Option<GitActionId>,
    /// The last of its events heard.
    heard: u64,
}

impl ActionRun {
    pub fn action(&self) -> GitStackedAction {
        self.action
    }

    pub fn phases(&self) -> &[PhaseStep] {
        &self.phases
    }

    pub fn output(&self) -> &HookOutput {
        &self.output
    }

    pub fn standing(&self) -> &RunStanding {
        &self.standing
    }

    /// Whether it may still do something.
    pub fn is_under_way(&self) -> bool {
        matches!(
            self.standing,
            RunStanding::Starting | RunStanding::Running { .. }
        )
    }

    /// The phase under way, or the first where none has begun.
    pub fn phase(&self) -> Option<GitActionPhase> {
        self.phases
            .iter()
            .find(|step| step.standing == PhaseStanding::Running)
            .or_else(|| {
                self.phases
                    .iter()
                    .find(|step| step.standing == PhaseStanding::Waiting)
            })
            .map(|step| step.phase)
    }

    /// Where trying it again begins, where it stopped part way: nothing it did
    /// is undone or done again.
    pub fn retries_from(&self) -> Option<GitActionPhase> {
        if !matches!(self.standing, RunStanding::Failed(_) | RunStanding::Lost(_)) {
            return None;
        }
        self.phases
            .iter()
            .find(|step| step.standing != PhaseStanding::Done)
            .map(|step| step.phase)
    }

    /// What it did, a line for each phase that did something, and what its
    /// reader is to do about what went less than well.
    pub fn outcome_lines(&self) -> Vec<(String, StatusRole)> {
        let mut lines = Vec::new();
        let outcome = &self.outcome;
        let unwritten = |copy: &Option<shaman_protocol::CopyProvenance>, what: &str| {
            copy.as_ref()
                .filter(|copy| !copy.generated_by_errand)
                .map(|copy| fallback_words(what, copy.fallback_reason.as_deref()))
        };
        if let Some(branch) = &outcome.branch {
            lines.push((
                format!("Made the branch {}", plain::one_line(&branch.name)),
                StatusRole::Success,
            ));
        }
        if let Some(commit) = &outcome.commit {
            lines.push((
                format!(
                    "Committed {} {}",
                    plain::one_line(commit.sha.get(..7).unwrap_or(&commit.sha)),
                    plain::one_line(&commit.subject)
                ),
                StatusRole::Success,
            ));
            if let Some(why) = unwritten(&commit.copy, "The commit message") {
                lines.push((why, StatusRole::Warning));
            }
            if let Some(problem) = &commit.index_problem {
                lines.push((capitalized(&plain::one_line(problem)), StatusRole::Warning));
            }
        }
        if let Some(push) = &outcome.push {
            let to = format!(
                "{} on {}",
                plain::one_line(&push.branch),
                plain::one_line(&push.remote)
            );
            lines.push((
                if push.up_to_date {
                    format!("{to} was up to date already")
                } else {
                    format!("Pushed to {to}")
                },
                StatusRole::Success,
            ));
        }
        if let Some(opened) = &outcome.pr {
            let number = opened.pull_request.number;
            let title = plain::one_line(&opened.title);
            lines.push((
                match (opened.already_open, opened.is_draft) {
                    (true, _) => format!("#{number} was open already: {title}"),
                    (false, true) => format!("Opened draft #{number}: {title}"),
                    (false, false) => format!("Opened #{number}: {title}"),
                },
                StatusRole::Success,
            ));
            if let Some(why) = unwritten(&opened.copy, "The pull request") {
                lines.push((why, StatusRole::Warning));
            }
            if self.place.session.is_some() && !opened.linked {
                lines.push((
                    format!("#{number} could not be linked to this session"),
                    StatusRole::Warning,
                ));
            }
        }
        lines
    }

    /// The page of the pull request it opened.
    pub fn opened(&self) -> Option<&str> {
        plain::web_url(&self.outcome.pr.as_ref()?.url)
    }

    /// What became of it, in one line for a reader looking elsewhere.
    fn came_to(&self) -> (String, StatusRole) {
        match &self.standing {
            RunStanding::Failed(error) if error.kind == GitActionErrorKind::Cancelled => (
                format!("{} was cancelled", action_label(self.action)),
                StatusRole::Warning,
            ),
            RunStanding::Failed(error) => (
                format!(
                    "{} stopped: {}",
                    action_label(self.action),
                    plain::one_line(&error.message)
                ),
                StatusRole::Error,
            ),
            RunStanding::Lost(why) => (why.clone(), StatusRole::Warning),
            _ => {
                let lines = self.outcome_lines();
                // What its reader is to put right is said over what went well.
                let said = lines
                    .iter()
                    .find(|(_, role)| *role == StatusRole::Warning)
                    .or_else(|| lines.last())
                    .cloned();
                said.unwrap_or_else(|| {
                    (
                        format!("{} finished", action_label(self.action)),
                        StatusRole::Success,
                    )
                })
            }
        }
    }

    pub(super) fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        renames.apply_origin(&mut self.place.at.origin);
    }

    fn mark(&mut self, phase: GitActionPhase, standing: PhaseStanding) {
        match self.phases.iter_mut().find(|step| step.phase == phase) {
            Some(step) => step.standing = standing,
            None => self.phases.push(PhaseStep { phase, standing }),
        }
    }

    /// Every phase under way is done: the next has begun, or all are over.
    fn finish_phase(&mut self) {
        for step in &mut self.phases {
            if step.standing == PhaseStanding::Running {
                step.standing = PhaseStanding::Done;
            }
        }
    }

    fn hear(&mut self, event: GitActionEvent) {
        if event.seq <= self.heard {
            return;
        }
        if event.seq > self.heard + 1 && self.heard > 0 {
            self.output
                .push(OutputKind::Said, "… some output was let go of …");
        }
        self.heard = event.seq;
        match event.event {
            GitActionEventKind::ActionStarted { phases, .. } => {
                for phase in phases {
                    if !self.phases.iter().any(|step| step.phase == phase) {
                        self.mark(phase, PhaseStanding::Waiting);
                    }
                }
            }
            GitActionEventKind::PhaseStarted { phase } => {
                self.finish_phase();
                self.mark(phase, PhaseStanding::Running);
                self.output.push(OutputKind::Said, phase_label(phase));
            }
            GitActionEventKind::HookStarted { hook } => {
                self.output
                    .push(OutputKind::Said, &format!("Running the {hook} hook"));
            }
            GitActionEventKind::HookOutput { stream, text } => {
                let kind = match stream {
                    GitHookStream::Stderr => OutputKind::Stderr,
                    GitHookStream::Stdout | GitHookStream::Unknown => OutputKind::Stdout,
                };
                self.output.push(kind, &text);
            }
            GitActionEventKind::HookFinished { hook, exit_code } => {
                if exit_code == 0 {
                    self.output
                        .push(OutputKind::Said, &format!("The {hook} hook passed"));
                } else {
                    self.output.push(
                        OutputKind::Failed,
                        &format!("The {hook} hook failed with code {exit_code}"),
                    );
                }
            }
            GitActionEventKind::ActionFinished { outcome } => {
                self.finish_phase();
                // One that proved unneeded never began.
                self.phases
                    .retain(|step| step.standing == PhaseStanding::Done);
                self.take_outcome(*outcome);
                self.standing = RunStanding::Finished;
            }
            GitActionEventKind::ActionFailed { outcome } => {
                let error = outcome.error.clone().unwrap_or_else(|| {
                    GitActionError::new(GitActionErrorKind::Unknown, "the action stopped part way")
                });
                let failed = outcome.failed_phase;
                self.take_outcome(*outcome);
                self.fail(error, failed);
            }
            GitActionEventKind::Unknown => {}
        }
    }

    /// Takes in what each phase did, over what those of an earlier try did.
    fn take_outcome(&mut self, outcome: GitActionOutcome) {
        let held = &mut self.outcome;
        held.branch = outcome.branch.or(held.branch.take());
        held.commit = outcome.commit.or(held.commit.take());
        held.push = outcome.push.or(held.push.take());
        held.pr = outcome.pr.or(held.pr.take());
    }

    fn fail(&mut self, error: GitActionError, phase: Option<GitActionPhase>) {
        let standing = if error.kind == GitActionErrorKind::Cancelled {
            PhaseStanding::Cancelled
        } else {
            PhaseStanding::Failed
        };
        let failed = phase
            .filter(|phase| self.phases.iter().any(|step| step.phase == *phase))
            .or_else(|| self.phase());
        // Each phase begins as the one before it is done.
        let at = self
            .phases
            .iter()
            .position(|step| Some(step.phase) == failed);
        for (place, step) in self.phases.iter_mut().enumerate() {
            match at {
                Some(at) if place < at => step.standing = PhaseStanding::Done,
                Some(at) if place == at => step.standing = standing,
                _ => {}
            }
        }
        self.output.push(OutputKind::Failed, &error.message);
        self.standing = RunStanding::Failed(error);
    }

    /// What is left to do of what it was asked: what it made already is made,
    /// so it is tried again past that.
    fn remains(&self, mut request: StackedGitActionRequest) -> StackedGitActionRequest {
        request.action = self.action;
        if self.outcome.branch.is_some() {
            request.feature_branch = false;
        }
        if self.outcome.commit.is_some() {
            request.action = if self.action.creates_pull_request() {
                GitStackedAction::CreatePr
            } else {
                GitStackedAction::Push
            };
            request.feature_branch = false;
            request.file_paths = None;
            request.commit_message = None;
        }
        request
    }
}

/// What words not written by an Agent are told of, and why they were not.
fn fallback_words(what: &str, why: Option<&str>) -> String {
    match why {
        Some(why) => format!(
            "{what} says only what Git does of the change: {}",
            plain::one_line(why)
        ),
        None => format!("{what} says only what Git does of the change"),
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
    /// The files to choose among, and how many are chosen, where not all are
    /// committed.
    pub chosen: Option<(usize, Vec<FileRow>)>,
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
    pub editing_base: Option<&'a str>,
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
        let under_way = self.runs.contains_key(&at);
        let known = self.tree(&at).is_some();
        let smart = self.smart_action(&at);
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
        self.sheet = Some(WorkSheet::Actions(ActionsSheet {
            place: place.clone(),
            editing: None,
            file: None,
            opened: false,
            undecided: preset.is_none() && !known && !under_way,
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
    /// `busy`, by title: none is committed from under, or switched.
    pub fn set_busy(&mut self, busy: Vec<String>) {
        self.busy = busy;
    }

    /// What has just been read of the Worktree `at` settles what its actions,
    /// opened before, were waiting to know.
    pub(super) fn settle_drafts(&mut self, at: &WorktreeAt) {
        let smart = self.smart_action(at);
        let read = self.tree_failure(at).is_none();
        let Some(sheet) = self.actions_sheet().filter(|sheet| sheet.place.at == *at) else {
            return;
        };
        let first = !std::mem::replace(&mut sheet.opened, true);
        let undecided = std::mem::take(&mut sheet.undecided);
        if undecided
            && let Some(action) = smart
            && let Some(draft) = self.drafts.get_mut(at)
        {
            draft.action = action;
        }
        if first && read {
            self.write_wanted_copy(true);
        }
    }

    /// What a commit message is written of: what is changed, of that which is
    /// to be committed.
    fn message_basis(&self, at: &WorktreeAt) -> Option<String> {
        let tree = self.tree(at)?;
        let draft = self.drafts.get(at)?;
        let files = changed_files(tree)
            .into_iter()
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
        let files = changed_files(tree)
            .into_iter()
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
    /// have moved since.
    fn write_wanted_copy(&mut self, opening: bool) {
        let Some(place) = self.open_place() else {
            return;
        };
        let at = place.at.clone();
        if self.runs.contains_key(&at) {
            return;
        }
        let message = self.message_basis(&at);
        let pull_request = self.pull_request_basis(&at);
        let busy = !self.busy.is_empty();
        let Some(draft) = self.drafts.get(&at) else {
            return;
        };
        let wants = |copy: &Wording, blank: bool, basis: &Option<String>| {
            basis.is_some()
                && copy.writing.is_none()
                && !copy.edited
                && copy.of != *basis
                && (blank || opening)
        };
        let message = draft.action.commits()
            && !busy
            && wants(&draft.message_copy, draft.message.is_empty(), &message);
        let pull_request = draft.action.creates_pull_request()
            && !(busy && draft.action.commits())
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

    /// Has the words of the action shown written afresh, in place of what is
    /// there once they are.
    pub fn write_copy_again(&mut self) {
        self.notice = None;
        let Some(place) = self.open_place() else {
            return;
        };
        if self
            .runs
            .get(&place.at)
            .is_some_and(ActionRun::is_under_way)
        {
            return;
        }
        let Some(action) = self.drafts.get(&place.at).map(|draft| draft.action) else {
            return;
        };
        if !action.commits() && !action.creates_pull_request() {
            self.say("Pushing needs no message", StatusRole::Info);
            return;
        }
        if action.commits() {
            self.write_message(&place);
        }
        if action.creates_pull_request() {
            self.write_pull_request(&place);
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
                draft.title = plain::one_line(&written.title);
                draft.body = plain::prose(written.body.trim());
                draft.template = written.template.as_deref().map(plain::one_line);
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
        let standing = |copy: &Wording, basis: Option<String>| CopyStanding {
            writing: copy.writing.is_some(),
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
            editing_base: (sheet.editing == Some(WorkField::BaseBranch))
                .then_some(draft.base.as_str()),
            files: tree
                .filter(|_| draft.action.commits())
                .map(|tree| self.files_reading(sheet, draft, tree)),
            message: draft.action.commits().then(|| {
                (
                    copy(&draft.message, WorkField::CommitMessage),
                    standing(&draft.message_copy, self.message_basis(at)),
                )
            }),
            pull_request: draft.action.creates_pull_request().then(|| {
                (
                    copy(&draft.title, WorkField::PullRequestTitle),
                    copy(&draft.body, WorkField::PullRequestBody),
                    standing(&draft.pull_request_copy, self.pull_request_basis(at)),
                )
            }),
            template: draft
                .template
                .clone()
                .filter(|_| draft.action.creates_pull_request()),
            phases: phases_of(draft.action, draft.makes_branch()),
            standing: match (self.tree_failure(at), self.is_reading_tree(at)) {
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

    fn files_reading(
        &self,
        sheet: &ActionsSheet,
        draft: &Draft,
        tree: &shaman_protocol::WorkingTreeStatus,
    ) -> FilesReading {
        let files = changed_files(tree);
        let focused = sheet
            .file
            .as_ref()
            .and_then(|path| files.iter().position(|file| file.path == *path))
            .unwrap_or(0);
        FilesReading {
            total: files.len(),
            chosen: draft.only.as_ref().map(|only| {
                let rows = files
                    .into_iter()
                    .enumerate()
                    .map(|(at, file)| FileRow {
                        shown: plain::one_line(&file.path),
                        selected: only.contains(&file.path),
                        focused: at == focused,
                        change: file.change,
                        path: file.path,
                    })
                    .collect::<Vec<_>>();
                (rows.iter().filter(|row| row.selected).count(), rows)
            }),
        }
    }

    /// The files chosen that are still changed, where not all are committed.
    fn chosen_files(&self, at: &WorktreeAt) -> Option<Vec<String>> {
        let only = self.drafts.get(at)?.only.as_ref()?;
        let files = changed_files(self.tree(at)?);
        Some(
            files
                .into_iter()
                .filter(|file| only.contains(&file.path))
                .map(|file| file.path)
                .collect(),
        )
    }

    /// Why the action set out for the Worktree `at` cannot be begun as things
    /// stand. The Server judges it again, and says what this cannot see.
    fn refusal(&self, at: &WorktreeAt) -> Option<String> {
        if self.runs.get(at).is_some_and(ActionRun::is_under_way) {
            return Some(ALREADY_RUNNING.to_owned());
        }
        let draft = self.drafts.get(at)?;
        if draft.action.commits() && !self.busy.is_empty() {
            let names = self
                .busy
                .iter()
                .map(|title| format!("“{}”", plain::one_line_within(title, 60)))
                .collect::<Vec<_>>()
                .join(", ");
            let (are, them) = if self.busy.len() == 1 {
                ("is", "it")
            } else {
                ("are", "them")
            };
            return Some(format!(
                "{names} {are} working in this worktree — wait for {them} to finish, or choose \
                 Push or Create PR"
            ));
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
            if changed_files(tree).is_empty() {
                return Some("Nothing is changed to commit".to_owned());
            }
            if self
                .chosen_files(at)
                .is_some_and(|chosen| chosen.is_empty())
            {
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
        let files = self.tree(&at).map(changed_files).unwrap_or_default();
        let Some(draft) = self.draft_to_change() else {
            return;
        };
        if !draft.action.commits() {
            self.say("This action commits no files", StatusRole::Info);
            return;
        }
        draft.only = match draft.only.take() {
            Some(_) => None,
            None => Some(files.into_iter().map(|file| file.path).collect()),
        };
    }

    pub fn move_file_focus(&mut self, by: isize) {
        let Some(at) = self.open_place().map(|place| place.at) else {
            return;
        };
        let files = self.tree(&at).map(changed_files).unwrap_or_default();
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
        let files = self.tree(&place.at).map(changed_files).unwrap_or_default();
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
        if let Some(only) = self.draft_to_change().and_then(|draft| draft.only.as_mut())
            && !only.remove(&named)
        {
            only.insert(named.clone());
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
        let by_reader = |copy: &mut Wording| {
            copy.writing = None;
            copy.edited = true;
            copy.note = None;
        };
        match field {
            WorkField::CommitMessage => {
                draft.message = plain::prose(&text);
                by_reader(&mut draft.message_copy);
            }
            WorkField::PullRequestTitle => {
                draft.title = plain::drawn(&text).into_owned();
                by_reader(&mut draft.pull_request_copy);
            }
            WorkField::PullRequestBody => {
                draft.body = plain::prose(&text);
                by_reader(&mut draft.pull_request_copy);
            }
            WorkField::BaseBranch => draft.base = plain::drawn(&text).into_owned(),
            WorkField::LinkReference | WorkField::CheckoutReference => {}
        }
    }

    /// What the action set out for `place` asks for: the words shown, and
    /// none where none are.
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
            file_paths: self.chosen_files(&place.at).filter(|_| commits),
            draft: draft.draft && opens,
            base_branch: draft.named_base().filter(|_| opens),
            commit_message: said(&draft.message).filter(|_| commits),
            pr_title: said(&draft.title).filter(|_| opens),
            pr_body: said(&draft.body).filter(|_| opens),
        })
    }

    /// Begins the action set out, or says why it cannot be begun.
    pub fn begin_action(&mut self) {
        self.notice = None;
        self.finish_editing();
        let Some(place) = self.open_place() else {
            return;
        };
        if self.runs.contains_key(&place.at) {
            return;
        }
        if let Some(refusal) = self.refusal(&place.at) {
            self.say(refusal, StatusRole::Warning);
            return;
        }
        let Some(request) = self.request_of(&place) else {
            return;
        };
        // What was still being written is written as it runs instead.
        if let Some(draft) = self.drafts.get_mut(&place.at) {
            draft.message_copy.writing = None;
            draft.pull_request_copy.writing = None;
        }
        let action = request.action;
        let phases = phases_of(action, request.feature_branch)
            .into_iter()
            .map(|phase| PhaseStep {
                phase,
                standing: PhaseStanding::Waiting,
            })
            .collect();
        self.begin_run(ActionRun {
            place,
            action,
            request,
            phases,
            output: HookOutput::default(),
            standing: RunStanding::Starting,
            outcome: no_outcome(),
            ask: 0,
            id: None,
            heard: 0,
        });
    }

    fn begin_run(&mut self, mut run: ActionRun) {
        let at = run.place.at.clone();
        run.standing = RunStanding::Starting;
        run.id = None;
        run.heard = 0;
        run.ask = self.ask(
            &at.origin,
            Pending::BeginAction(at.clone()),
            WorkRequest::BeginAction(Box::new(run.request.clone())),
        );
        self.runs.insert(at, run);
    }

    /// Tries the action that stopped in the Worktree shown again from where it
    /// stopped, with its words as they now stand.
    pub fn retry_action(&mut self) {
        self.notice = None;
        self.finish_editing();
        let Some(place) = self.open_place() else {
            return;
        };
        let Some(phase) = self.runs.get(&place.at).and_then(ActionRun::retries_from) else {
            return;
        };
        let Some(written) = self.request_of(&place) else {
            return;
        };
        let Some(mut run) = self.runs.remove(&place.at) else {
            return;
        };
        run.request = run.remains(StackedGitActionRequest {
            // What was set out as it was begun stands; its words are the
            // reader's to have put right since.
            commit_message: written.commit_message,
            pr_title: written.pr_title,
            pr_body: written.pr_body,
            ..run.request.clone()
        });
        if run.request.action.commits() && !self.busy.is_empty() {
            let refusal = {
                self.runs.insert(place.at.clone(), run);
                self.busy_refusal()
            };
            self.say(refusal, StatusRole::Warning);
            return;
        }
        for step in &mut run.phases {
            if step.standing != PhaseStanding::Done {
                step.standing = PhaseStanding::Waiting;
            }
        }
        run.output.push(
            OutputKind::Said,
            &format!("Trying again from {}", phase_label(phase)),
        );
        self.begin_run(run);
    }

    fn busy_refusal(&self) -> String {
        "A session is working in this worktree — wait for it to finish, then try again".to_owned()
    }

    /// Puts aside the action that stopped in the Worktree shown, to set out
    /// another: what it did stands.
    pub fn set_out_again(&mut self) {
        self.notice = None;
        let Some(place) = self.open_place() else {
            return;
        };
        if self.runs.get(&place.at).is_none_or(ActionRun::is_under_way) {
            return;
        }
        if let Some(run) = self.runs.remove(&place.at)
            && let Some(draft) = self.drafts.get_mut(&place.at)
        {
            draft.action = run.remains(run.request.clone()).action;
            draft.feature_branch &= run.outcome.branch.is_none();
        }
        self.read_tree(&place.at, place.root);
    }

    /// Asks the action running in the Worktree shown to stop: what it did
    /// already stands.
    pub fn cancel_action(&mut self) {
        let Some(at) = self.open_place().map(|place| place.at) else {
            return;
        };
        let Some(run) = self.runs.get_mut(&at) else {
            return;
        };
        match run.standing {
            // Stopped as soon as its Server has said which it is.
            RunStanding::Starting | RunStanding::Running { stopping: false } => {
                run.standing = RunStanding::Running { stopping: true };
            }
            _ => return,
        }
        if let Some(action_id) = run.id {
            self.ask(
                &at.origin,
                Pending::CancelAction(at.clone()),
                WorkRequest::CancelAction { action_id },
            );
        }
    }

    pub(super) fn take_begun(
        &mut self,
        id: u64,
        at: &WorktreeAt,
        result: Result<WorkResponse, WorkFailure>,
    ) {
        let now = self.now();
        let next = self.asked + 1;
        let Some(run) = self.runs.get_mut(at).filter(|run| run.ask == id) else {
            return;
        };
        match answered!(result, ActionBegun) {
            Ok(action_id) => {
                let stopping = matches!(run.standing, RunStanding::Running { stopping: true });
                run.id = Some(action_id);
                run.standing = RunStanding::Running { stopping };
                run.ask = next;
                self.ask(
                    &at.origin,
                    Pending::FollowAction(at.clone()),
                    WorkRequest::FollowAction { action_id },
                );
                if stopping {
                    self.ask(
                        &at.origin,
                        Pending::CancelAction(at.clone()),
                        WorkRequest::CancelAction { action_id },
                    );
                }
            }
            Err(failure) if failure.unanswered => self.lose_run(
                at,
                "The connection was lost as the git action began, so whether it ran isn't known \
                 — see what's changed before trying again",
            ),
            Err(failure) => {
                let message = failure.guidance(&at.origin, None, now).message;
                let Some(run) = self.runs.get_mut(at) else {
                    return;
                };
                let error = failure.git.map_or_else(
                    || GitActionError::new(GitActionErrorKind::Unknown, message),
                    |error| *error,
                );
                run.fail(error, None);
                self.end_run(at);
            }
        }
    }

    /// Takes one more thing heard of the action followed in `at`, answering
    /// whether more may come.
    pub(super) fn take_followed(
        &mut self,
        id: u64,
        at: &WorktreeAt,
        result: Result<WorkResponse, WorkFailure>,
    ) -> bool {
        let now = self.now();
        let Some(run) = self
            .runs
            .get_mut(at)
            .filter(|run| run.ask == id && run.is_under_way())
        else {
            return false;
        };
        match answered!(result, ActionEvent) {
            Ok(event) => {
                run.hear(*event);
                let more = run.is_under_way();
                if !more {
                    self.end_run(at);
                }
                more
            }
            Err(failure) => {
                let why = failure.guidance(&at.origin, None, now).message;
                self.lose_run(
                    at,
                    &format!(
                        "{why}. What became of the git action isn't known — see what's changed \
                         before trying again"
                    ),
                );
                false
            }
        }
    }

    pub(super) fn take_cancelled(
        &mut self,
        at: &WorktreeAt,
        result: Result<WorkResponse, WorkFailure>,
    ) {
        let now = self.now();
        // Asked of one that has just ended, it has nothing left to say.
        if let Err(failure) = result
            && let Some(run) = self.runs.get_mut(at)
            && run.standing == (RunStanding::Running { stopping: true })
        {
            run.standing = RunStanding::Running { stopping: false };
            let guidance = failure.guidance(&at.origin, None, now);
            self.say(guidance.message, guidance.role);
        }
    }

    /// What became of the action in `at` can no longer be heard.
    pub(super) fn lose_run(&mut self, at: &WorktreeAt, why: &str) {
        if let Some(run) = self.runs.get_mut(at).filter(|run| run.is_under_way()) {
            let failed = run.phase();
            for step in &mut run.phases {
                if Some(step.phase) == failed {
                    step.standing = PhaseStanding::Failed;
                }
            }
            run.standing = RunStanding::Lost(why.to_owned());
            self.end_run(at);
        }
    }

    /// The action in `at` is over: what it changed is read again, what was
    /// written for what it did is spent, and a reader looking elsewhere is
    /// told.
    fn end_run(&mut self, at: &WorktreeAt) {
        let Some(run) = self.runs.get(at) else {
            return;
        };
        let place = run.place.clone();
        let said = run.came_to();
        if let Some(draft) = self.drafts.get_mut(at) {
            if run.outcome.commit.is_some() {
                draft.message.clear();
                draft.message_copy = Wording::default();
                draft.only = None;
            }
            if run.outcome.branch.is_some() {
                draft.feature_branch = false;
            }
            if run.outcome.pr.is_some() {
                draft.title.clear();
                draft.body.clear();
                draft.pull_request_copy = Wording::default();
                draft.template = None;
                draft.draft = false;
            }
        }
        let watched = self.open_place().is_some_and(|open| open.at == *at);
        if !watched {
            self.say_elsewhere(said.0, said.1);
        }
        self.read_tree(at, place.root.clone());
        self.read_branch(&place, false);
    }

    /// Steps back from a field, has an action under way stop, or closes the
    /// actions: one asked to stop already is left to.
    pub(super) fn step_back_from_actions(&mut self) {
        if self.finish_editing() {
            return;
        }
        let at = self.open_place().map(|place| place.at);
        let stops = at.and_then(|at| self.runs.get(&at)).is_some_and(|run| {
            matches!(
                run.standing,
                RunStanding::Starting | RunStanding::Running { stopping: false }
            )
        });
        if stops {
            self.cancel_action();
        } else {
            self.sheet = None;
        }
    }

    /// What Enter does with the actions as they stand: begins the one set out,
    /// tries one that stopped again, or leaves one that is done with.
    pub fn activate_actions(&mut self) -> WorkOutcome {
        let standing = self
            .open_place()
            .and_then(|place| self.runs.get(&place.at))
            .map(|run| run.standing.clone());
        match standing {
            None => self.begin_action(),
            Some(RunStanding::Finished) => self.sheet = None,
            Some(RunStanding::Failed(_) | RunStanding::Lost(_)) => self.retry_action(),
            Some(RunStanding::Starting | RunStanding::Running { .. }) => {}
        }
        WorkOutcome::Nothing
    }

    /// Opens the pull request the action shown opened.
    pub fn open_created(&self) -> WorkOutcome {
        self.open_place()
            .and_then(|place| self.runs.get(&place.at)?.opened().map(str::to_owned))
            .map_or(WorkOutcome::Nothing, WorkOutcome::OpenLink)
    }
}

fn no_outcome() -> GitActionOutcome {
    GitActionOutcome {
        branch: None,
        commit: None,
        push: None,
        pr: None,
        failed_phase: None,
        error: None,
    }
}
