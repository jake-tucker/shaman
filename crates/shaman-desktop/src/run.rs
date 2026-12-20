//! The run: what the process's start hands its client over to as soon as the client has attached. It is
//! `shaman-client-runtime`'s [`Runtime`], on the start's own thread, driving the model the window holds in Rune's
//! state: it lands [`StartEvent::Running`] first, with the one [`Replier`] every reply the window's model makes comes
//! back through, and then each event it hands out crosses to the window once, by `AppHandle::update`, as a
//! [`StartEvent::Handed`]. The Server's first answer and its Settings pass through it like everything after them, so
//! what the runtime does as a Server answers (asking it to discover its Models, and to list its Remotes) is done at the
//! first attach as at every one after. What the runtime asks the app for that only a platform can do is
//! [`Desktop`]'s.
//!
//! The start is not over until the Server's Settings have arrived, and lasts at most the start's attach limit, past
//! which it fails as lost. A Server lost before then is followed through the client's own recovery, within that limit,
//! and a stream that fails before then fails the start. Two things the Server says leave the window with no Server to
//! draw from whenever they come: a Manual stop and a Server of another release. The run ends at either, saying which,
//! and lets go of its client with it, which then neither starts the Server again nor replaces it. A run that fails once
//! attached says so too, as having ended.
//!
//! Like the start, it names no Rune type.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use shaman_client_model::attachments::ClipboardRead;
use shaman_client_model::events::ManagedEvent;
use shaman_client_runtime::{
    ApplySpawn, Client, Event, OwnRequestContext, Runtime, RuntimeEvent, Whereabouts,
};
use shaman_managed_client::{ManagedClient, SessionStreamError};

use crate::start::{Cause, Land, StartConfig, StartEvent, StartFailure};

pub mod own;

pub use own::{OwnAnswer, OwnRequest};

/// What the desktop app supplies the runtime: fetched Picture and Attachment bytes travel back from the runtime's
/// `GET /v1/attachments/{id}` worker as raw in-memory bytes (`Arc<[u8]>`) so Rune decodes them on its own image
/// decoder threads without ever writing to disk. The composer's paste/drop and the Transcript's links go through the
/// app's OS services (`os`) on the window's thread. The window's own requests, the settings view's of its Server's
/// Providers, are carried out by [`own`].
#[derive(Debug, Default)]
pub struct Desktop {
    connectivity_stream: Option<tokio::task::JoinHandle<()>>,
    remote_topology_stream: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Desktop {
    fn drop(&mut self) {
        if let Some(handle) = self.connectivity_stream.take() {
            handle.abort();
        }
        if let Some(handle) = self.remote_topology_stream.take() {
            handle.abort();
        }
    }
}

impl Client for Desktop {
    type Request = OwnRequest;
    type Answer = OwnAnswer;
    type DrawnAt = ();
    type Drawable = Arc<[u8]>;

    fn access_request(request: &OwnRequest) -> bool {
        matches!(
            request,
            OwnRequest::Peers(_)
                | OwnRequest::RotateIdentity { .. }
                | OwnRequest::CheckRemoteConnectivity { .. }
                | OwnRequest::SetRemoteNetworkSharing { .. }
                | OwnRequest::FetchRemoteConnectionDetails { .. }
        )
    }

