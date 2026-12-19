//! Managed connection establishment, replacement, and crash recovery orchestration.

use std::{collections::HashSet, time::Duration};

use anyhow::{Result, anyhow};
use shaman_client::{RecoveryBackoff, SessionCatalogOutcome};
use shaman_client_model::another_release::AnotherRelease;
use tokio::sync::{mpsc, watch};

use crate::protocol::{
    Health, LifecycleState, PROTOCOL_VERSION, RuntimeDescriptor, ServerShutdown, ShutdownReason,
};

use super::{
    Attachment, ManagedClient, ManagedClientConfig, ManagedEvent, RecoveryFailure, RecoveryStatus,
    Upkeep,
    event_stream::{self, StreamOutcome},
    launcher::{self, ConnectStage, StartupError, StartupFailure},
    lifecycle::{self, Registration},
    loopback,
};

struct ActiveConnection {
    descriptor: RuntimeDescriptor,
    health: Health,
    lifecycle_response: reqwest::Response,
    catalog_response: reqwest::Response,
}

struct ManagedStreamResponses {
    lifecycle: reqwest::Response,
    catalog: reqwest::Response,
}

pub(super) async fn connect(
    config: ManagedClientConfig,
    stages: launcher::Stages<'_>,
) -> Result<ManagedClient> {
    stages(ConnectStage::Finding);
    let baseline = launcher::StopBaseline::read(&config);
    let deadline = tokio::time::Instant::now() + config.startup_timeout;
    let http = crate::loopback_http_client();
    let connection = establish_connection(&config, &http, deadline, baseline, stages).await?;
    let (events_tx, events) = mpsc::channel(32);
    let (descriptor_tx, descriptor) = watch::channel(connection.descriptor.clone());
    let task = tokio::spawn(run_managed_client(
        config.clone(),
        http.clone(),
        connection,
        baseline,
        events_tx,
        descriptor_tx,
    ));
    Ok(client_of(
        &config,
        http,
        events,
        descriptor,
        Upkeep::Following(task),
    ))
}

/// A client that reaches the Channel's Server as [`connect`] does and opens
/// nothing else, answering its health where it was not the one found published.
pub(super) async fn for_one_command(
    config: ManagedClientConfig,
) -> Result<(ManagedClient, Option<Health>)> {
    let baseline = launcher::StopBaseline::read(&config);
    let published = lifecycle::published_instance(&config);
    let mut deadline = tokio::time::Instant::now() + config.startup_timeout;
    let Registration { descriptor, health } =
        launcher::ensure_server(&config, &mut deadline, baseline, &|_| {}).await?;
    let brought_about = published != Some(descriptor.identity.instance_id);
    // Nothing reports events to it.
    let (_, events) = mpsc::channel(1);
    let (descriptor_tx, descriptor) = watch::channel(descriptor);
    let client = client_of(
        &config,
        crate::loopback_http_client(),
        events,
        descriptor,
        Upkeep::Found {
            _descriptor: descriptor_tx,
        },
    );
    Ok((client, brought_about.then_some(health)))
}

/// A client of the Channel's Server where one is running, hearing its events: see
/// [`ManagedClient::attach_if_running`].
pub(super) async fn attach_if_running(config: ManagedClientConfig) -> Result<Attachment> {
    let deadline = tokio::time::Instant::now() + config.startup_timeout;
    let mut interval = config.initial_readiness_interval;
    loop {
        let not_ready = match lifecycle::inspect_registration(&config).await? {
            lifecycle::RegistrationInspection::Live(registration)
                if registration.health.lifecycle == LifecycleState::Ready =>
            {
                return attach(&config, *registration).await;
            }
            lifecycle::RegistrationInspection::Live(registration) => {
                match registration.health.lifecycle {
                    LifecycleState::Stopping => "it is stopping".to_owned(),
                    LifecycleState::Failed => "it failed".to_owned(),
                    LifecycleState::Starting | LifecycleState::Ready | LifecycleState::Unknown => {
                        "it is starting".to_owned()
                    }
                }
            }
            lifecycle::RegistrationInspection::Unreachable(reason) => {
                format!("it does not answer: {reason}")
            }
            // Registered by none, or by one gone: running only where something holds the Channel's election, as a
            // Server does on its way up and down.
            lifecycle::RegistrationInspection::Missing
            | lifecycle::RegistrationInspection::Stale(_) => {
                if !lifecycle::channel_is_owned(&config)? {
                    return Ok(Attachment::NoneRunning);
                }
                "it holds the channel and has not said it is ready".to_owned()
            }
        };
        if tokio::time::Instant::now() >= deadline {
            return Ok(Attachment::NotReady(not_ready));
        }
        tokio::time::sleep(interval).await;
        interval = (interval * 2).min(config.max_readiness_interval);
    }
}

