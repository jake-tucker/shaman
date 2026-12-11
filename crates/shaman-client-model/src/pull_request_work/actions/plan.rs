//! What an action would do as things stand, and whether its reader has been
//! shown it.
//!
//! An action leaves this machine, and nothing undoes it, so a key pressed
//! confirms only what it was pressed over. A Client tells the model each plan
//! it has drawn whole; the plan confirmed is the last of those, where nothing
//! of it has changed for long enough to be read, and nothing it acts on has
//! moved. Where any of that fails, nothing is begun and the reader is asked
//! again. What is sent names the branch and the commit it was shown at, so its
//! Server refuses it of any other.
//!
//! # What a Client does
//!
//! - It draws [`PullRequestWork::action_plan`] before an action is begun and
//!   before one is tried again: every one of [`ActionPlan::steps`], each of
//!   which it may cut short only saying so, with the whole of it somewhere its
//!   reader can turn to, and the files it commits counted, with a list of them
//!   to look through.
//! - Once all of that stands on the screen, with nothing over it and the keys
//!   its own, it says so by [`PullRequestWork::note_plan_shown`]. Where there
//!   is no room for it, it says nothing to the model and tells its reader how
//!   to make some: otherwise no press ever confirms and nobody knows why. What
//!   the model says of a press must not itself take that room.
//! - It notes the plan again on every frame that draws it, or at the least on
//!   the first after the plan changed and after every press: a press that
//!   confirmed nothing may have let go of what was shown, and then only a plan
//!   noted since is confirmed.
//! - Whether trying again is offered comes of [`PullRequestWork::next_try`]
//!   alone, never of how the action stopped: none means it may not be, and
//!   [`PullRequestWork::retry_refusal`] says why. [`NextTry::AskAgain`] needs
//!   no plan.

use std::{collections::BTreeSet, sync::Arc};

use shaman_protocol::{
    EXPECTED_FILES_BYTES, GitActionPhase, GitStackedAction, PushTarget, SessionTimestamp,
    StackedGitActionRequest, WorkingTreeStatus,
};

use super::{super::ChangedFile, *};

/// How long after a plan is first shown as it stands, or after a press that
/// confirmed nothing, the next may confirm it, in milliseconds: a key pressed
/// twice or held down never does, nor one pressed as something changed.
pub const CONFIRMS_AFTER_MS: u64 = 400;

const NOT_SHOWN: &str = "Look over what this does first, then press again";
const MOVED: &str = "What's here has changed since it was shown — look it over, then press again";
const READING: &str = "Still reading what's changed here";
const READING_AGAIN: &str = "Reading what's changed here again";
const UNSURE: &str = "Whether it made its commit isn't known, and the branch has moved since — \
                      set out another to see what is left to do";
const FILES_GONE: &str = "None of the files it was to commit is changed any more";
const BUSY_RETRY: &str =
    "A session is working in this worktree — wait for it to finish, then try again";

/// How a Worktree stands, by what an action there acts on.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Stands {
    pub(super) branch: Option<String>,
    pub(super) head: Option<String>,
    files: Arc<[ChangedFile]>,
}

impl Stands {
    fn of(tree: &WorkingTreeStatus, files: Arc<[ChangedFile]>) -> Self {
        Self {
            branch: tree.branch.clone(),
            head: tree.head_sha.clone(),
            files,
        }
    }

    /// Whether `tree` is on the branch and at the commit this is.
    pub(super) fn is_where(&self, tree: &WorkingTreeStatus) -> bool {
        self.branch == tree.branch && self.head == tree.head_sha
    }
}

/// What an action is to do, as a Client shows it before it is begun.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActionPlan {
    /// What it asks for, but for which files: see [`Self::request`].
    pub(super) request: StackedGitActionRequest,
    /// The only files it commits, where not everything changed.
    pub(super) only: Option<Arc<BTreeSet<String>>>,
    /// Where it goes on from, for one tried again.
    retries: Option<GitActionPhase>,
    pub(super) stands: Stands,
    /// Where what it pushes goes, where its Server says.
    target: Option<PushTarget>,
    /// The branch a pull request naming none is known to merge into.
    base: Option<String>,
}

