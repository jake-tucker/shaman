//! The Server's updater (ADR-0099): the one live owner of update activity for its Channel. It checks 30 seconds
//! after it starts and every 6 hours after, backing off from 15 minutes to 4 hours over a run of failed checks or
//! stages, and as `updates.mode` says, stages a newer release in the background; it follows a change of that Setting
//! at once. Its Clients read how it stands on `GET /v1/update` and hear each change on the Server's event stream, and
//! ask it to check, stage, read release notes, snooze, apply, and claim a rollback's Notice through the routes here.
//!
//! These routes are server administration, refused to Peers and offered to no Sidekick: an update replaces this
//! machine's Shaman alone.
//!
//! A check or a stage runs as a task of its own, which every request asking for it meanwhile waits on rather than
//! starting another, and which the Server may stop where it began it of its own accord. Nothing that finishes after
//! an apply began, or that failed while an update stood staged, displaces either: an update is only ever replaced by
//! one that has verified.

use std::{
    future::Future,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use shaman_release_manifest::Version;
use tokio::{
    sync::{Notify, watch},
    task::AbortHandle,
    time::Instant,
};
use uuid::Uuid;

use super::{AppState, decode_session_command, is_authenticated};
use crate::{
    protocol::{
        SettingsSnapshot, UpdateMode,
        update::{
            ApplyUpdateRequest, ApplyUpdateResponse, ManualGuidance, ManualReason,
            ReleaseNotesResponse, ReleaseSummary, ReleaseTrack, RollbackNoticeClaim,
            RollbackNoticeClaimRequest, SnoozeRequest, UpdateEligibility, UpdateFailurePhase,
            UpdateRefusal, UpdateRefusalCode, UpdateSnapshot, UpdateState,
        },
    },
    provider::wait_for_shutdown,
    updater::{
        ApplyHandoff, ApplyLauncher, CheckOutcome, DiscoveredRelease, FetchError, InstallTarget,
        StageFailure, StageProgress, StagedRelease, StoredState, Updater, UpdaterAccess,
        UpdaterTimings,
    },
};

pub(super) fn routes() -> crate::route_table::Routes<AppState> {
    crate::route_table::Routes::new()
        .get("/v1/update", read_update)
        .post("/v1/update/check", check_for_update)
        .post("/v1/update/stage", stage_update)
        .get("/v1/update/release-notes", read_release_notes)
        .post("/v1/update/snooze", snooze_update)
        .post("/v1/update/apply", apply_update)
        .post("/v1/update/rollback-notice/claim", claim_rollback_notice)
}

/// What the Server is, as an apply helper needs it named.
#[derive(Clone, Debug)]
pub(crate) struct UpdateContext {
    pub(crate) data_dir: PathBuf,
    pub(crate) state_base_dir: PathBuf,
    pub(crate) data_base_dir: PathBuf,
    pub(crate) config_dir: Option<PathBuf>,
    pub(crate) identity_store: Option<String>,
    pub(crate) channel: String,
    pub(crate) instance_id: Uuid,
}

impl UpdateContext {
    fn release_channel(&self) -> bool {
        self.channel == shaman_managed_client::channel::Channel::RELEASE
    }
}

/// What a run and whoever stops or joins it say to each other, each read and set with the standing held.
#[derive(Clone, Default)]
struct RunFlags {
    /// Set as the run is stopped, so what it is about to say once stopped is never said.
    cancelled: Arc<AtomicBool>,
    /// Set as the run says how it came out, so what asks for another after it begins one rather than joining what
    /// is left of this one, which is only storing what it found.
    settled: Arc<AtomicBool>,
}

impl RunFlags {
    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn settle(&self) {
        self.settled.store(true, Ordering::SeqCst);
    }
}

/// One run of a check or a stage: a task of its own, which every request asking for it meanwhile waits on.
#[derive(Clone)]
struct Run {
    finished: Shared<BoxFuture<'static, ()>>,
    task: AbortHandle,
    flags: RunFlags,
}

impl Run {
    fn start<F: Future<Output = ()> + Send + 'static>(work: impl FnOnce(RunFlags) -> F) -> Self {
        let flags = RunFlags::default();
        let task = tokio::spawn(work(flags.clone()));
        let handle = task.abort_handle();
        Self {
            finished: async move {
                let _ = task.await;
            }
            .boxed()
            .shared(),
            task: handle,
            flags,
        }
    }

    /// Whether it is still to say how it came out, whether or not anything waits on it.
    fn running(&self) -> bool {
        !self.task.is_finished() && !self.flags.settled.load(Ordering::SeqCst)
    }

    fn cancel(&self) {
        self.flags.cancelled.store(true, Ordering::SeqCst);
        self.task.abort();
    }
}

/// A check under way, and whether a Client waits on it, so its failure is one to show.
struct CheckRun {
    run: Run,
    asked: Arc<AtomicBool>,
    told: Told,
}

/// How the updater stood as a check came out, which whoever waited on that check is answered with: not as it stands
/// once the check has also stored what it found, by when a check begun behind it may have said otherwise.
type Told = Arc<std::sync::Mutex<Option<UpdateSnapshot>>>;

/// A stage under way, of `version`.
struct StageRun {
    run: Run,
    version: Version,
    /// Begun by the Server of its own accord, rather than by a Client asking.
    background: bool,
}

/// The check and the stage under way, if any.
#[derive(Default)]
struct RunsUnderWay {
    check: Option<CheckRun>,
    stage: Option<StageRun>,
    /// A replacement stage must wait for the previous writer and its cleanup.
    cleanup: Option<Run>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BackgroundStop {
    /// The connection became restricted. Leave local verification alone.
    Download,
    /// The mode changed to check only.
    Stage,
    /// The mode changed to off, or the server is shutting down.
    All,
}

/// How the updater stands in memory: what it stores, what the last check found, its failures in a row, and the state
/// its Clients are told.
struct UpdaterStanding {
    stored: StoredState,
    /// Whether what was stored before this Server could not be read, so `stored` is begun without it, and is not to be
    /// written over it until it has been.
    unread: bool,
    /// The newer release the last check found, its manifest verified.
    discovered: Option<DiscoveredRelease>,
    /// How many checks in a row failed in a way trying again could mend.
    check_failures: u32,
    /// How many stages in a row did.
    stage_failures: u32,
    state: UpdateState,
}

impl UpdaterStanding {
    /// How many failures in a row the next background check backs off for.
    fn failures(&self) -> u32 {
        self.check_failures.max(self.stage_failures)
    }