/// Attaches to the Server `registration` names, ready, opening its event stream.
async fn attach(config: &ManagedClientConfig, registration: Registration) -> Result<Attachment> {
    let Registration { descriptor, health } = registration;
    let http = crate::loopback_http_client();
    let stream = tokio::time::timeout(
        config.health_check_timeout,
        event_stream::open(&http, &descriptor, config.app),
    )
    .await
    .map_err(|_| anyhow!("the server's event stream did not open"))?
    .map_err(|error| anyhow!("could not open the server's event stream: {error}"))?;
    let (events_tx, events) = mpsc::channel(32);
    let instance_id = descriptor.identity.instance_id;
    tokio::spawn(async move {
        tokio::select! {
            _ = events_tx.closed() => {},
            _ = event_stream::consume(stream, &events_tx, instance_id) => {},
        }
    });
    let (descriptor_tx, descriptor) = watch::channel(descriptor);
    let client = client_of(
        config,
        http,
        events,
        descriptor,
        Upkeep::Found {
            _descriptor: descriptor_tx,
        },
    );
    Ok(Attachment::Attached(Box::new(client), Box::new(health)))
}

/// A client as `config` has it, and what keeps its Server named to it.
fn client_of(
    config: &ManagedClientConfig,
    http: reqwest::Client,
    events: mpsc::Receiver<ManagedEvent>,
    descriptor: watch::Receiver<RuntimeDescriptor>,
    upkeep: Upkeep,
) -> ManagedClient {
    ManagedClient {
        events,
        http,
        descriptor,
        initial_recovery_backoff: config.initial_recovery_backoff,
        max_recovery_backoff: config.max_recovery_backoff,
        attachment_fetch_timeout: config.attachment_fetch_timeout,
        session_silence_timeout: config.session_silence_timeout,
        config_dir: config.runtime.config_dir().map(ToOwned::to_owned),
        upkeep,
    }
}

async fn establish_connection(
    config: &ManagedClientConfig,
    http: &reqwest::Client,
    mut deadline: tokio::time::Instant,
    baseline: launcher::StopBaseline,
    stages: launcher::Stages<'_>,
) -> Result<ActiveConnection> {
    let Registration { descriptor, health } =
        launcher::ensure_server(config, &mut deadline, baseline, stages).await?;
    stages(ConnectStage::Attaching);
    // The server found ready may be stopped manually before its streams
    // open, and then that stop is why they did not.
    let streams = match open_managed_streams(http, &descriptor, deadline, config).await {
        Ok(streams) => streams,
        Err(error) => {
            baseline.ensure_not_stopped(config)?;
            return Err(launcher::startup_error(
                config,
                StartupFailure::StreamsDidNotOpen,
                &error.to_string(),
            ));
        }
    };
    Ok(ActiveConnection {
        descriptor,
        health,
        lifecycle_response: streams.lifecycle,
        catalog_response: streams.catalog,
    })
}

