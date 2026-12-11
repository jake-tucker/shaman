//! Owning-Server source control discovery, with no Agent Provider dependencies.
use crate::protocol::{
    GitActionError, GitActionErrorKind, Repository, RepositoryId, RepositoryLocation,
    ResolvedWorkspace, SourceControlAvailability, Workspace,
};
use async_trait::async_trait;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
mod actions;
mod directory_listing;
mod git;
pub mod naming;
mod preparation;
mod pull_requests;
pub use actions::{
    ActionStanding, BranchActions, BranchChanges, Cancellation, Canceller, ChangeBudget,
    CommitChanges, HookEvent, HookWatch, HookedAct, MadeCommit, MadePush, PullRequestTemplate,
    PushRoute, RemoteBranch, RemoteLeads, StagedCommit,
};
pub(crate) use directory_listing::{
    is_directory, is_hidden, list_directory, readable_directory, written_path,
};
pub use git::GitSourceControl;
pub(crate) use preparation::PreparationStore;
pub use pull_requests::{
    BranchStanding, CheckedOutPullRequest, CommitSummary, FetchedPullRequest, GitRemote,
    LocalWorkingTreeStatus, PullRequestCheckedOut, PullRequestCheckoutPlace,
    PullRequestCheckoutPlan, PullRequestCheckoutRefusal, PullRequestPush, WorkingIn,
    sibling_repository_url,
};

/// Shape the durable recovery reading for the branch fate Git actually uses.
/// A deleted branch must leave its last commit reachable through detached
/// recovery; a retained branch keeps the inspected reading unchanged.
pub(crate) fn recovery_for_branch_outcome(
    inspection: &crate::protocol::CheckoutSummary,
    outcome: crate::protocol::CheckoutBranchOutcome,
) -> Result<crate::protocol::CheckoutSummary, &'static str> {
    let mut recovery = inspection.clone();
    if outcome == crate::protocol::CheckoutBranchOutcome::Deleted {
        recovery.revision = match &inspection.revision {
            Some(crate::protocol::CheckoutRevision::Branch {
                commit: Some(commit),
                ..
            }) => Some(crate::protocol::CheckoutRevision::Detached {
                commit: commit.clone(),
            }),
            _ => return Err("A branch without a retained commit cannot be deleted safely"),
        };
    }
    Ok(recovery)
}

/// `url` with the credential it may carry — the user information before the
/// host of a URL spelled with a scheme — put out of sight, as the Log spells
/// a Repository URL. An address of any other form, such as `git@host:path`
/// or a local path, carries none and is answered as it is.
pub(crate) fn without_credentials(url: &str) -> std::borrow::Cow<'_, str> {
    let Some(scheme) = url.find("://") else {
        return url.into();
    };
    let host = scheme + "://".len();
    let authority = url[host..]
        .find(['/', '?', '#'])
        .map_or(&url[host..], |end| &url[host..host + end]);
    match authority.rfind('@') {
        Some(at) => format!("{}***{}", &url[..host], &url[host + at..]).into(),
        None => url.into(),
    }
}

/// `url`, trimmed and with any embedded credentials redacted, or `None` when
/// blank.
pub(crate) fn redacted_repository_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    (!trimmed.is_empty()).then(|| without_credentials(trimmed).into_owned())
}

/// Observable preparation boundaries, injectable for interruption testing and hosts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreparationCheckpoint {
    IntentPersisted,
    BranchCreated,
    RegistrationCreated,
    CheckoutCreated,
    SessionPersisted,
    Admitted,
    IntentRetired,
}

/// What is said of a new Worktree asked of a directory in no Repository.
pub(crate) const NOT_IN_A_REPOSITORY: &str =
    "A new Worktree can only be made in a Repository, and this directory is not in one";

/// What the Worktree a name addresses in a Repository comes to, as an Agent
/// naming one outright for a brokered Subagent finds it: the location
/// `<name>` beneath the managed container, and the branch a Managed Worktree
/// of that name takes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NamedCheckout {
    /// Nothing holds the name: a new Managed Worktree is to be created as
    /// this plan says, on the branch the name takes, from the commit the
    /// source stands at.
    Create(Box<crate::protocol::PreparedCheckout>),
    /// A Worktree of the Repository stands at the location, rooted there, to
    /// be reused as it stands, whoever made it.
    Reuse(PathBuf),
    /// Nothing stands at the location but `branch`, the branch the name
    /// takes, survives, checked out nowhere else: the Worktree `checkout`
    /// names is to be recovered there from that branch's tip.
    Recover {
        checkout: crate::protocol::CheckoutAssociation,
        branch: String,
    },
}

/// Why a name addresses no Worktree that may be created, reused or
/// recovered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NamedCheckoutRefusal {
    /// Something stands at the location that is not a Worktree of the
    /// Repository.
    NotAWorktree { location: PathBuf },
    /// The branch the name takes is checked out in the Worktree at `at`, and
    /// Git checks a branch out in only one at once.
    CheckedOutElsewhere {
        branch: String,
        location: PathBuf,
        at: PathBuf,
    },
    /// Git would refuse the branch the name takes beside `existing`, which
    /// clashes with it as `clash` says.
    BranchConflict {
        branch: String,
        existing: String,
        clash: BranchClash,
    },
    /// An unfinished preparation of a Managed Worktree means to make its
    /// Worktree at the location.
    Reserved { location: PathBuf },
    /// Anything else, in the source control system's own words.
    Unavailable(String),
}

/// How an existing branch keeps Git from creating another beside it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BranchClash {
    /// It has the other's name, differing at most in case, which a
    /// case-insensitive filesystem holds as the same loose ref.
    CaseVariant,
    /// It stands beneath the other's name, which it needs as a directory:
    /// `feature/fix/old` beside `feature/fix`.
    Beneath,
    /// The other would stand beneath its name, which it holds as a branch
    /// rather than a directory: `feature/fix` beside `feature/fix/old`.
    Encloses,
}

/// Why a Clone of a Repository URL made no Workspace. Nothing the Clone
/// began is left at its destination, unless removing it failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CloneFailure {
    /// Something already stands at the destination, which the Clone left as
    /// it was.
    Occupied,
    /// The source control system could not Clone it, in its own words.
    Failed(String),
    /// The Clone was still running when its timeout passed, and was stopped.
    TimedOut,
    /// The Clone failed, or was stopped once its timeout passed, and what it
    /// left at its destination could not be removed, as this says.
    LeftBehind(String),
}

/// A whole clone taking its destination's name, which an owner of its own
/// sees through — naming it, or removing it where it cannot be named —
/// whatever becomes of whoever holds this, or of whoever asked for the
/// Clone: what it comes to is the Workspace made at the destination, as the
/// Clone knows it, or why it could not be named there.
pub struct CloneLanding(
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Workspace, CloneFailure>> + Send>>,
);

impl CloneLanding {
    /// The landing `landing` comes to.
    pub fn new(
        landing: impl std::future::Future<Output = Result<Workspace, CloneFailure>> + Send + 'static,
    ) -> Self {
        Self(Box::pin(landing))
    }
}

impl std::future::Future for CloneLanding {
    type Output = Result<Workspace, CloneFailure>;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        self.0.as_mut().poll(context)
    }
}

impl std::fmt::Debug for CloneLanding {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CloneLanding")
    }
}

/// A directory a Clone is made in, as its Server records it: where it is,
/// and the Server run whose Clone made it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagingRecord {
    pub directory: PathBuf,
    pub run: String,
}

/// Where a Server records the directories its Clones are made in: each
/// before it is made, and forgotten once it is gone, so that what a Clone of
/// a run that died left behind is found again at the next start, and
/// nothing a Clone did not make ever is. Every call blocks, so each is made
/// on a thread of its own.
pub trait StagingRecords: Send + Sync {
    /// Records `record`'s directory as made by its run's Clone.
    fn record(&self, record: &StagingRecord) -> Result<(), String>;
    /// Forgets `directory`, once nothing of a Clone is left there.
    fn forget(&self, directory: &Path) -> Result<(), String>;
    /// Every directory recorded and not yet forgotten.
    fn recorded(&self) -> Result<Vec<StagingRecord>, String>;
}

/// What one Server run's Clones make their directories under: the run,
/// which each marks what it makes with, and the records each is kept in.
#[derive(Clone)]
pub struct CloneStaging {
    run: String,
    records: Arc<dyn StagingRecords>,
}

impl CloneStaging {
    /// A run of its own, recording in `records`.
    pub fn new(records: Arc<dyn StagingRecords>) -> Self {
        Self {
            run: uuid::Uuid::new_v4().to_string(),
            records,
        }
    }

    /// A run of its own, recording in memory alone, so nothing a Clone of
    /// it leaves behind is found again by another: for a host that keeps
    /// nothing, and for a test.
    pub fn in_memory() -> Self {
        Self::new(Arc::new(RecordedInMemory::default()))
    }
}

/// Staging records kept for as long as the process lives.
#[derive(Default)]
struct RecordedInMemory(Mutex<HashMap<PathBuf, String>>);

impl StagingRecords for RecordedInMemory {
    fn record(&self, record: &StagingRecord) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .insert(record.directory.clone(), record.run.clone());
        Ok(())
    }

    fn forget(&self, directory: &Path) -> Result<(), String> {
        self.0.lock().unwrap().remove(directory);
        Ok(())
    }

    fn recorded(&self) -> Result<Vec<StagingRecord>, String> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(directory, run)| StagingRecord {
                directory: directory.clone(),
                run: run.clone(),
            })
            .collect())
    }
}

