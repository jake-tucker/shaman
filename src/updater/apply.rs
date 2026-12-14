//! The apply helper, `shaman __apply-update --handoff <path>` (ADR-0100): run from the currently installed `shaman`,
//! the known-good build, detached from the Server that handed it the update, it puts the staged update in place and
//! either commits it once the new Server is ready or rolls everything back.
//!
//! 1. **Before anything stops**, it finds the desktop app running, stages each replacement beside the install — a
//!    rename on one disk, a copy across two — and checks the install's directory may be written and holds room. A
//!    failure here takes back what it staged and leaves the running Server and its Sessions as they were.
//! 2. **It stops the Server** as one being replaced, recording no Manual stop, and takes the Channel's election the
//!    moment the Server lets it go, holding it across the snapshot and the swap so a Keeper sees a Server standing
//!    throughout and launches nothing.
//! 3. **It copies the Session database aside**, its WAL folded in, failing closed before any binary is touched.
//! 4. **It swaps the install**, as [`swap`] does on each platform.
//! 5. **It starts the new Server** in the old one's environment and lets the election go, then waits on `GET /health`
//!    for it to be ready as the new build. Ready, the update is committed and what was set aside let go; not, the new
//!    Server is ended, the election taken again, the binaries and the database put back, the failure recorded for the
//!    next Server to tell its Clients once, and the old Server started again.
//! 6. **The desktop app**, kept open throughout so a rollback never closes it, is closed and opened again on the new
//!    version once the update is committed.
//!
//! An apply asked for with no Server running — by `shaman update` standing alone — swaps the install and starts no
//! Server, so a Manual stop stays one.
//!
//! Nothing set aside — an installed file or bundle, the database's copy — is let go unless what it stands for was put
//! back, or the update committed. Where a rollback cannot finish, all of it is kept with the journal, which the next
//! Server to start resolves before it opens its storage (`journal::recover`).
//!
//! It writes how it goes to `<state_dir>/update.log`, afresh for each apply, and where it is to
//! `<data_dir>/updates/apply-journal.json` for Clients to show.

mod database;
mod desktop;
mod disk;
mod journal;
mod os;
mod swap;

pub(crate) use disk::in_its_words;

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use shaman_managed_client::{
    LaunchedServer, ManagedClientConfig, ReplacementStop, ServerStatus,
    apply_helper::installed_shaman, ask_replacement_stop, launch_server, server_status,
};
use shaman_release_manifest::Version;
use uuid::Uuid;

use self::{
    desktop::{DesktopApp, DesktopWaits},
    disk::{ApplyFs, OsFs, retrying},
    journal::{ApplyLock, BACKUP_DIR, Journal, Recovery},
    swap::{ApplyFailure, Staged, SwapPlan, Swapped},
};
use super::{ApplyHandoff, Platform, UpdateStore, UpdaterAccess, UpdaterTimings};
use crate::protocol::update::{
    ApplyJournal, ApplyPhase, InstallKind, ManualReason, NewServer, RollbackNotice,
};

/// The log an apply writes, in the Channel's state directory.
pub const UPDATE_LOG_FILE: &str = "update.log";

/// The file, beneath `<data_dir>/updates/`, an apply that failed without replacing anything leaves for the Server —
/// still running, or started again — to tell its Clients.
pub(crate) const APPLY_FAILURE_FILE: &str = "apply-failure.json";

/// How long a helper waits for the apply lock that whoever looks whether a helper runs holds for a moment.
const APPLY_LOCK_PATIENCE: Duration = Duration::from_secs(1);

/// How long an apply with no Server running waits for the Channel's election, which whoever looks whether a Server
/// holds it holds for a moment.
const ELECTION_PATIENCE: Duration = Duration::from_secs(1);

/// Why an apply failed without replacing anything, for the Server it was applied over.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct ApplyFailureRecord {
    /// The apply this tells of, as its handoff named it.
    pub(crate) apply_id: Uuid,
    pub(crate) from_version: String,
    pub(crate) target_version: String,
    pub(crate) message: String,
    /// Why the update must be installed by hand, where that is why it failed.
    #[serde(default)]
    pub(crate) manual: Option<ManualReason>,
    /// Whether the staged update was consumed, so it must be staged afresh before it is applied again.
    pub(crate) payload_lost: bool,
}

/// How an apply came out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// The update is in place, and the new Server, where one was started, is ready.
    Committed,
    /// The update failed with the install as it was: where it must be installed by hand, saying why.
    NotApplied(String, Option<ManualReason>),
    /// The new Server failed, and the install and the Session database were put back.
    RolledBack(String),
    /// The update could not be committed nor wholly put back: every copy is kept, with the journal, for the next
    /// Server to start to resolve.
    Unresolved(String),
}

/// Runs the apply helper for the handoff at `handoff_path`, as `shaman __apply-update` does: logging to
/// `<state_dir>/update.log` and exiting 0 only where the update was committed. The handoff, which holds the whole
/// environment of the Server that wrote it, is removed however the apply goes.
pub async fn run_from_handoff(handoff_path: &Path) -> ExitCode {
    let read = std::fs::read(handoff_path)
        .map_err(|error| error.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|error| error.to_string()));
    let _ = std::fs::remove_file(handoff_path);
    let handoff: ApplyHandoff = match read {
        Ok(handoff) => handoff,
        Err(error) => {
            eprintln!(
                "could not read the update's handoff at {}: {error}",
                handoff_path.display()
            );
            return ExitCode::FAILURE;
        }
    };
    match apply_logged(&handoff).await {
        ApplyOutcome::Committed => ExitCode::SUCCESS,
        ApplyOutcome::NotApplied(..)
        | ApplyOutcome::RolledBack(_)
        | ApplyOutcome::Unresolved(_) => ExitCode::FAILURE,
    }
}

/// Applies the update `handoff` names as the apply helper does, logging to `<state_dir>/update.log` on the disk the
/// helper applies on, under this build's timings: for the helper, and for `shaman update` applying in its own process
/// where no Server runs.
pub(crate) async fn apply_logged(handoff: &ApplyHandoff) -> ApplyOutcome {
    let _logging = start_log(handoff);
    let timings = UpdaterAccess::for_this_build().timings;
    let outcome = apply_on(&*helper_disk(), handoff, timings).await;
    if let ApplyOutcome::NotApplied(reason, _)
    | ApplyOutcome::RolledBack(reason)
    | ApplyOutcome::Unresolved(reason) = &outcome
    {
        tracing::error!("the update was not applied: {reason}");
    }
    outcome
}

/// An apply a helper is running now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApplyUnderWay {
    /// The version it applies, as its journal names it; `None` where it has yet to write one.
    pub(crate) target_version: Option<Version>,
}