    /// Whether the state stands whatever a check finds: an apply under way, or a stage.
    fn held(&self) -> bool {
        matches!(
            self.state,
            UpdateState::Applying { .. }
                | UpdateState::Downloading { .. }
                | UpdateState::Verifying { .. }
        )
    }

    /// A release the server may stage on its own, excluding manual installs,
    /// transfers already in progress and releases that failed verification.
    fn stageable(&self) -> Option<&DiscoveredRelease> {
        self.discovered.as_ref().filter(|release| {
            release.manual.is_none()
                && !self.held()
                && self.stored.failed_version != Some(release.version)
        })
    }

    /// Show the last release found, preserving one already staged.
    fn show_found(&mut self) {
        if let Some(release) = &self.discovered {
            self.state = match self.staged_as(release.version) {
                Some(staged) => ready(staged),
                None => UpdateState::Available {
                    release: release.summary.clone(),
                    manual_only: release.manual.clone(),
                },
            };
        }
    }

    /// The staged update, where it is of `version`.
    fn staged_as(&self, version: Version) -> Option<&StagedRelease> {
        self.stored
            .staged
            .as_ref()
            .filter(|staged| staged.version == version)
    }
}

fn ready(staged: &StagedRelease) -> UpdateState {
    UpdateState::Ready {
        release: staged.release.clone(),
        staged_at: staged.staged_at,
        checks: staged.checks,
    }
}

struct Inner {
    /// The updater, `None` where what it keeps could not be opened.
    updater: Option<Updater>,
    install: InstallTarget,
    current_version: Version,
    /// `true` when startup cleared a staged release at or below `current_version`,
    /// indicating this Server just started after committing a self-update.
    committed_self_update_on_start: bool,
    snapshot: watch::Sender<UpdateSnapshot>,
    standing: Mutex<UpdaterStanding>,
    runs: Mutex<RunsUnderWay>,
    /// Woken as a check or a failed stage finishes, so the next background check is timed from then.
    rescheduled: Notify,
    applying: AtomicBool,
    /// Held while `state.json` is written, so writes land in the order they were asked for.
    saving: tokio::sync::Mutex<()>,
    settings: watch::Receiver<SettingsSnapshot>,
    context: UpdateContext,
    shutdown: watch::Receiver<bool>,
}

/// The Server's updater.
#[derive(Clone)]
pub(crate) struct UpdateService {
    inner: Arc<Inner>,
}

/// Why a Client's request was refused.
pub(crate) struct Refusal {
    status: StatusCode,
    code: UpdateRefusalCode,
    message: String,
}

impl Refusal {
    fn not_applicable(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: UpdateRefusalCode::NotApplicable,
            message: message.into(),
        }
    }

    fn apply_in_progress() -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: UpdateRefusalCode::ApplyInProgress,
            message: "an update is already being applied".to_owned(),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: UpdateRefusalCode::InvalidRequest,
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: UpdateRefusalCode::Internal,
            message: message.into(),
        }
    }

    fn into_response(self) -> Response {
        (
            self.status,
            Json(UpdateRefusal {
                code: self.code,
                message: self.message,
            }),
        )
            .into_response()
    }
}

impl UpdateService {
    /// The updater `access` gives, for the Server `context` names, following `updates.mode` as `settings` say and
    /// stopping as `shutdown` does. It begins its background checks once [`Self::spawn`] is called.
    pub(crate) fn new(
        access: UpdaterAccess,
        context: UpdateContext,
        settings: watch::Receiver<SettingsSnapshot>,
        shutdown: watch::Receiver<bool>,
    ) -> Self {
        let current_version = access.running_version();
        // What an update set aside beside this install and could not remove while it ran.
        shaman_managed_client::update_leftovers::sweep_beside_current_executable(&context.data_dir);
        let updater = Updater::new(access, &context.data_dir, context.release_channel())
            .inspect_err(|error| {
                tracing::error!(
                    "the updater could not open what it keeps, so it checks nothing: {error}"
                );
            })
            .ok();
        let install = match &updater {
            Some(updater) => updater.install().clone(),
            None => InstallTarget {
                eligibility: UpdateEligibility::DevBuild,
                ..crate::updater::this_install_unchecked()
            },
        };
        let Opening {
            stored,
            unread,
            discovered,
            state,
            committed_self_update: committed_self_update_on_start,
        } = match &updater {
            Some(updater) => opening_state(updater),
            None => Opening::default(),
        };
        let standing = UpdaterStanding {
            stored,
            unread,
            discovered,
            check_failures: 0,
            stage_failures: 0,
            state,
        };
        let snapshot = watch::channel(snapshot_of(&install, current_version, &standing)).0;
        Self {
            inner: Arc::new(Inner {
                updater,
                install,
                current_version,
                committed_self_update_on_start,
                snapshot,
                standing: Mutex::new(standing),
                runs: Mutex::default(),
                rescheduled: Notify::new(),
                applying: AtomicBool::new(false),
                saving: tokio::sync::Mutex::new(()),
                settings,
                context,
                shutdown,
            }),
        }
    }