#[async_trait]
pub trait PreparationObserver: Send + Sync {
    async fn checkpoint(
        &self,
        at: PreparationCheckpoint,
        preparation: &crate::protocol::PreparedCheckout,
    ) -> Result<(), String>;
}

#[async_trait]
pub trait SourceControl: Send + Sync {
    /// Observation point after a Reclaim candidate is selected and before its
    /// Repository mutation guard is acquired. Adapters ordinarily do nothing;
    /// deterministic Server tests use it to admit work in that race window.
    async fn reclaim_candidate_observed(&self, _target: &crate::protocol::CheckoutRemovalTarget) {}

    async fn checkpoint(
        &self,
        _at: PreparationCheckpoint,
        _preparation: &crate::protocol::PreparedCheckout,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn inspect_removal(
        &self,
        _target: &crate::protocol::CheckoutRemovalTarget,
    ) -> Result<crate::protocol::CheckoutRemovalInspection, String> {
        Err("Working-copy removal is unsupported".into())
    }
    async fn removal_branch_outcome(
        &self,
        _target: &crate::protocol::CheckoutRemovalTarget,
        _inspection: &crate::protocol::CheckoutRemovalInspection,
    ) -> Result<crate::protocol::CheckoutBranchOutcome, String> {
        Ok(crate::protocol::CheckoutBranchOutcome::Retained)
    }
    async fn remove_checkout(
        &self,
        _target: &crate::protocol::CheckoutRemovalTarget,
        _inspection: &crate::protocol::CheckoutRemovalInspection,
        _force: bool,
        _branch_outcome: crate::protocol::CheckoutBranchOutcome,
    ) -> Result<crate::protocol::CheckoutBranchOutcome, String> {
        Err("Working-copy removal is unsupported".into())
    }
    /// Remove one freshly inspected Reclaim candidate without force. Adapters
    /// may release only their own verified operation locks before delegating
    /// to the same native removal used by the explicit path.
    async fn reclaim_checkout(
        &self,
        target: &crate::protocol::CheckoutRemovalTarget,
        inspection: &crate::protocol::CheckoutRemovalInspection,
        branch_outcome: crate::protocol::CheckoutBranchOutcome,
        _preparations: &[crate::protocol::PreparedCheckout],
    ) -> Result<crate::protocol::CheckoutBranchOutcome, String> {
        if inspection.requires_force() {
            return Err("Worktree requires force and is not eligible for Reclaim".to_owned());
        }
        self.remove_checkout(target, inspection, false, branch_outcome)
            .await
    }
    /// Retire adapter-owned evidence for a failed preparation after its
    /// Worktree has been removed. Implementations must use exact ownership
    /// proof and compare-and-swap deletion.
    async fn retire_preparation(
        &self,
        _preparation: &crate::protocol::PreparedCheckout,
        _retire_branch: bool,
    ) -> Result<crate::protocol::CheckoutBranchOutcome, String> {
        Err("Preparation ownership retirement is unsupported".into())
    }
    /// Whether this system made `checkout` for Shaman, rather than someone having
    /// made it themselves where Shaman keeps its own. Reclaim removes only what
    /// this answers for, so a system that cannot tell keeps the default and has
    /// nothing removed unattended.
    async fn made_checkout(
        &self,
        _repository: &Repository,
        _checkout: &crate::protocol::CheckoutAssociation,
    ) -> bool {
        false
    }
    /// When `checkout`, made or turned to for a Session yet to begin there,
    /// was last checked out so, where no Turn has run there since: Reclaim
    /// leaves it to that Session until the threshold has passed. An error is a
    /// checkout that could not be asked, which says neither.
    async fn awaiting_session(
        &self,
        _repository: &Repository,
        _checkout: &crate::protocol::CheckoutAssociation,
    ) -> Result<Option<crate::protocol::SessionTimestamp>, String> {
        Ok(None)
    }
    /// A Turn has begun in `checkout`, which awaits no Session any longer.
    async fn session_arrived(
        &self,
        _repository: &Repository,
        _checkout: &crate::protocol::CheckoutAssociation,
    ) -> Result<(), String> {
        Ok(())
    }
    async fn discover(&self, directory: &Path) -> ResolvedWorkspace;
    /// Whether this system Clones a Repository URL into a new directory, as
    /// [`SourceControl::clone_repository`] does. Every system says, as every
    /// one reads directories, so one that cannot Clone says why here and in
    /// what [`SourceControl::clone_repository`] answers.
    fn clone_capability(&self) -> crate::protocol::SourceControlCapability;
    /// Clone the Repository `url` names into `destination`, a directory not
    /// there yet whose parent is, checking out `branch` or the Repository's
    /// default, and answer the Workspace made there as the Clone knows it —
    /// its identity and where and how it is presented — without reading it
    /// again, which [`SourceControl::discover`] does. The Clone is the
    /// system's ordinary one, and asks no one anything: a credential it
    /// cannot find fails it at once. Nothing stands at `destination` until
    /// the Clone is whole, so no half-made one is ever taken for a
    /// Workspace, and nothing standing there is ever replaced: anything
    /// already there, or come to stand there meanwhile, refuses it and is
    /// left as it was. `timeout` bounds making the clone, and the call
    /// answers once it is whole, with its [`CloneLanding`]: giving it its
    /// name — or removing it where it cannot have one — is seen through on
    /// its own whatever the time, and whatever becomes of whoever awaits
    /// it. Whatever the Clone makes on its way is recorded in `staging`,
    /// under its run, before it is made, and forgotten once it is gone. A
    /// Clone that fails leaves nothing behind once it answers; what one
    /// stopped at its deadline, or abandoned, began is removed on its own,
    /// and what a Server that died meanwhile left is removed at the next
    /// start by [`SourceControl::sweep_abandoned_clones`].
    async fn clone_repository(
        &self,
        url: &str,
        destination: &Path,
        branch: Option<&str>,
        timeout: std::time::Duration,
        staging: &CloneStaging,
    ) -> Result<CloneLanding, CloneFailure>;
    /// Waits until everything Clones have left to see through on their own
    /// — naming a whole clone, removing one that cannot be named or was
    /// abandoned — is done: what a stopping Server waits on, a bounded
    /// while, before it lets go.
    async fn settle_clones(&self);
    /// Removes what Clones of a Server run no longer alive recorded in
    /// `staging`'s records and left mid-way, and nothing else — nothing
    /// unrecorded, however it is named — forgetting each record nothing of
    /// a Clone stands at any longer: run at a Server's start, as the
    /// backstop to [`SourceControl::settle_clones`] for a Server that died
    /// or was cut off before its Clones settled.
    async fn sweep_abandoned_clones(&self, staging: &CloneStaging);
    /// Plan a Managed Worktree named from `name`, a fragment already shaped by
    /// [`naming::name_fragment`] or [`naming::proposed_fragment`]. It takes the first of [`naming::numbered`]
    /// whose location and branch are free and whose destination is not
    /// `reserved` by another stored preparation; nothing already holding a
    /// name is displaced to make room. A name differing from a branch only in
    /// case, or clashing with one as a directory, counts as held.
    async fn plan_checkout(
        &self,
        _id: crate::protocol::PreparationId,
        _source: &ResolvedWorkspace,
        _name: &str,
        _reserved: &[PathBuf],
    ) -> Result<crate::protocol::PreparedCheckout, String> {
        Err("Working-copy creation is unsupported".to_owned())
    }
    /// Find what stands for the Worktree `name` addresses in `source`'s
    /// Repository, a name given outright and already shaped by
    /// [`naming::name_fragment`], which is never numbered: the location
    /// `name` beneath the managed container, and the branch a Managed
    /// Worktree called `name` takes there. A Worktree of the Repository
    /// standing at the location is found whatever it stands at. Where nothing
    /// stands there, the branch is found retained, or else a plan is made
    /// for a new Managed Worktree from the commit `source` stands at, as
    /// [`SourceControl::plan_checkout`] makes one under the identity `id`.
    /// Nothing is made or changed here.
    ///
    /// Refused for anything else at the location, a location `reserved` by
    /// another stored preparation, the branch checked out in another
    /// Worktree, and a branch Git would refuse beside the existing ones.
    async fn find_named_checkout(
        &self,
        _id: crate::protocol::PreparationId,
        _source: &ResolvedWorkspace,
        _name: &str,
        _reserved: &[PathBuf],
    ) -> Result<NamedCheckout, NamedCheckoutRefusal> {
        Err(NamedCheckoutRefusal::Unavailable(
            "Working-copy creation is unsupported".to_owned(),
        ))
    }
    async fn prepare_checkout(
        &self,
        _plan: &crate::protocol::PreparedCheckout,
    ) -> Result<ResolvedWorkspace, String> {
        Err("Working-copy creation is unsupported".to_owned())
    }

    /// Validate a retained working copy, restoring an absent one when supported.
    /// Report recreation after all adapter-owned initialization succeeds, including
    /// when resuming a partial attempt, so every native connection can reconnect.
    async fn recover_checkout(
        &self,
        _repository: &Repository,
        checkout: &crate::protocol::CheckoutAssociation,
    ) -> Result<crate::protocol::CheckoutRecovery, String> {
        let reading = self.observe(checkout).await;
        if matches!(reading.availability, SourceControlAvailability::Available) {
            Ok(crate::protocol::CheckoutRecovery {
                checkout: checkout.clone(),
                recreated: false,
            })
        } else {
            Err(
                "Working-copy recovery is unsupported; restore the known checkout before retrying"
                    .to_owned(),
            )
        }
    }
    /// Read the known working copy, never replacing its identity with a new
    /// repository that happens to occupy the same path.
    async fn observe(
        &self,
        checkout: &crate::protocol::CheckoutAssociation,
    ) -> crate::protocol::CheckoutSummary {
        let resolved = self.discover(&checkout.root).await;
        resolved
            .checkouts
            .into_iter()
            .find(|reading| reading.association.id == checkout.id)
            .unwrap_or_else(|| crate::protocol::CheckoutSummary {
                association: checkout.clone(),
                revision: None,
                availability: SourceControlAvailability::Unavailable {
                    reason: "The known checkout is missing or unreadable".to_owned(),
                },
            })
    }
    /// Every Worktree this Repository presently has, named rather than read.
    /// Checkout observation enumerates a known Repository through this on its
    /// own cadence, so a Worktree added or removed outside Shaman is picked up;
    /// it is one call per Repository, and each named Worktree is then read by
    /// [`SourceControl::observe`].
    ///
    /// A listing that could not be taken is an error rather than an empty
    /// Repository, so that a source control system briefly unable to answer is
    /// never mistaken for every Worktree having gone.
    async fn list_checkouts(
        &self,
        repository: &Repository,
    ) -> Result<Vec<crate::protocol::CheckoutAssociation>, String> {
        Ok(self
            .discover(repository.presentation_path())
            .await
            .checkouts
            .into_iter()
            .filter(|reading| reading.association.repository == repository.id)
            .map(|reading| reading.association)
            .collect())
    }
    /// Every remote of the Repository `directory` is in, by name, its URL as
    /// configured and with any credential put out of sight.
    async fn remotes(&self, _directory: &Path) -> Result<Vec<GitRemote>, String> {
        Err("Remotes are unsupported".to_owned())
    }
    /// Where each of `names` that is a remote of the Repository `directory`
    /// is in leads, every rewrite of its URLs followed. Nothing the Repository
    /// names is run.
    async fn remote_leads(
        &self,
        _directory: &Path,
        _names: &[&str],
    ) -> Result<Vec<RemoteLeads>, String> {
        Err("Remotes are unsupported".to_owned())
    }
    /// The hooks and programs that doing `act` in the Worktree at `root`
    /// would run, as its Repository names them, each in words: what nobody
    /// held to a sandbox may have this Server run for them.
    async fn programs_run_by(&self, _root: &Path, _act: HookedAct) -> Result<Vec<String>, String> {
        Err("Hooks are unsupported".to_owned())
    }
    /// The local status of the Worktree `directory` is in: nothing is
    /// fetched and no Forge is asked.
    async fn working_tree_status(
        &self,
        _directory: &Path,
    ) -> Result<LocalWorkingTreeStatus, String> {
        Err("Working-tree status is unsupported".to_owned())
    }
    /// What the Worktree `directory` is in stands on, read without looking
    /// at its files.
    async fn branch_standing(&self, _directory: &Path) -> Result<BranchStanding, String> {
        Err("Branch standing is unsupported".to_owned())
    }
    /// Fetches the head of the pull request `plan` checks out into the
    /// Repository `directory` is in. Nothing any Worktree stands on moves, so
    /// it is asked outside the Repository's mutation guard, however long its
    /// remote takes.
    async fn fetch_pull_request(
        &self,
        _directory: &Path,
        _plan: &PullRequestCheckoutPlan,
    ) -> Result<FetchedPullRequest, PullRequestCheckoutRefusal> {
        Err(PullRequestCheckoutRefusal::Failed(
            "Pull request checkout is unsupported".to_owned(),
        ))
    }
    /// Checks `fetched` out as `plan` says, in `repository`, which
    /// `directory` is in, under its mutation guard. A local checkout refuses a
    /// Worktree with tracked changes, or one `working_in` says a Session
    /// works in; a Managed Worktree's reuses the linked Worktree that has the
    /// branch already, moving it to the head only where nothing would be lost
    /// and no Session works there. One that fails leaves nothing it made. A
    /// Managed Worktree checked out so awaits the Session to begin there; see
    /// [`Self::awaiting_session`].
    async fn checkout_pull_request(
        &self,
        _repository: &Repository,
        _directory: &Path,
        _plan: &PullRequestCheckoutPlan,
        _fetched: &FetchedPullRequest,
        _working_in: &WorkingIn<'_>,
    ) -> Result<PullRequestCheckedOut, PullRequestCheckoutRefusal> {
        Err(PullRequestCheckoutRefusal::Failed(
            "Pull request checkout is unsupported".to_owned(),
        ))
    }
    /// The pull request `branch` of the Repository `directory` is in was
    /// checked out for, where [`Self::checkout_pull_request`] checked it out.
    async fn checked_out_pull_request(
        &self,
        _directory: &Path,
        _branch: &str,
    ) -> Result<Option<CheckedOutPullRequest>, String> {
        Ok(None)
    }
    /// The diff of `directory`'s Worktree — committed and not — against
    /// where its branch left `base`, cut to `max_bytes`.
    async fn diff_against(
        &self,
        _directory: &Path,
        _base: &str,
        _max_bytes: usize,
    ) -> Result<String, String> {
        Err("Diffs are unsupported".to_owned())
    }
    /// The commits `directory`'s branch has that `base` does not, newest
    /// first, at most `max`.
    async fn log_since(
        &self,
        _directory: &Path,
        _base: &str,
        _max: usize,
    ) -> Result<Vec<CommitSummary>, String> {
        Err("Logs are unsupported".to_owned())
    }
    /// What this system does of stacked git actions, where it does any.
    fn branch_actions(&self) -> Option<&dyn BranchActions> {
        None
    }
    /// Reuse a reading within one discovery batch only when the adapter can
    /// establish that this directory has the same nearest checkout.
    fn reuse_discovery(
        &self,
        _directory: &Path,
        _previous: &ResolvedWorkspace,
    ) -> Option<ResolvedWorkspace> {
        None
    }
}

#[derive(Clone)]
pub(crate) struct SourceControlService {
    adapter: Arc<dyn SourceControl>,
    repositories: Arc<Mutex<HashMap<RepositoryId, Repository>>>,
    /// Counts each change of what [`Self::repositories`] answers, while
    /// `repositories` is held as the change left it.
    repository_changes: crate::change_count::ChangeCount,
    mutations: Arc<Mutex<HashMap<RepositoryId, Arc<tokio::sync::Mutex<()>>>>>,
    /// The fetches of pull requests' heads, one a Repository at once.
    fetches: Arc<Mutex<HashMap<RepositoryId, Arc<tokio::sync::Mutex<()>>>>>,
    incarnations: Arc<Mutex<HashMap<crate::protocol::CheckoutId, u64>>>,
    /// The directory Shaman owns outside source control, which is a directory
    /// Workspace of its own whatever Repository encloses it.
    sidekick: Option<crate::sidekick::SidekickWorkspace>,
    /// The run this Server's Clones mark what they make with, and where they
    /// record it.
    clone_staging: CloneStaging,
}

impl SourceControlService {
    pub(crate) async fn reclaim_candidate_observed(
        &self,
        target: &crate::protocol::CheckoutRemovalTarget,
    ) {
        self.adapter.reclaim_candidate_observed(target).await;
    }
    pub(crate) fn new(adapter: Arc<dyn SourceControl>) -> Self {
        Self {
            adapter,
            repositories: Default::default(),
            repository_changes: Default::default(),
            mutations: Default::default(),
            fetches: Default::default(),
            incarnations: Default::default(),
            sidekick: None,
            clone_staging: CloneStaging::in_memory(),
        }
    }