/// The apply a helper is running now, where one is: it holds the apply lock. Only looks: it makes nothing, not even
/// the lock's file.
pub(crate) fn apply_under_way(updates_dir: &Path) -> Option<ApplyUnderWay> {
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(updates_dir.join(crate::protocol::update::APPLY_LOCK_FILE))
        .ok()?;
    match lock.try_lock_exclusive() {
        // Free: let go again as `lock` is dropped.
        Ok(()) => None,
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            Some(ApplyUnderWay {
                target_version: std::fs::read(
                    updates_dir.join(crate::protocol::update::APPLY_JOURNAL_FILE),
                )
                .ok()
                .and_then(|bytes| serde_json::from_slice::<ApplyJournal>(&bytes).ok())
                .and_then(|journal| journal.target_version.parse().ok()),
            })
        }
        Err(_) => None,
    }
}

/// Whether the desktop app of the install of `kind` at `install_path` is running.
pub(crate) fn desktop_running(kind: InstallKind, install_path: &Path) -> bool {
    DesktopApp::of(kind, install_path, Platform::this())
        .is_some_and(|app| !app.running().is_empty())
}

/// The disk the helper applies on: the OS's, but where the test override names faults for it to meet.
fn helper_disk() -> Box<dyn ApplyFs> {
    #[cfg(shaman_updater_test_override)]
    {
        let faults = super::access::test_apply_faults();
        if !faults.is_empty() {
            return Box::new(disk::faults::FaultyFs::named(&faults));
        }
    }
    Box::new(OsFs)
}

/// Writes this process's log to `<state_dir>/update.log`, private to its user and emptied first.
fn start_log(handoff: &ApplyHandoff) -> Option<tracing::subscriber::DefaultGuard> {
    let config = channel_config(handoff).ok()?;
    let path = config.state_dir().join(UPDATE_LOG_FILE);
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path).ok()?;
    let _ = crate::runtime::protect_current_user_file(&path);
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(false)
        .with_writer(std::sync::Mutex::new(file))
        .with_max_level(tracing::Level::INFO)
        .finish();
    Some(tracing::subscriber::set_default(subscriber))
}

/// The Channel the handoff names, as a Client reaches its Server, launching the installed `shaman` in exactly the
/// environment of the Server being replaced.
fn channel_config(handoff: &ApplyHandoff) -> anyhow::Result<ManagedClientConfig> {
    let mut config = ManagedClientConfig::new(&handoff.state_base_dir, handoff.channel.as_str())?
        .with_data_dir(&handoff.data_base_dir)
        .with_server_executable(installed_shaman(
            handoff.install_kind,
            &handoff.install_path,
        ))
        .with_cleared_server_environment();
    if let Some(config_dir) = &handoff.config_dir {
        config = config.with_config_dir(config_dir);
    }
    if let Some(store) = &handoff.identity_store {
        config = config.with_identity_store(store.parse()?);
    }
    for (key, value) in &handoff.server_env {
        config = config.with_server_env(OsString::from(key), OsString::from(value));
    }
    Ok(config)
}

/// How much room beside the install staging needs: the update itself, should it have to be copied there.
fn room_needed(payload: &Path) -> u64 {
    fn size(path: &Path) -> u64 {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_dir() => std::fs::read_dir(path)
                .map(|entries| {
                    entries
                        .filter_map(Result::ok)
                        .map(|entry| size(&entry.path()))
                        .sum()
                })
                .unwrap_or(0),
            Ok(metadata) => metadata.len(),
            Err(_) => 0,
        }
    }
    size(payload)
}

/// Applies the update `handoff` names, as the module describes, under `timings`.
pub async fn apply(handoff: &ApplyHandoff, timings: UpdaterTimings) -> ApplyOutcome {
    apply_on(&OsFs, handoff, timings).await
}

/// Applies the update `handoff` names on `disk`.
pub(crate) async fn apply_on(
    disk: &dyn ApplyFs,
    handoff: &ApplyHandoff,
    timings: UpdaterTimings,
) -> ApplyOutcome {
    match Apply::begin(disk, handoff, timings) {
        Ok(apply) => apply.run().await,
        Err(outcome) => outcome,
    }
}

/// The Channel's election, held by this helper.
struct Election(#[allow(dead_code)] std::fs::File);

/// What becomes of the Server once an apply gives up having replaced nothing.
enum Restart {
    /// It never stopped.
    None,
    /// It was asked to stop, and the election never came: one is launched to take it once it is let go.
    Launch,
    /// It stopped, and this helper holds the election: one is launched and handed it.
    Holding(Election),
}

/// One apply under way: what it was handed and what it has come to.
struct Apply<'a> {
    disk: &'a dyn ApplyFs,
    handoff: &'a ApplyHandoff,
    timings: UpdaterTimings,
    platform: Platform,
    config: ManagedClientConfig,
    store: UpdateStore,
    updates_dir: PathBuf,
    /// Where the Session database's copy is kept.
    backup_dir: PathBuf,
    plan: SwapPlan,
    journal: Journal,
    app: Option<DesktopApp>,
    desktop_pids: Vec<u32>,
    /// The build the new Server must say it is to pass `/health`.
    expected_identity: String,
    apply_lock: Option<ApplyLock>,
}

impl<'a> Apply<'a> {
    /// Takes the apply lock and reads all an apply decides by before anything is touched; an outcome where it cannot.
    fn begin(
        disk: &'a dyn ApplyFs,
        handoff: &'a ApplyHandoff,
        timings: UpdaterTimings,
    ) -> Result<Self, ApplyOutcome> {
        let not_applied = |message: String| ApplyOutcome::NotApplied(message, None);
        let platform = Platform::this();
        let store = UpdateStore::open(&handoff.data_dir)
            .map_err(|error| not_applied(format!("could not open the update's store: {error}")))?;
        let updates_dir = store.directory().to_path_buf();
        let apply_lock = match journal::take_apply_lock(&updates_dir, APPLY_LOCK_PATIENCE) {
            Ok(Some(held)) => held,
            Ok(None) => return Err(not_applied("another update is being applied".to_owned())),
            Err(error) => {
                return Err(not_applied(format!(
                    "could not take the apply lock: {error}"
                )));
            }
        };
        let config = channel_config(handoff)
            .map(|config| {
                config
                    .with_stop_timeout(timings.stop_timeout)
                    .with_election_handoff(timings.election_handoff)
            })
            .map_err(|error| not_applied(format!("could not name the channel: {error:#}")))?;
        // Read before anything stops: a new version that cannot be told apart is never started, rather than started
        // and held to an identity it could never match.
        let expected_identity = shaman_managed_client::build_identity::for_executable(
            &handoff.staged_shaman,
        )
        .map_err(|error| {
            let message = format!("could not identify the update's shaman: {error:#}");
            leave_failure(
                &updates_dir,
                handoff,
                &ApplyFailure::from(message.clone()),
                false,
            );
            not_applied(message)
        })?;
        let id = Uuid::new_v4().simple().to_string()[..8].to_owned();
        let plan = SwapPlan::for_install(
            handoff.install_kind,
            &handoff.install_path,
            &handoff.payload_root,
            &handoff.staged_shaman,
            platform,
            &id,
        );
        let app = DesktopApp::of(handoff.install_kind, &handoff.install_path, platform);
        let desktop_pids = app.as_ref().map(DesktopApp::running).unwrap_or_default();
        let journal = Journal::new(
            &updates_dir,
            ApplyJournal {
                from_version: handoff.from_version.to_string(),
                target_version: handoff.target_version.to_string(),
                phase: ApplyPhase::Preparing,
                install_kind: handoff.install_kind,
                started_at: super::now(),
                replacements: plan.replacements(),
                db_backup_path: None,
                target_identity: Some(expected_identity.clone()),
                new_server: NewServer::NotStarted,
                db_existed: None,
                rollback_notice: None,
            },
        );
        Ok(Self {
            disk,
            handoff,
            timings,
            platform,
            backup_dir: updates_dir
                .join(BACKUP_DIR)
                .join(handoff.from_version.to_string()),
            updates_dir,
            config,
            store,
            plan,
            journal,
            app,
            desktop_pids,
            expected_identity,
            apply_lock: Some(apply_lock),
        })
    }