    /// Begins the background checks, where this install makes any.
    pub(crate) fn spawn(&self) {
        if self.updater().is_some() {
            tokio::spawn(self.clone().run());
        }
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<UpdateSnapshot> {
        self.inner.snapshot.subscribe()
    }

    /// Whether this Server started immediately after committing a self-update
    /// (detected when startup cleared a staged release at or below this version).
    pub(crate) fn committed_self_update_on_start(&self) -> bool {
        self.inner.committed_self_update_on_start
    }

    pub(crate) fn snapshot(&self) -> UpdateSnapshot {
        self.inner.snapshot.borrow().clone()
    }

    fn mode(&self) -> UpdateMode {
        self.inner.settings.borrow().settings.updates.mode
    }

    fn updater(&self) -> Option<&Updater> {
        self.inner
            .updater
            .as_ref()
            .filter(|updater| updater.checks())
    }

    fn timings(&self) -> Option<UpdaterTimings> {
        self.updater().map(|updater| *updater.timings())
    }

    fn standing(&self) -> std::sync::MutexGuard<'_, UpdaterStanding> {
        self.inner.standing.lock().expect("the updater's standing")
    }

    fn runs(&self) -> std::sync::MutexGuard<'_, RunsUnderWay> {
        self.inner.runs.lock().expect("the updates under way")
    }

    /// Changes how the updater stands by `change`, then tells every Client, where that changed. No I/O is done under
    /// it: what is stored is written by [`Self::persist`] after.
    fn change<T>(&self, change: impl FnOnce(&mut UpdaterStanding) -> T) -> T {
        let mut standing = self.standing();
        let answer = change(&mut standing);
        let snapshot = snapshot_of(&self.inner.install, self.inner.current_version, &standing);
        // Told while the standing is still held, so two changes are never told out of order.
        self.inner.snapshot.send_if_modified(|current| {
            let changed = *current != snapshot;
            *current = snapshot;
            changed
        });
        drop(standing);
        answer
    }

    /// Writes `state.json` as the updater stands now, off the runtime's threads. Writes are taken in turn, each of
    /// what stands as it is taken, so a later change is never overwritten by an earlier one. What was stored before and
    /// could not be read as the Server started is read first, and taken up; while it still cannot be, nothing is written
    /// over it.
    async fn persist(&self) {
        let Some(store) = self.updater().and_then(Updater::store).cloned() else {
            return;
        };
        let _saving = self.inner.saving.lock().await;
        if self.standing().unread {
            let before = store.clone();
            match tokio::task::spawn_blocking(move || before.load()).await {
                Ok(Ok(before)) => self.change(|standing| {
                    standing.stored = std::mem::take(&mut standing.stored).over(before);
                    standing.unread = false;
                }),
                Ok(Err(error)) => {
                    tracing::warn!("the updater's state is not written over one unread: {error}");
                    return;
                }
                Err(error) => {
                    tracing::warn!("the updater's state could not be read: {error}");
                    return;
                }
            }
        }
        let stored = self.standing().stored.clone();
        match tokio::task::spawn_blocking(move || store.save(&stored)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!("the updater's state could not be stored: {error}"),
            Err(error) => tracing::warn!("the updater's state could not be stored: {error}"),
        }
    }

    /// Removes every staged release but those of `keep`, off the runtime's threads.
    async fn sweep(&self, keep: Vec<Version>) {
        if let Some(store) = self.updater().and_then(Updater::store).cloned() {
            let _ = tokio::task::spawn_blocking(move || store.sweep(&keep)).await;
        }
    }

    /// The background checks: the first `initial_check` after the start, and each after as long as the last ordinary
    /// check, or the backoff after a run of failed checks or stages, says. A change of `updates.mode` is followed at
    /// once, a check under way among what it stops.
    async fn run(self) {
        let Some(timings) = self.timings() else {
            return;
        };
        let mut shutdown = self.inner.shutdown.clone();
        let mut settings = self.inner.settings.clone();
        let mut mode = self.mode();
        settings.mark_unchanged();
        // `None` while a check runs: its finishing times the next.
        let mut deadline = Some(Instant::now() + timings.initial_check);
        loop {
            let downloading = mode == UpdateMode::Auto && self.background_downloading();
            let due = async {
                match deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                () = wait_for_shutdown(&mut shutdown) => {
                    self.cancel_background(BackgroundStop::All);
                    return;
                }
                changed = settings.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let next = self.mode();
                    if next == mode {
                        continue;
                    }
                    let previous = std::mem::replace(&mut mode, next);
                    // A check falling due is left to fall due: changing the mode never puts it off.
                    deadline = if self.follow_mode(previous, next).await {
                        Some(Instant::now())
                    } else {
                        deadline.or_else(|| Some(Instant::now() + self.next_wait(&timings)))
                    };
                }
                () = self.inner.rescheduled.notified() => {
                    deadline = Some(Instant::now() + self.next_wait(&timings));
                }
                () = due => {
                    deadline = None;
                    let started = mode != UpdateMode::Off && self.start_check(false).is_some();
                    if !started {
                        deadline = Some(Instant::now() + self.next_wait(&timings));
                    }
                }
                // Revisit the local data preference without repeating the release
                // check or changing the deadline for the next one.
                () = tokio::time::sleep(timings.network_recheck),
                    if mode == UpdateMode::Auto && self.download_available(&self.standing()) => {
                    self.stage_in_background().await;
                }
                () = tokio::time::sleep(timings.download_network_recheck), if downloading => {
                    // A client may have taken over the transfer, or verification
                    // may have begun, while the system answered.
                    if let Some(updater) = self.updater()
                        && updater.access().network_restricted().await
                    {
                        self.cancel_background(BackgroundStop::Download);
                    }
                }
            }
        }
    }

    fn next_wait(&self, timings: &UpdaterTimings) -> Duration {
        timings.after_failures(self.standing().failures())
    }

    /// Follows `updates.mode` changing from `previous` to `next`, answering whether to check at once: turned on from
    /// off, or changed while backing off after failures, which the change forgets. Turned to auto from check-only, a
    /// release already found is staged; turned from auto, a background download stops, keeping an update already
    /// staged; turned off, no check or stage goes on in the background and nothing found unasked stands to be shown.
    async fn follow_mode(&self, previous: UpdateMode, next: UpdateMode) -> bool {
        let backing_off = self.change(|standing| {
            let backing_off = standing.failures() > 0;
            standing.check_failures = 0;
            standing.stage_failures = 0;
            backing_off
        });
        match (previous, next) {
            (UpdateMode::Off, _) => return true,
            (UpdateMode::CheckOnly, UpdateMode::Auto) => {
                // Turning auto back on also forgets a transient staging failure.
                self.change(|standing| {
                    if standing.stageable().is_some() {
                        standing.show_found();
                    }
                });
                self.stage_in_background().await;
            }
            (UpdateMode::Auto, UpdateMode::CheckOnly) => {
                self.cancel_background(BackgroundStop::Stage);
            }
            (_, UpdateMode::Off) => {
                self.cancel_background(BackgroundStop::All);
                self.change(|standing| {
                    let unasked = match &standing.state {
                        UpdateState::Checking
                        | UpdateState::Available { .. }
                        | UpdateState::Downloading { .. }
                        | UpdateState::Verifying { .. } => true,
                        UpdateState::Failed { user_initiated, .. } => !user_initiated,
                        UpdateState::Idle { .. }
                        | UpdateState::UpToDate { .. }
                        | UpdateState::Ready { .. }
                        | UpdateState::Applying { .. } => false,
                    };
                    if unasked {
                        standing.state = UpdateState::Idle {
                            last_checked_at: standing.stored.last_checked_at,
                        };
                    }
                });
            }
            _ => {}
        }
        // Forgetting a backoff is checking at once, rather than an ordinary interval after the last failure.
        backing_off && next != UpdateMode::Off
    }

    /// Stop and publish the result under the same locks used by a client
    /// joining the transfer and by progress advancing to verification.
    fn cancel_background(&self, stop: BackgroundStop) {
        let mut runs = self.runs();
        if stop == BackgroundStop::All
            && let Some(check) = runs
                .check
                .take_if(|check| check.run.running() && !check.asked.load(Ordering::SeqCst))
        {
            check.run.cancel();
        }
        let cancelled = self.change(|standing| {
            if stop == BackgroundStop::Download
                && !matches!(standing.state, UpdateState::Downloading { .. })
            {
                return None;
            }
            let stage = runs
                .stage
                .take_if(|stage| stage.background && stage.run.running())?;
            stage.run.cancel();
            if stop != BackgroundStop::All {
                standing.show_found();
            }
            standing.staged_as(stage.version).is_none().then_some(stage)
        });
        if let Some(stage) = cancelled
            && let Some(store) = self.updater().and_then(Updater::store).cloned()
        {
            // Cancellation is asynchronous. Even an immediate manual restart
            // must not write into the directory this task is about to clear.
            let previous = runs.cleanup.take();
            runs.cleanup = Some(Run::start(move |_| async move {
                if let Some(previous) = previous {
                    previous.finished.await;
                }
                stage.run.finished.await;
                let _ =
                    tokio::task::spawn_blocking(move || store.clear_staged(stage.version)).await;
            }));
        }
    }

    fn stage_running(&self) -> bool {
        self.runs()
            .stage
            .as_ref()
            .is_some_and(|stage| stage.run.running())
    }

    fn background_downloading(&self) -> bool {
        let runs = self.runs();
        runs.stage
            .as_ref()
            .is_some_and(|stage| stage.background && stage.run.running())
            && matches!(self.standing().state, UpdateState::Downloading { .. })
    }

    /// Begins a check, or joins the one under way, answering what finishes with it; `None` where none may run: while
    /// a release is staged, the latest there is, or an update applied. A Client's check, where `asked`, is told as
    /// one, and forgets any backoff.
    fn start_check(&self, asked: bool) -> Option<(Shared<BoxFuture<'static, ()>>, Told)> {
        if self.updater().is_none()
            || self.inner.applying.load(Ordering::SeqCst)
            || self.stage_running()
        {
            return None;
        }
        if asked {
            self.change(|standing| {
                standing.check_failures = 0;
                standing.stage_failures = 0;
            });
        }
        let mut runs = self.runs();
        if let Some(check) = runs.check.as_ref().filter(|check| check.run.running()) {
            if asked {
                check.asked.store(true, Ordering::SeqCst);
            }
            // Joined only where it is still to come out, and so to read that it was asked for: one that came out
            // meanwhile is left to store what it found, and another begun.
            if check.run.running() {
                return Some((check.run.finished.clone(), check.told.clone()));
            }
        }
        let flag = Arc::new(AtomicBool::new(asked));
        let told = Told::default();
        let service = self.clone();
        let asking = flag.clone();
        let telling = told.clone();
        let run = Run::start(move |flags| service.run_check(asking, telling, flags));
        let finished = run.finished.clone();
        runs.check = Some(CheckRun {
            run,
            asked: flag,
            told: told.clone(),
        });
        Some((finished, told))
    }

    /// Checks for a newer release, joining a check under way rather than starting another, and staging what it finds
    /// where `updates.mode` is auto and this install may. Asked for by a Client where `asked`, so its failure is shown.
    ///
    /// Answers how the updater stood as that check came out, or as it stands now where none ran or it was stopped.
    pub(crate) async fn check(&self, asked: bool) -> UpdateSnapshot {
        if let Some((finished, told)) = self.start_check(asked) {
            finished.await;
            // Every Client waiting on the one check is answered alike.
            if let Some(told) = told
                .lock()
                .expect("a check's answer is not poisoned")
                .clone()
            {
                return told;
            }
        }
        self.snapshot()
    }

    async fn run_check(self, asked: Arc<AtomicBool>, told: Told, flags: RunFlags) {
        let Some(updater) = self.updater() else {
            return;
        };
        self.change(|standing| {
            if !standing.held() && !matches!(standing.state, UpdateState::Ready { .. }) {
                standing.state = UpdateState::Checking;
            }
        });
        let outcome = updater.check().await;
        let running = updater.running_version();
        let timings = *updater.timings();
        let stage = self.change(|standing| {
            // Read with the standing held, as a stop is: a check stopped is never told.
            if flags.cancelled() {
                return None;
            }
            flags.settle();
            let asked = asked.load(Ordering::SeqCst);
            let now = crate::updater::now();
            standing.stored.last_checked_at = Some(now);
            match outcome {
                Ok(CheckOutcome::UpToDate) => {
                    standing.check_failures = 0;
                    standing.discovered = None;
                    standing.stored.clear_moot(running, None);
                    if !standing.held() && standing.stored.staged.is_none() {
                        standing.state = UpdateState::UpToDate { checked_at: now };
                    }
                    Some(false)
                }
                Ok(CheckOutcome::Available(release)) => {
                    standing.check_failures = 0;
                    standing.stored.clear_moot(running, Some(release.version));
                    standing.discovered = Some(*release);
                    if !standing.held() {
                        standing.show_found();
                    }
                    Some(self.download_available(standing))
                }
                Err(error) => {
                    let (phase, message, wait) = match error {
                        FetchError::Transient(message) => {
                            standing.check_failures += 1;
                            let wait = timings.after_failures(standing.failures());
                            (UpdateFailurePhase::Check, message, wait)
                        }
                        FetchError::Invalid(message) => {
                            standing.check_failures = 0;
                            (UpdateFailurePhase::Check, message, timings.poll_interval)
                        }
                        FetchError::Refused(message) => {
                            standing.check_failures = 0;
                            (UpdateFailurePhase::Verify, message, timings.poll_interval)
                        }
                    };
                    tracing::info!("the check for a Shaman update failed: {message}");
                    // A staged update stays ready through a check that failed unasked; an apply or stage under way
                    // stays whatever.
                    let shown = asked || !matches!(standing.state, UpdateState::Ready { .. });
                    if !standing.held() && shown {
                        standing.state = UpdateState::Failed {
                            phase,
                            message,
                            retry_at: Some(crate::updater::from_now(wait)),
                            release: standing
                                .discovered
                                .as_ref()
                                .map(|release| release.summary.clone()),
                            user_initiated: asked,
                            manual: None,
                        };
                    }
                    Some(false)
                }
            }
        });
        let Some(stage) = stage else {
            return;
        };
        *told.lock().expect("a check's answer is not poisoned") = Some(self.snapshot());
        self.persist().await;
        if stage && self.mode() == UpdateMode::Auto {
            self.stage_in_background().await;
            // On a restricted network the release remains available for an explicit download.
            *told.lock().expect("a check's answer is not poisoned") = Some(self.snapshot());
        }
        self.inner.rescheduled.notify_one();
    }

    fn install_stages(&self) -> bool {
        self.inner.install.eligibility.stages()
    }

    fn download_available(&self, standing: &UpdaterStanding) -> bool {
        self.install_stages()
            && matches!(standing.state, UpdateState::Available { .. })
            && standing.stageable().is_some()
    }

    /// Only automatic downloads consult the system's data preference. Re-read
    /// the mode and release under the runs lock after the probe, so cancellation
    /// either prevents this start or sees the run it must stop.
    async fn stage_in_background(&self) {
        let Some(updater) = self.updater() else {
            return;
        };
        if !self.download_available(&self.standing()) {
            return;
        }
        if updater.access().network_restricted().await {
            return;
        }
        let mut runs = self.runs();
        if self.mode() != UpdateMode::Auto || *self.inner.shutdown.borrow() {
            return;
        }
        let release = {
            let standing = self.standing();
            if !matches!(standing.state, UpdateState::Available { .. }) {
                return;
            }
            standing.stageable().cloned()
        };
        if let Some(release) = release {
            drop(self.start_stage(&mut runs, release, false));
        }
    }

    /// Shows `release` ready where it already stands staged, answering whether it did.
    fn ready_if_staged(&self, release: &DiscoveredRelease) -> bool {
        self.change(|standing| {
            let Some(staged) = standing.staged_as(release.version) else {
                return false;
            };
            if !matches!(standing.state, UpdateState::Applying { .. }) {
                standing.state = ready(staged);
            }
            true
        })
    }

    /// Stages the release a Client asked for, answering once it is staged or has failed. One already staged —
    /// ready, or standing again after an apply that never began — is not staged twice.
    pub(crate) async fn stage(&self) -> Result<(), Refusal> {
        if self.updater().is_none() || !self.install_stages() {
            return Err(Refusal::not_applicable(
                "this install does not stage updates",
            ));
        }
        if self.inner.applying.load(Ordering::SeqCst) {
            return Err(Refusal::apply_in_progress());
        }
        let release = {
            let standing = self.standing();
            let Some(release) = standing.discovered.clone() else {
                return Err(Refusal::not_applicable(
                    "there is no update to stage; check for one first",
                ));
            };
            if release.manual.is_some() {
                return Err(Refusal::not_applicable(
                    "this update must be installed by hand",
                ));
            }
            release
        };
        let finished = {
            let mut runs = self.runs();
            if self.ready_if_staged(&release) {
                return Ok(());
            }
            self.start_stage(&mut runs, release, true)
        };
        finished.await;
        Ok(())
    }

    /// Stages `release`, joining a stage under way rather than starting another; one a Client asked for is no longer
    /// one the Server may stop of its own accord. Its Clients are told it is downloading as it begins.
    fn start_stage(
        &self,
        runs: &mut RunsUnderWay,
        release: DiscoveredRelease,
        asked: bool,
    ) -> Shared<BoxFuture<'static, ()>> {
        if let Some(stage) = runs.stage.as_mut().filter(|stage| stage.run.running()) {
            stage.background &= !asked;
            return stage.run.finished.clone();
        }
        let total = self
            .updater()
            .and_then(|updater| updater.archive_size(&release))
            .unwrap_or_default();
        self.change(|standing| {
            standing.state = UpdateState::Downloading {
                release: release.summary.clone(),
                bytes_downloaded: 0,
                total_bytes: total,
            };
        });
        let version = release.version;
        let service = self.clone();
        let cleanup = runs.cleanup.clone();
        let run = Run::start(move |flags| async move {
            if let Some(cleanup) = cleanup {
                cleanup.finished.await;
            }
            service.run_stage(release, asked, flags).await;
        });
        let finished = run.finished.clone();
        runs.stage = Some(StageRun {
            run,
            version,
            background: !asked,
        });
        finished
    }

    async fn run_stage(self, release: DiscoveredRelease, asked: bool, flags: RunFlags) {
        let Some(updater) = self.updater() else {
            return;
        };
        let timings = *updater.timings();
        let summary = release.summary.clone();
        let mut told = (std::time::Instant::now(), 0u64);
        let service = self.clone();
        let stopped = flags.clone();
        let progress = move |progress: StageProgress| {
            let state = match progress {
                StageProgress::Downloading { received, total } => {
                    // Told to Clients at most every progress interval, and at each further twentieth.
                    let step = (total / 20).max(1);
                    let due = told.0.elapsed() >= timings.progress_interval
                        || received.saturating_sub(told.1) >= step
                        || received == total;
                    if received == 0 || !due {
                        return;
                    }
                    told = (std::time::Instant::now(), received);
                    UpdateState::Downloading {
                        release: summary.clone(),
                        bytes_downloaded: received,
                        total_bytes: total,
                    }
                }
                StageProgress::Verifying => UpdateState::Verifying {
                    release: summary.clone(),
                },
            };
            service.change(|standing| {
                if !stopped.cancelled() {
                    standing.state = state;
                }
            });
        };
        let outcome = updater.stage(&release, progress).await;
        let staged = self.change(|standing| match outcome {
            _ if flags.cancelled() => None,
            Ok(staged) => {
                flags.settle();
                standing.stage_failures = 0;
                standing.state = ready(&staged);
                // Only now, verified, does it replace what was staged before.
                standing.stored.staged = Some(staged);
                // What the last check found is kept too, its release notes with it.
                let mut keep = vec![release.version];
                keep.extend(standing.discovered.as_ref().map(|found| found.version));
                Some(Ok(keep))
            }
            Err(StageFailure {
                phase,
                message,
                transient,
            }) => {
                flags.settle();
                tracing::info!("staging Shaman {} failed: {message}", release.version);
                let retry_at = if transient {
                    standing.stage_failures += 1;
                    Some(crate::updater::from_now(
                        timings.after_failures(standing.failures()),
                    ))
                } else {
                    // Refused as no release should be: never tried again of the Server's own accord.
                    standing.stored.failed_version = Some(release.version);
                    standing.stored.failed_reason = Some(message.clone());
                    None
                };
                // A failure the Server met unasked leaves an update staged before standing ready.
                standing.state = match (&standing.stored.staged, asked) {
                    (Some(staged), false) => ready(staged),
                    _ => UpdateState::Failed {
                        phase,
                        message,
                        retry_at,
                        release: Some(release.summary.clone()),
                        user_initiated: asked,
                        manual: None,
                    },
                };
                Some(Err(transient))
            }
        });
        match staged {
            None => {}
            Some(Ok(keep)) => {
                self.persist().await;
                self.sweep(keep).await;
            }
            Some(Err(transient)) => {
                self.persist().await;
                if transient {
                    // The next check, which stages it again, comes after the backoff.
                    self.inner.rescheduled.notify_one();
                }
            }
        }
    }

    /// The notes of the releases an update found moves through.
    pub(crate) async fn release_notes(&self) -> Result<ReleaseNotesResponse, Refusal> {
        let Some(updater) = self.updater() else {
            return Err(Refusal::not_applicable("this install checks for no update"));
        };
        let release =
            self.standing().discovered.clone().ok_or_else(|| {
                Refusal::not_applicable("there is no update to read the notes of")
            })?;
        updater
            .release_notes(&release)
            .await
            .map_err(|error| Refusal {
                status: StatusCode::BAD_GATEWAY,
                code: UpdateRefusalCode::ReleaseUnreadable,
                message: format!("the release notes could not be read: {error}"),
            })
    }

    /// Puts off the passive notice of the release `version`.
    pub(crate) async fn snooze(&self, version: &str) -> Result<(), Refusal> {
        let version: Version = version
            .parse()
            .map_err(|error| Refusal::invalid(format!("{error}")))?;
        if version <= self.inner.current_version {
            return Err(Refusal::invalid(format!(
                "Shaman {version} is no newer than the version running"
            )));
        }
        self.change(|standing| standing.stored.snoozed_version = Some(version));
        self.persist().await;
        Ok(())
    }

    /// Hands the staged update to the apply helper: spawned here, or by the Client asking where `caller_spawn`, from
    /// the handoff written for it. Refused while one is already being applied, and where none is staged and ready.
    ///
    /// A helper the Client spawns is watched for `apply_watchdog`: one that has not stopped the Server by then never
    /// began. One spawned here is watched as it runs, however long it takes to make ready before it stops the
    /// Server, and the apply fails only should it exit without having stopped it.
    pub(crate) async fn apply(
        &self,
        request: ApplyUpdateRequest,
    ) -> Result<ApplyUpdateResponse, Refusal> {
        if self.inner.applying.load(Ordering::SeqCst) {
            return Err(Refusal::apply_in_progress());
        }
        let Some(updater) = self.updater() else {
            return Err(Refusal::not_applicable("this install applies no update"));
        };
        let staged = {
            let standing = self.standing();
            match (&standing.state, &standing.stored.staged) {
                (UpdateState::Ready { .. }, Some(staged)) if self.install_stages() => {
                    staged.clone()
                }
                _ => {
                    return Err(Refusal::not_applicable(
                        "no update is staged and ready to apply",
                    ));
                }
            }
        };
        if self
            .inner
            .applying
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(Refusal::apply_in_progress());
        }
        let refuse = |message: String| {
            self.inner.applying.store(false, Ordering::SeqCst);
            Refusal::internal(message)
        };
        let helper = match crate::updater::helper_exe() {
            Ok(helper) => helper,
            Err(error) => return Err(refuse(format!("Shaman could not name itself: {error}"))),
        };
        let context = &self.inner.context;
        let apply_id = Uuid::new_v4();
        let handoff = ApplyHandoff {
            apply_id,
            from_version: updater.running_version(),
            target_version: staged.version,
            install_kind: self.inner.install.kind,
            install_path: self.inner.install.path.clone(),
            payload_root: staged.payload_root.clone(),
            staged_shaman: staged.shaman.clone(),
            channel: context.channel.clone(),
            state_base_dir: context.state_base_dir.clone(),
            data_base_dir: context.data_base_dir.clone(),
            config_dir: context.config_dir.clone(),
            identity_store: context.identity_store.clone(),
            data_dir: context.data_dir.clone(),
            server_instance: Some(context.instance_id),
            // This process's own, which the Server it is replaced by is launched in exactly; a variable that is no
            // text cannot be handed over, and is left out.
            server_env: std::env::vars_os()
                .filter_map(|(key, value)| {
                    Some((key.into_string().ok()?, value.into_string().ok()?))
                })
                .collect(),
            gui_env: request.gui_env,
            caller_spawn: request.caller_spawn,
        };
        let Some(store) = updater.store().cloned() else {
            return Err(refuse("this install applies no update".to_owned()));
        };
        let written = tokio::task::spawn_blocking(move || store.write_handoff(&handoff))
            .await
            .map_err(std::io::Error::other)
            .and_then(|written| written);
        let path = match written {
            Ok(path) => path,
            Err(error) => {
                return Err(refuse(format!(
                    "the update's handoff could not be written: {error}"
                )));
            }
        };
        let target_version = staged.version.to_string();
        self.change(|standing| {
            standing.state = UpdateState::Applying {
                target_version: target_version.clone(),
            };
        });
        if request.caller_spawn {
            let within = updater.timings().apply_watchdog;
            self.watch_apply(
                async move { tokio::time::sleep(within).await }.boxed(),
                "the update did not begin: the helper never stopped the server",
                staged,
                (apply_id, path.clone()),
            );
            return Ok(ApplyUpdateResponse {
                target_version,
                handoff_path: Some(path),
                helper_exe: Some(helper),
            });
        }
        let launched = match &updater.access().launcher {
            ApplyLauncher::Detached => crate::updater::spawn_apply_helper(&helper, &path),
            ApplyLauncher::Posed(launch) => launch(&helper, &path),
        };
        match launched {
            Ok(exited) => {
                self.watch_apply(
                    exited,
                    "the update did not complete: its helper exited without stopping the server",
                    staged,
                    (apply_id, path.clone()),
                );
                Ok(ApplyUpdateResponse {
                    target_version,
                    handoff_path: None,
                    helper_exe: None,
                })
            }
            Err(error) => {
                let message = format!("the update could not be started: {error}");
                self.fail_apply(message.clone(), None, &staged);
                Err(refuse(message))
            }
        }
    }

    /// Fails the apply, saying `message` — or why its helper said it failed, where it left that — once `given_up`
    /// resolves while this Server still runs; the staged update stands to be applied again, unless the helper consumed
    /// it. The handoff of `apply`, which holds this Server's whole environment, is removed then whatever became of
    /// its helper.
    fn watch_apply(
        &self,
        given_up: impl Future<Output = ()> + Send + 'static,
        message: &'static str,
        staged: StagedRelease,
        (apply_id, handoff): (Uuid, PathBuf),
    ) {
        let service = self.clone();
        let mut shutdown = self.inner.shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = wait_for_shutdown(&mut shutdown) => {}
                () = given_up => {
                    let _ = tokio::fs::remove_file(&handoff).await;
                    if service.inner.applying.load(Ordering::SeqCst) {
                        let left = service
                            .updater()
                            .and_then(Updater::store)
                            .map(|store| store.directory().to_path_buf());
                        let left = match left {
                            Some(directory) => tokio::task::spawn_blocking(move || {
                                crate::updater::take_apply_failure(&directory)
                            })
                            .await
                            .ok()
                            .flatten(),
                            None => None,
                        }
                        .filter(|left| left.apply_id == apply_id);
                        let payload_lost = left.as_ref().is_some_and(|left| left.payload_lost);
                        let manual = left.as_ref().and_then(|left| left.manual);
                        let message = left.map_or_else(|| message.to_owned(), |left| left.message);
                        service.fail_apply(message, manual, &staged);
                        if payload_lost {
                            service.change(|standing| standing.stored.staged = None);
                            service.persist().await;
                        }
                        service.inner.applying.store(false, Ordering::SeqCst);
                    }
                }
            }
        });
    }

    fn fail_apply(&self, message: String, manual: Option<ManualReason>, staged: &StagedRelease) {
        tracing::warn!("applying Shaman {} failed: {message}", staged.version);
        self.change(|standing| {
            standing.state = UpdateState::Failed {
                phase: UpdateFailurePhase::Apply,
                message,
                retry_at: None,
                release: Some(staged.release.clone()),
                user_initiated: true,
                manual: apply_guidance(manual, Some(&staged.release)),
            };
        });
    }

    /// Gives the Client run `claimant` the Notice of the rollback `notice`, where it is the one pending and no Client
    /// has been given it, answering whether it gave it; the Client given it, claiming again, is told it was.
    pub(crate) async fn claim_rollback_notice(&self, notice: Uuid, claimant: Uuid) -> bool {
        let (claimed, changed) = self.change(|standing| {
            if let Some(given) = standing.stored.given_rollback_notice
                && given.notice == notice
            {
                return (given.claimant == claimant, false);
            }
            if standing
                .stored
                .pending_rollback_notice
                .as_ref()
                .is_none_or(|pending| pending.id != notice)
            {
                return (false, false);
            }
            standing.stored.pending_rollback_notice = None;
            standing.stored.given_rollback_notice =
                Some(crate::updater::GivenNotice { notice, claimant });
            (true, true)
        });
        if changed {
            self.persist().await;
        }
        claimed
    }
}