    /// Has this Server's Clones record what they make in `staging`'s
    /// records, under its run, so the next start finds what one left.
    pub(crate) fn with_clone_staging(mut self, staging: CloneStaging) -> Self {
        self.clone_staging = staging;
        self
    }

    /// Reads `sidekick`'s directory as a directory Workspace of its own
    /// wherever a directory is resolved — for the Sidekick Workspace's own
    /// route, a path a Client names, a Session's beginning, and the regrouping
    /// of Sessions after a restart alike — rather than as part of a Repository
    /// the data root happens to lie within, so its identity is always the one
    /// that makes its Sessions Sidekicks' (ADR 0042).
    pub(crate) fn with_sidekick_workspace(
        mut self,
        sidekick: crate::sidekick::SidekickWorkspace,
    ) -> Self {
        self.sidekick = Some(sidekick);
        self
    }

    /// What `directory` reads as when it is the Sidekick Workspace's: a
    /// directory Workspace outside source control, as one no Repository
    /// encloses would read, and nothing when it is any other directory.
    fn sidekick_reading(&self, directory: &Path) -> Option<ResolvedWorkspace> {
        if !self
            .sidekick
            .as_ref()
            .is_some_and(|sidekick| sidekick.is_directory(directory))
        {
            return None;
        }
        let path = crate::paths::canonical(directory).unwrap_or_else(|_| directory.to_owned());
        let mut reading = ResolvedWorkspace::directory(path.clone());
        if !path.is_dir() {
            reading.execution_status = crate::protocol::ExecutionDirectoryStatus::Unavailable {
                reason: "Execution Directory is missing or unreadable".to_owned(),
            };
        }
        Some(reading)
    }