    fn had_running_server(&self) -> bool {
        self.handoff.server_instance.is_some()
    }

    async fn run(mut self) -> ApplyOutcome {
        tracing::info!(
            "applying Shaman {} over {} at {}; desktop app running as {:?}",
            self.handoff.target_version,
            self.handoff.from_version,
            self.handoff.install_path.display(),
            self.desktop_pids
        );

        // 1. Before anything stops. The journal comes first, so whatever is staged is swept should this end here; one
        // that cannot be written stops the apply before anything is touched, as every phase's does before it changes
        // anything a later start could otherwise not resolve.
        if let Err(failure) = self.journal.enter(self.disk, ApplyPhase::Preparing) {
            self.journal.remove(self.disk);
            return self.not_applied(&failure, false);
        }
        let staged = match self
            .plan
            .stage(self.disk, room_needed(&self.handoff.payload_root))
        {
            Ok(staged) => staged,
            Err(refused) => {
                self.journal.remove(self.disk);
                return self.not_applied(&refused.failure, !refused.payload_intact);
            }
        };

        // 2. Stop the Server and hold the election.
        if let Err(failure) = self.journal.enter(self.disk, ApplyPhase::Stopping) {
            return self.abandon(&staged, &failure, Restart::None).await;
        }
        let election = match stop_and_hold(&self.config, self.handoff, self.timings).await {
            Ok(election) => election,
            Err(StopRefused { failure, asked }) => {
                let restart = if asked {
                    Restart::Launch
                } else {
                    Restart::None
                };
                return self.abandon(&staged, &failure, restart).await;
            }
        };

        // 3. Copy the Session database aside.
        if self.had_running_server() {
            if let Err(failure) = self.journal.enter(self.disk, ApplyPhase::Snapshotting) {
                return self
                    .abandon(&staged, &failure, Restart::Holding(election))
                    .await;
            }
            match database::snapshot(self.disk, &self.handoff.data_dir, &self.backup_dir) {
                Ok(copy) => {
                    self.journal.entry.db_existed = Some(copy.is_some());
                    self.journal.entry.db_backup_path = copy;
                }
                Err(failure) => {
                    return self
                        .abandon(&staged, &failure, Restart::Holding(election))
                        .await;
                }
            }
        }

        // 4. Swap the install, once the journal names the database's copy and what is set aside.
        if let Err(failure) = self.journal.enter(self.disk, ApplyPhase::Replacing) {
            let restart = if self.had_running_server() {
                Restart::Holding(election)
            } else {
                Restart::None
            };
            return self.abandon(&staged, &failure, restart).await;
        }
        let swapped = match self.plan.swap(self.disk, &staged) {
            Ok(swapped) => swapped,
            Err(refused) if refused.install_restored => {
                let restart = if self.had_running_server() {
                    Restart::Holding(election)
                } else {
                    Restart::None
                };
                return self.abandon(&staged, &refused.failure, restart).await;
            }
            Err(refused) => return self.recover_swap(&refused.failure, election).await,
        };
        self.after_swap();

        if !self.had_running_server() {
            // Nothing on disk says to keep the new version yet — the journal reads `Replacing` — so a commit that cannot
            // be journalled is never begun: letting go of what was set aside, one file after another, under a journal
            // that keeps the old version would leave a kill meanwhile to put back only what was not yet let go.
            if let Err(failure) = self.journal.enter(self.disk, ApplyPhase::Committing) {
                self.journal.entry.phase = ApplyPhase::Replacing;
                return self.recover_swap(&failure, election).await;
            }
            drop(election);
            self.commit(&swapped, None);
            return ApplyOutcome::Committed;
        }

        // 5. Start the new Server and wait on it. From here it may serve, so its database is never put back unless it
        // is ended unready; a journal that cannot say so puts the old version back rather than start the new one,
        // which a later start would otherwise undo under a database it had migrated.
        self.journal.entry.new_server = NewServer::Started;
        if let Err(failure) = self.journal.enter(self.disk, ApplyPhase::Starting) {
            self.journal.entry.new_server = NewServer::NotStarted;
            self.journal.entry.phase = ApplyPhase::Replacing;
            return self.recover_swap(&failure, election).await;
        }
        let gate = match self.start_server(election).await {
            Ok(mut server) => self
                .wait_until_ready(&mut server)
                .await
                .map_err(|reason| (reason, Some(server))),
            Err(error) => Err((
                format!("the new version could not be started: {error:#}"),
                None,
            )),
        };
        match gate {
            Ok(instance_id) => {
                tracing::info!(
                    "Shaman {} is ready; committing the update",
                    self.handoff.target_version
                );
                self.commit(&swapped, Some(instance_id));
                ApplyOutcome::Committed
            }
            Err((reason, server)) => {
                tracing::error!(
                    "Shaman {} failed its health check: {reason}",
                    self.handoff.target_version
                );
                let _ = self.journal.enter(self.disk, ApplyPhase::RollingBack);
                self.roll_back(server, &reason).await
            }
        }
    }

    /// Gives the apply up having replaced nothing: takes back what was staged, lets go of the database's copy and the
    /// journal, leaves why for the Server, and sees a Server is running again where one was.
    async fn abandon(
        &mut self,
        staged: &Staged,
        failure: &ApplyFailure,
        restart: Restart,
    ) -> ApplyOutcome {
        let payload_lost = !self.plan.unstage(self.disk, staged);
        self.drop_database_copy();
        self.journal.remove(self.disk);
        let outcome = self.not_applied(failure, payload_lost);
        match restart {
            Restart::None => {}
            Restart::Launch => {
                if let Err(error) = launch_server(&self.config) {
                    tracing::error!("could not start the server again: {error:#}");
                }
            }
            Restart::Holding(election) => self.restart(election).await,
        }
        outcome
    }

    /// Leaves why the apply failed, the install as it was, for the Server.
    fn not_applied(&self, failure: &ApplyFailure, payload_lost: bool) -> ApplyOutcome {
        if payload_lost {
            let _ = self.store.clear_staged(self.handoff.target_version);
        }
        leave_failure(&self.updates_dir, self.handoff, failure, payload_lost);
        ApplyOutcome::NotApplied(failure.message.clone(), failure.manual)
    }