impl ActionPlan {
    /// `request`, of a Worktree standing as `tree` does, refused by its Server
    /// of one that stands anywhere else.
    fn of(
        mut request: StackedGitActionRequest,
        only: Option<Arc<BTreeSet<String>>>,
        retries: Option<GitActionPhase>,
        tree: &WorkingTreeStatus,
        files: Arc<[ChangedFile]>,
        base: Option<String>,
    ) -> Self {
        let stands = Stands::of(tree, files);
        request.expected_branch = stands.branch.clone();
        request.expected_head = stands.head.clone();
        Self {
            target: if request.feature_branch {
                tree.new_branch_push_target.clone()
            } else {
                tree.push_target.clone()
            },
            only: only.filter(|_| request.action.commits()),
            request,
            retries,
            stands,
            base,
        }
    }

    pub fn action(&self) -> GitStackedAction {
        self.request.action
    }

    /// What its Server is asked for, the files it commits named where not
    /// everything changed is, and otherwise said to have been shown, as many of
    /// them as there is room for, so that none is left out of it unsaid.
    pub(in super::super) fn request(&self) -> StackedGitActionRequest {
        let mut request = self.request.clone();
        request.file_paths = self.only.as_ref().map(|only| {
            self.stands
                .files
                .iter()
                .filter(|file| only.contains(&file.path))
                .map(|file| file.path.clone())
                .collect()
        });
        if request.action.commits() && request.file_paths.is_none() {
            let mut room = EXPECTED_FILES_BYTES;
            let shown = self.stands.files.iter().map_while(|file| {
                // Its quotes and the comma after it beside it.
                room = room.checked_sub(file.path.len() + 3)?;
                Some(file.path.clone())
            });
            request.expected_files = Some(shown.collect());
        }
        request
    }

    /// The files it commits: none where it commits none.
    pub fn files(&self) -> Arc<[ChangedFile]> {
        if !self.request.action.commits() {
            return Arc::default();
        }
        match &self.only {
            None => self.stands.files.clone(),
            Some(only) => self
                .stands
                .files
                .iter()
                .filter(|file| only.contains(&file.path))
                .cloned()
                .collect(),
        }
    }

    /// What it does, a sentence for each thing that leaves the Worktree as it
    /// is now: what is committed, and to which branch; where that is pushed;
    /// and the pull request opened. Each is plain and on one line, however
    /// long.
    pub fn steps(&self) -> Vec<String> {
        let request = &self.request;
        let action = request.action;
        let branch = plain::one_line(self.stands.branch.as_deref().unwrap_or("this branch"));
        let first_line = |text: &Option<String>| {
            let line = plain::one_line(text.as_deref()?.lines().next()?);
            Some(line).filter(|line| !line.is_empty())
        };
        let mut steps = Vec::new();
        if action.commits() {
            let files = match count_chosen(&self.stands.files, self.only.as_deref()) {
                1 => "1 file".to_owned(),
                files => format!("{files} files"),
            };
            let to = if request.feature_branch {
                "a new branch, named as it runs".to_owned()
            } else {
                branch.clone()
            };
            steps.push(match first_line(&request.commit_message) {
                Some(subject) => format!("Commits {files} to {to}: “{subject}”"),
                None => format!("Commits {files} to {to}, with a message written as it runs"),
            });
        }
        if action.pushes() || action.creates_pull_request() {
            let what = if action.commits() { "it" } else { &branch };
            let to = match &self.target {
                Some(target) => format!(" to {}", target_words(target, &branch)),
                None => ", and its server doesn't say where".to_owned(),
            };
            let where_needed = if action.pushes() {
                ""
            } else {
                ", where it isn't there already"
            };
            steps.push(format!("Pushes {what}{to}{where_needed}"));
        }
        if action.creates_pull_request() {
            let draft = if request.draft { "draft " } else { "" };
            let into = request
                .base_branch
                .as_deref()
                .or(self.base.as_deref())
                .map_or_else(|| "the default base".to_owned(), plain::one_line);
            steps.push(match first_line(&request.pr_title) {
                Some(title) => format!("Opens a {draft}pull request into {into}: “{title}”"),
                None => {
                    format!("Opens a {draft}pull request into {into}, titled as it runs")
                }
            });
        }
        steps
    }