/// How to install `release` by hand where an apply failed for `manual`.
fn apply_guidance(
    manual: Option<ManualReason>,
    release: Option<&ReleaseSummary>,
) -> Option<ManualGuidance> {
    crate::updater::apply_guidance(manual?, release.map(|release| release.release_url.clone()))
}

/// What the updater opens with, as [`opening_state`] reads it.
struct Opening {
    stored: StoredState,
    /// Whether what was stored could not be read ([`UpdaterStanding::unread`]).
    unread: bool,
    discovered: Option<DiscoveredRelease>,
    state: UpdateState,
    /// Whether the running build is one an update staged.
    committed_self_update: bool,
}

impl Default for Opening {
    fn default() -> Self {
        Self {
            stored: StoredState::default(),
            unread: false,
            discovered: None,
            state: UpdateState::Idle {
                last_checked_at: None,
            },
            committed_self_update: false,
        }
    }
}

/// What the updater opens with: what it stored, swept of what a newer running build made moot and of every staged
/// release but the one it records, and that one restored where it still verifies. Read once as the Server starts,
/// before it serves anything.
fn opening_state(updater: &Updater) -> Opening {
    let Some(store) = updater.store() else {
        return Opening::default();
    };
    // A helper that failed having replaced nothing leaves why, which is told once — where it tells of an apply over this
    // very version, and to a newer one, and is otherwise stale.
    let running = updater.running_version();
    let failed_apply = crate::updater::take_apply_failure(store.directory()).filter(|failed| {
        let current = failed.from_version == running.to_string()
            && failed
                .target_version
                .parse::<Version>()
                .is_ok_and(|target| target > running);
        if !current {
            tracing::info!("a stale apply failure is let go: {}", failed.message);
        }
        current
    });
    let (mut stored, unread) = match store.load() {
        Ok(stored) => (stored, false),
        Err(error) => {
            tracing::warn!("the updater's state could not be read: {error}");
            (StoredState::default(), true)
        }
    };
    let committed_self_update = stored
        .staged
        .as_ref()
        .is_some_and(|staged| staged.version <= running);
    let mut changed = stored.clear_moot(running, None);
    if failed_apply
        .as_ref()
        .is_some_and(|failed| failed.payload_lost)
    {
        changed |= stored.staged.take().is_some();
    }
    let restored = stored
        .staged
        .clone()
        .and_then(|staged| updater.restore(&staged).map(|release| (staged, release)));
    let (discovered, state) = match restored {
        Some((staged, release)) => (Some(release), ready(&staged)),
        None => {
            changed |= stored.staged.take().is_some();
            (
                None,
                UpdateState::Idle {
                    last_checked_at: stored.last_checked_at,
                },
            )
        }
    };
    let state = match failed_apply {
        Some(failed) => {
            let release = stored.staged.as_ref().map(|staged| staged.release.clone());
            UpdateState::Failed {
                phase: UpdateFailurePhase::Apply,
                message: failed.message,
                retry_at: None,
                manual: apply_guidance(failed.manual, release.as_ref()),
                release,
                user_initiated: true,
            }
        }
        None => state,
    };
    // Unread, it may record a release staged here, so none is swept.
    if !unread {
        let keep: Vec<Version> = stored.staged.iter().map(|staged| staged.version).collect();
        store.sweep(&keep);
        if changed && let Err(error) = store.save(&stored) {
            tracing::warn!("the updater's state could not be stored: {error}");
        }
    }
    Opening {
        stored,
        unread,
        discovered,
        state,
        committed_self_update,
    }
}

