//! The Server's updater (ADR-0099): the one live owner of update activity for its Channel. It checks 30 seconds
//! after it starts and every 6 hours after, backing off from 15 minutes to 4 hours over a run of failed checks, and
//! as `updates.mode` says, stages a newer release in the background; it follows a change of that Setting at once.
//! Its Clients read how it stands on `GET /v1/update` and hear each change on the Server's event stream, and ask it
//! to check, stage, read release notes, snooze, apply, and claim a rollback's Notice through the routes here.
//!
//! These routes are server administration, refused to Peers and offered to no Sidekick: an update replaces this
//! machine's Shaman alone.

use std::{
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
use tokio::{
    sync::{Notify, watch},
    task::AbortHandle,
    time::Instant,
};
use uuid::Uuid;

use super::{AppState, decode_session_command, is_authenticated, session_error_response};
use crate::{
    protocol::{
        SessionErrorCode, SettingsSnapshot, UpdateMode,
        update::{
            ApplyUpdateRequest, ApplyUpdateResponse, ReleaseTrack, RollbackNoticeClaim,
            RollbackNoticeClaimRequest, SnoozeRequest, UpdateEligibility, UpdateFailurePhase,
            UpdateSnapshot, UpdateState,
        },
    },
    provider::wait_for_shutdown,
    updater::{
        ApplyHandoff, ApplyLauncher, CheckOutcome, DiscoveredRelease, FetchError, InstallTarget,
        StageFailure, StageProgress, StoredState, Updater, UpdaterAccess,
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
    pub(crate) state_dir: PathBuf,
    pub(crate) channel: String,
    pub(crate) release_channel: bool,
    pub(crate) instance_id: Uuid,
}

/// One run of a check or a stage, a task of its own, which every request asking for it meanwhile waits on rather than
/// starting another.
#[derive(Clone)]
struct Flight {
    finished: Shared<BoxFuture<'static, ()>>,
    task: AbortHandle,
}

impl Flight {
    fn start(work: impl std::future::Future<Output = ()> + Send + 'static) -> Self {
        let task = tokio::spawn(work);
        let handle = task.abort_handle();
        Self {
            finished: async move {
                let _ = task.await;
            }
            .boxed()
            .shared(),
            task: handle,
        }
    }

    /// Whether it still runs, whether or not anything waits on it.
    fn running(&self) -> bool {
        !self.task.is_finished()
    }
}

struct StageFlight {
    flight: Flight,
    /// Begun by the Server of its own accord, rather than by a Client asking.
    background: bool,
}

#[derive(Default)]
struct Flights {
    check: Option<Flight>,
    stage: Option<StageFlight>,
}

/// What the updater holds in memory beside what it stores.
struct Memory {
    stored: StoredState,
    /// The newer release the last check found, its manifest verified.
    discovered: Option<DiscoveredRelease>,
    /// How many checks in a row failed in a way trying again could mend.
    failures: u32,
    state: UpdateState,
}

struct Inner {
    /// The updater, `None` where what it keeps could not be opened.
    updater: Option<Updater>,
    install: InstallTarget,
    current_version: String,
    snapshot: watch::Sender<UpdateSnapshot>,
    memory: Mutex<Memory>,
    flights: Mutex<Flights>,
    /// Woken once a Client's check has finished, so the next background check is a whole interval after it.
    rescheduled: Notify,
    applying: AtomicBool,
    /// Whether a Client is waiting on the check under way, so its failure is one to show.
    asked_check: AtomicBool,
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
    message: String,
}

impl Refusal {
    fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: message.into(),
        }
    }

    fn into_response(self) -> Response {
        session_error_response(self.status, SessionErrorCode::InvalidCommand, self.message)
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
        let current_version = access.running_version().to_string();
        let updater = Updater::new(access, &context.data_dir, context.release_channel)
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
        let (stored, discovered, state) = match &updater {
            Some(updater) => opening_state(updater),
            None => (
                StoredState::default(),
                None,
                UpdateState::Idle {
                    last_checked_at: None,
                },
            ),
        };
        let memory = Memory {
            stored,
            discovered,
            failures: 0,
            state,
        };
        let snapshot = watch::channel(snapshot_of(&install, &current_version, &memory)).0;
        Self {
            inner: Arc::new(Inner {
                updater,
                install,
                current_version,
                snapshot,
                memory: Mutex::new(memory),
                flights: Mutex::default(),
                rescheduled: Notify::new(),
                applying: AtomicBool::new(false),
                asked_check: AtomicBool::new(false),
                settings,
                context,
                shutdown,
            }),
        }
    }

    /// Begins the background checks, where this install makes any.
    pub(crate) fn spawn(&self) {
        let checks = self.inner.updater.as_ref().is_some_and(Updater::checks);
        if checks {
            tokio::spawn(self.clone().run());
        }
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<UpdateSnapshot> {
        self.inner.snapshot.subscribe()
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

    /// Changes what is held in memory by `change`, then tells every Client how the updater stands, where that
    /// changed.
    fn change<T>(&self, change: impl FnOnce(&mut Memory) -> T) -> T {
        let mut memory = self.inner.memory.lock().expect("the updater's memory");
        let answer = change(&mut memory);
        let snapshot = snapshot_of(&self.inner.install, &self.inner.current_version, &memory);
        // Told while the memory is still held, so two changes are never told out of order.
        self.inner.snapshot.send_if_modified(|current| {
            let changed = *current != snapshot;
            *current = snapshot;
            changed
        });
        drop(memory);
        answer
    }

    /// Stores what the updater keeps, as `memory` holds it.
    fn store(&self, memory: &Memory) {
        if let Some(store) = self.updater().and_then(Updater::store)
            && let Err(error) = store.save(&memory.stored)
        {
            tracing::warn!("the updater's state could not be stored: {error}");
        }
    }

    /// The background checks: the first `initial_check` after the start, and each after as long as the last ordinary
    /// check, or the backoff after a run of failed ones, says; a change of `updates.mode` is followed at once.
    async fn run(self) {
        let Some(updater) = self.updater() else {
            return;
        };
        let timings = *updater.timings();
        let mut shutdown = self.inner.shutdown.clone();
        let mut settings = self.inner.settings.clone();
        let mut mode = self.mode();
        settings.mark_unchanged();
        let mut deadline = Instant::now() + timings.initial_check;
        loop {
            tokio::select! {
                biased;
                () = wait_for_shutdown(&mut shutdown) => {
                    self.cancel_background_stage();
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
                    if self.follow_mode(previous, next) {
                        deadline = Instant::now();
                    }
                    continue;
                }
                () = self.inner.rescheduled.notified() => {
                    deadline = Instant::now() + self.next_wait(&timings);
                    continue;
                }
                () = tokio::time::sleep_until(deadline) => {}
            }
            if mode != UpdateMode::Off {
                self.check(false).await;
            }
            deadline = Instant::now() + self.next_wait(&timings);
        }
    }

    fn next_wait(&self, timings: &crate::updater::UpdaterTimings) -> Duration {
        let failures = self
            .inner
            .memory
            .lock()
            .expect("the updater's memory")
            .failures;
        timings.after_failures(failures)
    }

    /// Follows `updates.mode` changing from `previous` to `next`, answering whether to check at once: turned on from
    /// off. Turned to auto from check-only, a release already found is staged; turned from auto, a background
    /// download stops, keeping an update already staged; turned off, nothing goes on in the background and nothing
    /// found unasked stands to be shown. Any backoff is forgotten.
    fn follow_mode(&self, previous: UpdateMode, next: UpdateMode) -> bool {
        self.change(|memory| memory.failures = 0);
        match (previous, next) {
            (UpdateMode::Off, _) => return true,
            (UpdateMode::CheckOnly, UpdateMode::Auto) => self.stage_in_background(),
            (UpdateMode::Auto, UpdateMode::CheckOnly) => {
                if self.cancel_background_stage() {
                    self.change(|memory| {
                        if let Some(release) = &memory.discovered {
                            memory.state = UpdateState::Available {
                                release: release.summary.clone(),
                                manual_only: release.manual.clone(),
                            };
                        }
                    });
                }
            }
            (_, UpdateMode::Off) => {
                self.cancel_background_stage();
                self.change(|memory| {
                    let unasked = match &memory.state {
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
                        memory.state = UpdateState::Idle {
                            last_checked_at: memory.stored.last_checked_at.clone(),
                        };
                    }
                });
            }
            _ => {}
        }
        false
    }

    /// Stops a stage the Server began of its own accord, answering whether one was under way.
    fn cancel_background_stage(&self) -> bool {
        let mut flights = self.inner.flights.lock().expect("the updater's flights");
        let running = flights
            .stage
            .as_ref()
            .is_some_and(|stage| stage.background && stage.flight.running());
        if running && let Some(stage) = flights.stage.take() {
            stage.flight.task.abort();
        }
        running
    }

    fn stage_running(&self) -> bool {
        self.inner
            .flights
            .lock()
            .expect("the updater's flights")
            .stage
            .as_ref()
            .is_some_and(|stage| stage.flight.running())
    }

    /// Checks for a newer release, joining a check under way rather than starting another, and staging what it finds
    /// where `updates.mode` is auto and this install may. Asked for by a Client where `asked`, so its failure is shown
    /// and the next background check waits a whole interval after it.
    pub(crate) async fn check(&self, asked: bool) {
        if self.updater().is_none() || self.inner.applying.load(Ordering::SeqCst) {
            return;
        }
        if asked {
            self.inner.asked_check.store(true, Ordering::SeqCst);
            self.change(|memory| memory.failures = 0);
        }
        // A release being staged is the latest there is: there is nothing to check meanwhile.
        if !self.stage_running() {
            let flight = {
                let mut flights = self.inner.flights.lock().expect("the updater's flights");
                match flights.check.as_ref().filter(|flight| flight.running()) {
                    Some(flight) => flight.clone(),
                    None => {
                        let service = self.clone();
                        let flight = Flight::start(async move { service.run_check().await });
                        flights.check = Some(flight.clone());
                        flight
                    }
                }
            };
            flight.finished.await;
        }
        if asked {
            self.inner.rescheduled.notify_one();
        }
    }

    async fn run_check(self) {
        let Some(updater) = self.updater() else {
            return;
        };
        self.change(|memory| {
            if !matches!(memory.state, UpdateState::Ready { .. }) {
                memory.state = UpdateState::Checking;
            }
        });
        let outcome = updater.check().await;
        let asked = self.inner.asked_check.swap(false, Ordering::SeqCst);
        let running = updater.running_version();
        let timings = *updater.timings();
        let stage = self.change(|memory| {
            let now = crate::updater::now();
            memory.stored.last_checked_at = Some(now.clone());
            let ready = matches!(memory.state, UpdateState::Ready { .. });
            let mut stage = false;
            match outcome {
                Ok(CheckOutcome::UpToDate) => {
                    memory.failures = 0;
                    memory.discovered = None;
                    memory.stored.clear_moot(running, None);
                    if memory.stored.staged.is_none() || !ready {
                        memory.state = UpdateState::UpToDate { checked_at: now };
                    }
                }
                Ok(CheckOutcome::Available(release)) => {
                    memory.failures = 0;
                    memory.stored.clear_moot(running, Some(release.version));
                    let staged_this = memory
                        .stored
                        .staged
                        .as_ref()
                        .is_some_and(|staged| staged.version == release.version);
                    if !staged_this && memory.stored.staged.take().is_some() {
                        // An older staged release is moot beside a newer one; it is swept as the newer is staged.
                        if let Some(store) = updater.store() {
                            store.sweep(None);
                        }
                    }
                    if !(staged_this && ready) {
                        memory.state = UpdateState::Available {
                            release: release.summary.clone(),
                            manual_only: release.manual.clone(),
                        };
                        stage = release.manual.is_none()
                            && self.install_stages()
                            && memory.stored.failed_version != Some(release.version);
                    }
                    memory.discovered = Some(*release);
                }
                Err(error) => {
                    let (phase, message, wait) = match error {
                        FetchError::Transient(message) => {
                            memory.failures += 1;
                            (
                                UpdateFailurePhase::Check,
                                message,
                                timings.after_failures(memory.failures),
                            )
                        }
                        FetchError::Invalid(message) => {
                            memory.failures = 0;
                            (UpdateFailurePhase::Check, message, timings.poll_interval)
                        }
                        FetchError::Refused(message) => {
                            memory.failures = 0;
                            (UpdateFailurePhase::Verify, message, timings.poll_interval)
                        }
                    };
                    tracing::info!("the check for a Shaman update failed: {message}");
                    // A staged update stays ready through a check that failed unasked.
                    if asked || !ready {
                        memory.state = UpdateState::Failed {
                            phase,
                            message,
                            retry_at: Some(crate::updater::from_now(wait)),
                            release: memory
                                .discovered
                                .as_ref()
                                .map(|release| release.summary.clone()),
                            user_initiated: asked,
                        };
                    }
                }
            }
            self.store(memory);
            stage
        });
        if stage && self.mode() == UpdateMode::Auto {
            self.stage_in_background();
        }
    }

    fn install_stages(&self) -> bool {
        self.inner.install.eligibility.stages()
    }

    /// Stages the release found, in the background, where one stands available to stage and has not failed.
    fn stage_in_background(&self) {
        let release = {
            let memory = self.inner.memory.lock().expect("the updater's memory");
            match (&memory.state, &memory.discovered) {
                (
                    UpdateState::Available {
                        manual_only: None, ..
                    },
                    Some(release),
                ) if memory.stored.failed_version != Some(release.version) => release.clone(),
                _ => return,
            }
        };
        if self.install_stages() {
            drop(self.start_stage(release, false));
        }
    }

    /// Stages the release a Client asked for, answering once it is staged or has failed.
    pub(crate) async fn stage(&self) -> Result<(), Refusal> {
        if self.updater().is_none() || !self.install_stages() {
            return Err(Refusal::conflict("this install does not stage updates"));
        }
        if self.inner.applying.load(Ordering::SeqCst) {
            return Err(Refusal::conflict("an update is already being applied"));
        }
        let release = {
            let memory = self.inner.memory.lock().expect("the updater's memory");
            let Some(release) = memory.discovered.clone() else {
                return Err(Refusal::conflict(
                    "there is no update to stage; check for one first",
                ));
            };
            if release.manual.is_some() {
                return Err(Refusal::conflict("this update must be installed by hand"));
            }
            // Already staged — ready, or standing again after an apply that never began — it is not staged twice.
            let staged = memory
                .stored
                .staged
                .clone()
                .filter(|staged| staged.version == release.version && staged.shaman.is_file());
            drop(memory);
            if let Some(staged) = staged {
                self.change(|memory| {
                    memory.state = UpdateState::Ready {
                        release: staged.release,
                        staged_at: staged.staged_at,
                        checks: staged.checks,
                    };
                });
                return Ok(());
            }
            release
        };
        self.start_stage(release, true).await;
        Ok(())
    }

    /// Stages `release`, joining a stage under way rather than starting another; one a Client asked for is no longer
    /// one the Server may stop of its own accord.
    fn start_stage(
        &self,
        release: DiscoveredRelease,
        asked: bool,
    ) -> Shared<BoxFuture<'static, ()>> {
        let mut flights = self.inner.flights.lock().expect("the updater's flights");
        if let Some(stage) = flights
            .stage
            .as_mut()
            .filter(|stage| stage.flight.running())
        {
            stage.background &= !asked;
            return stage.flight.finished.clone();
        }
        let service = self.clone();
        let flight = Flight::start(async move { service.run_stage(release, asked).await });
        let finished = flight.finished.clone();
        flights.stage = Some(StageFlight {
            flight,
            background: !asked,
        });
        finished
    }

    async fn run_stage(self, release: DiscoveredRelease, asked: bool) {
        let Some(updater) = self.updater() else {
            return;
        };
        let timings = *updater.timings();
        let summary = release.summary.clone();
        let mut told = (std::time::Instant::now(), 0u64);
        let service = self.clone();
        let progress = move |progress: StageProgress| {
            let state = match progress {
                StageProgress::Downloading { received, total } => {
                    // Told to Clients at most every progress interval, and at each further twentieth.
                    let step = (total / 20).max(1);
                    let first = received == 0;
                    let due = told.0.elapsed() >= timings.progress_interval
                        || received.saturating_sub(told.1) >= step
                        || received == total;
                    if !first && !due {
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
            service.change(|memory| memory.state = state);
        };
        let outcome = updater.stage(&release, progress).await;
        self.change(|memory| {
            match outcome {
                Ok(staged) => {
                    if let Some(store) = updater.store() {
                        store.sweep(Some(staged.version));
                    }
                    memory.state = UpdateState::Ready {
                        release: staged.release.clone(),
                        staged_at: staged.staged_at.clone(),
                        checks: staged.checks,
                    };
                    memory.stored.staged = Some(staged);
                }
                Err(StageFailure {
                    phase,
                    message,
                    transient,
                }) => {
                    tracing::info!("staging Shaman {} failed: {message}", release.version);
                    let retry_at = if transient {
                        memory.failures += 1;
                        Some(crate::updater::from_now(
                            timings.after_failures(memory.failures),
                        ))
                    } else {
                        // Refused as no release should be: never tried again of the Server's own accord.
                        memory.stored.failed_version = Some(release.version);
                        memory.stored.failed_reason = Some(message.clone());
                        None
                    };
                    memory.state = UpdateState::Failed {
                        phase,
                        message,
                        retry_at,
                        release: Some(release.summary.clone()),
                        user_initiated: asked,
                    };
                }
            }
            self.store(memory);
        });
    }

    /// The notes of the releases an update found moves through.
    pub(crate) async fn release_notes(
        &self,
    ) -> Result<crate::protocol::update::ReleaseNotesResponse, Refusal> {
        let Some(updater) = self.updater() else {
            return Err(Refusal::conflict("this install checks for no update"));
        };
        let release = self
            .inner
            .memory
            .lock()
            .expect("the updater's memory")
            .discovered
            .clone()
            .ok_or_else(|| Refusal::conflict("there is no update to read the notes of"))?;
        updater
            .release_notes(&release)
            .await
            .map_err(|error| Refusal {
                status: StatusCode::BAD_GATEWAY,
                message: format!("the release notes could not be read: {error}"),
            })
    }

    /// Puts off the passive notice of the release `version`.
    pub(crate) fn snooze(&self, version: &str) -> Result<(), Refusal> {
        let version: shaman_release_manifest::Version =
            version.parse().map_err(|error| Refusal {
                status: StatusCode::BAD_REQUEST,
                message: format!("{error}"),
            })?;
        if version <= self.running_version() {
            return Err(Refusal {
                status: StatusCode::BAD_REQUEST,
                message: format!("Shaman {version} is no newer than the version running"),
            });
        }
        self.change(|memory| {
            memory.stored.snoozed_version = Some(version);
            self.store(memory);
        });
        Ok(())
    }

    fn running_version(&self) -> shaman_release_manifest::Version {
        self.inner
            .current_version
            .parse()
            .expect("the running version is a version")
    }

    /// Hands the staged update to the apply helper: spawned here, or by the Client asking where `caller_spawn`, from
    /// the handoff written for it. Refused while one is already being applied, and where none is staged and ready.
    pub(crate) fn apply(
        &self,
        request: ApplyUpdateRequest,
    ) -> Result<ApplyUpdateResponse, Refusal> {
        if self.inner.applying.load(Ordering::SeqCst) {
            return Err(Refusal::conflict("an update is already being applied"));
        }
        let Some(updater) = self.updater() else {
            return Err(Refusal::conflict("this install applies no update"));
        };
        let staged = {
            let memory = self.inner.memory.lock().expect("the updater's memory");
            match (&memory.state, &memory.stored.staged) {
                (UpdateState::Ready { .. }, Some(staged)) if self.install_stages() => {
                    staged.clone()
                }
                _ => return Err(Refusal::conflict("no update is staged and ready to apply")),
            }
        };
        if self
            .inner
            .applying
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(Refusal::conflict("an update is already being applied"));
        }
        let failed = |service: &Self, message: String| {
            service.inner.applying.store(false, Ordering::SeqCst);
            Refusal {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                message,
            }
        };
        let helper = match crate::updater::helper_exe() {
            Ok(helper) => helper,
            Err(error) => {
                return Err(failed(
                    self,
                    format!("Shaman could not name itself: {error}"),
                ));
            }
        };
        let context = &self.inner.context;
        let handoff = ApplyHandoff {
            from_version: updater.running_version(),
            target_version: staged.version,
            install_kind: self.inner.install.kind,
            install_path: self.inner.install.path.clone(),
            payload_root: staged.payload_root.clone(),
            staged_shaman: staged.shaman.clone(),
            channel: context.channel.clone(),
            state_dir: context.state_dir.clone(),
            data_dir: context.data_dir.clone(),
            server_instance: context.instance_id,
            gui_env: request.gui_env,
            caller_spawn: request.caller_spawn,
        };
        let path = match updater.store().map(|store| store.write_handoff(&handoff)) {
            Some(Ok(path)) => path,
            Some(Err(error)) => {
                return Err(failed(
                    self,
                    format!("the update's handoff could not be written: {error}"),
                ));
            }
            None => return Err(failed(self, "this install applies no update".to_owned())),
        };
        let target_version = staged.version.to_string();
        self.change(|memory| {
            memory.state = UpdateState::Applying {
                target_version: target_version.clone(),
            };
        });
        let response = if request.caller_spawn {
            ApplyUpdateResponse {
                target_version,
                handoff_path: Some(path),
                helper_exe: Some(helper),
            }
        } else {
            let launched = match &updater.access().launcher {
                ApplyLauncher::Detached => crate::updater::spawn_apply_helper(&helper, &path),
                ApplyLauncher::Posed(launch) => launch(&helper, &path),
            };
            if let Err(error) = launched {
                let message = format!("the update could not be started: {error}");
                self.fail_apply(message.clone(), &staged);
                return Err(failed(self, message));
            }
            ApplyUpdateResponse {
                target_version,
                handoff_path: None,
                helper_exe: None,
            }
        };
        self.watch_apply(updater.timings().apply_watchdog, staged);
        Ok(response)
    }

    /// Holds the apply to stopping this Server within `within`: one that has not is held to have failed, and the
    /// staged update stands to be applied again.
    fn watch_apply(&self, within: Duration, staged: crate::updater::StagedRelease) {
        let service = self.clone();
        let mut shutdown = self.inner.shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = wait_for_shutdown(&mut shutdown) => {}
                () = tokio::time::sleep(within) => {
                    if service.inner.applying.load(Ordering::SeqCst) {
                        service.fail_apply(
                            "the update did not begin: the helper never stopped the server".to_owned(),
                            &staged,
                        );
                        service.inner.applying.store(false, Ordering::SeqCst);
                    }
                }
            }
        });
    }

    fn fail_apply(&self, message: String, staged: &crate::updater::StagedRelease) {
        tracing::warn!("applying Shaman {} failed: {message}", staged.version);
        self.change(|memory| {
            memory.state = UpdateState::Failed {
                phase: UpdateFailurePhase::Apply,
                message,
                retry_at: None,
                release: Some(staged.release.clone()),
                user_initiated: true,
            };
        });
    }

    /// Gives the Client run `claimant` the Notice of the rollback `notice`, where it is the one pending and no Client
    /// has been given it, answering whether it gave it; the Client given it, claiming again, is told it was.
    pub(crate) fn claim_rollback_notice(&self, notice: Uuid, claimant: Uuid) -> bool {
        self.change(|memory| {
            if let Some(given) = memory.stored.given_rollback_notice
                && given.notice == notice
            {
                return given.claimant == claimant;
            }
            if memory
                .stored
                .pending_rollback_notice
                .as_ref()
                .is_none_or(|pending| pending.id != notice)
            {
                return false;
            }
            memory.stored.pending_rollback_notice = None;
            memory.stored.given_rollback_notice =
                Some(crate::updater::GivenNotice { notice, claimant });
            self.store(memory);
            true
        })
    }
}