    /// Whether what it acts on is not what `held` acted on, whatever its
    /// reader has chosen since: a file changed matters to a commit alone.
    fn has_moved_from(&self, held: &Self) -> bool {
        self.retries != held.retries
            || self.stands.branch != held.stands.branch
            || self.stands.head != held.stands.head
            || self.request.action.commits()
                && held.request.action.commits()
                && self.stands.files != held.stands.files
            || self.request.action == held.request.action
                && self.request.feature_branch == held.request.feature_branch
                && self.target != held.target
    }
}

/// Where `target` is, for a push of `branch`: the branch there named only
/// where it goes by another name.
fn target_words(target: &PushTarget, branch: &str) -> String {
    let remote = plain::one_line(&target.remote);
    let there = target
        .branch
        .as_deref()
        .map(plain::one_line)
        .filter(|there| there != branch)
        .map(|there| format!("{there} on "))
        .unwrap_or_default();
    let repository = target
        .repository
        .as_deref()
        .map(|repository| {
            let repository = plain::one_line(repository);
            match target.host.as_deref().map(plain::one_line) {
                Some(host) if host != "github.com" => format!(" ({host}/{repository})"),
                _ => format!(" ({repository})"),
            }
        })
        .unwrap_or_default();
    format!("{there}{remote}{repository}")
}

/// The plan its reader was last shown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Shown {
    plan: Box<ActionPlan>,
    /// When it was first shown just as it is.
    since: SessionTimestamp,
    /// Whether what it acts on moved between two it was shown.
    moved: bool,
}

/// What trying again an action that stopped comes to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NextTry {
    /// Goes on from this phase.
    From(GitActionPhase),
    /// Asks its Server again what became of it, which changes nothing.
    AskAgain,
}

impl PullRequestWork {
    /// What Enter, or trying again, would do as everything stands: none while
    /// how the Worktree stands is being read, and where it cannot be begun. A
    /// Client draws it, and once every step of it stands on the screen says so
    /// by [`Self::note_plan_shown`]; see the module's own words.
    pub fn action_plan(&self) -> Option<ActionPlan> {
        let Some(WorkSheet::Actions(sheet)) = &self.sheet else {
            return None;
        };
        let at = &sheet.place.at;
        if !sheet.settled || self.tree_failure(at).is_some() {
            return None;
        }
        let tree = self.tree(at)?;
        let base = self.drafts.get(at)?.known_base.clone();
        match self.runs.get(at) {
            Some(run) => {
                let NextTry::From(phase) = self.next_try(at)? else {
                    return None;
                };
                if self.retry_refusal(at).is_some() {
                    return None;
                }
                let request = self.retry_request(run)?;
                let only = run.only.clone();
                let files = self.files(at);
                Some(ActionPlan::of(
                    request,
                    only,
                    Some(phase),
                    tree,
                    files,
                    base,
                ))
            }
            None => {
                if self.refusal(at).is_some() {
                    return None;
                }
                let request = self.request_of(&sheet.place)?;
                let only = self.drafts.get(at)?.only.clone();
                let files = self.files(at);
                Some(ActionPlan::of(request, only, None, tree, files, base))
            }
        }
    }

    /// A Client drew `plan`, every step of it on the screen with nothing over
    /// it, at `at` by the clock it tells [`Self::tick`]. Only a plan noted
    /// since the last press that confirmed nothing is confirmed by the next,
    /// so one is noted again after each; noting one twice is no harm.
    pub fn note_plan_shown(&mut self, plan: ActionPlan, at: SessionTimestamp) {
        let Some(sheet) = self.actions_sheet() else {
            return;
        };
        match &mut sheet.shown {
            Some(shown) => {
                if *shown.plan != plan {
                    shown.moved |= plan.has_moved_from(&shown.plan);
                    shown.since = at;
                    *shown.plan = plan;
                }
            }
            shown @ None => {
                *shown = Some(Shown {
                    plan: Box::new(plan),
                    since: at,
                    moved: false,
                });
            }
        }
    }