    /// Resolves a swap that failed and could not put the install back itself, as the next start would: by what the
    /// journal says was set aside. Resolved, the old Server is started again; not, every copy is kept for that start.
    async fn recover_swap(&mut self, failure: &ApplyFailure, election: Election) -> ApplyOutcome {
        let had_running_server = self.had_running_server();
        match journal::recover(
            self.disk,
            &self.updates_dir,
            &self.handoff.data_dir,
            Some(&self.journal.entry),
        ) {
            Recovery::Kept(why) => {
                let message = format!(
                    "{failure}; and the install could not be put back, so it is left for the next start: {why}"
                );
                tracing::error!("{message}");
                leave_failure(
                    &self.updates_dir,
                    self.handoff,
                    &ApplyFailure::from(message.clone()),
                    true,
                );
                drop(election);
                ApplyOutcome::Unresolved(message)
            }
            Recovery::Nothing | Recovery::Resolved { .. } => {
                let outcome = self.not_applied(failure, true);
                if had_running_server {
                    self.restart(election).await;
                }
                outcome
            }
        }
    }

    /// What is refreshed once the install is swapped, none of which fails the update: the macOS app's times, so Launch
    /// Services and the Dock see it changed, and a link to its `shaman` that the swap left dangling; a Linux desktop
    /// install's launcher entry and icons.
    fn after_swap(&self) {
        let handoff = self.handoff;
        match (handoff.install_kind, self.platform) {
            (InstallKind::Desktop, Platform::MacOs) => {
                if let Err(error) = os::touch_bundle(&handoff.install_path) {
                    tracing::info!("could not refresh the app's times: {error}");
                }
                if let Some(home) = self
                    .variable("HOME")
                    .map(PathBuf::from)
                    .or_else(dirs::home_dir)
                {
                    repair_dangling_link(&home.join(".local/bin/shaman"), &handoff.install_path);
                }
            }
            (InstallKind::Desktop, Platform::Linux) => {
                let data_home = self
                    .variable("XDG_DATA_HOME")
                    .map(PathBuf::from)
                    .or_else(|| {
                        self.variable("HOME")
                            .map(|home| Path::new(&home).join(".local/share"))
                    });
                match data_home {
                    Some(data_home) => {
                        if let Err(error) = desktop::refresh_linux_launcher(
                            &handoff.payload_root,
                            &handoff.install_path,
                            &data_home,
                        ) {
                            tracing::warn!(
                                "the desktop app's launcher was left as it was: {error}"
                            );
                        }
                    }
                    None => tracing::info!("no data directory to refresh the launcher in"),
                }
            }
            _ => {}
        }
    }