/// What the updater opens with: what it stored, swept of what a newer running build made moot and of every staged
/// release but the one it records, and that one restored where it still verifies.
fn opening_state(updater: &Updater) -> (StoredState, Option<DiscoveredRelease>, UpdateState) {
    let Some(store) = updater.store() else {
        return (
            StoredState::default(),
            None,
            UpdateState::Idle {
                last_checked_at: None,
            },
        );
    };
    let mut stored = store.load();
    let mut changed = stored.clear_moot(updater.running_version(), None);
    let restored = stored
        .staged
        .clone()
        .and_then(|staged| updater.restore(&staged).map(|release| (staged, release)));
    let (discovered, state) = match restored {
        Some((staged, release)) => (
            Some(release),
            UpdateState::Ready {
                release: staged.release,
                staged_at: staged.staged_at,
                checks: staged.checks,
            },
        ),
        None => {
            changed |= stored.staged.take().is_some();
            (
                None,
                UpdateState::Idle {
                    last_checked_at: stored.last_checked_at.clone(),
                },
            )
        }
    };
    store.sweep(stored.staged.as_ref().map(|staged| staged.version));
    if changed && let Err(error) = store.save(&stored) {
        tracing::warn!("the updater's state could not be stored: {error}");
    }
    (stored, discovered, state)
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
        "0.0.0",
        &Memory {
            stored: StoredState::default(),
            discovered: None,
            failures: 0,
            state: UpdateState::Idle {
                last_checked_at: None,
            },
        },
    )
}

fn snapshot_of(install: &InstallTarget, current_version: &str, memory: &Memory) -> UpdateSnapshot {
    UpdateSnapshot {
        current_version: current_version.to_owned(),
        track: ReleaseTrack::Stable,
        install_kind: install.kind,
        install_path: install.path.clone(),
        eligibility: install.eligibility.clone(),
        snoozed_version: memory
            .stored
            .snoozed_version
            .map(|version| version.to_string()),
        state: memory.state.clone(),
        rollback_notice: memory.stored.pending_rollback_notice.clone(),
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
    state.updates.check(true).await;
    Json(state.updates.snapshot()).into_response()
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
    match state.updates.snooze(&request.version) {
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
    match state.updates.apply(request) {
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
        .claim_rollback_notice(claim.notice, claim.claimant);
    Json(RollbackNoticeClaim { claimed }).into_response()
}