/// How the updater of a build that follows no release stands, for a test standing an event stream up alone.
#[cfg(test)]
pub(super) fn dev_build_snapshot() -> UpdateSnapshot {
    snapshot_of(
        &InstallTarget {
            kind: crate::protocol::update::InstallKind::Bare,
            path: PathBuf::new(),
            eligibility: UpdateEligibility::DevBuild,
        },
        Version::new(0, 0, 0),
        &UpdaterStanding {
            stored: StoredState::default(),
            unread: false,
            discovered: None,
            check_failures: 0,
            stage_failures: 0,
            state: UpdateState::Idle {
                last_checked_at: None,
            },
        },
    )
}

fn snapshot_of(
    install: &InstallTarget,
    current_version: Version,
    standing: &UpdaterStanding,
) -> UpdateSnapshot {
    UpdateSnapshot {
        current_version: current_version.to_string(),
        track: ReleaseTrack::Stable,
        install_kind: install.kind,
        install_path: install.path.clone(),
        eligibility: install.eligibility.clone(),
        snoozed_version: standing
            .stored
            .snoozed_version
            .map(|version| version.to_string()),
        state: standing.state.clone(),
        rollback_notice: standing.stored.pending_rollback_notice.clone(),
    }
}

async fn read_update(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(state.updates.snapshot()).into_response()
}