    /// The plan a press just made confirms, or none, its reader told why.
    pub(super) fn confirmed_plan(&mut self) -> Option<ActionPlan> {
        let now = self.now();
        let plan = self.action_plan();
        let sheet = self.actions_sheet()?;
        let pressed = sheet.pressed.replace(now);
        let Some(plan) = plan else {
            self.say_why_no_plan();
            return None;
        };
        let sheet = self.actions_sheet()?;
        let Some(shown) = &mut sheet.shown else {
            self.say(NOT_SHOWN, StatusRole::Info);
            return None;
        };
        if shown.moved || *shown.plan != plan && plan.has_moved_from(&shown.plan) {
            sheet.shown = None;
            self.say(MOVED, StatusRole::Warning);
            return None;
        }
        if *shown.plan != plan {
            sheet.shown = None;
            self.say(NOT_SHOWN, StatusRole::Info);
            return None;
        }
        // A clock put back leaves what was shown no later than now, so it is
        // waited on no longer than anything else.
        let since = shown.since.0.max(pressed.map_or(0, |pressed| pressed.0));
        if since > now.0 {
            shown.since = now;
        }
        if now.0 < since.min(now.0).saturating_add(CONFIRMS_AFTER_MS) {
            self.say(
                format!(
                    "That was too quick to have been read — wait a moment, then press again to {}",
                    action_verb(plan.action())
                ),
                StatusRole::Info,
            );
            return None;
        }
        sheet.shown = None;
        Some(plan)
    }

    fn say_why_no_plan(&mut self) {
        let Some(place) = self.open_place() else {
            return;
        };
        let at = &place.at;
        let refusal = if self.runs.contains_key(at) {
            self.retry_refusal(at)
        } else {
            self.refusal(at)
        };
        if let Some(refusal) = refusal {
            self.say(refusal, StatusRole::Warning);
        } else if self.tree_failure(at).is_some() {
            self.read_tree(at, place.root.clone());
            self.say(READING_AGAIN, StatusRole::Info);
        } else {
            self.say(READING, StatusRole::Info);
        }
    }

    /// What trying again the action that stopped in the Worktree `at` does,
    /// which is whether a Client offers it, and as what: nothing where whether it made a commit is not known and the branch has
    /// moved, since trying again might commit twice.
    pub fn next_try(&self, at: &WorktreeAt) -> Option<NextTry> {
        let run = self.runs.get(at)?;
        let phase = run.retries_from()?;
        if run.may_be_asked_after() {
            return Some(NextTry::AskAgain);
        }
        if run.commit_is_unsure() && self.tree(at).is_some_and(|tree| !run.began.is_where(tree)) {
            return None;
        }
        Some(NextTry::From(phase))
    }

    /// Why the action that stopped in the Worktree `at` cannot be tried again
    /// as things stand.
    pub fn retry_refusal(&self, at: &WorktreeAt) -> Option<String> {
        let run = self.runs.get(at)?;
        run.retries_from()?;
        let Some(next) = self.next_try(at) else {
            return Some(UNSURE.to_owned());
        };
        if next == NextTry::AskAgain {
            return None;
        }
        let request = self.retry_request(run)?;
        if !request.action.commits() {
            return None;
        }
        if !self.busy.is_empty() {
            return Some(BUSY_RETRY.to_owned());
        }
        self.tree(at)?;
        let files = self.files(at);
        if files.is_empty() {
            return Some(NOTHING_CHANGED.to_owned());
        }
        (count_chosen(&files, run.only.as_deref()) == 0).then(|| FILES_GONE.to_owned())
    }

    /// What trying `run` again asks for: what it did already left out, and
    /// its words and its base as its reader has put them right since.
    pub(super) fn retry_request(&self, run: &ActionRun) -> Option<StackedGitActionRequest> {
        let written = self.request_of(run.place())?;
        Some(run.remains(StackedGitActionRequest {
            commit_message: written.commit_message,
            pr_title: written.pr_title,
            pr_body: written.pr_body,
            base_branch: written.base_branch,
            ..run.request.clone()
        }))
    }
}