    fn carry_out(&mut self, request: OwnRequest, context: OwnRequestContext<'_, OwnAnswer>) {
        match request {
            OwnRequest::SubscribeLocalConnectivity | OwnRequest::ResnapshotLocalConnectivity => {
                let resnapshot = matches!(request, OwnRequest::ResnapshotLocalConnectivity);
                if resnapshot
                    || !self
                        .connectivity_stream
                        .as_ref()
                        .is_some_and(|handle| !handle.is_finished())
                {
                    if let Some(handle) = self.connectivity_stream.take() {
                        handle.abort();
                    }
                    let administration = context.managed.administration();
                    let answers = context.answers();
                    self.connectivity_stream = Some(tokio::spawn(async move {
                        use shaman_managed_client::LocalConnectivityEvent;

                        const INITIAL_BACKOFF: std::time::Duration =
                            std::time::Duration::from_millis(250);
                        const MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(2);
                        let mut backoff = INITIAL_BACKOFF;
                        loop {
                            if let Ok(mut stream) = administration.local_connectivity_events().await
                            {
                                while let Some(item) = stream.next().await {
                                    match item {
                                        Ok(
                                            LocalConnectivityEvent::Snapshot(snapshot)
                                            | LocalConnectivityEvent::Changed(snapshot),
                                        ) => {
                                            backoff = INITIAL_BACKOFF;
                                            if answers
                                                .send(OwnAnswer::LocalConnectivityUpdated {
                                                    snapshot,
                                                })
                                                .is_err()
                                            {
                                                return;
                                            }
                                        }
                                        Ok(LocalConnectivityEvent::Heartbeat(heartbeat)) => {
                                            backoff = INITIAL_BACKOFF;
                                            if answers
                                                .send(OwnAnswer::LocalConnectivityHeartbeat {
                                                    heartbeat,
                                                })
                                                .is_err()
                                            {
                                                return;
                                            }
                                        }
                                        Err(_) => break,
                                    }
                                }
                            }
                            if answers
                                .send(OwnAnswer::LocalConnectivityStreamLost)
                                .is_err()
                            {
                                return;
                            }
                            tokio::time::sleep(backoff).await;
                            backoff = (backoff * 2).min(MAX_BACKOFF);
                        }
                    }));
                }
                if !self
                    .remote_topology_stream
                    .as_ref()
                    .is_some_and(|handle| !handle.is_finished())
                {
                    let administration = context.managed.administration();
                    let answers = context.answers();
                    self.remote_topology_stream = Some(tokio::spawn(async move {
                        const INITIAL_BACKOFF: std::time::Duration =
                            std::time::Duration::from_millis(250);
                        const MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(2);
                        let mut backoff = INITIAL_BACKOFF;
                        loop {
                            if let Ok(mut stream) =
                                administration.local_remote_topology_events().await
                            {
                                while let Some(item) = stream.next().await {
                                    match item {
                                        Ok(snapshot) => {
                                            backoff = INITIAL_BACKOFF;
                                            if answers
                                                .send(OwnAnswer::RemoteTopologyUpdated { snapshot })
                                                .is_err()
                                            {
                                                return;
                                            }
                                        }
                                        Err(_) => break,
                                    }
                                }
                            }
                            if answers.send(OwnAnswer::RemoteTopologyStreamLost).is_err() {
                                return;
                            }
                            tokio::time::sleep(backoff).await;
                            backoff = (backoff * 2).min(MAX_BACKOFF);
                        }
                    }));
                }
            }
            OwnRequest::UnsubscribeLocalConnectivity => {
                if let Some(handle) = self.connectivity_stream.take() {
                    handle.abort();
                }
                if let Some(handle) = self.remote_topology_stream.take() {
                    handle.abort();
                }
            }
            other => own::carry_out(other, context.managed, context.answers()),
        }
    }

    fn read_clipboard(&mut self, done: Box<dyn FnOnce(ClipboardRead) + Send>) {
        done(ClipboardRead::Empty);
    }

    fn open_link(&mut self, _target: &str) {}

