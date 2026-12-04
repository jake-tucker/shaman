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
//! It writes how it goes to `<state_dir>/update.log`, afresh for each apply, and where it is to
//! `<data_dir>/updates/apply-journal.json` for Clients to show.

mod database;
mod desktop;
mod fs;
mod journal;
mod os;
mod swap;

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use shaman_managed_client::{
    LaunchedServer, ManagedClientConfig, ReplacementStop, ServerStatus, ask_replacement_stop,
    launch_server, server_status,
};

use self::{
    desktop::{DesktopApp, DesktopWaits},
    fs::{ApplyFs, OsFs},
    journal::{BACKUP_DIR, Journal},
    swap::{ApplyFailure, SwapPlan},
};
use super::{ApplyHandoff, Platform, UpdateStore, UpdaterAccess, UpdaterTimings};
use crate::protocol::update::{ApplyJournal, ApplyPhase, InstallKind, RollbackNotice};

/// The log an apply writes, in the Channel's state directory.
pub const UPDATE_LOG_FILE: &str = "update.log";

/// The file, beneath `<data_dir>/updates/`, an apply that failed before it stopped the Server leaves for that Server
/// — still running, or started again — to tell its Clients.
pub(crate) const APPLY_FAILURE_FILE: &str = "apply-failure.json";

/// Why an apply failed without rolling anything back.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct ApplyFailureRecord {
    pub(crate) target_version: String,
    pub(crate) message: String,
}

/// How an apply came out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// The update is in place, and the new Server, where one was started, is ready.
    Committed,
    /// The update failed before it replaced anything; the install is as it was.
    NotApplied(String),
    /// The new Server failed, and the install and the Session database were put back.
    RolledBack(String),
}

/// Runs the apply helper for the handoff at `handoff_path`, as `shaman __apply-update` does: logging to
/// `<state_dir>/update.log` and exiting 0 only where the update was committed.
pub async fn run_from_handoff(handoff_path: &Path) -> ExitCode {
    let handoff: ApplyHandoff = match std::fs::read(handoff_path)
        .map_err(|error| error.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|error| error.to_string()))
    {
        Ok(handoff) => handoff,
        Err(error) => {
            eprintln!(
                "could not read the update's handoff at {}: {error}",
                handoff_path.display()
            );
            return ExitCode::FAILURE;
        }
    };
    let _logging = start_log(&handoff);
    let outcome = apply(&handoff, UpdaterAccess::for_this_build().timings).await;
    let _ = std::fs::remove_file(handoff_path);
    match outcome {
        ApplyOutcome::Committed => ExitCode::SUCCESS,
        ApplyOutcome::NotApplied(reason) | ApplyOutcome::RolledBack(reason) => {
            tracing::error!("the update was not applied: {reason}");
            ExitCode::FAILURE
        }
    }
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
        .with_server_executable(installed_shaman(handoff, Platform::this()))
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