    /// The adapter's reading of `directory` within `batch`, but for the
    /// Sidekick Workspace's, which no adapter is asked about.
    async fn discover_in_batch(
        &self,
        batch: &mut DiscoveryBatch,
        directory: &Path,
    ) -> ResolvedWorkspace {
        match self.sidekick_reading(directory) {
            Some(reading) => reading,
            None => batch.discover(self.adapter.as_ref(), directory).await,
        }
    }
    pub(crate) async fn inspect_removal(
        &self,
        target: &crate::protocol::CheckoutRemovalTarget,
    ) -> Result<crate::protocol::CheckoutRemovalInspection, String> {
        self.adapter.inspect_removal(target).await
    }
    pub(crate) async fn removal_branch_outcome(
        &self,
        target: &crate::protocol::CheckoutRemovalTarget,
        inspection: &crate::protocol::CheckoutRemovalInspection,
    ) -> Result<crate::protocol::CheckoutBranchOutcome, String> {
        self.adapter
            .removal_branch_outcome(target, inspection)
            .await
    }
    pub(crate) async fn remove_checkout(
        &self,
        target: &crate::protocol::CheckoutRemovalTarget,
        inspection: &crate::protocol::CheckoutRemovalInspection,
        force: bool,
        branch_outcome: crate::protocol::CheckoutBranchOutcome,
    ) -> Result<crate::protocol::CheckoutBranchOutcome, String> {
        self.adapter
            .remove_checkout(target, inspection, force, branch_outcome)
            .await
    }
    pub(crate) async fn reclaim_checkout(
        &self,
        target: &crate::protocol::CheckoutRemovalTarget,
        inspection: &crate::protocol::CheckoutRemovalInspection,
        branch_outcome: crate::protocol::CheckoutBranchOutcome,
        preparations: &[crate::protocol::PreparedCheckout],
    ) -> Result<crate::protocol::CheckoutBranchOutcome, String> {
        self.adapter
            .reclaim_checkout(target, inspection, branch_outcome, preparations)
            .await
    }
    pub(crate) async fn retire_preparation(
        &self,
        preparation: &crate::protocol::PreparedCheckout,
        retire_branch: bool,
    ) -> Result<crate::protocol::CheckoutBranchOutcome, String> {
        self.adapter
            .retire_preparation(preparation, retire_branch)
            .await
    }
    pub(crate) async fn mutation_guard(
        &self,
        id: &RepositoryId,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self
            .mutations
            .lock()
            .unwrap()
            .entry(id.clone())
            .or_default()
            .clone();
        lock.lock_owned().await
    }
    /// Every remote of the Repository `directory` is in; see
    /// [`SourceControl::remotes`].
    pub(crate) async fn remotes(&self, directory: &Path) -> Result<Vec<GitRemote>, String> {
        self.adapter.remotes(directory).await
    }
    /// Where remotes of the Repository `directory` is in lead; see
    /// [`SourceControl::remote_leads`].
    pub(crate) async fn remote_leads(
        &self,
        directory: &Path,
        names: &[&str],
    ) -> Result<Vec<RemoteLeads>, String> {
        self.adapter.remote_leads(directory, names).await
    }
    /// Has `work` make a Worktree from `root` for an Agent, and put away what
    /// it could not make. Where the Agent is not `unrestricted`, nothing the
    /// Repository names is run for any of it, since the Agent could have
    /// written it and it would run outside whatever holds the Agent
    /// (ADR-0112). Answers what was not run beside what came of the work, each
    /// in words; where that cannot be read, why, and nothing is made.
    pub(crate) async fn making_worktree_for_agent<T>(
        &self,
        root: &Path,
        unrestricted: bool,
        work: impl Future<Output = T>,
    ) -> Result<(T, Vec<String>), String> {
        if unrestricted {
            return Ok((git::trusting(work).await, Vec::new()));
        }
        let not_run = self
            .programs_run_by(root, HookedAct::NewWorktree)
            .await
            .map_err(|why| format!("which hooks it has could not be read: {why}"))?;
        // As nothing is, unless it is trusted to.
        Ok((work.await, not_run))
    }
    /// Has `work` run what its Repository names for Git to run, where
    /// `trusted`: what the user asks for themselves, or an Agent that runs
    /// what it likes. Everything else this Server has Git do runs none of it
    /// (ADR-0112).
    pub(crate) async fn trusting<T>(trusted: bool, work: impl Future<Output = T>) -> T {
        if trusted {
            git::trusting(work).await
        } else {
            work.await
        }
    }
    /// What `act` would run; see [`SourceControl::programs_run_by`].
    pub(crate) async fn programs_run_by(
        &self,
        root: &Path,
        act: HookedAct,
    ) -> Result<Vec<String>, String> {
        self.adapter.programs_run_by(root, act).await
    }
    /// What the adapter does of stacked git actions; see [`BranchActions`],
    /// whose own words say which of it is asked under
    /// [`Self::mutation_guard`].
    pub(crate) fn branch_actions(&self) -> Result<&dyn BranchActions, GitActionError> {
        self.adapter.branch_actions().ok_or_else(|| {
            GitActionError::new(
                GitActionErrorKind::NoWorktree,
                "this server's source control makes no commits",
            )
        })
    }
    /// The local status of `directory`'s Worktree; see
    /// [`SourceControl::working_tree_status`].
    pub(crate) async fn working_tree_status(
        &self,
        directory: &Path,
    ) -> Result<LocalWorkingTreeStatus, String> {
        self.adapter.working_tree_status(directory).await
    }
    /// The pull request `branch` was checked out for; see
    /// [`SourceControl::checked_out_pull_request`].
    pub(crate) async fn checked_out_pull_request(
        &self,
        directory: &Path,
        branch: &str,
    ) -> Result<Option<CheckedOutPullRequest>, String> {
        self.adapter
            .checked_out_pull_request(directory, branch)
            .await
    }
    /// What `directory`'s Worktree stands on; see
    /// [`SourceControl::branch_standing`].
    pub(crate) async fn branch_standing(&self, directory: &Path) -> Result<BranchStanding, String> {
        self.adapter.branch_standing(directory).await
    }
    /// Fetches a pull request's head; see
    /// [`SourceControl::fetch_pull_request`]. One fetch of `repository` is
    /// under way at once, since two of one ref would fail each other.
    pub(crate) async fn fetch_pull_request(
        &self,
        repository: &RepositoryId,
        directory: &Path,
        plan: &PullRequestCheckoutPlan,
    ) -> Result<FetchedPullRequest, PullRequestCheckoutRefusal> {
        let turn = self
            .fetches
            .lock()
            .unwrap()
            .entry(repository.clone())
            .or_default()
            .clone();
        let _turn = turn.lock().await;
        self.adapter.fetch_pull_request(directory, plan).await
    }
    /// Checks a fetched pull request out as
    /// [`SourceControl::checkout_pull_request`] does, its caller holding
    /// `repository`'s mutation guard.
    pub(crate) async fn checkout_pull_request(
        &self,
        repository: &Repository,
        directory: &Path,
        plan: &PullRequestCheckoutPlan,
        fetched: &FetchedPullRequest,
        working_in: &WorkingIn<'_>,
    ) -> Result<PullRequestCheckedOut, PullRequestCheckoutRefusal> {
        self.adapter
            .checkout_pull_request(repository, directory, plan, fetched, working_in)
            .await
    }
    pub(crate) fn try_mutation_guard(
        &self,
        id: &RepositoryId,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        let lock = self
            .mutations
            .lock()
            .unwrap()
            .entry(id.clone())
            .or_default()
            .clone();
        lock.try_lock_owned().ok()
    }
    pub(crate) async fn prepare_execution(
        &self,
        session: &crate::protocol::Session,
        guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    ) -> Result<ExecutionLease, String> {
        use crate::protocol::*;
        let Some(checkout) = &session.checkout else {
            return Ok(ExecutionLease {
                reading: None,
                guard,
                incarnation: 0,
                recreated: false,
            });
        };
        let repository = session
            .workspace
            .repository
            .as_ref()
            .ok_or("Known checkout has no Repository association")?;
        let guard = match guard {
            Some(guard) => guard,
            None => self.mutation_guard(&repository.id).await,
        };
        let recovered = if checkout.kind == CheckoutKind::Linked {
            // What its Agent could have written is run as the Worktree is made
            // again only where that Agent may run anything.
            let unrestricted = session
                .approval_posture
                .as_ref()
                .is_some_and(|posture| crate::sessions::runs_unrestricted(&posture.value));
            let recovering = self.adapter.recover_checkout(repository, checkout);
            Self::trusting(unrestricted, recovering).await?
        } else {
            // Main working copies are validated by exact discovery below;
            // background observation is reserved for catalog interest.
            CheckoutRecovery {
                checkout: checkout.clone(),
                recreated: false,
            }
        };
        // Every Session sharing this root must see a recreation even if the
        // triggering Session subsequently fails its own subdirectory check.
        let incarnation = {
            let mut incarnations = self.incarnations.lock().unwrap();
            let incarnation = incarnations.entry(checkout.id.clone()).or_default();
            if recovered.recreated {
                *incarnation = incarnation.saturating_add(1);
            }
            *incarnation
        };
        let path = crate::paths::canonical(&session.execution_directory.path).map_err(|_| format!("The exact Execution Directory {} is unavailable after Worktree recovery; choose another Session or restore this subdirectory", session.execution_directory.path.display()))?;
        if !path.is_dir()
            || !path.starts_with(&checkout.root)
            || path != session.execution_directory.path
        {
            return Err(
                "The Session's exact Execution Directory changed; execution was not redirected"
                    .to_owned(),
            );
        }
        let association = exact_checkout(
            self.adapter.discover(&path).await,
            &session.workspace.id,
            &checkout.id,
        )?;
        let reading = CheckoutSummary {
            revision: association.recovery_revision.clone(),
            association,
            availability: SourceControlAvailability::Available,
        };
        Ok(ExecutionLease {
            reading: Some(reading),
            guard: Some(guard),
            incarnation,
            recreated: recovered.recreated,
        })
    }
    /// A Turn of `session` has reached its Provider, so the Worktree it works in
    /// has the Session it may have awaited. Until then that Session may yet be
    /// refused, and gone with all that names the Worktree: a Worktree left
    /// marked is only kept the longer, and one unmarked too soon is Reclaimed
    /// from under whoever asks again.
    pub(crate) async fn turn_began(&self, session: &crate::protocol::Session) {
        let Some(checkout) = session
            .checkout
            .as_ref()
            .filter(|checkout| checkout.kind == crate::protocol::CheckoutKind::Linked)
        else {
            return;
        };
        let Some(repository) = &session.workspace.repository else {
            return;
        };
        if let Err(error) = self.adapter.session_arrived(repository, checkout).await {
            tracing::warn!(
                checkout = %checkout.root.display(),
                "the worktree is still marked as awaiting a session: {error}"
            );
        }
    }
    pub(crate) async fn checkpoint(
        &self,
        at: PreparationCheckpoint,
        plan: &crate::protocol::PreparedCheckout,
    ) -> Result<(), String> {
        self.adapter.checkpoint(at, plan).await
    }
    /// Plan the Worktree a preparation request asks for, named `derived`
    /// where an Errand derived a name for it, and otherwise from its first
    /// Prompt without the markers of that Prompt's bound Skill Invocations or
    /// the labels of its Attachments.
    pub(crate) async fn plan_checkout(
        &self,
        request: &crate::protocol::PrepareCheckoutRequest,
        derived: Option<&str>,
        reserved: &[PathBuf],
    ) -> Result<
        (
            crate::protocol::PreparedCheckout,
            tokio::sync::OwnedMutexGuard<()>,
        ),
        String,
    > {
        let naming_text = naming::without_bound_spans(
            &request.prompt.text,
            &request.prompt.skill_invocations,
            &request.prompt.attachments,
        )?;
        let name = match derived {
            Some(derived) => derived.to_owned(),
            None => naming::name_fragment(&naming_text),
        };
        let (mut plan, guard) = self
            .plan_worktree(request.id, &request.source.path, &name, reserved)
            .await?;
        if let Some(intended) = request.intended_session {
            plan.intended_session = intended;
        }
        Ok((plan, guard))
    }
    /// Plan a new Managed Worktree named `name`, a fragment shaped as every
    /// Managed Worktree's name is, and started from the commit `source` stands
    /// at, which the plan captures with the branch naming it under the
    /// Repository's mutation guard, answered with the plan. The plan intends a
    /// Session to begin there, under an identity of its own, until it is told
    /// otherwise.
    pub(crate) async fn plan_worktree(
        &self,
        id: crate::protocol::PreparationId,
        source_directory: &Path,
        name: &str,
        reserved: &[PathBuf],
    ) -> Result<
        (
            crate::protocol::PreparedCheckout,
            tokio::sync::OwnedMutexGuard<()>,
        ),
        String,
    > {
        let (current, _, guard) = self.resolve_under_guard(source_directory).await?;
        let plan = self
            .adapter
            .plan_checkout(id, &current, name, reserved)
            .await?;
        Ok((plan, guard))
    }
    /// What `source_directory` reads as under the mutation guard of the
    /// Repository it lies in, read again once the guard is held and refused
    /// where it has come to lie in another, answered with that Repository as
    /// it was read then and the guard, for what is made of the Repository to
    /// be made under it.
    async fn resolve_under_guard(
        &self,
        source_directory: &Path,
    ) -> Result<
        (
            ResolvedWorkspace,
            Repository,
            tokio::sync::OwnedMutexGuard<()>,
        ),
        String,
    > {
        let source = self.resolve(source_directory, None).await;
        let repository = source
            .workspace
            .repository
            .as_ref()
            .ok_or(NOT_IN_A_REPOSITORY)?;
        let guard = self.mutation_guard(&repository.id).await;
        let current = self
            .resolve(source_directory, Some(&source.workspace))
            .await;
        let Some(repository) = current
            .workspace
            .repository
            .as_deref()
            .filter(|current| current.id == repository.id)
            .cloned()
        else {
            return Err("Source Repository changed during preparation".into());
        };
        Ok((current, repository, guard))
    }
    /// Find what the Worktree `name`, a name given outright, addresses in the
    /// Repository `source_directory` lies in, as
    /// [`SourceControl::find_named_checkout`] finds it, under that
    /// Repository's mutation guard, answered with the Repository as it was
    /// read then and the guard, for whatever is made or recovered of it to
    /// be made under it.
    pub(crate) async fn find_named_worktree(
        &self,
        id: crate::protocol::PreparationId,
        source_directory: &Path,
        name: &str,
        reserved: &[PathBuf],
    ) -> Result<(NamedCheckout, Repository, tokio::sync::OwnedMutexGuard<()>), NamedCheckoutRefusal>
    {
        let (current, repository, guard) = self
            .resolve_under_guard(source_directory)
            .await
            .map_err(NamedCheckoutRefusal::Unavailable)?;
        let found = self
            .adapter
            .find_named_checkout(id, &current, name, reserved)
            .await?;
        Ok((found, repository, guard))
    }
    /// Recover the linked Worktree `checkout` names in `repository` where it
    /// has gone, as a Turn about to work there recovers one, its caller
    /// holding the Repository's mutation guard.
    pub(crate) async fn recover_checkout(
        &self,
        repository: &Repository,
        checkout: &crate::protocol::CheckoutAssociation,
    ) -> Result<crate::protocol::CheckoutRecovery, String> {
        self.adapter.recover_checkout(repository, checkout).await
    }
    pub(crate) async fn prepare_checkout(
        &self,
        plan: &crate::protocol::PreparedCheckout,
    ) -> Result<ResolvedWorkspace, String> {
        self.adapter.prepare_checkout(plan).await
    }
    pub(crate) async fn observe(
        &self,
        checkout: &crate::protocol::CheckoutAssociation,
    ) -> crate::protocol::CheckoutSummary {
        self.adapter.observe(checkout).await
    }
    pub(crate) fn remember(&self, workspace: &Workspace) {
        if let Some(repository) = workspace.repository.as_deref() {
            let mut moved = false;
            let mut repositories = self.repositories.lock().unwrap();
            repositories
                .entry(repository.id.clone())
                .and_modify(|known| {
                    if matches!(known.location, RepositoryLocation::UnknownMain)
                        && !matches!(repository.location, RepositoryLocation::UnknownMain)
                    {
                        known.location = repository.location.clone();
                        moved = true;
                    }
                    if known.origin_url.is_none() && repository.origin_url.is_some() {
                        known.origin_url = repository.origin_url.clone();
                        moved = true;
                    }
                })
                .or_insert_with(|| {
                    moved = true;
                    repository.clone()
                });
            if moved {
                self.repository_changes.changed();
            }
        }
    }