async fn open_managed_streams(
    http: &reqwest::Client,
    descriptor: &RuntimeDescriptor,
    deadline: tokio::time::Instant,
    config: &ManagedClientConfig,
) -> Result<ManagedStreamResponses> {
    let startup_timeout = config.startup_timeout;
    // Either failure drops the sibling future, including any response it has
    // already opened. Both handshakes spend the same remaining startup budget.
    let (lifecycle, catalog) = tokio::try_join!(
        open_required_stream(
            deadline,
            startup_timeout,
            "event stream",
            event_stream::open(http, descriptor, config.app),
        ),
        open_required_stream(
            deadline,
            startup_timeout,
            "Session catalog stream",
            open_catalog(http, descriptor),
        ),
    )?;
    Ok(ManagedStreamResponses { lifecycle, catalog })
}

/// The local Server's own Session catalog stream, which this client hydrates
/// its catalog from as it finds and keeps that Server.
async fn open_catalog(
    http: &reqwest::Client,
    descriptor: &RuntimeDescriptor,
) -> reqwest::Result<reqwest::Response> {
    http.get(format!("{}/v1/session-events", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .send()
        .await?
        .error_for_status()
}

async fn open_required_stream(
    deadline: tokio::time::Instant,
    startup_timeout: Duration,
    name: &str,
    opening: impl std::future::Future<Output = reqwest::Result<reqwest::Response>>,
) -> Result<reqwest::Response> {
    match tokio::time::timeout_at(deadline, opening).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(error)) if error.status().is_some() => {
            Err(anyhow!("server rejected the initial {name}: {error}"))
        }
        Ok(Err(error)) => Err(anyhow!("could not open the initial {name}: {error}")),
        Err(_) => Err(anyhow!(
            "initial {name} did not open within {startup_timeout:?}"
        )),
    }
}

