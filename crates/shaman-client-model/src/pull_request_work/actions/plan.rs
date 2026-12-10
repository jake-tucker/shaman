//! What an action would do as things stand, and whether its reader has been
//! shown it.
//!
//! An action leaves this machine, and nothing undoes it, so a key pressed
//! confirms only what it was pressed over. A Client tells the model each plan
//! it has drawn whole; the plan confirmed is the last of those, where nothing
//! has moved since and where the key is not one still carried over from what
//! opened it. Where any of that fails, nothing is begun and the reader is
//! asked again.

use shaman_protocol::{
    GitActionPhase, GitStackedAction, SessionTimestamp, StackedGitActionRequest, WorkingTreeStatus,
};

use super::{super::ChangedFile, *};

/// How long after what an action does is first shown, or after a press that
/// confirmed nothing, the next may confirm it, in milliseconds: a key pressed
/// twice or held down never does.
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
    files: Vec<ChangedFile>,
}

impl Stands {
    fn of(tree: &WorkingTreeStatus) -> Self {
        Self {
            branch: tree.branch.clone(),
            head: tree.head_sha.clone(),
            files: changed_files(tree),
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
    pub(in super::super) request: StackedGitActionRequest,
    /// Where it goes on from, for one tried again.
    retries: Option<GitActionPhase>,
    pub(super) stands: Stands,
}

impl ActionPlan {
    pub fn action(&self) -> GitStackedAction {
        self.request.action
    }

    /// What it does, in one sentence.
    pub fn words(&self) -> String {
        let action = self.request.action;
        let branch = plain::one_line(self.stands.branch.as_deref().unwrap_or("this branch"));
        let mut does = Vec::new();
        if action.commits() {
            let files = self
                .request
                .file_paths
                .as_ref()
                .map_or(self.stands.files.len(), Vec::len);
            let files = if files == 1 {
                "1 file".to_owned()
            } else {
                format!("{files} files")
            };
            does.push(if self.request.feature_branch {
                format!("commits {files} to a new branch")
            } else {
                format!("commits {files} to {branch}")
            });
        }
        if action.pushes() {
            does.push(if action.commits() {
                "pushes it".to_owned()
            } else {
                format!("pushes {branch}")
            });
        }
        if action.creates_pull_request() {
            let draft = if self.request.draft { "draft " } else { "" };
            let into = self
                .request
                .base_branch
                .as_deref()
                .map(|base| format!(" into {}", plain::one_line(base)))
                .unwrap_or_default();
            does.push(if action.commits() {
                format!("opens a {draft}pull request{into}")
            } else {
                format!("opens a {draft}pull request of {branch}{into}, pushing it where needed")
            });
        }
        let last = does.pop().unwrap_or_default();
        if does.is_empty() {
            format!("This {last}")
        } else {
            format!("This {} and {last}", does.join(", "))
        }
    }

    /// The first line of the message it commits with, where it has one.
    pub fn message(&self) -> Option<String> {
        let first = self.request.commit_message.as_deref()?.lines().next()?;
        Some(plain::one_line(first)).filter(|line| !line.is_empty())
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
    }
}

/// The plan its reader was last shown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Shown {
    plan: ActionPlan,
    /// When a plan was first shown since the actions were opened, or since
    /// their reader was last asked again.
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
    /// Client that draws it whole says so by [`Self::note_plan_shown`].
    pub fn action_plan(&self) -> Option<ActionPlan> {
        let Some(WorkSheet::Actions(sheet)) = &self.sheet else {
            return None;
        };
        let at = &sheet.place.at;
        if !sheet.settled || self.tree_failure(at).is_some() {
            return None;
        }
        let stands = Stands::of(self.tree(at)?);
        match self.runs.get(at) {
            Some(run) => {
                let NextTry::From(phase) = self.next_try(at)? else {
                    return None;
                };
                if self.retry_refusal(at).is_some() {
                    return None;
                }
                Some(ActionPlan {
                    request: self.retry_request(run)?,
                    retries: Some(phase),
                    stands,
                })
            }
            None => {
                if self.refusal(at).is_some() {
                    return None;
                }
                Some(ActionPlan {
                    request: self.request_of(&sheet.place)?,
                    retries: None,
                    stands,
                })
            }
        }
    }

    /// A Client drew `plan` whole, at `at`.
    pub fn note_plan_shown(&mut self, plan: ActionPlan, at: SessionTimestamp) {
        let Some(sheet) = self.actions_sheet() else {
            return;
        };
        match &mut sheet.shown {
            Some(shown) => {
                shown.moved |= plan.has_moved_from(&shown.plan);
                shown.plan = plan;
            }
            shown @ None => {
                *shown = Some(Shown {
                    plan,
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
        let Some(shown) = &sheet.shown else {
            self.say(NOT_SHOWN, StatusRole::Info);
            return None;
        };
        if shown.moved || shown.plan != plan && plan.has_moved_from(&shown.plan) {
            sheet.shown = None;
            self.say(MOVED, StatusRole::Warning);
            return None;
        }
        if shown.plan != plan {
            sheet.shown = None;
            self.say(NOT_SHOWN, StatusRole::Info);
            return None;
        }
        let quiet_from = shown.since.0.max(pressed.map_or(0, |pressed| pressed.0));
        if now.0 < quiet_from.saturating_add(CONFIRMS_AFTER_MS) {
            self.say(
                format!("Press once more to {}", action_verb(plan.action())),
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

    /// What trying again the action that stopped in the Worktree `at` does:
    /// nothing where whether it made a commit is not known and the branch has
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
        let tree = self.tree(at)?;
        if changed_files(tree).is_empty() {
            return Some(NOTHING_CHANGED.to_owned());
        }
        request
            .file_paths
            .is_some_and(|paths| paths.is_empty())
            .then(|| FILES_GONE.to_owned())
    }

    /// What trying `run` again asks for: what it did already left out, and
    /// its words as its reader has put them right since.
    pub(super) fn retry_request(&self, run: &ActionRun) -> Option<StackedGitActionRequest> {
        let written = self.request_of(run.place())?;
        let mut request = run.remains(StackedGitActionRequest {
            commit_message: written.commit_message,
            pr_title: written.pr_title,
            pr_body: written.pr_body,
            ..run.request.clone()
        });
        if let (Some(paths), Some(tree)) = (&mut request.file_paths, self.tree(&run.place().at)) {
            let changed = changed_files(tree);
            paths.retain(|path| changed.iter().any(|file| file.path == *path));
        }
        Some(request)
    }
}