/// The installed `shaman`, which a Server is launched from, before and after the swap alike.
fn installed_shaman(handoff: &ApplyHandoff, platform: Platform) -> PathBuf {
    match (handoff.install_kind, platform) {
        (InstallKind::Bare, _) => handoff.install_path.clone(),
        (InstallKind::Desktop, Platform::MacOs) => {
            handoff.install_path.join("Contents/Helpers/shaman")
        }
        (InstallKind::Desktop, _) => handoff.install_path.join(platform.exe("shaman")),
    }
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
    let fs = OsFs;
    let platform = Platform::this();
    let store = match UpdateStore::open(&handoff.data_dir) {
        Ok(store) => store,
        Err(error) => {
            return ApplyOutcome::NotApplied(format!("could not open the update's store: {error}"));
        }
    };
    let updates_dir = store.directory().to_path_buf();
    let _held = match journal::take_apply_lock(&updates_dir) {
        Ok(Some(held)) => held,
        Ok(None) => return ApplyOutcome::NotApplied("another update is being applied".to_owned()),
        Err(error) => {
            return ApplyOutcome::NotApplied(format!("could not take the apply lock: {error}"));
        }
    };
    let config = match channel_config(handoff) {
        // A Server launched here may find the election still held, for as long as this helper waits on it to start;
        // it is told to wait as long as the new version is given to be ready.
        Ok(config) => config
            .with_stop_timeout(timings.stop_timeout)
            .with_election_handoff(timings.health_timeout),
        Err(error) => {
            return ApplyOutcome::NotApplied(format!("could not name the channel: {error:#}"));
        }
    };
    let id = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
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
    tracing::info!(
        "applying Shaman {} over {} at {}; desktop app running as {desktop_pids:?}",
        handoff.target_version,
        handoff.from_version,
        handoff.install_path.display()
    );

    // 1. Before anything stops.
    let staged = match plan.stage(&fs, room_needed(&handoff.payload_root)) {
        Ok(staged) => staged,
        Err(failure) => {
            leave_failure(&updates_dir, handoff, &failure.0);
            return ApplyOutcome::NotApplied(failure.0);
        }
    };
    let mut journal = Journal::new(
        &updates_dir,
        ApplyJournal {
            from_version: handoff.from_version.to_string(),
            target_version: handoff.target_version.to_string(),
            phase: ApplyPhase::Stopping,
            install_kind: handoff.install_kind,
            started_at: super::now(),
            backup_paths: plan.sibling_paths(),
            db_backup_path: None,
        },
    );
    journal.enter(ApplyPhase::Stopping);

    // 2. Stop the Server and hold the election.
    let had_running_server = handoff.server_instance.is_some();
    let election = match stop_and_hold(&config, handoff, timings).await {
        Ok(election) => election,
        Err(failure) => {
            plan.unstage(&fs, &staged);
            journal.remove();
            leave_failure(&updates_dir, handoff, &failure.0);
            return ApplyOutcome::NotApplied(failure.0);
        }
    };

    // 3. Copy the Session database aside.
    let backup_dir = updates_dir
        .join(BACKUP_DIR)
        .join(handoff.from_version.to_string());
    let db_backup = if had_running_server {
        journal.enter(ApplyPhase::Snapshotting);
        match database::snapshot(&fs, &handoff.data_dir, &backup_dir) {
            Ok(copy) => copy,
            Err(failure) => {
                plan.unstage(&fs, &staged);
                drop_database_copy(&fs, &backup_dir);
                journal.remove();
                leave_failure(&updates_dir, handoff, &failure.0);
                restart(&config, election, timings).await;
                return ApplyOutcome::NotApplied(failure.0);
            }
        }
    } else {
        None
    };
    journal.entry.db_backup_path = db_backup.clone();

    // 4. Swap the install.
    journal.enter(ApplyPhase::Replacing);
    let swapped = match plan.swap(&fs) {
        Ok(swapped) => swapped,
        Err(failure) => {
            // What the swap put back consumed its replacements, so the update is staged no longer.
            plan.unstage(&fs, &staged);
            drop_database_copy(&fs, &backup_dir);
            journal.remove();
            forget_staged(&store, handoff);
            leave_failure(&updates_dir, handoff, &failure.0);
            if had_running_server {
                restart(&config, election, timings).await;
            }
            return ApplyOutcome::NotApplied(failure.0);
        }
    };
    after_swap(handoff, platform);

    if !had_running_server {
        drop(election);
        commit(
            &fs,
            &plan,
            &backup_dir,
            &mut journal,
            handoff,
            app.as_ref(),
            &desktop_pids,
            timings,
        );
        return ApplyOutcome::Committed;
    }

    // 5. Start the new Server and wait on it.
    journal.enter(ApplyPhase::Starting);
    let expected =
        shaman_managed_client::build_identity::for_executable(installed_shaman(handoff, platform))
            .unwrap_or_default();
    let started = launch_server(&config);
    if let Ok(server) = &started {
        await_election_entry(&config, server, timings).await;
    }
    drop(election);
    let gate = match started {
        Ok(mut server) => {
            let ready = wait_until_ready(&config, &mut server, &expected, timings).await;
            ready.map_err(|reason| (reason, Some(server)))
        }
        Err(error) => Err((
            format!("the new version could not be started: {error:#}"),
            None,
        )),
    };
    match gate {
        Ok(()) => {
            tracing::info!(
                "Shaman {} is ready; committing the update",
                handoff.target_version
            );
            commit(
                &fs,
                &plan,
                &backup_dir,
                &mut journal,
                handoff,
                app.as_ref(),
                &desktop_pids,
                timings,
            );
            ApplyOutcome::Committed
        }
        Err((reason, server)) => {
            tracing::error!(
                "Shaman {} failed its health check: {reason}",
                handoff.target_version
            );
            journal.enter(ApplyPhase::RollingBack);
            roll_back(
                &fs,
                &plan,
                swapped,
                &config,
                handoff,
                server,
                db_backup.as_deref(),
                &store,
                &reason,
                timings,
            )
            .await;
            drop_database_copy(&fs, &backup_dir);
            journal.remove();
            ApplyOutcome::RolledBack(reason)
        }
    }
}