async fn check_for_update(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(state.updates.check(true).await).into_response()
}

async fn stage_update(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.updates.stage().await {
        Ok(()) => Json(state.updates.snapshot()).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

async fn read_release_notes(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.updates.release_notes().await {
        Ok(notes) => Json(notes).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

async fn snooze_update(State(state): State<AppState>, request: Request) -> Response {
    let request =
        match decode_session_command::<SnoozeRequest>(&state, request, "Update snooze").await {
            Ok(request) => request,
            Err(response) => return response,
        };
    match state.updates.snooze(&request.version).await {
        Ok(()) => Json(state.updates.snapshot()).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

async fn apply_update(State(state): State<AppState>, request: Request) -> Response {
    let request =
        match decode_session_command::<ApplyUpdateRequest>(&state, request, "Update apply").await {
            Ok(request) => request,
            Err(response) => return response,
        };
    match state.updates.apply(request).await {
        Ok(response) => Json(response).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

async fn claim_rollback_notice(State(state): State<AppState>, request: Request) -> Response {
    let claim = match decode_session_command::<RollbackNoticeClaimRequest>(
        &state,
        request,
        "Rollback Notice claim",
    )
    .await
    {
        Ok(claim) => claim,
        Err(response) => return response,
    };
    let claimed = state
        .updates
        .claim_rollback_notice(claim.notice, claim.claimant)
        .await;
    Json(RollbackNoticeClaim { claimed }).into_response()
}