    /// Counts every change of what [`Self::repositories`] answers, which
    /// presents each Workspace a listing names, so the listing a Server
    /// pushes moves with it.
    pub(crate) fn repository_changes(&self) -> crate::change_count::ChangeCount {
        self.repository_changes.clone()
    }
    /// Every Repository this Server has grouped a Workspace for, however it came
    /// to know it — through a Session at startup, or through a Workspace
    /// resolution since. Checkout observation watches all of their Worktrees,
    /// including the ones no Session works in.
    pub(crate) fn repositories(&self) -> Vec<Repository> {
        self.repositories
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect()
    }
    /// The Workspace `directory` is the root of, where it is one a
    /// Repository is read at: the Repository presented there, or the one
    /// whose Worktree it is the root of, wherever that Repository is
    /// presented. Read as [`Self::read_unremembered`] reads it; a directory
    /// merely within a Worktree is the root of none.
    pub(crate) async fn workspace_rooted_at(
        &self,
        directory: &Path,
    ) -> Option<crate::protocol::WorkspaceId> {
        let reading = self.read_unremembered(directory).await;
        let repository = reading.workspace.repository.as_deref()?;
        (repository.presentation_path() == directory
            || reading
                .checkout
                .as_ref()
                .is_some_and(|checkout| checkout.root == directory))
        .then(|| reading.workspace.id.clone())
    }
    /// Whether this Server's source control Clones a Repository URL.
    pub(crate) fn clone_capability(&self) -> crate::protocol::SourceControlCapability {
        self.adapter.clone_capability()
    }
    /// Waits until what Clones have left to see through is done; see
    /// [`SourceControl::settle_clones`].
    pub(crate) async fn settle_clones(&self) {
        self.adapter.settle_clones().await;
    }
    /// Removes what Clones of a dead Server run recorded and left; see
    /// [`SourceControl::sweep_abandoned_clones`].
    pub(crate) async fn sweep_abandoned_clones(&self) {
        self.adapter
            .sweep_abandoned_clones(&self.clone_staging)
            .await;
    }
    /// Clones `url` into `destination` as [`SourceControl::clone_repository`]
    /// does, recording what it makes as this Server's. The Repository made
    /// there is not remembered, so it joins no checkout observation until a
    /// Session works in it.
    pub(crate) async fn clone_repository(
        &self,
        url: &str,
        destination: &Path,
        branch: Option<&str>,
        timeout: std::time::Duration,
    ) -> Result<CloneLanding, CloneFailure> {
        self.adapter
            .clone_repository(url, destination, branch, timeout, &self.clone_staging)
            .await
    }
    pub(crate) async fn list_checkouts(
        &self,
        repository: &Repository,
    ) -> Result<Vec<crate::protocol::CheckoutAssociation>, String> {
        self.adapter.list_checkouts(repository).await
    }
    pub(crate) async fn made_checkout(
        &self,
        repository: &Repository,
        checkout: &crate::protocol::CheckoutAssociation,
    ) -> bool {
        self.adapter.made_checkout(repository, checkout).await
    }
    pub(crate) async fn awaiting_session(
        &self,
        repository: &Repository,
        checkout: &crate::protocol::CheckoutAssociation,
    ) -> Result<Option<crate::protocol::SessionTimestamp>, String> {
        self.adapter.awaiting_session(repository, checkout).await
    }
    pub(crate) fn workspaces(&self) -> Vec<Workspace> {
        self.repositories
            .lock()
            .unwrap()
            .values()
            .map(repository_workspace)
            .collect()
    }
    pub(crate) fn reuse_discovery(
        &self,
        directory: &Path,
        previous: &ResolvedWorkspace,
    ) -> Option<ResolvedWorkspace> {
        // The Sidekick Workspace shares no reading with an enclosing checkout.
        if self.sidekick_reading(directory).is_some() {
            return None;
        }
        self.adapter.reuse_discovery(directory, previous)
    }
    /// Selection has a different contract from explicit path entry: a Client's
    /// remembered directory remains selected when unavailable, never substituted.
    ///
    /// One selection is one discovery batch: each revalidation below asks
    /// whether a directory still belongs to the Workspace as of this request,
    /// so a directory already read for it is not read from source control again.
    pub(crate) async fn resolve_selection(
        &self,
        named: &Path,
        known: Option<&Workspace>,
        request: &crate::protocol::ResolveWorkspaceRequest,
    ) -> Result<ResolvedWorkspace, String> {
        use crate::protocol::{
            ExecutionDirectory, ExecutionDirectoryStatus, SourceControlAvailability,
        };
        if (request.checkout_id.is_some() || request.remembered_execution_directory.is_some())
            && request.workspace_id.is_none()
        {
            return Err("Choose a Workspace before selecting an execution location".to_owned());
        }
        if request.checkout_id.is_some() && request.remembered_execution_directory.is_some() {
            return Err("Choose one execution location".to_owned());
        }
        let path = crate::paths::canonical(named).unwrap_or_else(|_| named.to_owned());
        if request.workspace_id.is_none() && !path.is_dir() {
            return Err(if path.exists() {
                "Not a directory"
            } else {
                "No directory there"
            }
            .to_owned());
        }
        let mut batch = DiscoveryBatch::default();
        let mut resolved = self.resolve_in_batch(&mut batch, &path, known).await;
        if request
            .workspace_id
            .as_ref()
            .is_some_and(|id| id != &resolved.workspace.id)
        {
            return Err("The selected directory no longer belongs to this Workspace".to_owned());
        }
        if let Some(id) = &request.checkout_id {
            let checkout = resolved
                .checkouts
                .iter()
                .find(|checkout| &checkout.association.id == id)
                .ok_or_else(|| "This Worktree is no longer known to its Repository".to_owned())?;
            if let SourceControlAvailability::Unavailable { reason } = &checkout.availability {
                return Err(reason.clone());
            }
            let selected = self
                .resolve_in_batch(&mut batch, &checkout.association.root, None)
                .await;
            if selected.workspace.id != resolved.workspace.id
                || selected
                    .checkout
                    .as_ref()
                    .is_none_or(|checkout| &checkout.id != id)
                || selected
                    .execution_directory
                    .as_ref()
                    .is_none_or(|directory| directory.path != checkout.association.root)
            {
                return Err(
                    "The selected Worktree is missing or no longer belongs to this Repository"
                        .to_owned(),
                );
            }
            return Ok(selected);
        }
        if let Some(directory) = &request.remembered_execution_directory {
            // Revalidate actual membership without restoring a durable association:
            // an unrelated replacement directory must not inherit its old Repository.
            let remembered = self.discover_in_batch(&mut batch, &directory.path).await;
            resolved.execution_directory = Some(ExecutionDirectory {
                path: directory.path.clone(),
            });
            resolved.execution_status = if let ExecutionDirectoryStatus::Unavailable { reason } =
                &remembered.execution_status
            {
                ExecutionDirectoryStatus::Unavailable {
                    reason: reason.clone(),
                }
            } else if remembered.workspace.id != resolved.workspace.id {
                ExecutionDirectoryStatus::Unavailable {
                    reason: "The remembered directory no longer belongs to this Workspace"
                        .to_owned(),
                }
            } else {
                remembered.execution_status
            };
            resolved.checkout = if remembered.workspace.id == resolved.workspace.id {
                remembered.checkout
            } else {
                None
            };
            // Keep the original spelling when missing, canonicalize only when
            // the addressed Server could still read this exact directory.
            if !matches!(
                resolved.execution_status,
                ExecutionDirectoryStatus::Unavailable { .. }
            ) {
                resolved.execution_directory = remembered.execution_directory;
            }
        }
        if request.remembered_execution_directory.is_none()
            && resolved.execution_directory.is_some()
            && resolved.workspace.repository.is_some()
        {
            let actual = self.discover_in_batch(&mut batch, &path).await;
            if actual.workspace.id != resolved.workspace.id {
                resolved.execution_status = ExecutionDirectoryStatus::Unavailable {
                    reason:
                        "The known main checkout is missing or no longer belongs to this Repository"
                            .to_owned(),
                };
                resolved.checkout = None;
            }
        }
        Ok(resolved)
    }