    fn drawable((): &(), bytes: Vec<u8>) -> anyhow::Result<Arc<[u8]>> {
        Ok(Arc::from(bytes))
    }
}

/// An event the runtime hands the window, with the ticket its answer names.
pub type Handed = shaman_client_runtime::Handed<Desktop>;

/// Where the window's model sends every reply it makes.
pub type Replier = shaman_client_runtime::Replier<Desktop>;

/// One thing the window asks the runtime to carry out.
pub type Ask = shaman_client_runtime::Ask<Desktop>;

/// Runs the runtime over `client`, which has just attached, until the window ends it, the start fails, a Manual stop
/// or a Server of another release ends it, or it fails, landing each event with `land`. The runtime reads an update's
/// apply journal beneath the Channel's data directory while an apply is watched, and on macOS spawns the apply helper
/// the window asks for itself, so the helper carries the app's signature for App Management (ADR-0100).
pub(crate) async fn run(client: ManagedClient, config: StartConfig, land: Land) {
    let runtime = Runtime::new(
        client,
        Desktop::default(),
        Whereabouts::default(),
        config.runtime,
    )
    .watching_updates(
        config.client.data_dir().join("updates"),
        config.journal_poll,
    )
    .spawning_apply_helper(apply_spawn())
    .claiming_notices_as(config.notice_claimant);
    drive(runtime, config, land).await;
}

/// Who spawns the helper of an apply the window asks for: the app itself on macOS, the Server elsewhere.
pub(crate) fn apply_spawn() -> ApplySpawn {
    if cfg!(target_os = "macos") {
        ApplySpawn::ByClient
    } else {
        ApplySpawn::ByServer
    }
}

/// Drives `runtime` as [`run`] says: a test hands it one standing as the test needs.
async fn drive(runtime: Runtime<Desktop>, config: StartConfig, land: Land) {
    let (replier, replies) = shaman_client_runtime::replies();
    land(StartEvent::Running(replier));
    land(StartEvent::ServerLog(config.client.server_log_path()));
    let attached = AtomicBool::new(false);
    let mut attaching = Attaching::default();
    let lost = || StartEvent::Failed(StartFailure::new(Cause::Lost, None, Some(&config.client)));
    let hand = |handed: Handed| {
        if let Some(event) = lifecycle_of(&handed.event) {
            attaching.hear(event);
        }
        match judged(&handed.event, attached.load(Ordering::Acquire)) {
            Judged::Ends(ended) => {
                land(ended);
                false
            }
            Judged::Lost => {
                land(lost());
                false
            }
            Judged::Hand => {
                if attaching.attached() {
                    attached.store(true, Ordering::Release);
                }
                land(StartEvent::Handed(Box::new(handed)));
                true
            }
        }
    };
    // Past the limit, a start not yet attached fails as lost; once attached, it never does.
    let limit = async {
        tokio::time::sleep(config.attach_limit).await;
        if attached.load(Ordering::Acquire) {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        ended = runtime.run(hand, replies) => {
            if let Err(error) = ended {
                land(if attached.load(Ordering::Acquire) {
                    StartEvent::Failed(StartFailure::new(
                        ended_by(&error),
                        Some(format!("{error:#}")),
                        Some(&config.client),
                    ))
                } else {
                    lost()
                });
            }
        }
        // A Server of another release whose successor is not ready by the limit fails here as lost too, and "Try
        // again" then replaces that successor as any launch replaces a Server of another build.
        () = limit => land(lost()),
    }
}

/// Why a run that had attached ended with `error`: the open Session's own stream failed in a way no recovery mends,
/// or, for anything else, the client stopped.
fn ended_by(error: &anyhow::Error) -> Cause {
    if error.downcast_ref::<SessionStreamError>().is_some() {
        Cause::SessionUnreadable
    } else {
        Cause::Ended
    }
}

/// The lifecycle event of this machine's Server that `event` is, where it is one.
pub(crate) fn lifecycle_of(event: &Event<Desktop>) -> Option<&ManagedEvent> {
    match event {
        Event::Runtime(RuntimeEvent::Lifecycle(event)) => Some(event),
        _ => None,
    }
}

/// How far a start has come toward attaching: the one place that decides when it has, which is once the Server has
/// answered and its Settings have arrived.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Attaching {
    answered: bool,
    settings: bool,
}

impl Attaching {
    /// Takes what the Server said of its own life.
    pub(crate) fn hear(&mut self, event: &ManagedEvent) {
        match event {
            ManagedEvent::Connected(_) => self.answered = true,
            ManagedEvent::SettingsSnapshot(_) => self.settings = true,
            _ => {}
        }
    }

    /// Whether the start has attached.
    pub(crate) fn attached(self) -> bool {
        self.answered && self.settings
    }
}

/// What an event the run hands out comes to for the start.
#[derive(Debug)]
enum Judged {
    /// It ends the start, which says so.
    Ends(StartEvent),
    /// The Server's stream failed before its Settings arrived, which fails the start as lost.
    Lost,
    /// It is the window's.
    Hand,
}

/// What `event` comes to for a start that has `attached`, or has not yet.
fn judged(event: &Event<Desktop>, attached: bool) -> Judged {
    match lifecycle_of(event) {
        // The only stop a client is told of: a replacement is followed to the Server that replaces it, and one whose
        // wire matches is attached to as after any restart.
        Some(ManagedEvent::ServerShutdown(_)) => Judged::Ends(StartEvent::Stopped),
        Some(ManagedEvent::AnotherRelease(release)) => {
            Judged::Ends(StartEvent::AnotherRelease(*release))
        }
        // What a lost stream says is a client's words for an engineer: the window says it in its own.
        Some(ManagedEvent::Fatal(_)) if !attached => Judged::Lost,
        _ => Judged::Hand,
    }
}

#[cfg(test)]
mod tests;
