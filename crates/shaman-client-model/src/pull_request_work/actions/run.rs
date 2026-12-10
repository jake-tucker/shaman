//! One stacked git action, as it runs and as it ended.

use std::{collections::BTreeSet, sync::Arc};

use shaman_protocol::{
    GitActionError, GitActionErrorKind, GitActionEvent, GitActionEventKind, GitActionId,
    GitActionOutcome, GitActionPhase, GitHookStream, GitStackedAction, StackedGitActionRequest,
};

use super::{
    super::{Workplace, WorktreeAt, asks::capitalized},
    HookOutput, OutputKind, action_label, phase_label, phases_of,
    plan::{ActionPlan, Stands},
};
use crate::{issues::plain, status::StatusRole};

/// How much of an error is said to a reader looking elsewhere, in characters.
const SAID_CHARS: usize = 240;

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
    pub(super) request: StackedGitActionRequest,
    /// The only files it was to commit, where not everything changed.
    pub(super) only: Option<Arc<BTreeSet<String>>>,
    /// How its Worktree stood as it was begun, by which a commit nobody heard
    /// of is known not to have been made.
    pub(super) began: Stands,
    /// Whether it may have made a branch or a commit nobody heard of. Only its
    /// Server saying what became of it, or that it has begun another try, says
    /// otherwise: a try refused leaves it as unsure as it was.
    pub(super) unsure: bool,
    /// The action its reader chose, whatever remains of it.
    action: GitStackedAction,
    pub(super) phases: Vec<PhaseStep>,
    pub(super) output: HookOutput,
    pub(super) standing: RunStanding,
    pub(super) outcome: GitActionOutcome,
    /// The ask it is begun or followed by.
    pub(super) ask: u64,
    /// Which it is on its Server, while that may still say what became of it.
    pub(super) id: Option<GitActionId>,
    /// The last of its events heard.
    pub(super) heard: u64,
}

impl ActionRun {
    /// The action `plan` is of in `place`, about to be begun there.
    pub(super) fn of(place: Workplace, plan: ActionPlan) -> Self {
        let ActionPlan {
            request,
            only,
            stands: began,
            ..
        } = plan;
        Self {
            place,
            action: request.action,
            phases: phases_of(request.action, request.feature_branch)
                .into_iter()
                .map(|phase| PhaseStep {
                    phase,
                    standing: PhaseStanding::Waiting,
                })
                .collect(),
            request,
            only,
            began,
            unsure: false,
            output: HookOutput::default(),
            standing: RunStanding::Starting,
            outcome: no_outcome(),
            ask: 0,
            id: None,
            heard: 0,
        }
    }

    pub(super) fn place(&self) -> &Workplace {
        &self.place
    }

    /// The Worktree it runs in.
    pub fn place_at(&self) -> &WorktreeAt {
        &self.place.at
    }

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

    fn is_done(&self, phase: GitActionPhase) -> bool {
        self.phases
            .iter()
            .any(|step| step.phase == phase && step.standing == PhaseStanding::Done)
    }

    /// Whether it made its commit, by what it came to or by what was heard to
    /// begin after it: the rest may have been lost.
    pub(super) fn has_committed(&self) -> bool {
        self.outcome.commit.is_some() || self.is_done(GitActionPhase::Commit)
    }

    pub(super) fn has_made_branch(&self) -> bool {
        self.outcome.branch.is_some() || self.is_done(GitActionPhase::Branch)
    }

    pub(super) fn has_opened(&self) -> bool {
        self.outcome.pr.is_some() || self.is_done(GitActionPhase::Pr)
    }

    /// Whether nobody can say what became of it yet, but its Server may once
    /// it is asked again.
    pub(super) fn may_be_asked_after(&self) -> bool {
        matches!(self.standing, RunStanding::Lost(_)) && self.id.is_some()
    }

    /// Whether it may have made a branch or a commit nobody heard of.
    pub(super) fn commit_is_unsure(&self) -> bool {
        self.unsure && !self.has_committed()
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
    pub(super) fn came_to(&self) -> String {
        match &self.standing {
            RunStanding::Failed(error) if error.kind == GitActionErrorKind::Cancelled => {
                format!("{} was cancelled", action_label(self.action))
            }
            RunStanding::Failed(error) => format!(
                "{} stopped: {}",
                action_label(self.action),
                plain::one_line_within(&error.message, SAID_CHARS)
            ),
            RunStanding::Lost(why) => why.clone(),
            _ => {
                let lines = self.outcome_lines();
                // What its reader is to put right is said over what went well.
                lines
                    .iter()
                    .find(|(_, role)| *role == StatusRole::Warning)
                    .or_else(|| lines.last())
                    .map(|(line, _)| line.clone())
                    .unwrap_or_else(|| format!("{} finished", action_label(self.action)))
            }
        }
    }

    pub(in super::super) fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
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

    pub(super) fn hear(&mut self, event: GitActionEvent) {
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
                self.unsure = false;
                self.finish_phase();
                // One that proved unneeded never began.
                self.phases
                    .retain(|step| step.standing == PhaseStanding::Done);
                self.take_outcome(*outcome);
                self.standing = RunStanding::Finished;
            }
            GitActionEventKind::ActionFailed { outcome } => {
                self.unsure = false;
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

    pub(super) fn fail(&mut self, error: GitActionError, phase: Option<GitActionPhase>) {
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
        // A hook that refused has had that said of it as it ended.
        let said = error.kind == GitActionErrorKind::HookFailed
            && self
                .output
                .lines()
                .next_back()
                .is_some_and(|line| line.kind == OutputKind::Failed);
        if !said {
            for line in error.message.lines() {
                self.output.push(OutputKind::Failed, line);
            }
        }
        self.standing = RunStanding::Failed(error);
    }

    /// What is left to do of what it was asked: what it made already is made,
    /// so it is tried again past that.
    pub(super) fn remains(&self, mut request: StackedGitActionRequest) -> StackedGitActionRequest {
        request.action = self.action;
        if self.has_made_branch() {
            request.feature_branch = false;
        }
        if self.has_committed() {
            request.action = if self.action.creates_pull_request() {
                GitStackedAction::CreatePr
            } else {
                GitStackedAction::Push
            };
            request.feature_branch = false;
            request.commit_message = None;
        }
        request
    }
}

/// What words not written by an Agent are told of, and why they were not.
pub(super) fn fallback_words(what: &str, why: Option<&str>) -> String {
    match why {
        Some(why) => format!(
            "{what} says only what Git does of the change: {}",
            plain::one_line(why)
        ),
        None => format!("{what} says only what Git does of the change"),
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