    pub(crate) async fn resolve(
        &self,
        directory: &Path,
        known: Option<&Workspace>,
    ) -> ResolvedWorkspace {
        self.resolve_in_batch(&mut DiscoveryBatch::default(), directory, known)
            .await
    }

    /// What `directory` reads as to source control — the Sidekick
    /// Workspace's as a directory of its own — without this Server
    /// remembering the Repository found there, or learning anything of it.
    /// Discovery reads every Repository directly within each Workspace Root
    /// this way, and Reclaim each Workspace Registry entry nothing else
    /// names, since a remembered Repository is one checkout observation
    /// watches the Worktrees of for as long as the Server runs; a caller
    /// that acts on the reading teaches the Server what it found through
    /// [`Self::learn_main_checkout`].
    pub(crate) async fn read_unremembered(&self, directory: &Path) -> ResolvedWorkspace {
        match self.sidekick_reading(directory) {
            Some(reading) => reading,
            None => self.adapter.discover(directory).await,
        }
    }

    /// Teaches a Repository this Server remembers what a fresh reading `read`
    /// found of its main checkout (where it had none) and its `origin` URL. A
    /// Repository not remembered stays so.
    pub(crate) fn learn_main_checkout(&self, read: &Repository) {
        let Some(mut repositories) = self.repositories.lock().ok() else {
            return;
        };
        let Some(known) = repositories.get_mut(&read.id) else {
            return;
        };
        let mut changed = false;
        if !matches!(read.location, RepositoryLocation::UnknownMain)
            && matches!(known.location, RepositoryLocation::UnknownMain)
        {
            known.location = read.location.clone();
            changed = true;
        }
        if known.origin_url != read.origin_url {
            known.origin_url = read.origin_url.clone();
            changed = true;
        }
        if changed {
            self.repository_changes.changed();
        }
    }
    /// Resolve within one discovery batch, so that several directories which
    /// fall back to the same Repository metadata or main checkout are read from
    /// source control once rather than once per directory.
    pub(crate) async fn resolve_in_batch(
        &self,
        batch: &mut DiscoveryBatch,
        directory: &Path,
        known: Option<&Workspace>,
    ) -> ResolvedWorkspace {
        // Whatever a Session there was once grouped under, the Sidekick
        // Workspace is no Repository's.
        if let Some(reading) = self.sidekick_reading(directory) {
            return reading;
        }
        let resolved = batch.discover(self.adapter.as_ref(), directory).await;
        self.resolve_read_in_batch(batch, resolved, known).await
    }