async fn run_managed_client(
    config: ManagedClientConfig,
    http: reqwest::Client,
    mut connection: ActiveConnection,
    baseline: launcher::StopBaseline,
    events: mpsc::Sender<ManagedEvent>,
    descriptor: watch::Sender<RuntimeDescriptor>,
) {
    let mut known_session_ids: Option<HashSet<_>> = None;
    if events.send(ManagedEvent::Connecting).await.is_err() {
        return;
    }
    loop {
        let first_catalog_snapshot = known_session_ids.is_none();
        descriptor.send_replace(connection.descriptor.clone());
        let active_descriptor = connection.descriptor.clone();
        let active_instance_id = connection.descriptor.instance_id;
        let active_build_identity = connection.health.build_identity.clone();
        let (catalog_hydrated, catalog_hydration) = tokio::sync::oneshot::channel();
        let (connection_announced, catalog_announced) = tokio::sync::oneshot::channel();
        let catalog = shaman_client::consume_session_catalog(
            loopback::response_of(connection.catalog_response),
            &events,
            &mut known_session_ids,
            catalog_hydrated,
            // The lifecycle stream already carries the Model Catalog, after
            // Connected and Settings.
            false,
            Some(catalog_announced),
        );
        tokio::pin!(catalog);
        let mut initial_checkout_states = Vec::new();
        let stream_result = tokio::select! {
            biased;
            outcome = &mut catalog => Some(ActiveStreamResult::Catalog(outcome)),
            hydrated = catalog_hydration => {
                let Ok(checkout_states) = hydrated else { return };
                if first_catalog_snapshot {
                    initial_checkout_states = checkout_states;
                }
                None
            }
        };
        let stream_result = match stream_result {
            Some(stream_result) => stream_result,
            None => {
                tracing::info!(
                    instance_id = %connection.health.instance_id,
                    pid = connection.health.pid,
                    "connected to Shaman server"
                );
                if events
                    .send(ManagedEvent::Connected(connection.health))
                    .await
                    .is_err()
                {
                    return;
                }
                for checkout_state in initial_checkout_states {
                    let changed = crate::protocol::CheckoutStateChanged {
                        checkout_id: checkout_state.association.id.clone(),
                        checkout_state: Some(checkout_state),
                    };
                    if events
                        .send(ManagedEvent::CheckoutStateChanged(changed))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                // Only now does the catalog pass on what it pushed after its
                // snapshot — the Workspace listing first among it.
                let _ = connection_announced.send(());
                let lifecycle = event_stream::consume(
                    connection.lifecycle_response,
                    &events,
                    active_instance_id,
                );
                tokio::pin!(lifecycle);
                tokio::select! {
                    biased;
                    outcome = &mut lifecycle => ActiveStreamResult::Lifecycle(outcome),
                    outcome = &mut catalog => {
                        if matches!(
                            outcome,
                            Ok(SessionCatalogOutcome::Disconnected)
                        ) {
                            let health = lifecycle::inspect_descriptor_health(&active_descriptor);
                            tokio::pin!(health);
                            tokio::select! {
                                biased;
                                lifecycle = &mut lifecycle => {
                                    ActiveStreamResult::Lifecycle(lifecycle)
                                }
                                health = &mut health => match health {
                                    Ok(health) if health.lifecycle == LifecycleState::Ready => {
                                        ActiveStreamResult::Catalog(outcome)
                                    }
                                    Ok(_) | Err(_) => {
                                        ActiveStreamResult::Lifecycle(lifecycle.await)
                                    }
                                }
                            }
                        } else {
                            ActiveStreamResult::Catalog(outcome)
                        }
                    },
                }
            }
        };
        let replaced_instance_id = match stream_result {
            ActiveStreamResult::Lifecycle(Ok(StreamOutcome::Disconnected)) => None,
            ActiveStreamResult::Lifecycle(Ok(StreamOutcome::ManualShutdown)) => return,
            ActiveStreamResult::Lifecycle(Ok(StreamOutcome::Replacement { instance_id })) => {
                Some(instance_id)
            }
            ActiveStreamResult::Lifecycle(Ok(StreamOutcome::ReceiverClosed))
            | ActiveStreamResult::Catalog(Ok(SessionCatalogOutcome::ReceiverClosed)) => return,
            ActiveStreamResult::Catalog(Ok(SessionCatalogOutcome::Disconnected)) => None,
            ActiveStreamResult::Lifecycle(Err(error)) | ActiveStreamResult::Catalog(Err(error)) => {
                tracing::error!("managed server stream failed: {error:#}");
                let _ = events.send(ManagedEvent::Fatal(error.to_string())).await;
                return;
            }
        };

        if let Some(replaced_instance_id) = replaced_instance_id {
            tracing::info!(%replaced_instance_id, "managed server is being replaced");
            if events
                .send(ManagedEvent::Recovering(RecoveryStatus {
                    attempt: 1,
                    retry_in: Duration::ZERO,
                    unreachable: None,
                }))
                .await
                .is_err()
            {
                return;
            }
            let deadline = tokio::time::Instant::now() + config.startup_timeout;
            match wait_for_protocol_compatible_connection(
                &config,
                &http,
                Some(replaced_instance_id),
                deadline,
                baseline,
            )
            .await
            {
                ConnectionWait::Ready(replacement) => {
                    connection = *replacement;
                    continue;
                }
                ConnectionWait::Stopped(stopped) => {
                    leave_on_manual_stop(&events, stopped).await;
                    return;
                }
                ConnectionWait::Incompatible(server) => {
                    leave_for_another_release(&config, &events, "replacement", &server).await;
                    return;
                }
                ConnectionWait::TimedOut => {
                    // An update's helper stopped the Server and left without
                    // a Server back, as one that died would: recovery brings
                    // one back, which sweeps what it left.
                    let data_dir = config.data_dir().to_path_buf();
                    let updated = tokio::task::spawn_blocking(move || {
                        crate::update_leftovers::applying(&data_dir)
                    })
                    .await
                    .unwrap_or(false);
                    if !updated {
                        let message = format!(
                            "replacement Shaman server did not become ready within {:?}",
                            config.startup_timeout
                        );
                        tracing::error!("{message}");
                        let _ = events.send(ManagedEvent::Fatal(message)).await;
                        return;
                    }
                    tracing::warn!(
                        "an update's helper left no Shaman server ready; recovering one"
                    );
                }
            }
        }

        let configured_build_can_restore =
            crate::build_identity::for_executable(&config.server_executable)
                .is_ok_and(|identity| identity == active_build_identity);
        let mut attempt = 1;
        let mut retry_in = Duration::ZERO;
        let mut backoff =
            RecoveryBackoff::new(config.initial_recovery_backoff, config.max_recovery_backoff);
        loop {
            tracing::warn!(
                attempt,
                retry_in_ms = retry_in.as_millis() as u64,
                "recovering managed server connection"
            );
            if events
                .send(ManagedEvent::Recovering(RecoveryStatus {
                    attempt,
                    retry_in,
                    unreachable: None,
                }))
                .await
                .is_err()
            {
                return;
            }
            tokio::time::sleep(retry_in).await;

            // Every attempt holds to the stop this client set out from, never
            // to one recorded since: a Manual stop recorded while it was away
            // is as final for it as for the clients that saw it happen.
            if let Some(stopped) = baseline.stopped_since(&config) {
                leave_on_manual_stop(&events, stopped).await;
                return;
            }
            let deadline = tokio::time::Instant::now() + config.startup_timeout;
            let recovery = if configured_build_can_restore {
                // A recovery reports no stages: the client's events say how it stands.
                establish_connection(&config, &http, deadline, baseline, &|_| {}).await
            } else {
                match wait_for_protocol_compatible_connection(
                    &config, &http, None, deadline, baseline,
                )
                .await
                {
                    ConnectionWait::Ready(replacement) => Ok(*replacement),
                    ConnectionWait::Stopped(stopped) => {
                        leave_on_manual_stop(&events, stopped).await;
                        return;
                    }
                    ConnectionWait::Incompatible(server) => {
                        leave_for_another_release(&config, &events, "recovery", &server).await;
                        return;
                    }
                    ConnectionWait::TimedOut => Err(launcher::startup_error(
                        &config,
                        StartupFailure::TimedOut,
                        "compatible Shaman server is not ready",
                    )),
                }
            };
            match recovery {
                Ok(recovered) => {
                    connection = recovered;
                    break;
                }
                // A Server of the build on disk speaking another wire: the build on disk changed
                // under this client since it last connected, and no retry meets that Server.
                Err(error)
                    if let Some(release) = error
                        .downcast_ref::<StartupError>()
                        .and_then(StartupError::another_release) =>
                {
                    let _ = events.send(ManagedEvent::AnotherRelease(release)).await;
                    return;
                }
                // A Manual stop recorded during the attempt — ending the
                // server it launched, or the one it found ready before its
                // streams opened — means the user stopped the Channel while
                // this client was restoring it. That stop is as final here as
                // for the clients attached to the server it stopped, so this
                // client leaves as they do rather than launching again.
                Err(error) => match error.downcast::<launcher::StoppedDuringLaunch>() {
                    Ok(stopped) => {
                        leave_on_manual_stop(&events, stopped.instance_id).await;
                        return;
                    }
                    Err(error) => {
                        tracing::warn!(
                            attempt,
                            "managed server recovery attempt failed: {error:#}"
                        );
                        if events
                            .send(ManagedEvent::RecoveryAttemptFailed(recovery_failure(
                                &error,
                            )))
                            .await
                            .is_err()
                        {
                            return;
                        }
                        attempt = attempt.saturating_add(1);
                        retry_in = backoff.next();
                    }
                },
            }
        }
    }
}

/// Maps a failed recovery attempt's error to its Client-agnostic
/// [`RecoveryFailure`] so each Client renders its own wording.
fn recovery_failure(error: &anyhow::Error) -> RecoveryFailure {
    let Some(startup) = error.downcast_ref::<StartupError>() else {
        return RecoveryFailure::Unreachable;
    };
    match startup.failure() {
        StartupFailure::Unidentified => RecoveryFailure::Unidentified,
        StartupFailure::Unlaunchable => RecoveryFailure::Unlaunchable,
        StartupFailure::Exited => RecoveryFailure::Exited,
        StartupFailure::TimedOut => RecoveryFailure::TimedOut,
        StartupFailure::ReportedFailed => RecoveryFailure::ReportedFailed,
        StartupFailure::StreamsDidNotOpen => RecoveryFailure::StreamsDidNotOpen,
        StartupFailure::WireDiffers => RecoveryFailure::WireDiffers,
    }
}

/// Tells the client that the server `instance_id` was stopped manually,
/// as that server's final event tells the clients attached to it, so it
/// leaves the same way.
async fn leave_on_manual_stop(events: &mpsc::Sender<ManagedEvent>, instance_id: uuid::Uuid) {
    tracing::info!(%instance_id, "the channel was stopped while this client recovered its server");
    let _ = events
        .send(ManagedEvent::ServerShutdown(ServerShutdown {
            instance_id,
            reason: ShutdownReason::Manual,
        }))
        .await;
}

/// Tells the client that the Server it found while recovering, `server`, is
/// of another release and speaks a wire it does not, naming which side to
/// update rather than either side's wire; the log keeps both numbers.
/// `found` says how the Server was come upon, for the log.
async fn leave_for_another_release(
    config: &ManagedClientConfig,
    events: &mpsc::Sender<ManagedEvent>,
    found: &str,
    server: &Health,
) {
    let release = another_release(config, server);
    tracing::error!(
        server_protocol_version = server.protocol_version,
        client_protocol_version = PROTOCOL_VERSION,
        server_build_identity = %server.build_identity,
        ?release,
        "the {found} Shaman server is of another release and speaks another wire"
    );
    let _ = events.send(ManagedEvent::AnotherRelease(release)).await;
}

/// Which side to update where `server` is of another release than this
/// client: told by the build of the `shaman` the client starts, read on disk
/// now, and by whose wire is the newer. A `shaman` that cannot be read is
/// told as one of another build than the Server's.
fn another_release(config: &ManagedClientConfig, server: &Health) -> AnotherRelease {
    let on_disk = crate::build_identity::for_executable(&config.server_executable).ok();
    AnotherRelease::between(on_disk.as_deref(), &server.identity)
}

enum ConnectionProbe {
    Pending,
    Ready(Box<ActiveConnection>),
    /// A Server ready on a wire other than the client's.
    Incompatible(Box<Health>),
    /// A Manual stop of this instance was recorded since the client's
    /// baseline.
    Stopped(uuid::Uuid),
}

enum ActiveStreamResult {
    Lifecycle(Result<StreamOutcome>),
    Catalog(Result<SessionCatalogOutcome>),
}

enum ConnectionWait {
    Ready(Box<ActiveConnection>),
    /// A Server ready on a wire other than the client's.
    Incompatible(Box<Health>),
    TimedOut,
    /// A Manual stop of this instance was recorded since the client's
    /// baseline, which ends the wait as it ends the client.
    Stopped(uuid::Uuid),
}

/// Waits for a server other than `excluded_instance_id` — the successor a
/// replacement promised, or whatever another client restored — launching
/// none itself, and holding to `baseline` throughout: a Manual stop recorded
/// since ends the wait, whether it stopped the successor while this client
/// was opening its streams or came before a server its user started again.
async fn wait_for_protocol_compatible_connection(
    config: &ManagedClientConfig,
    http: &reqwest::Client,
    excluded_instance_id: Option<uuid::Uuid>,
    mut deadline: tokio::time::Instant,
    baseline: launcher::StopBaseline,
) -> ConnectionWait {
    let began = tokio::time::Instant::now();
    loop {
        match probe_protocol_compatible_connection(
            config,
            http,
            excluded_instance_id,
            deadline,
            baseline,
        )
        .await
        {
            ConnectionProbe::Ready(connection) => return ConnectionWait::Ready(connection),
            ConnectionProbe::Incompatible(server) => {
                return ConnectionWait::Incompatible(server);
            }
            ConnectionProbe::Stopped(stopped) => return ConnectionWait::Stopped(stopped),
            ConnectionProbe::Pending => {}
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            // Looked at only once the wait would end, so a helper at work is
            // probed once a startup's length at most.
            let updates = config.data_dir().join("updates");
            let running = tokio::task::spawn_blocking(move || {
                crate::update_leftovers::helper_running(&updates)
            })
            .await
            .unwrap_or(false);
            match apply_extension(config, began, now, running) {
                Some(extended) => deadline = extended,
                None => return ConnectionWait::TimedOut,
            }
        }
        tokio::time::sleep_until((now + Duration::from_millis(50)).min(deadline)).await;
    }
}

/// Where a wait for a Server begun at `began` reached its deadline at `now`:
/// a deadline a startup's length on where an update's helper is `running` —
/// it stopped the Server, and holds the election for as long as it copies and
/// swaps, then lets it go for the Server it launched and is at work until that
/// one is ready, or the old one is back (ADR-0100) — and none where none runs,
/// or the helper's own budgets have passed, so the client's recovery brings a
/// Server back to sweep what a helper that died left.
fn apply_extension(
    config: &ManagedClientConfig,
    began: tokio::time::Instant,
    now: tokio::time::Instant,
    running: bool,
) -> Option<tokio::time::Instant> {
    (running && now < began + config.apply_wait).then(|| now + config.startup_timeout)
}

async fn probe_protocol_compatible_connection(
    config: &ManagedClientConfig,
    http: &reqwest::Client,
    excluded_instance_id: Option<uuid::Uuid>,
    deadline: tokio::time::Instant,
    baseline: launcher::StopBaseline,
) -> ConnectionProbe {
    let probed = tokio::time::timeout_at(deadline, lifecycle::probe(config)).await;
    // Decided before whatever the probe found is attached to.
    if let Some(stopped) = baseline.stopped_since(config) {
        return ConnectionProbe::Stopped(stopped);
    }
    let Ok(Ok(Registration { descriptor, health })) = probed else {
        return ConnectionProbe::Pending;
    };
    if excluded_instance_id == Some(descriptor.instance_id) {
        return ConnectionProbe::Pending;
    }
    if excluded_instance_id == Some(health.instance_id) || health.lifecycle != LifecycleState::Ready
    {
        return ConnectionProbe::Pending;
    }
    if health.protocol_version != PROTOCOL_VERSION {
        return ConnectionProbe::Incompatible(Box::new(health));
    }
    let Ok(streams) = open_managed_streams(http, &descriptor, deadline, config).await else {
        // The server found ready may have been stopped manually while its
        // streams opened, and then that stop is why they did not.
        return baseline
            .stopped_since(config)
            .map_or(ConnectionProbe::Pending, ConnectionProbe::Stopped);
    };
    ConnectionProbe::Ready(Box::new(ActiveConnection {
        descriptor,
        health,
        lifecycle_response: streams.lifecycle,
        catalog_response: streams.catalog,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{INITIAL_RECOVERY_BACKOFF, MAX_RECOVERY_BACKOFF};

    #[test]
    fn default_recovery_backoff_doubles_from_fifty_millis_and_caps_at_five_seconds() {
        let mut waits = Vec::new();
        let mut backoff = RecoveryBackoff::with_fraction_bps(
            INITIAL_RECOVERY_BACKOFF,
            MAX_RECOVERY_BACKOFF,
            10_000,
        );
        waits.extend((0..10).map(|_| backoff.next()));
        assert_eq!(
            waits,
            [50, 100, 200, 400, 800, 1600, 3200, 5000, 5000, 5000]
                .map(Duration::from_millis)
                .to_vec()
        );
        assert_eq!(INITIAL_RECOVERY_BACKOFF, Duration::from_millis(50));
        assert_eq!(MAX_RECOVERY_BACKOFF, Duration::from_secs(5));
    }

    #[tokio::test]
    async fn attaching_finds_no_server_where_none_holds_the_channel() {
        let state = tempfile::tempdir().unwrap();
        let config = ManagedClientConfig::new(state.path(), "attach")
            .unwrap()
            .with_startup_timeout(Duration::from_secs(60));
        config.runtime.create_private_runtime_dir().unwrap();
        assert!(matches!(
            attach_if_running(config).await.unwrap(),
            Attachment::NoneRunning
        ));
    }

    #[tokio::test]
    async fn a_channel_held_by_a_server_not_yet_ready_is_waited_on_and_then_told_apart_from_none() {
        use fs2::FileExt;
        let state = tempfile::tempdir().unwrap();
        let config = ManagedClientConfig::new(state.path(), "attach")
            .unwrap()
            .with_startup_timeout(Duration::from_millis(50));
        config.runtime.create_private_runtime_dir().unwrap();
        // Held as a Server on its way up holds it, before it publishes where it answers.
        let election = crate::channel::open_election_lock(&config.lock_path()).unwrap();
        election.try_lock_exclusive().unwrap();
        match attach_if_running(config).await.unwrap() {
            Attachment::NotReady(why) => assert!(why.contains("holds the channel"), "{why}"),
            Attachment::NoneRunning => panic!("a held channel is no channel without a server"),
            Attachment::Attached(..) => panic!("nothing answers to attach to"),
        }
    }

    #[test]
    fn a_replacement_is_waited_on_while_a_helper_runs_and_no_longer_than_its_budgets() {
        let state = tempfile::tempdir().unwrap();
        let config = ManagedClientConfig::new(state.path(), "stable")
            .unwrap()
            .with_startup_timeout(Duration::from_millis(100))
            .with_apply_wait(Duration::from_millis(1_000));
        let began = tokio::time::Instant::now();
        let now = began + Duration::from_millis(100);
        assert_eq!(
            apply_extension(&config, began, now, false),
            None,
            "with no helper running, a journal or none, the wait ends when it would"
        );
        assert_eq!(
            apply_extension(&config, began, now, true),
            Some(now + Duration::from_millis(100)),
            "while a helper runs, the wait goes on a startup's length"
        );
        assert_eq!(
            apply_extension(&config, began, began + Duration::from_millis(1_000), true),
            None,
            "past the helper's budgets, the wait ends and recovery takes over"
        );
    }

    #[test]
    fn a_helper_is_seen_running_by_the_lock_it_holds_and_not_by_its_journal() {
        use fs2::FileExt as _;
        let updates = tempfile::tempdir().unwrap();
        assert!(!crate::update_leftovers::helper_running(updates.path()));
        std::fs::write(
            updates
                .path()
                .join(crate::protocol::update::APPLY_JOURNAL_FILE),
            b"{}",
        )
        .unwrap();
        assert!(
            !crate::update_leftovers::helper_running(updates.path()),
            "a journal a dead helper left is no helper"
        );
        let held = std::fs::File::create(
            updates
                .path()
                .join(crate::protocol::update::APPLY_LOCK_FILE),
        )
        .unwrap();
        held.try_lock_exclusive().unwrap();
        assert!(crate::update_leftovers::helper_running(updates.path()));
        drop(held);
        assert!(!crate::update_leftovers::helper_running(updates.path()));
    }

    #[test]
    fn recovery_failure_maps_every_startup_failure_and_falls_back_to_unreachable() {
        let cases = [
            (StartupFailure::Unidentified, RecoveryFailure::Unidentified),
            (StartupFailure::Unlaunchable, RecoveryFailure::Unlaunchable),
            (StartupFailure::Exited, RecoveryFailure::Exited),
            (StartupFailure::TimedOut, RecoveryFailure::TimedOut),
            (
                StartupFailure::ReportedFailed,
                RecoveryFailure::ReportedFailed,
            ),
            (
                StartupFailure::StreamsDidNotOpen,
                RecoveryFailure::StreamsDidNotOpen,
            ),
            (StartupFailure::WireDiffers, RecoveryFailure::WireDiffers),
        ];
        for (startup, expected) in cases {
            let error = anyhow::Error::new(StartupError::standing_in(startup, "raw error"));
            assert_eq!(recovery_failure(&error), expected);
        }
        assert_eq!(
            recovery_failure(&anyhow!("unexpected io error")),
            RecoveryFailure::Unreachable
        );
    }
}