    /// The variable `name` of the replaced Server's environment, or of this process's where it named none.
    fn variable(&self, name: &str) -> Option<String> {
        self.handoff
            .server_env
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var(name).ok())
            .filter(|value| !value.is_empty())
    }

    /// Launches the Channel's Server from the installed `shaman` while holding `election`, and lets the election go
    /// once that Server has come as far as entering it.
    async fn start_server(&self, election: Election) -> anyhow::Result<LaunchedServer> {
        let started = launch_server(&self.config);
        if let Ok(server) = &started {
            self.await_election_entry(server).await;
        }
        drop(election);
        started
    }

    /// Waits, holding the election, for the Server just launched to come as far as entering it — it begins its Log just
    /// before — so the election is free for no longer than that Server takes to see it let go, too short a moment for a
    /// Keeper to take for a crash, however long its executable took to start. The Server was told to wait on the
    /// election for `election_handoff`, so this waits half that at most, and no longer than the Server runs; one that
    /// names its Log otherwise is let have the election once that passes, as it would be without this wait (ADR-0100
    /// names what this relies on of the next version).
    async fn await_election_entry(&self, server: &LaunchedServer) {
        let Some(pid) = server.id() else {
            return;
        };
        let deadline = tokio::time::Instant::now() + self.timings.election_handoff / 2;
        while tokio::time::Instant::now() < deadline && os::is_running(pid) {
            if crate::logging::has_begun_log(
                self.config.state_dir(),
                crate::logging::Role::Server,
                pid,
            ) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// Waits for the Channel's Server to be ready as the update's build, returning its `instance_id`, or giving up at
    /// the health timeout — or at once where `server` exited with no other Server standing in its place.
    async fn wait_until_ready(&self, server: &mut LaunchedServer) -> Result<Uuid, String> {
        let deadline = tokio::time::Instant::now() + self.timings.health_timeout;
        loop {
            let status = server_status(&self.config).await;
            if let Ok(ServerStatus::Ready(health)) = &status {
                if health.identity.build_identity == self.expected_identity {
                    return Ok(health.instance_id);
                }
                tracing::info!(
                    "a server of another build stands: {}",
                    health.identity.build_identity
                );
            }
            let another_stands = matches!(
                status,
                Ok(ServerStatus::Ready(_) | ServerStatus::Starting(_))
            );
            if let Ok(Some(exited)) = server.try_wait()
                && !another_stands
            {
                return Err(format!(
                    "the new version exited before it was ready ({exited})"
                ));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "the new version was not ready within {:?}",
                    self.timings.health_timeout
                ));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Commits the update: lets go of what was set aside and the database's copy, then closes the desktop app and opens
    /// it again on the new version where it was running.
    fn commit(&mut self, swapped: &Swapped, started_instance_id: Option<Uuid>) {
        // Journalled first, so a kill while committing finishes the update rather than half undoing it. A standalone
        // apply journalled it before it came here; after a Server was started, a journal that cannot be written still
        // tells a later start to keep the new version, from `Starting`, so committing goes on.
        if self.journal.entry.phase != ApplyPhase::Committing {
            let _ = self.journal.enter(self.disk, ApplyPhase::Committing);
        }
        let mut left = self.plan.commit(self.disk, swapped);
        self.drop_database_copy();
        if let Some(app) = &self.app
            && !self.desktop_pids.is_empty()
        {
            let _ = self.journal.enter(self.disk, ApplyPhase::Relaunching);
            let waits = DesktopWaits {
                self_exit: self.timings.desktop_exit_wait,
                after_asking: self.timings.desktop_close_wait,
                quit_script: self.timings.desktop_quit_script_timeout,
            };
            let reopened = desktop::close_and_reopen(
                app,
                &self.desktop_pids,
                waits,
                &self.handoff.gui_env,
                &relaunch_env(self.platform, started_instance_id),
            );
            tracing::info!("desktop app: {reopened:?}");
            // On Windows the old app's executable is let go once it has closed.
            if !left.is_empty() {
                left = self.plan.commit(self.disk, swapped);
            }
        }
        if !left.is_empty() {
            tracing::info!("left for a later start to remove: {left:?}");
        }
        self.journal.remove(self.disk);
    }

    /// Rolls the update back: ends the new Server, takes the election again, and — where that Server provably served
    /// nothing — puts back the binaries and the database as a recovery would after a kill (`journal::recover`), records
    /// the failure for the old Server to tell its Clients once, and starts the old Server again.
    ///
    /// A new Server that may have served — one that could not be ended, or where another had to be asked to give the
    /// election back — keeps its version: putting the database back would lose what it was given. Without the election
    /// nothing is touched, and the next start keeps the new version likewise.
    async fn roll_back(&mut self, server: Option<LaunchedServer>, reason: &str) -> ApplyOutcome {
        let ended = match server {
            Some(mut server) => server
                .kill()
                .inspect_err(|error| {
                    tracing::warn!("could not end the new version's server: {error}")
                })
                .is_ok(),
            None => true,
        };
        let Some((election, asked_another)) = self.take_election_back().await else {
            let message = format!(
                "{reason}; and the channel was not let go to roll the update back, so the new version is kept"
            );
            tracing::error!("{message}");
            return ApplyOutcome::Unresolved(message);
        };
        let served_nothing = ended && !asked_another;
        if served_nothing {
            // The Notice is journalled with the phase, before anything is put back, so a kill before the rollback is
            // recorded leaves the next start to record it. A journal that cannot be written is no reason to keep a
            // version that failed: a kill meanwhile leaves one telling a later start to keep the new version, which,
            // having served nothing, migrates whichever database it finds afresh.
            self.journal.entry.new_server = NewServer::EndedUnready;
            self.journal.entry.rollback_notice = Some(self.rollback_notice(reason));
            let _ = self.journal.enter(self.disk, ApplyPhase::RollingBack);
        }
        let recovered = journal::recover(
            self.disk,
            &self.updates_dir,
            &self.handoff.data_dir,
            Some(&self.journal.entry),
        );
        match recovered {
            Recovery::Kept(why) => {
                let message = format!(
                    "{reason}; and rolling back failed: {why}. Every copy is kept, and the next start finishes it"
                );
                tracing::error!("{message}");
                self.record_rollback(&message);
                drop(election);
                // The next Server to start resolves the journal, which a helper still holding the lock would keep it from.
                self.apply_lock = None;
                ApplyOutcome::Unresolved(message)
            }
            Recovery::Nothing | Recovery::Resolved { .. } if !served_nothing => {
                let message = format!(
                    "{reason}; but the new version may have served, so it is kept rather than rolled back"
                );
                tracing::error!("{message}");
                self.restart(election).await;
                ApplyOutcome::Unresolved(message)
            }
            // `journal::recover` recorded the rollback before it let the journal go.
            Recovery::Nothing | Recovery::Resolved { .. } => {
                self.restart(election).await;
                tracing::info!("rolled back to Shaman {}", self.handoff.from_version);
                ApplyOutcome::RolledBack(reason.to_owned())
            }
        }
    }

    /// The rollback Notice telling the old Server's Clients once that the update failed for `reason` and was rolled
    /// back.
    fn rollback_notice(&self, reason: &str) -> RollbackNotice {
        RollbackNotice {
            id: Uuid::new_v4(),
            attempted_version: self.handoff.target_version.to_string(),
            restored_version: self.handoff.from_version.to_string(),
            reason: reason.to_owned(),
            log_path: self.config.state_dir().join(UPDATE_LOG_FILE),
        }
    }

    /// Records in `state.json`, for the old Server to tell its Clients once, that the update failed for `reason` and
    /// was rolled back as far as it could be; written while this helper holds the election, so no Server writes it
    /// meanwhile. The Notice is the one the journal holds, where it holds one, so the later start that finishes the
    /// rollback records the same Notice again rather than a second.
    fn record_rollback(&self, reason: &str) {
        let notice = match &self.journal.entry.rollback_notice {
            Some(journalled) => RollbackNotice {
                reason: reason.to_owned(),
                ..journalled.clone()
            },
            None => self.rollback_notice(reason),
        };
        if let Err(error) = retrying(self.disk, Platform::this(), || {
            journal::record_rollback(&self.store, &self.journal.entry, &notice)
        }) {
            tracing::error!("could not record the rollback: {error}");
        }
    }

    /// Takes the election back from whatever holds it after the new Server was ended — one a Keeper launched
    /// meanwhile, say, which is asked to stop — for as long as a stop is given, answering whether another had to be
    /// asked; `None` where none let it go.
    async fn take_election_back(&self) -> Option<(Election, bool)> {
        let lock = crate::runtime::open_election_lock(&self.config.runtime().lock_path()).ok()?;
        let deadline = tokio::time::Instant::now() + self.timings.stop_timeout;
        let mut asked = false;
        loop {
            if lock.try_lock_exclusive().is_ok() {
                return Some((Election(lock), asked));
            }
            if !asked
                && let Ok(ServerStatus::Ready(health) | ServerStatus::Starting(health)) =
                    server_status(&self.config).await
            {
                asked = true;
                let _ = ask_replacement_stop(&self.config, health.identity.instance_id).await;
            }
            if tokio::time::Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Starts the Channel's Server again from the installed `shaman`, handing it `election`, and waits on it to be
    /// ready, as far as the health timeout.
    async fn restart(&self, election: Election) {
        match self.start_server(election).await {
            Ok(_server) => {
                let deadline = tokio::time::Instant::now() + self.timings.health_timeout;
                while tokio::time::Instant::now() < deadline {
                    if let Ok(ServerStatus::Ready(_)) = server_status(&self.config).await {
                        tracing::info!("the server is running again");
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                tracing::warn!("the server was started again but not yet ready");
            }
            Err(error) => tracing::error!("could not start the server again: {error:#}"),
        }
    }

    /// Lets go of the Session database's copy, and of the folder of copies once it holds no other.
    fn drop_database_copy(&self) {
        let _ = self.disk.remove(&self.backup_dir);
        if let Some(copies) = self.backup_dir.parent() {
            self.disk.remove_empty_dir(copies);
        }
    }
}

/// Why the Server could not be stopped and its election held, and whether it was asked to stop.
struct StopRefused {
    failure: ApplyFailure,
    asked: bool,
}

/// Stops the Server the handoff names, where one runs, and takes the election the moment it lets it go; with none
/// running, takes it at once, refusing where a Server has started since.
async fn stop_and_hold(
    config: &ManagedClientConfig,
    handoff: &ApplyHandoff,
    timings: UpdaterTimings,
) -> Result<Election, StopRefused> {
    let refused = |message: String, asked| StopRefused {
        failure: ApplyFailure::from(message),
        asked,
    };
    let lock =
        crate::runtime::open_election_lock(&config.runtime().lock_path()).map_err(|error| {
            refused(
                format!("could not open the channel's election: {error}"),
                false,
            )
        })?;
    let Some(instance) = handoff.server_instance else {
        // Whoever only looks whether a Server holds the election takes it for a moment to tell, so a moment's hold is
        // waited out; one held longer is a Server started since.
        let deadline = tokio::time::Instant::now() + ELECTION_PATIENCE;
        loop {
            if lock.try_lock_exclusive().is_ok() {
                return Ok(Election(lock));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(refused(
                    "a Shaman server started for the channel while the update was being prepared"
                        .to_owned(),
                    false,
                ));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let old_pid = match ask_replacement_stop(config, instance).await {
        Ok(ReplacementStop::Asked(health)) => Some(health.identity.pid),
        Ok(ReplacementStop::NoneRunning) => None,
        // The request may have reached the Server, which may be stopping now: one is launched again regardless, which
        // waits on the election and gives up harmlessly where the old one still stands.
        Err(error) => {
            return Err(refused(
                format!("could not stop the running server: {error:#}"),
                true,
            ));
        }
    };
    let deadline = tokio::time::Instant::now() + timings.stop_timeout;
    loop {
        if lock.try_lock_exclusive().is_ok() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(refused(
                "the running server did not let the channel go in time".to_owned(),
                true,
            ));
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    // The Server lets the election go as the last thing it does, its storage flushed; its process is given the stop's
    // time again to end, so nothing of it holds the database as it is copied.
    if let Some(pid) = old_pid {
        let ended = tokio::time::Instant::now() + timings.stop_timeout;
        while os::is_running(pid) && tokio::time::Instant::now() < ended {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    Ok(Election(lock))
}

/// Points the link at `link` to the `shaman` the app at `bundle` carries, where it is a link into that bundle that no
/// longer leads anywhere; a link that leads somewhere, or none at all, is left as it is.
fn repair_dangling_link(link: &Path, bundle: &Path) {
    #[cfg(unix)]
    {
        let Ok(metadata) = std::fs::symlink_metadata(link) else {
            return;
        };
        if !metadata.file_type().is_symlink() || std::fs::metadata(link).is_ok() {
            return;
        }
        let Ok(target) = std::fs::read_link(link) else {
            return;
        };
        if !target.starts_with(bundle) {
            return;
        }
        let repaired = link.with_file_name(format!(".shaman.link.{}", std::process::id()));
        let _ = std::fs::remove_file(&repaired);
        let done = std::os::unix::fs::symlink(bundle.join("Contents/Helpers/shaman"), &repaired)
            .and_then(|()| std::fs::rename(&repaired, link));
        match done {
            Ok(()) => tracing::info!("repaired the link at {}", link.display()),
            Err(error) => {
                let _ = std::fs::remove_file(&repaired);
                tracing::info!("could not repair the link at {}: {error}", link.display());
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (link, bundle);
    }
}

/// What the desktop app is opened again with besides its own environment:
/// - on macOS, when the apply helper started the new Server, its `instance_id` in
///   [`crate::protocol::update::RELAUNCH_REPLACE_SERVER_ENV`] so the reopened app replaces that
///   helper-spawned Server with one launched directly by the app bundle (keeping macOS Local
///   Network privacy attributed to the app);
/// - under the test override, the override itself, which macOS's `open` would not pass on, and
///   the state directory its test is taken down by.
fn relaunch_env(platform: Platform, started_instance_id: Option<Uuid>) -> Vec<(String, String)> {
    let mut carried = Vec::new();
    if platform == Platform::MacOs
        && let Some(instance_id) = started_instance_id
    {
        carried.push((
            crate::protocol::update::RELAUNCH_REPLACE_SERVER_ENV.to_owned(),
            instance_id.to_string(),
        ));
    }
    #[cfg(shaman_updater_test_override)]
    if let Ok(path) = std::env::var(super::TEST_CONFIG_VARIABLE) {
        carried.push((super::TEST_CONFIG_VARIABLE.to_owned(), path));
        if let Ok(state_dir) = std::env::var("SHAMAN_STATE_DIR") {
            carried.push(("SHAMAN_STATE_DIR".to_owned(), state_dir));
        }
    }
    carried
}

/// Leaves why the apply of `handoff` failed, having replaced nothing, for the Server to tell its Clients.
fn leave_failure(
    updates_dir: &Path,
    handoff: &ApplyHandoff,
    failure: &ApplyFailure,
    payload_lost: bool,
) {
    tracing::error!("the update failed: {failure}");
    let record = ApplyFailureRecord {
        apply_id: handoff.apply_id,
        from_version: handoff.from_version.to_string(),
        target_version: handoff.target_version.to_string(),
        message: failure.message.clone(),
        manual: failure.manual,
        payload_lost,
    };
    let bytes = serde_json::to_vec_pretty(&record).expect("a failure serializes");
    if let Err(error) =
        crate::runtime::replace_private_file(&updates_dir.join(APPLY_FAILURE_FILE), &bytes)
    {
        tracing::warn!("could not leave the failure for the server: {error:#}");
    }
}

/// Resolves what an apply helper that never finished left, where none runs now, as a Server does as it starts and
/// before it opens its storage, answering whether it put back any installed file — after which the executable this
/// process runs may no longer be the one installed.
pub(crate) fn sweep_unfinished_apply(updates_dir: &Path, data_dir: &Path) -> Result<bool, String> {
    match journal::sweep_unfinished(&OsFs, updates_dir, data_dir) {
        Recovery::Nothing => Ok(false),
        Recovery::Resolved { restored } => Ok(restored),
        Recovery::Kept(why) => Err(why),
    }
}

/// Takes the reason an apply left, where it left one.
pub(crate) fn take_apply_failure(updates_dir: &Path) -> Option<ApplyFailureRecord> {
    let path = updates_dir.join(APPLY_FAILURE_FILE);
    let bytes = std::fs::read(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::{
        disk::faults::{Fault, FaultyFs, Op},
        *,
    };
    use crate::protocol::update::APPLY_JOURNAL_FILE;

    /// A bare install reading `old` with no Server running, and an update staged for it reading `new`.
    struct Standalone {
        _root: tempfile::TempDir,
        handoff: ApplyHandoff,
        updates: PathBuf,
    }

    fn standalone() -> Standalone {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let config = ManagedClientConfig::new(&state, "apply-unit").unwrap();
        let data_dir = config.data_dir().to_path_buf();
        std::fs::create_dir_all(config.state_dir()).unwrap();
        let store = UpdateStore::open(&data_dir).unwrap();
        let payload = store
            .staged_dir("0.2.0".parse().unwrap(), true)
            .unwrap()
            .join("unpacked/shaman-v0.2.0");
        let exe = Platform::this().exe("shaman");
        std::fs::create_dir_all(&payload).unwrap();
        std::fs::write(payload.join(&exe), "new").unwrap();
        let install = root.path().join("install");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join(&exe), "old").unwrap();
        let handoff = ApplyHandoff {
            apply_id: Uuid::new_v4(),
            from_version: "0.1.0".parse().unwrap(),
            target_version: "0.2.0".parse().unwrap(),
            install_kind: InstallKind::Bare,
            install_path: install.join(&exe),
            payload_root: payload.clone(),
            staged_shaman: payload.join(&exe),
            channel: "apply-unit".to_owned(),
            state_base_dir: state.clone(),
            data_base_dir: state,
            config_dir: None,
            identity_store: None,
            data_dir,
            server_instance: None,
            server_env: Vec::new(),
            gui_env: Default::default(),
            caller_spawn: false,
        };
        Standalone {
            updates: store.directory().to_path_buf(),
            _root: root,
            handoff,
        }
    }

    fn timings() -> UpdaterTimings {
        UpdaterTimings {
            stop_timeout: Duration::from_millis(100),
            health_timeout: Duration::from_millis(100),
            ..UpdaterTimings::default()
        }
    }

    fn hidden_beside(path: &Path) -> Vec<String> {
        std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with('.'))
            .collect()
    }

    #[tokio::test]
    async fn a_standalone_apply_swaps_the_install_and_leaves_nothing_behind() {
        let at = standalone();
        assert_eq!(
            apply_on(&OsFs, &at.handoff, timings()).await,
            ApplyOutcome::Committed
        );
        assert_eq!(
            std::fs::read_to_string(&at.handoff.install_path).unwrap(),
            "new"
        );
        assert!(!at.updates.join(APPLY_JOURNAL_FILE).exists());
        assert_eq!(
            hidden_beside(&at.handoff.install_path),
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn a_refused_swap_leaves_the_install_and_the_staged_update_to_be_applied_again() {
        let at = standalone();
        let target = at
            .handoff
            .install_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let disk = FaultyFs::new().failing(
            Fault::on(Op::Rename, || {
                std::io::Error::from(std::io::ErrorKind::PermissionDenied)
            })
            .to(&format!("install{}{target}", std::path::MAIN_SEPARATOR)),
        );
        let outcome = apply_on(&disk, &at.handoff, timings()).await;
        assert!(
            matches!(outcome, ApplyOutcome::NotApplied(..)),
            "{outcome:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&at.handoff.install_path).unwrap(),
            "old"
        );
        assert_eq!(
            std::fs::read_to_string(&at.handoff.staged_shaman).unwrap(),
            "new",
            "the staged update stands to be applied again"
        );
        assert!(!at.updates.join(APPLY_JOURNAL_FILE).exists());
        assert_eq!(
            hidden_beside(&at.handoff.install_path),
            Vec::<String>::new()
        );
        let failed = take_apply_failure(&at.updates).expect("why is left for the server");
        assert_eq!(failed.apply_id, at.handoff.apply_id);
        assert!(!failed.payload_lost);
    }

    #[tokio::test]
    async fn a_journal_that_cannot_be_written_stops_the_apply_before_what_it_would_journal() {
        // A standalone apply journals `Preparing`, `Stopping`, `Replacing` and `Committing`: failing any of the first
        // three gives up with the install untouched and the update still staged to be applied again. The fourth is
        // `a_standalone_commit_never_begins_unjournalled_and_a_kill_while_committing_leaves_one_version`'s.
        for (write, phase) in ["preparing", "stopping", "replacing"]
            .into_iter()
            .enumerate()
        {
            let at = standalone();
            let disk = FaultyFs::new().failing(
                Fault::on(Op::WriteFile, || {
                    std::io::Error::from(std::io::ErrorKind::StorageFull)
                })
                .to(APPLY_JOURNAL_FILE)
                .after(write),
            );
            let outcome = apply_on(&disk, &at.handoff, timings()).await;
            match &outcome {
                ApplyOutcome::NotApplied(why, _) => {
                    assert!(why.contains("journal"), "{phase}: {why}");
                }
                outcome => panic!("{phase}: {outcome:?}"),
            }
            assert_eq!(
                std::fs::read_to_string(&at.handoff.install_path).unwrap(),
                "old",
                "{phase}"
            );
            assert_eq!(
                std::fs::read_to_string(&at.handoff.staged_shaman).unwrap(),
                "new",
                "{phase}: the staged update stands to be applied again"
            );
            assert!(!at.updates.join(APPLY_JOURNAL_FILE).exists(), "{phase}");
            assert_eq!(
                hidden_beside(&at.handoff.install_path),
                Vec::<String>::new(),
                "{phase}"
            );
        }
    }

    /// The files of a desktop install on this platform, beneath its install path.
    fn desktop_files() -> &'static [&'static str] {
        match Platform::this() {
            Platform::MacOs => &["Contents/Helpers/shaman", "Contents/MacOS/shaman-desktop"],
            Platform::Linux => &["shaman", "shaman-desktop"],
            Platform::Windows => &["shaman.exe", "shaman-desktop.exe", "app-icon-256.png"],
        }
    }

    /// [`standalone`], as a desktop install of this platform whose every file reads `old`, its update's `new`: more
    /// than one file to replace on Linux and Windows, and a bundle on macOS. Its environment keeps the launcher a Linux
    /// desktop install refreshes beneath the test's own directory.
    fn standalone_desktop() -> Standalone {
        let mut at = standalone();
        let root = at._root.path().to_path_buf();
        let unpacked = at.handoff.payload_root.parent().unwrap().to_path_buf();
        let (install, payload) = match Platform::this() {
            Platform::MacOs => (root.join("desktop/Shaman.app"), unpacked.join("Shaman.app")),
            _ => (root.join("desktop"), unpacked.join("shaman-desktop-v0.2.0")),
        };
        for name in desktop_files() {
            for (base, text) in [(&install, "old"), (&payload, "new")] {
                let path = base.join(name);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
        }
        at.handoff.install_kind = InstallKind::Desktop;
        at.handoff.staged_shaman = payload.join(desktop_files()[0]);
        at.handoff.install_path = install;
        at.handoff.payload_root = payload;
        at.handoff.server_env = vec![
            ("HOME".to_owned(), root.join("home").display().to_string()),
            (
                "XDG_DATA_HOME".to_owned(),
                root.join("share").display().to_string(),
            ),
        ];
        at
    }

    fn installed(at: &Standalone) -> Vec<String> {
        desktop_files()
            .iter()
            .map(|name| std::fs::read_to_string(at.handoff.install_path.join(name)).unwrap())
            .collect()
    }

    /// A disk whose `Committing` journal write, a standalone apply's fourth, fails.
    fn committing_unwritable() -> FaultyFs {
        FaultyFs::new().failing(
            Fault::on(Op::WriteFile, || {
                std::io::Error::from(std::io::ErrorKind::StorageFull)
            })
            .to(APPLY_JOURNAL_FILE)
            .after(3),
        )
    }

    #[test]
    fn a_standalone_commit_never_begins_unjournalled_and_a_kill_while_committing_leaves_one_version()
     {
        let runtime = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
        };
        // Its `Committing` journal unwritten, the apply puts the old version back before it lets anything go.
        let at = standalone_desktop();
        let outcome =
            runtime().block_on(apply_on(&committing_unwritable(), &at.handoff, timings()));
        assert!(
            matches!(outcome, ApplyOutcome::NotApplied(..)),
            "{outcome:?}"
        );
        assert!(
            installed(&at).iter().all(|text| text == "old"),
            "{:?}",
            installed(&at)
        );
        assert!(!at.updates.join(APPLY_JOURNAL_FILE).exists());

        // Killed at any step of it — of the apply, of the commit, of putting it back — the next start finds one version
        // throughout, whichever it is.
        for change in 0.. {
            let at = standalone_desktop();
            let disk = committing_unwritable().crashing_at(change);
            let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                runtime().block_on(apply_on(&disk, &at.handoff, timings()))
            }))
            .is_err();
            sweep_unfinished_apply(&at.updates, &at.handoff.data_dir).unwrap();
            let read = installed(&at);
            assert!(
                read.iter().all(|text| *text == read[0]),
                "killed at {change}: {read:?}"
            );
            if !killed {
                assert!(change > 0, "never killed");
                assert!(read.iter().all(|text| text == "old"));
                break;
            }
        }
    }

    #[tokio::test]
    async fn an_update_whose_shaman_cannot_be_identified_is_refused_before_anything_is_touched() {
        let at = standalone();
        std::fs::remove_file(&at.handoff.staged_shaman).unwrap();
        let outcome = apply_on(&OsFs, &at.handoff, timings()).await;
        let ApplyOutcome::NotApplied(message, _) = outcome else {
            panic!("{outcome:?}");
        };
        assert!(message.contains("could not identify"), "{message}");
        assert_eq!(
            std::fs::read_to_string(&at.handoff.install_path).unwrap(),
            "old"
        );
        assert!(!at.updates.join(APPLY_JOURNAL_FILE).exists());
    }

    #[tokio::test]
    async fn a_staged_update_missing_its_shaman_is_refused_before_the_server_is_touched_and_is_let_go()
     {
        let at = standalone();
        let disk = FaultyFs::new();
        // Identified, then gone before it is staged.
        let begun = Apply::begin(&disk, &at.handoff, timings()).ok().unwrap();
        std::fs::remove_file(&at.handoff.staged_shaman).unwrap();
        let outcome = begun.run().await;
        assert!(
            matches!(outcome, ApplyOutcome::NotApplied(..)),
            "{outcome:?}"
        );
        assert!(take_apply_failure(&at.updates).unwrap().payload_lost);
        assert_eq!(
            std::fs::read_to_string(&at.handoff.install_path).unwrap(),
            "old"
        );
    }

    #[tokio::test]
    async fn a_standalone_apply_waits_out_a_moment_the_election_is_held_to_look_at_it() {
        let at = standalone();
        let config = channel_config(&at.handoff).unwrap();
        let held = crate::runtime::open_election_lock(&config.runtime().lock_path()).unwrap();
        held.try_lock_exclusive().unwrap();
        let (looked, released) = std::sync::mpsc::channel::<()>();
        let looker = std::thread::spawn(move || {
            // Held as a look holds it, and let go once the apply has begun waiting on it.
            let _ = released.recv();
            FileExt::unlock(&held).unwrap();
        });
        let applying = tokio::spawn({
            let handoff = at.handoff.clone();
            async move { apply_on(&OsFs, &handoff, timings()).await }
        });
        while !at.updates.join(APPLY_JOURNAL_FILE).exists()
            || !std::fs::read_to_string(at.updates.join(APPLY_JOURNAL_FILE))
                .unwrap_or_default()
                .contains("stopping")
        {
            tokio::task::yield_now().await;
        }
        looked.send(()).unwrap();
        looker.join().unwrap();
        assert_eq!(applying.await.unwrap(), ApplyOutcome::Committed);
        assert_eq!(
            std::fs::read_to_string(&at.handoff.install_path).unwrap(),
            "new"
        );
    }

    #[tokio::test]
    async fn a_stop_that_fails_once_asked_still_brings_a_server_back() {
        use crate::protocol::{
            Health, LifecycleState, PROTOCOL_VERSION, RuntimeDescriptor, ServerIdentity,
        };
        let mut at = standalone();
        let instance = Uuid::new_v4();
        at.handoff.server_instance = Some(instance);
        let identity = ServerIdentity {
            instance_id: instance,
            pid: std::process::id(),
            protocol_version: PROTOCOL_VERSION,
            build_identity: "the replaced build".to_owned(),
        };
        // A Server that answers as the one being replaced, and fails the stop it was asked for.
        let health = Health::new(identity.clone(), LifecycleState::Ready);
        let router = axum::Router::new()
            .route(
                "/health",
                axum::routing::get(move || {
                    let health = health.clone();
                    async move { axum::Json(health) }
                }),
            )
            .route(
                "/v1/server/stop",
                axum::routing::post(|| async { axum::http::StatusCode::INTERNAL_SERVER_ERROR }),
            );
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        let config = channel_config(&at.handoff).unwrap();
        std::fs::write(
            config.runtime().descriptor_path(),
            serde_json::to_vec(&RuntimeDescriptor::new(
                base_url,
                "token".to_owned(),
                identity,
            ))
            .unwrap(),
        )
        .unwrap();

        let outcome = apply_on(&OsFs, &at.handoff, timings()).await;
        let ApplyOutcome::NotApplied(message, _) = outcome else {
            panic!("{outcome:?}");
        };
        assert!(message.contains("could not stop"), "{message}");
        assert!(
            config.server_log_path().exists(),
            "a Server was launched again, the stop having been asked for"
        );
        assert_eq!(
            std::fs::read_to_string(&at.handoff.install_path).unwrap(),
            "old"
        );
        assert_eq!(
            std::fs::read_to_string(&at.handoff.staged_shaman).unwrap(),
            "new"
        );
        assert!(!at.updates.join(APPLY_JOURNAL_FILE).exists());
    }

    #[test]
    fn a_rollback_left_unresolved_records_the_notice_its_journal_holds() {
        let at = standalone();
        let journalled = RollbackNotice {
            id: Uuid::from_u128(7),
            attempted_version: "0.2.0".to_owned(),
            restored_version: "0.1.0".to_owned(),
            reason: "the new version was not ready".to_owned(),
            log_path: PathBuf::from("update.log"),
        };
        let Ok(mut apply) = Apply::begin(&OsFs, &at.handoff, timings()) else {
            panic!("the apply begins");
        };
        apply.journal.entry.rollback_notice = Some(journalled.clone());
        apply.record_rollback("the new version was not ready; and rolling back failed");
        let recorded = apply
            .store
            .load()
            .unwrap()
            .pending_rollback_notice
            .expect("the rollback is recorded");
        assert_eq!(recorded.id, journalled.id, "one Notice for one rollback");
        assert_eq!(
            recorded.reason,
            "the new version was not ready; and rolling back failed"
        );
    }

    #[test]
    fn relaunch_env_passes_replace_server_id_only_on_macos_when_started() {
        let id = Uuid::from_u128(42);
        let key = crate::protocol::update::RELAUNCH_REPLACE_SERVER_ENV;

        let macos = relaunch_env(Platform::MacOs, Some(id));
        assert!(macos.iter().any(|(k, v)| k == key && v == &id.to_string()));

        assert!(
            !relaunch_env(Platform::MacOs, None)
                .iter()
                .any(|(k, _)| k == key)
        );
        assert!(
            !relaunch_env(Platform::Linux, Some(id))
                .iter()
                .any(|(k, _)| k == key)
        );
        assert!(
            !relaunch_env(Platform::Windows, Some(id))
                .iter()
                .any(|(k, _)| k == key)
        );
    }
}