    /// What [`Self::read_unremembered`] read, `read`, as [`Self::resolve`]
    /// would have answered it, and remembered as that remembers: for a caller
    /// that judged the reading before letting this Server learn anything of
    /// it, and must act on the very reading it judged.
    pub(crate) async fn resolve_read(&self, read: ResolvedWorkspace) -> ResolvedWorkspace {
        self.resolve_read_in_batch(&mut DiscoveryBatch::default(), read, None)
            .await
    }

    /// The reading `resolved`, of a directory read within `batch`, resolved
    /// against the Workspace it is `known` by, and remembered.
    async fn resolve_read_in_batch(
        &self,
        batch: &mut DiscoveryBatch,
        mut resolved: ResolvedWorkspace,
        known: Option<&Workspace>,
    ) -> ResolvedWorkspace {
        if resolved.workspace.repository.is_none()
            && let Some(repository) = known.and_then(|known| known.repository.as_ref())
        {
            // A checkout of the known Repository already read in this batch
            // is a better reading of it than its bare metadata directory.
            let remembered = match batch.reading_of(&repository.id) {
                Some(reading) => reading,
                None => {
                    batch
                        .discover(self.adapter.as_ref(), &repository.metadata_directory)
                        .await
                }
            };
            if remembered
                .workspace
                .repository
                .as_ref()
                .is_some_and(|discovered| discovered.id == repository.id)
            {
                resolved.workspace = remembered.workspace;
                resolved.checkouts = remembered.checkouts;
            }
        }
        if resolved.workspace.repository.is_none()
            && let Some(known) = known.filter(|known| known.repository.is_some())
        {
            // No membership is guessed from a missing path's spelling. Only a
            // previously persisted association keeps an unavailable Repository known.
            let reason = match &resolved.workspace.source_control {
                SourceControlAvailability::Unavailable { reason } => reason.clone(),
                _ => "The known Repository is no longer readable at this Execution Directory"
                    .to_owned(),
            };
            resolved.workspace = known.clone();
            resolved.workspace.source_control = SourceControlAvailability::Unavailable {
                reason: reason.clone(),
            };
            let repository = resolved.workspace.repository.as_mut().unwrap();
            repository.capabilities.list_checkouts =
                crate::protocol::SourceControlCapability::Unsupported {
                    reason: reason.clone(),
                };
            repository.availability = SourceControlAvailability::Unavailable { reason };
        }
        // Git cannot name a separately located main checkout from its metadata.
        // A previously observed root can be revalidated without treating the label
        // itself as proof that a working copy still exists.
        let remembered_main = resolved
            .workspace
            .repository
            .as_ref()
            .and_then(|repository| {
                if !matches!(repository.location, RepositoryLocation::UnknownMain) {
                    return None;
                }
                self.repositories
                    .lock()
                    .unwrap()
                    .get(&repository.id)
                    .and_then(|previous| match &previous.location {
                        RepositoryLocation::Main { root } => {
                            Some((repository.id.clone(), root.clone()))
                        }
                        _ => None,
                    })
            });
        if let Some((id, root)) = remembered_main {
            let main = batch.discover(self.adapter.as_ref(), &root).await;
            if main
                .workspace
                .repository
                .as_ref()
                .is_some_and(|repository| repository.id == id)
            {
                resolved.workspace = main.workspace;
                resolved.checkouts = main.checkouts;
            } else if !resolved
                .checkouts
                .iter()
                .any(|checkout| checkout.association.root == root)
            {
                resolved.checkouts.push(crate::protocol::CheckoutSummary {
                    association: crate::protocol::CheckoutAssociation {
                        recovery_revision: None,
                        reclaim: None,
                        id: crate::protocol::CheckoutId::from_root(&id, &root),
                        repository: id,
                        root,
                        kind: crate::protocol::CheckoutKind::Main,
                    },
                    revision: None,
                    availability: SourceControlAvailability::Unavailable {
                        reason: "The known main checkout is missing or unreadable".to_owned(),
                    },
                });
            }
        }
        if let Some(repository) = resolved.workspace.repository.as_deref_mut() {
            let mut repositories = self.repositories.lock().unwrap();
            if matches!(repository.location, RepositoryLocation::UnknownMain)
                && let Some(previous) = repositories.get(&repository.id)
                && !matches!(previous.location, RepositoryLocation::UnknownMain)
            {
                repository.location = previous.location.clone();
            }
            if repositories
                .insert(repository.id.clone(), repository.clone())
                .as_ref()
                != Some(&*repository)
            {
                self.repository_changes.changed();
            }
            drop(repositories);
            resolved.workspace = repository_workspace(repository);
        }
        resolved
    }
}

/// Adapter readings memoized for the span of one discovery batch. Readings are
/// keyed by the path handed to the adapter, so the batch never guesses that
/// two spellings of a directory are the same place.
#[derive(Default)]
pub(crate) struct DiscoveryBatch {
    readings: HashMap<PathBuf, ResolvedWorkspace>,
}

impl DiscoveryBatch {
    async fn discover(&mut self, adapter: &dyn SourceControl, path: &Path) -> ResolvedWorkspace {
        if let Some(reading) = self.readings.get(path) {
            return reading.clone();
        }
        let reading = adapter.discover(path).await;
        self.readings.insert(path.to_owned(), reading.clone());
        reading
    }
    fn reading_of(&self, repository: &RepositoryId) -> Option<ResolvedWorkspace> {
        self.readings
            .values()
            .find(|reading| {
                reading
                    .workspace
                    .repository
                    .as_ref()
                    .is_some_and(|known| &known.id == repository)
            })
            .cloned()
    }
}

pub(crate) fn repository_workspace(repository: &Repository) -> Workspace {
    Workspace {
        id: repository.id.workspace_id(),
        path: repository.presentation_path().to_owned(),
        repository: Some(Box::new(repository.clone())),
        source_control: repository.availability.clone(),
        // Resolution never knows a Workspace's Icon or Description: both
        // are read from the `workspaces` table wherever this freshly resolved
        // value is applied to a Session (`SessionStore::create_in_with_identity`)
        // or regrouped (`SessionStore::regroup`).
        icon: None,
        description: None,
        unavailable: None,
    }
}

/// Holds the Repository mutation barrier through one native admission.
pub(crate) struct ExecutionLease {
    pub(crate) reading: Option<crate::protocol::CheckoutSummary>,
    pub(crate) guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    pub(crate) incarnation: u64,
    pub(crate) recreated: bool,
}

/// The checkout `exact`, a discovery of a Session's exact Execution
/// Directory, reads there, where it is still `checkout` of `workspace`. A
/// directory its source control could not read at all is refused as unread,
/// never as one that now belongs elsewhere: nothing was learned of it.
fn exact_checkout(
    exact: ResolvedWorkspace,
    workspace: &crate::protocol::WorkspaceId,
    checkout: &crate::protocol::CheckoutId,
) -> Result<crate::protocol::CheckoutAssociation, String> {
    use crate::protocol::SourceControlAvailability;
    match exact.checkout {
        Some(actual) if exact.workspace.id == *workspace && actual.id == *checkout => Ok(actual),
        _ => match &exact.workspace.source_control {
            SourceControlAvailability::Unavailable { reason }
                if exact.workspace.repository.is_none() =>
            {
                Err(format!(
                    "The exact Execution Directory could not be read: {reason}; the checkout was not checked, so retry once it can be read"
                ))
            }
            _ => Err("The exact Execution Directory now belongs to a different Repository or checkout; execution was not redirected".to_owned()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Why the stand-ins here Clone nothing.
    const STANDS_IN: &str = "This stand-in reads Repositories it is told of and Clones nothing";

    /// Knows one Repository by its metadata directory and nothing else.
    struct MetadataOnly {
        metadata: PathBuf,
        metadata_readings: AtomicUsize,
    }

    #[async_trait]
    impl SourceControl for MetadataOnly {
        // Knows Repositories only by what it is told, with nothing to Clone
        // from or into.
        fn clone_capability(&self) -> crate::protocol::SourceControlCapability {
            crate::protocol::SourceControlCapability::Unsupported {
                reason: STANDS_IN.to_owned(),
            }
        }
        async fn clone_repository(
            &self,
            _url: &str,
            _destination: &Path,
            _branch: Option<&str>,
            _timeout: std::time::Duration,
            _staging: &CloneStaging,
        ) -> Result<CloneLanding, CloneFailure> {
            Err(CloneFailure::Failed(STANDS_IN.to_owned()))
        }
        async fn settle_clones(&self) {}
        async fn sweep_abandoned_clones(&self, _staging: &CloneStaging) {}
        async fn discover(&self, directory: &Path) -> ResolvedWorkspace {
            let mut resolved = ResolvedWorkspace::directory(directory.to_owned());
            if directory == self.metadata {
                self.metadata_readings.fetch_add(1, Ordering::SeqCst);
                let repository = Repository {
                    id: RepositoryId::from_metadata("fake", &self.metadata),
                    system: "fake".to_owned(),
                    metadata_directory: self.metadata.clone(),
                    location: RepositoryLocation::Main {
                        root: self.metadata.clone(),
                    },
                    availability: SourceControlAvailability::Available,
                    capabilities: crate::protocol::SourceControlCapabilities::discovery_only(),
                    origin_url: None,
                };
                resolved.workspace = repository_workspace(&repository);
            } else {
                resolved.workspace.source_control = SourceControlAvailability::Unavailable {
                    reason: "missing".to_owned(),
                };
            }
            resolved
        }
    }

    /// Knows one Repository by its main and one linked checkout, counting how
    /// often each directory is read.
    struct Counting {
        main: PathBuf,
        linked: PathBuf,
        readings: Mutex<HashMap<PathBuf, usize>>,
    }

    impl Counting {
        fn take_readings(&self) -> HashMap<PathBuf, usize> {
            std::mem::take(&mut self.readings.lock().unwrap())
        }
    }

    #[async_trait]
    impl SourceControl for Counting {
        // Knows Repositories only by what it is told, with nothing to Clone
        // from or into.
        fn clone_capability(&self) -> crate::protocol::SourceControlCapability {
            crate::protocol::SourceControlCapability::Unsupported {
                reason: STANDS_IN.to_owned(),
            }
        }
        async fn clone_repository(
            &self,
            _url: &str,
            _destination: &Path,
            _branch: Option<&str>,
            _timeout: std::time::Duration,
            _staging: &CloneStaging,
        ) -> Result<CloneLanding, CloneFailure> {
            Err(CloneFailure::Failed(STANDS_IN.to_owned()))
        }
        async fn settle_clones(&self) {}
        async fn sweep_abandoned_clones(&self, _staging: &CloneStaging) {}
        async fn discover(&self, directory: &Path) -> ResolvedWorkspace {
            *self
                .readings
                .lock()
                .unwrap()
                .entry(directory.to_owned())
                .or_default() += 1;
            let mut resolved = ResolvedWorkspace::directory(directory.to_owned());
            if directory != self.main && directory != self.linked {
                return resolved;
            }
            let id = RepositoryId::from_metadata("fake", &self.main);
            let repository = Repository {
                id: id.clone(),
                system: "fake".to_owned(),
                metadata_directory: self.main.clone(),
                location: RepositoryLocation::Main {
                    root: self.main.clone(),
                },
                availability: SourceControlAvailability::Available,
                capabilities: crate::protocol::SourceControlCapabilities::discovery_only(),
                origin_url: None,
            };
            resolved.workspace = repository_workspace(&repository);
            resolved.checkouts = [
                (&self.main, crate::protocol::CheckoutKind::Main),
                (&self.linked, crate::protocol::CheckoutKind::Linked),
            ]
            .into_iter()
            .map(|(root, kind)| crate::protocol::CheckoutSummary {
                association: crate::protocol::CheckoutAssociation {
                    recovery_revision: None,
                    reclaim: None,
                    id: crate::protocol::CheckoutId::from_root(&id, root),
                    repository: id.clone(),
                    root: root.clone(),
                    kind,
                },
                revision: None,
                availability: SourceControlAvailability::Available,
            })
            .collect();
            resolved.checkout = resolved
                .checkouts
                .iter()
                .find(|checkout| checkout.association.root == directory)
                .map(|checkout| checkout.association.clone());
            resolved
        }
    }

    #[test]
    fn a_repository_urls_credential_is_put_out_of_sight_and_nothing_else() {
        for (url, shown) in [
            (
                "https://octocat:ghp_secret@github.com/org/atlas.git",
                "https://***@github.com/org/atlas.git",
            ),
            (
                "https://ghp_secret@github.com/org/atlas.git",
                "https://***@github.com/org/atlas.git",
            ),
            (
                "ssh://git@example.com:2222/atlas.git",
                "ssh://***@example.com:2222/atlas.git",
            ),
            ("https://user:p@ss@example.com", "https://***@example.com"),
            (
                "https://github.com/org/atlas.git",
                "https://github.com/org/atlas.git",
            ),
            (
                "https://github.com/org/atlas@v2.git",
                "https://github.com/org/atlas@v2.git",
            ),
            (
                "git@github.com:org/atlas.git",
                "git@github.com:org/atlas.git",
            ),
            ("file:///C:/src/atlas.git", "file:///C:/src/atlas.git"),
            (r"C:\src\atlas.git", r"C:\src\atlas.git"),
            ("--quiet", "--quiet"),
        ] {
            assert_eq!(without_credentials(url), shown, "{url}");
        }
    }

    #[tokio::test]
    async fn one_selection_reads_each_directory_once() {
        use crate::protocol::{ExecutionDirectory, ResolveWorkspaceRequest};
        let main = PathBuf::from("repository-main");
        let linked = PathBuf::from("repository-linked");
        let adapter = Arc::new(Counting {
            main: main.clone(),
            linked: linked.clone(),
            readings: Default::default(),
        });
        let service = SourceControlService::new(adapter.clone());
        let known = service.resolve(&main, None).await;
        let workspace = known.workspace;
        let checkout_of = |root: &Path| {
            known
                .checkouts
                .iter()
                .find(|checkout| checkout.association.root == root)
                .map(|checkout| checkout.association.id.clone())
        };
        let request = |checkout_id, remembered_execution_directory| ResolveWorkspaceRequest {
            checkout_id,
            remembered_execution_directory,
            workspace_id: Some(workspace.id.clone()),
            base: None,
            path: PathBuf::new(),
        };
        let selections = [
            ("the Workspace alone", request(None, None), &main),
            (
                "its main checkout",
                request(checkout_of(&main), None),
                &main,
            ),
            (
                "its main checkout remembered",
                request(None, Some(ExecutionDirectory { path: main.clone() })),
                &main,
            ),
            (
                "a linked checkout",
                request(checkout_of(&linked), None),
                &linked,
            ),
        ];
        adapter.take_readings();
        for (case, request, selected) in selections {
            let resolved = service
                .resolve_selection(&main, Some(&workspace), &request)
                .await
                .unwrap();
            assert_eq!(resolved.workspace.id, workspace.id, "{case}");
            assert_eq!(
                resolved.checkout.map(|checkout| checkout.root).as_ref(),
                Some(selected),
                "{case}"
            );
            let mut expected = HashMap::from([(main.clone(), 1)]);
            expected.insert(selected.clone(), 1);
            assert_eq!(adapter.take_readings(), expected, "{case}");
        }
    }

    /// A Session's exact Execution Directory that Git could not be run to
    /// read is refused for that, and never as one that moved elsewhere.
    #[tokio::test]
    async fn an_execution_directory_git_cannot_read_is_not_called_another_checkout() {
        use crate::protocol::{CheckoutId, RepositoryId};
        let scratch = tempfile::tempdir().expect("create a scratch directory");
        let directory = crate::paths::canonical(scratch.path()).expect("canonical scratch path");
        let repository = RepositoryId::from_metadata("git", &directory.join(".git"));
        let checkout = CheckoutId::from_root(&repository, &directory);
        let workspace = repository.workspace_id();

        let unrunnable = GitSourceControl::new(scratch.path().join("no-git-here"));
        let unread = exact_checkout(unrunnable.discover(&directory).await, &workspace, &checkout)
            .expect_err("nothing was read to accept");
        assert!(
            unread.contains("Git is not installed or cannot be found")
                && unread.contains("the checkout was not checked"),
            "the refusal says Git could not run: {unread}"
        );
        assert!(
            !unread.contains("different Repository"),
            "an unread directory is not called another checkout: {unread}"
        );

        let elsewhere = exact_checkout(
            ResolvedWorkspace::directory(directory),
            &workspace,
            &checkout,
        )
        .expect_err("a directory in no Repository is not the checkout");
        assert!(
            elsewhere.contains("different Repository or checkout"),
            "a directory read as outside the checkout still says so: {elsewhere}"
        );
    }

    #[tokio::test]
    async fn one_batch_reads_shared_repository_metadata_once() {
        let metadata = PathBuf::from("repository-metadata");
        let adapter = Arc::new(MetadataOnly {
            metadata: metadata.clone(),
            metadata_readings: AtomicUsize::new(0),
        });
        let service = SourceControlService::new(adapter.clone());
        let known = adapter.discover(&metadata).await.workspace;
        assert_eq!(adapter.metadata_readings.swap(0, Ordering::SeqCst), 1);

        let mut batch = DiscoveryBatch::default();
        service.resolve_in_batch(&mut batch, &metadata, None).await;
        assert_eq!(adapter.metadata_readings.load(Ordering::SeqCst), 1);
        for missing in ["missing-a", "missing-b", "missing-c"] {
            let resolved = service
                .resolve_in_batch(&mut batch, Path::new(missing), Some(&known))
                .await;
            let repository = resolved
                .workspace
                .repository
                .expect("the known Repository survives a missing directory");
            assert_eq!(repository.id, known.repository.as_ref().unwrap().id);
        }
        assert_eq!(
            adapter.metadata_readings.load(Ordering::SeqCst),
            1,
            "missing directories reuse the batch's reading of their Repository"
        );

        let mut batch = DiscoveryBatch::default();
        for missing in ["missing-a", "missing-b"] {
            service
                .resolve_in_batch(&mut batch, Path::new(missing), Some(&known))
                .await;
        }
        assert_eq!(
            adapter.metadata_readings.load(Ordering::SeqCst),
            2,
            "without a checkout reading, the metadata directory is read once per batch"
        );

        service.resolve(Path::new("missing-d"), Some(&known)).await;
        assert_eq!(
            adapter.metadata_readings.load(Ordering::SeqCst),
            3,
            "a fresh resolution outside the batch reads again"
        );
    }
}
