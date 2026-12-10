//! Beginning a git action, following it, stopping it, and trying again what
//! stopped part way.

use shaman_protocol::{GitActionError, GitActionErrorKind, StackedGitActionRequest};

use super::*;

impl PullRequestWork {
    /// Begins the action set out, where what it does is what its reader was
    /// last shown, or says why it is not begun.
    pub fn begin_action(&mut self) {
        self.notice = None;
        self.finish_editing();
        let Some(place) = self.open_place() else {
            return;
        };
        if self.runs.contains_key(&place.at) {
            return;
        }
        let Some(plan) = self.confirmed_plan() else {
            return;
        };
        // What was still being written is written as it runs instead.
        if let Some(draft) = self.drafts.get_mut(&place.at) {
            draft.message_copy.writing = None;
            draft.pull_request_copy.writing = None;
        }
        let request = plan.request();
        self.begin_run(ActionRun::of(place, plan), request);
    }

    fn begin_run(&mut self, mut run: ActionRun, request: StackedGitActionRequest) {
        let at = run.place().at.clone();
        run.standing = RunStanding::Starting;
        run.id = None;
        run.heard = 0;
        run.ask = self.ask(
            &at.origin,
            Pending::BeginAction(at.clone()),
            WorkRequest::BeginAction(Box::new(request)),
        );
        self.runs.insert(at, run);
    }

    /// Tries the action that stopped in the Worktree shown again from where it
    /// stopped, with its words as they now stand and where that is what its
    /// reader was last shown. One whose end nobody heard is asked after first.
    pub fn retry_action(&mut self) {
        self.notice = None;
        self.finish_editing();
        let Some(place) = self.open_place() else {
            return;
        };
        if self
            .runs
            .get(&place.at)
            .is_none_or(|run| run.retries_from().is_none())
        {
            return;
        }
        if self.next_try(&place.at) == Some(NextTry::AskAgain) {
            self.ask_after(&place.at);
            return;
        }
        let Some(plan) = self.confirmed_plan() else {
            return;
        };
        let Some(mut run) = self.runs.remove(&place.at) else {
            return;
        };
        let from = run.retries_from();
        let request = plan.request();
        run.request = plan.request;
        run.only = plan.only;
        run.began = plan.stands;
        for step in &mut run.phases {
            if step.standing != PhaseStanding::Done {
                step.standing = PhaseStanding::Waiting;
            }
        }
        if let Some(phase) = from {
            run.output.push(
                OutputKind::Said,
                &format!("Trying again from {}", phase_label(phase)),
            );
        }
        self.begin_run(run, request);
    }

    /// Follows the action in `at` once more, from the last of it heard: its
    /// Server may still say what became of it.
    fn ask_after(&mut self, at: &WorktreeAt) {
        let next = self.asked + 1;
        let Some(run) = self.runs.get_mut(at) else {
            return;
        };
        let Some(action_id) = run.id else {
            return;
        };
        for step in &mut run.phases {
            if step.standing == PhaseStanding::Failed {
                step.standing = if run.heard > 0 {
                    PhaseStanding::Running
                } else {
                    PhaseStanding::Waiting
                };
            }
        }
        run.standing = RunStanding::Running { stopping: false };
        run.output
            .push(OutputKind::Said, "Asking again what became of it");
        run.ask = next;
        self.ask(
            &at.origin,
            Pending::FollowAction(at.clone()),
            WorkRequest::FollowAction { action_id },
        );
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
            draft.feature_branch &= !run.has_made_branch();
            // What is left of one nobody heard the end of is for how its
            // Worktree stands to say.
            let unsure = run.commit_is_unsure();
            let after = self.asked;
            if let Some(sheet) = self.actions_sheet() {
                sheet.settle_after(after);
                sheet.undecided = unsure;
            }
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

    pub(in super::super) fn take_begun(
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
                // Its Server runs nothing else here, and begins at what the
                // reader was shown: whatever was tried before came to that.
                run.unsure = false;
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
    pub(in super::super) fn take_followed(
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
                // One its Server no longer tells of is asked after no more;
                // one only the connection was lost to may be.
                if !failure.unanswered {
                    run.id = None;
                }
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

    pub(in super::super) fn take_cancelled(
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
            self.say_of_actions(at, guidance.message, guidance.role);
        }
    }

    /// Says what an answer about the action in `at` came to, where its reader
    /// is looking at it, and otherwise by name.
    fn say_of_actions(&mut self, at: &WorktreeAt, text: String, role: StatusRole) {
        if self
            .actions_sheet()
            .is_some_and(|sheet| sheet.place.at == *at)
        {
            self.say(text, role);
        } else {
            let of = self
                .runs
                .get(at)
                .and_then(|run| run.place().session_reference());
            self.say_elsewhere(of, text);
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
            run.unsure |= run.request.action.commits() && !run.has_committed();
            run.output.push(OutputKind::Failed, why);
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
        let place = run.place().clone();
        let said = run.came_to();
        if let Some(draft) = self.drafts.get_mut(at) {
            if run.has_committed() {
                draft.message.clear();
                draft.message_copy = Wording::default();
                draft.only = None;
            }
            if run.has_made_branch() {
                draft.feature_branch = false;
            }
            if run.has_opened() {
                draft.title.clear();
                draft.body.clear();
                draft.title_edited = false;
                draft.body_edited = false;
                draft.pull_request_copy = Wording::default();
                draft.template = None;
                draft.draft = false;
            }
        }
        let after = self.asked;
        match self.actions_sheet().filter(|sheet| sheet.place.at == *at) {
            // What is left to do is judged by how it left things.
            Some(sheet) => sheet.settle_after(after),
            None => self.say_elsewhere(place.session_reference(), said),
        }
        self.read_tree(at, place.root.clone());
        self.read_branch(&place, false);
    }

    /// Steps back from a field, has an action under way stop, or closes the
    /// actions: one asked to stop already is left to.
    pub(in super::super) fn step_back_from_actions(&mut self) {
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