/// The Channel's election, held by this helper.
struct Election(#[allow(dead_code)] std::fs::File);

/// Stops the Server the handoff names, where one runs, and takes the election the moment it lets it go; with none
/// running, takes it at once, refusing where a Server has started since.
async fn stop_and_hold(
    config: &ManagedClientConfig,
    handoff: &ApplyHandoff,
    timings: UpdaterTimings,
) -> Result<Election, ApplyFailure> {
    let lock = crate::runtime::open_election_lock(&config.runtime().lock_path())
        .map_err(|error| ApplyFailure(format!("could not open the channel's election: {error}")))?;
    let Some(instance) = handoff.server_instance else {
        return match lock.try_lock_exclusive() {
            Ok(()) => Ok(Election(lock)),
            Err(_) => Err(ApplyFailure(
                "a Shaman server started for the channel while the update was being prepared"
                    .to_owned(),
            )),
        };
    };
    let old_pid = match ask_replacement_stop(config, instance).await {
        Ok(ReplacementStop::Asked(health)) => Some(health.identity.pid),
        Ok(ReplacementStop::NoneRunning) => None,
        Err(error) => {
            return Err(ApplyFailure(format!(
                "could not stop the running server: {error:#}"
            )));
        }
    };
    let deadline = tokio::time::Instant::now() + timings.stop_timeout;
    loop {
        if lock.try_lock_exclusive().is_ok() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(ApplyFailure(
                "the running server did not let the channel go in time".to_owned(),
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

/// What is refreshed once the install is swapped, none of which fails the update: the macOS app's times, so Launch
/// Services and the Dock see it changed, and a link to its `shaman` that the swap left dangling; a Linux desktop
/// install's launcher entry and icons.
fn after_swap(handoff: &ApplyHandoff, platform: Platform) {
    match (handoff.install_kind, platform) {
        (InstallKind::Desktop, Platform::MacOs) => {
            if let Err(error) = os::touch_bundle(&handoff.install_path) {
                tracing::info!("could not refresh the app's times: {error}");
            }
            if let Some(home) = dirs::home_dir() {
                repair_dangling_link(&home.join(".local/bin/shaman"), &handoff.install_path);
            }
        }
        (InstallKind::Desktop, Platform::Linux) => {
            let variable = |name: &str| {
                handoff
                    .server_env
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone())
                    .or_else(|| std::env::var(name).ok())
                    .filter(|value| !value.is_empty())
            };
            let data_home = variable("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| variable("HOME").map(|home| Path::new(&home).join(".local/share")));
            match data_home {
                Some(data_home) => {
                    if let Err(error) = desktop::refresh_linux_launcher(
                        &handoff.payload_root,
                        &handoff.install_path,
                        &data_home,
                    ) {
                        tracing::warn!("the desktop app's launcher was left as it was: {error}");
                    }
                }
                None => tracing::info!("no data directory to refresh the launcher in"),
            }
        }
        _ => {}
    }
}

/// Points the link at `link` to the `shaman` the app at `bundle` carries, where it is a link into that bundle that no
/// longer leads anywhere; a link that leads somewhere, or none at all, is left as it is.
fn repair_dangling_link(link: &Path, bundle: &Path) {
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
    #[cfg(unix)]
    {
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
}

/// Waits for the Channel's Server to be ready as the build `expected`, giving up at the health timeout, or at once
/// where `server` exited with no other Server holding the election in its place.
async fn wait_until_ready(
    config: &ManagedClientConfig,
    server: &mut LaunchedServer,
    expected: &str,
    timings: UpdaterTimings,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + timings.health_timeout;
    loop {
        if let Ok(ServerStatus::Ready(health)) = server_status(config).await {
            if health.identity.build_identity == expected {
                return Ok(());
            }
            tracing::info!(
                "a server of another build stands: {}",
                health.identity.build_identity
            );
        }
        if let Ok(Some(status)) = server.try_wait()
            && !channel_held(config)
        {
            return Err(format!(
                "the new version exited before it was ready ({status})"
            ));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "the new version was not ready within {:?}",
                timings.health_timeout
            ));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Whether a Server holds the Channel's election now.
fn channel_held(config: &ManagedClientConfig) -> bool {
    match crate::runtime::open_election_lock(&config.runtime().lock_path()) {
        Ok(lock) => lock.try_lock_exclusive().is_err(),
        Err(_) => false,
    }
}

/// Commits the update: lets go of what was set aside and the database's copy, then closes the desktop app and opens it
/// again on the new version where it was running.
#[allow(clippy::too_many_arguments)]
fn commit(
    fs: &dyn ApplyFs,
    plan: &SwapPlan,
    backup_dir: &Path,
    journal: &mut Journal,
    handoff: &ApplyHandoff,
    app: Option<&DesktopApp>,
    desktop_pids: &[u32],
    timings: UpdaterTimings,
) {
    let mut left = plan.commit(fs);
    drop_database_copy(fs, backup_dir);
    if let Some(app) = app
        && !desktop_pids.is_empty()
    {
        journal.enter(ApplyPhase::Relaunching);
        let waits = DesktopWaits {
            self_exit: timings.desktop_exit_wait,
            after_asking: timings.desktop_close_wait,
        };
        let reopened =
            desktop::close_and_reopen(app, desktop_pids, waits, &handoff.gui_env, &relaunch_env());
        tracing::info!("desktop app: {reopened:?}");
        // On Windows the old app's executable is let go once it has closed.
        if !left.is_empty() {
            left = plan.commit(fs);
        }
    }
    if !left.is_empty() {
        tracing::info!("left for a later start to remove: {left:?}");
    }
    journal.remove();
}

/// What the desktop app is opened again with besides its own environment: under the test override, the override
/// itself, which macOS's `open` would not pass on.
fn relaunch_env() -> Vec<(String, String)> {
    #[cfg(shaman_updater_test_override)]
    if let Ok(path) = std::env::var(super::TEST_CONFIG_VARIABLE) {
        return vec![(super::TEST_CONFIG_VARIABLE.to_owned(), path)];
    }
    Vec::new()
}

/// Rolls the update back: ends the new Server, takes the election again, puts back the binaries and the database,
/// records the failure for the old Server to tell its Clients once, and starts the old Server again.
#[allow(clippy::too_many_arguments)]
async fn roll_back(
    fs: &dyn ApplyFs,
    plan: &SwapPlan,
    swapped: swap::Swapped,
    config: &ManagedClientConfig,
    handoff: &ApplyHandoff,
    server: Option<LaunchedServer>,
    db_backup: Option<&Path>,
    store: &UpdateStore,
    reason: &str,
    timings: UpdaterTimings,
) {
    if let Some(mut server) = server
        && let Err(error) = server.kill()
    {
        tracing::warn!("could not end the new version's server: {error}");
    }
    let election = take_election_back(config, timings).await;
    if let Err(failure) = plan.reverse(fs, &swapped) {
        tracing::error!("the install could not be put back whole: {failure}");
    }
    if let Err(failure) = database::restore(fs, &handoff.data_dir, db_backup) {
        tracing::error!("{failure}");
    }
    let mut stored = store.load();
    stored.failed_version = Some(handoff.target_version);
    stored.failed_reason = Some(reason.to_owned());
    stored.staged = None;
    stored.pending_rollback_notice = Some(RollbackNotice {
        id: uuid::Uuid::new_v4(),
        attempted_version: handoff.target_version.to_string(),
        restored_version: handoff.from_version.to_string(),
        reason: reason.to_owned(),
        log_path: config.state_dir().join(UPDATE_LOG_FILE),
    });
    if let Err(error) = store.save(&stored) {
        tracing::error!("could not record the rollback: {error}");
    }
    match election {
        Some(election) => restart(config, election, timings).await,
        None => {
            if let Err(error) = launch_server(config) {
                tracing::error!("could not start the old version again: {error:#}");
            }
        }
    }
    tracing::info!("rolled back to Shaman {}", handoff.from_version);
}

/// Takes the election back from whatever holds it after the new Server was ended: one a Keeper launched meanwhile, say,
/// which is asked to stop. `None` where none let it go in time, and the rollback goes on all the same.
async fn take_election_back(
    config: &ManagedClientConfig,
    timings: UpdaterTimings,
) -> Option<Election> {
    let lock = crate::runtime::open_election_lock(&config.runtime().lock_path()).ok()?;
    let deadline = tokio::time::Instant::now() + timings.stop_timeout;
    let mut asked = false;
    loop {
        if lock.try_lock_exclusive().is_ok() {
            return Some(Election(lock));
        }
        if !asked
            && let Ok(ServerStatus::Ready(health) | ServerStatus::Starting(health)) =
                server_status(config).await
        {
            asked = true;
            let _ = ask_replacement_stop(config, health.identity.instance_id).await;
        }
        if tokio::time::Instant::now() >= deadline {
            tracing::warn!(
                "the channel's election was not let go in time; rolling back without it"
            );
            return None;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Waits, holding the election, for the Server just launched to come as far as entering it — it begins its Log just
/// before — so the election is free for no longer than that Server takes to see it let go, too short a moment for a
/// Keeper to take for a crash, however long its executable took to start. The Server was told to wait on the
/// election as long as the health timeout, so this waits half that at most, and no longer than the Server runs; one
/// that names its Log otherwise is let have the election once that passes, as it would be without this wait.
async fn await_election_entry(
    config: &ManagedClientConfig,
    server: &LaunchedServer,
    timings: UpdaterTimings,
) {
    let Some(pid) = server.id() else {
        return;
    };
    let deadline = tokio::time::Instant::now() + timings.health_timeout / 2;
    while tokio::time::Instant::now() < deadline && os::is_running(pid) {
        if crate::logging::has_begun_log(config.state_dir(), crate::logging::Role::Server, pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// Starts the Channel's Server again from the installed `shaman`, then lets `election` go, and waits on it to be
/// ready, as far as the health timeout.
async fn restart(config: &ManagedClientConfig, election: Election, timings: UpdaterTimings) {
    let started = launch_server(config);
    if let Ok(server) = &started {
        await_election_entry(config, server, timings).await;
    }
    drop(election);
    match started {
        Ok(_server) => {
            let deadline = tokio::time::Instant::now() + timings.health_timeout;
            while tokio::time::Instant::now() < deadline {
                if let Ok(ServerStatus::Ready(_)) = server_status(config).await {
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

/// Lets go of the Session database's copy in `backup_dir`, and of the folder of copies once it holds no other.
fn drop_database_copy(fs: &dyn ApplyFs, backup_dir: &Path) {
    let _ = fs.remove(backup_dir);
    if let Some(copies) = backup_dir.parent() {
        let _ = std::fs::remove_dir(copies);
    }
}

/// Leaves the reason an apply failed, where it replaced nothing, for the Server to tell its Clients.
fn leave_failure(updates_dir: &Path, handoff: &ApplyHandoff, message: &str) {
    tracing::error!("the update failed: {message}");
    let record = ApplyFailureRecord {
        target_version: handoff.target_version.to_string(),
        message: message.to_owned(),
    };
    let bytes = serde_json::to_vec_pretty(&record).expect("a failure serializes");
    if let Err(error) =
        crate::runtime::replace_private_file(&updates_dir.join(APPLY_FAILURE_FILE), &bytes)
    {
        tracing::warn!("could not leave the failure for the server: {error:#}");
    }
}

/// Forgets the staged update the failed swap consumed, so the Server started again stages it afresh.
fn forget_staged(store: &UpdateStore, handoff: &ApplyHandoff) {
    let mut stored = store.load();
    if stored
        .staged
        .as_ref()
        .is_some_and(|staged| staged.version == handoff.target_version)
    {
        stored.staged = None;
        if let Err(error) = store.save(&stored) {
            tracing::warn!("could not forget the staged update: {error}");
        }
    }
    let _ = store.clear_staged(handoff.target_version);
}

/// Sweeps what an apply helper that never finished left, where none runs now, as a Server does as it starts.
pub(crate) fn sweep_unfinished_apply(updates_dir: &Path) -> Option<ApplyJournal> {
    journal::sweep_unfinished(&OsFs, updates_dir)
}

/// Takes the reason an apply left, where it left one.
pub(crate) fn take_apply_failure(updates_dir: &Path) -> Option<ApplyFailureRecord> {
    let path = updates_dir.join(APPLY_FAILURE_FILE);
    let bytes = std::fs::read(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    serde_json::from_slice(&bytes).ok()
}
