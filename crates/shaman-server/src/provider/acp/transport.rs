//! The JSON-RPC 2.0 transport Shaman speaks over an ACP Provider's stdio.
//!
//! [`AcpTransport::launch`] spawns the Provider in a supervised process tree of its own and
//! starts reading what it writes. Messages are one JSON value a line. Requests Shaman sends
//! correlate by ID; the Provider's notifications, and the requests of it Shaman serves —
//! `session/request_permission` and `elicitation/create` — arrive in order as [`AcpIncoming`];
//! every other request it makes is refused `-32601` without ending anything. A line that is not
//! JSON-RPC is passed over, and only its length reaches the Log, since a Provider's stray output
//! may hold the conversation. Every path that ends the connection fails the requests still out
//! exactly once.

use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex, OnceLock,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
    },
};

use serde::Serialize;
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
    sync::{Mutex, mpsc, oneshot, watch},
    time::{Duration, timeout},
};

use super::projection::SessionMark;
use super::wire::{
    CancelRequestParams, CreateElicitationParams, CreateElicitationResponse, INVALID_PARAMS,
    IncomingMessage, METHOD_NOT_FOUND, OutgoingError, OutgoingNotification, OutgoingRequest,
    OutgoingResponse, PermissionOutcome, RequestPermissionParams, RequestPermissionResponse,
    RpcError, SessionNotification, SessionUpdate,
};
use crate::provider::{
    ProviderError, concise_remote_message,
    harness::{
        HarnessLink, HarnessSpec, ProcessGuard, ProcessRegistry, ProcessStdio,
        exit_after_output_ended, spawn_harness_process, supervise_harness_process,
    },
};

/// What the Provider said, in the order it said it, for the Session it runs.
#[derive(Debug)]
pub(super) enum AcpIncoming {
    /// A `session/update`, which arrives no later than the answer to the request it belongs to.
    Update(SessionNotification),
    /// A `session/request_permission`, which Shaman holds until it answers it, and which an
    /// interrupt answers `cancelled`.
    PermissionRequested {
        request_id: Value,
        params: RequestPermissionParams,
    },
    /// An `elicitation/create`, which Shaman holds until it answers it, an interrupt answers it
    /// `cancel`, or the Provider withdraws it with `$/cancel_request`.
    ElicitationRequested {
        request_id: Value,
        params: CreateElicitationParams,
    },
    /// A `$/cancel_request` notification withdrawing a pending `elicitation/create`.
    ElicitationCancelled { request_id: Value },
    /// The Session's own word, placed in line behind what the Provider said before it: where a
    /// Turn begins, and how it settles after every update the Provider sent ahead of its answer.
    Session(SessionMark),
    /// The connection ended without Shaman ending it: the Provider exited, or its output did.
    Lost(ProviderError),
    /// The connection ended because Shaman ended it.
    Closed,
}

/// Why a request the Provider was sent did not succeed.
#[derive(Clone, Debug)]
pub(super) struct RpcFailure {
    /// The JSON-RPC error code the Provider answered with, where it answered at all.
    code: Option<i64>,
    error: ProviderError,
}

impl RpcFailure {
    fn local(error: ProviderError) -> Self {
        Self { code: None, error }
    }

    /// The JSON-RPC error code the Provider refused the request with, where it refused it.
    pub(super) fn code(&self) -> Option<i64> {
        self.code
    }

    pub(super) fn into_error(self) -> ProviderError {
        self.error
    }
}

impl From<RpcFailure> for ProviderError {
    fn from(failure: RpcFailure) -> Self {
        failure.error
    }
}

impl std::fmt::Display for RpcFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(formatter)
    }
}

/// What a request does to the `session/update`s arriving while it is out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RequestKind {
    /// Nothing: they are the Session's, and reach it.
    Ordinary,
    /// `session/load` or `session/resume`: they replay a conversation the Transcript already
    /// holds, and are passed over until the request is answered.
    Restore,
    /// `session/prompt`, whose answer ends a Turn: nothing the Provider writes after it is read
    /// until whoever waits on it has put the Turn's end in line, so what the Provider says
    /// between Turns never lands in the Turn before.
    Turn,
}

/// The answer to a request, and for a Turn's, the hold on what the Provider writes after it.
struct Answer {
    result: Result<Value, RpcFailure>,
    in_line: Option<InLine>,
}

impl Answer {
    fn of(result: Result<Value, RpcFailure>) -> Self {
        Self {
            result,
            in_line: None,
        }
    }
}

/// Holds the reading of everything the Provider wrote after a Turn's answer until it is let go
/// of, which is once that Turn's end is in line.
pub(super) struct InLine {
    _held: oneshot::Sender<()>,
}

type Reply = oneshot::Sender<Answer>;

struct Pending {
    reply: Reply,
    kind: RequestKind,
}

struct TransportState {
    /// The Provider as failures name it, such as `Gemini CLI`.
    name: Arc<str>,
    pending: StdMutex<HashMap<String, Pending>>,
    /// Every `session/request_permission` not yet answered, by the Provider's request ID.
    permissions: StdMutex<Vec<Value>>,
    /// Every `elicitation/create` not yet answered, by the Provider's request ID.
    elicitations: StdMutex<Vec<Value>>,
    /// Whether this connection advertised form elicitation at the handshake; unattended Errands
    /// and probes leave this false so `elicitation/create` is refused `-32601`.
    accepts_elicitations: AtomicBool,
    /// The running Turn has been asked to stop, so every permission and elicitation it asks is
    /// answered cancelled the moment it arrives, until the Turn settles.
    cancelling: AtomicBool,
    /// How many restoring requests are out, while any of which every `session/update` is a
    /// replay of a conversation the Transcript already holds.
    restoring: AtomicUsize,
    incoming: mpsc::UnboundedSender<AcpIncoming>,
    /// Hears each `config_option_update` and `current_mode_update` as it is read, in line with
    /// the answers around it, so what the session runs under is never read stale.
    selection: OnceLock<SelectionObserver>,
    /// Shaman ended the connection, so its end is reported as closed rather than lost.
    closed: AtomicBool,
    ended: AtomicBool,
}

/// What hears a session's config and mode updates as they are read.
pub(super) type SelectionObserver = Box<dyn Fn(&SessionNotification) + Send + Sync>;

impl TransportState {
    /// Takes the request `key` out of those waiting for an answer, ending its suppression of
    /// replay where it restores a session.
    fn take_pending(&self, key: &str) -> Option<(Reply, RequestKind)> {
        let pending = self
            .pending
            .lock()
            .expect("ACP pending request lock is not poisoned")
            .remove(key)?;
        let kind = pending.kind;
        Some((self.forget(pending), kind))
    }

    fn forget(&self, pending: Pending) -> Reply {
        if pending.kind == RequestKind::Restore {
            self.restoring.fetch_sub(1, Ordering::AcqRel);
        }
        pending.reply
    }

    fn take_permissions(&self) -> Vec<Value> {
        std::mem::take(
            &mut *self
                .permissions
                .lock()
                .expect("ACP permission lock is not poisoned"),
        )
    }

    fn take_elicitations(&self) -> Vec<Value> {
        std::mem::take(
            &mut *self
                .elicitations
                .lock()
                .expect("ACP elicitation lock is not poisoned"),
        )
    }

    /// Has the request `id` wait among `pending`, answering whether it does: none does once the
    /// Turn is being cancelled. Asked under the lock those waiting are taken under, so a request
    /// made as the cancel begins is either among them or refused here.
    fn waits(&self, pending: &StdMutex<Vec<Value>>, id: &Value) -> bool {
        let mut pending = pending
            .lock()
            .expect("ACP pending request ID lock is not poisoned");
        let waits = !self.cancelling.load(Ordering::Acquire);
        if waits {
            pending.push(id.clone());
        }
        waits
    }

    fn take_permission(&self, request_id: &Value) -> Option<Value> {
        take_pending_id(&self.permissions, request_id)
    }

    fn take_elicitation(&self, request_id: &Value) -> Option<Value> {
        take_pending_id(&self.elicitations, request_id)
    }
}

fn take_pending_id(pending: &StdMutex<Vec<Value>>, request_id: &Value) -> Option<Value> {
    let mut ids = pending
        .lock()
        .expect("ACP pending request ID lock is not poisoned");
    let position = ids.iter().position(|waiting| waiting == request_id)?;
    Some(ids.remove(position))
}

/// The failure a request meets on a connection that has ended.
fn ended_error(name: &str) -> ProviderError {
    ProviderError::new(format!("the connection to {name} has ended")).mark_session_lost()
}

/// The Provider's stdin and what the transport knows of the connection: everything writing to
/// the Provider, and reading from it, takes.
#[derive(Clone)]
struct Channel {
    writer: Arc<Mutex<Option<ChildStdin>>>,
    state: Arc<TransportState>,
}

impl Channel {
    async fn write<T: Serialize + ?Sized>(
        &self,
        message: &T,
        method: &str,
    ) -> Result<(), ProviderError> {
        let name = &self.state.name;
        let mut bytes = serde_json::to_vec(message).map_err(|error| {
            ProviderError::new(format!("could not encode `{method}` for {name}: {error}"))
        })?;
        bytes.push(b'\n');
        let mut writer = self.writer.lock().await;
        let writer = writer.as_mut().ok_or_else(|| ended_error(name))?;
        let written = async {
            writer.write_all(&bytes).await?;
            writer.flush().await
        };
        written.await.map_err(|error| {
            ProviderError::new(format!("could not send `{method}` to {name}: {error}"))
                .mark_session_lost()
        })
    }

    async fn answer_permission_cancelled(&self, request_id: &Value) {
        let _ = self
            .write(
                &OutgoingResponse::new(
                    request_id,
                    &RequestPermissionResponse {
                        outcome: PermissionOutcome::Cancelled,
                    },
                ),
                "session/request_permission",
            )
            .await;
    }

    async fn answer_elicitation_cancelled(&self, request_id: &Value) {
        let _ = self
            .write(
                &OutgoingResponse::new(request_id, &CreateElicitationResponse::Cancel),
                "elicitation/create",
            )
            .await;
    }

    async fn close_stdin(&self) {
        let stdin = self.writer.lock().await.take();
        if let Some(mut stdin) = stdin {
            let _ = stdin.shutdown().await;
        }
    }
}

/// The process supervisor's handle to the transport running over the process it owns.
impl HarnessLink for Channel {
    fn close(&self) {
        close_transport(&self.state);
    }

    fn close_stdin(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(Channel::close_stdin(self))
    }

    fn terminate(&self, error: ProviderError) {
        terminate_transport(&self.state, error);
    }
}

/// An initialized connection's request channel into one supervised ACP Provider process.
#[derive(Clone)]
pub(super) struct AcpTransport {
    channel: Channel,
    next_id: Arc<AtomicI64>,
}

/// A launched Provider: the transport to it, what it says in order, and the grip on its process.
pub(super) struct AcpLaunch {
    pub(super) transport: AcpTransport,
    pub(super) incoming: mpsc::UnboundedReceiver<AcpIncoming>,
    pub(super) process: Arc<ProcessGuard>,
}

/// A request sent and not yet answered.
pub(super) struct PendingReply {
    method: String,
    key: String,
    receiver: oneshot::Receiver<Answer>,
    state: Arc<TransportState>,
}

impl PendingReply {
    /// Waits for a Turn's answer as long as the Turn runs, and holds what the Provider wrote
    /// after it until the [`InLine`] it answers is let go of.
    pub(super) async fn wait_in_line(self) -> (Result<Value, RpcFailure>, Option<InLine>) {
        let name = self.state.name.clone();
        match self.receiver.await {
            Ok(answer) => (answer.result, answer.in_line),
            Err(_) => (Err(RpcFailure::local(ended_error(&name))), None),
        }
    }

    /// Waits for the answer, for at most `bound` where there is one.
    pub(super) async fn wait(self, bound: Option<Duration>) -> Result<Value, RpcFailure> {
        let Self {
            method,
            key,
            receiver,
            state,
        } = self;
        let answer = match bound {
            Some(bound) => match timeout(bound, receiver).await {
                Ok(answer) => answer,
                Err(_) => {
                    state.take_pending(&key);
                    return Err(RpcFailure::local(ProviderError::new(format!(
                        "{} did not answer `{method}` in time",
                        state.name
                    ))));
                }
            },
            None => receiver.await,
        };
        answer.map_or_else(
            |_| Err(RpcFailure::local(ended_error(&state.name))),
            |answer| answer.result,
        )
    }
}

impl AcpTransport {
    /// Launches the Provider `spec` names in a supervised process tree and starts reading it.
    pub(super) async fn launch(
        spec: &HarnessSpec,
        processes: ProcessRegistry,
    ) -> Result<AcpLaunch, ProviderError> {
        let (process, ProcessStdio { stdin, stdout }) = spawn_harness_process(spec).await?;
        let (incoming_tx, incoming) = mpsc::unbounded_channel();
        let channel = Channel {
            writer: Arc::new(Mutex::new(Some(stdin))),
            state: Arc::new(TransportState {
                name: Arc::from(spec.name.as_str()),
                pending: StdMutex::new(HashMap::new()),
                permissions: StdMutex::new(Vec::new()),
                elicitations: StdMutex::new(Vec::new()),
                accepts_elicitations: AtomicBool::new(false),
                cancelling: AtomicBool::new(false),
                restoring: AtomicUsize::new(0),
                incoming: incoming_tx,
                selection: OnceLock::new(),
                closed: AtomicBool::new(false),
                ended: AtomicBool::new(false),
            }),
        };
        let (process, exit) =
            supervise_harness_process(process, processes, channel.clone()).await?;
        tokio::spawn(read_stdout(stdout, channel.clone(), exit));
        Ok(AcpLaunch {
            transport: Self {
                channel,
                next_id: Arc::new(AtomicI64::new(1)),
            },
            incoming,
            process,
        })
    }

    /// Sends a request and waits for its answer for at most `bound`.
    pub(super) async fn request<T: Serialize + ?Sized>(
        &self,
        method: &str,
        params: &T,
        bound: Option<Duration>,
    ) -> Result<Value, RpcFailure> {
        self.send_request(method, params, RequestKind::Ordinary)
            .await?
            .wait(bound)
            .await
    }

    /// Sends `session/load` or `session/resume`, every `session/update` the Provider sends until
    /// it answers being a replay of the conversation, which is passed over rather than told twice.
    pub(super) async fn restore<T: Serialize + ?Sized>(
        &self,
        method: &str,
        params: &T,
        bound: Duration,
    ) -> Result<Value, RpcFailure> {
        self.send_request(method, params, RequestKind::Restore)
            .await?
            .wait(Some(bound))
            .await
    }

    /// Sends a request without waiting for its answer.
    pub(super) async fn send_request<T: Serialize + ?Sized>(
        &self,
        method: &str,
        params: &T,
        kind: RequestKind,
    ) -> Result<PendingReply, RpcFailure> {
        let state = &self.channel.state;
        if state.ended.load(Ordering::Acquire) {
            return Err(RpcFailure::local(ended_error(&state.name)));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let key = id.to_string();
        let (reply, receiver) = oneshot::channel();
        if kind == RequestKind::Restore {
            state.restoring.fetch_add(1, Ordering::AcqRel);
        }
        state
            .pending
            .lock()
            .expect("ACP pending request lock is not poisoned")
            .insert(key.clone(), Pending { reply, kind });
        if let Err(error) = self
            .channel
            .write(&OutgoingRequest::new(id, method, params), method)
            .await
        {
            state.take_pending(&key);
            return Err(RpcFailure::local(error));
        }
        Ok(PendingReply {
            method: method.to_owned(),
            key,
            receiver,
            state: state.clone(),
        })
    }

    pub(super) async fn notify<T: Serialize + ?Sized>(
        &self,
        method: &str,
        params: &T,
    ) -> Result<(), ProviderError> {
        self.channel
            .write(&OutgoingNotification::new(method, params), method)
            .await
    }

    /// Marks this connection as offering form-mode elicitation; called before `initialize` for
    /// interactive Sessions so `elicitation/create` is served rather than refused `-32601`.
    pub(super) fn enable_elicitations(&self) {
        self.channel
            .state
            .accepts_elicitations
            .store(true, Ordering::Release);
    }

    /// Whether `request_id` is still waiting for an elicitation answer (not already cancelled by
    /// an interrupt, `$/cancel_request`, or Turn settlement).
    pub(super) fn is_elicitation_pending(&self, request_id: &Value) -> bool {
        self.channel
            .state
            .elicitations
            .lock()
            .expect("ACP elicitation lock is not poisoned")
            .iter()
            .any(|waiting| waiting == request_id)
    }

    /// Marks the running Turn asked to stop: from here every permission it asks is answered
    /// `cancelled` as it arrives, as ACP v1 requires of a client that has sent `session/cancel`.
    pub(super) fn begin_cancel(&self) {
        self.channel.state.cancelling.store(true, Ordering::Release);
    }

    /// Answers the `session/request_permission` `request_id` names with `outcome`, where it is
    /// still waiting, answering whether it was: one an interrupt has answered `cancelled`, or
    /// whose Turn has settled, is answered no more.
    pub(super) async fn answer_permission(
        &self,
        request_id: &Value,
        outcome: PermissionOutcome,
    ) -> Result<bool, ProviderError> {
        let Some(request_id) = self.channel.state.take_permission(request_id) else {
            return Ok(false);
        };
        self.channel
            .write(
                &OutgoingResponse::new(&request_id, &RequestPermissionResponse { outcome }),
                "session/request_permission",
            )
            .await?;
        Ok(true)
    }

    /// Has `observer` hear each config and mode update as it is read, before it reaches the
    /// Session; set once.
    pub(super) fn observe_selection(&self, observer: SelectionObserver) {
        let _ = self.channel.state.selection.set(observer);
    }

    /// Takes every request still waiting on the user, for [`Self::answer_cancelled`] to answer.
    /// Nothing else answers or forgets them from here, a Turn that ends meanwhile included.
    pub(super) fn take_waiting(&self) -> WaitingRequests {
        WaitingRequests {
            permissions: self.channel.state.take_permissions(),
            elicitations: self.channel.state.take_elicitations(),
        }
    }

    /// Answers every `session/request_permission` of `waiting` `cancelled`, and every
    /// `elicitation/create` `cancel`.
    pub(super) async fn answer_cancelled(&self, waiting: WaitingRequests) {
        for request_id in waiting.permissions {
            self.channel.answer_permission_cancelled(&request_id).await;
        }
        for request_id in waiting.elicitations {
            self.channel.answer_elicitation_cancelled(&request_id).await;
        }
    }

    /// Answers the `elicitation/create` `request_id` names with `response`, where it is still
    /// waiting, answering whether it was: one an interrupt or `$/cancel_request` has already
    /// answered `cancel`, or whose Turn has settled, is answered no more.
    pub(super) async fn answer_elicitation(
        &self,
        request_id: &Value,
        response: CreateElicitationResponse,
    ) -> Result<bool, ProviderError> {
        let Some(request_id) = self.channel.state.take_elicitation(request_id) else {
            return Ok(false);
        };
        self.channel
            .write(
                &OutgoingResponse::new(&request_id, &response),
                "elicitation/create",
            )
            .await?;
        Ok(true)
    }

    /// Refuses the `elicitation/create` `request_id` names with a JSON-RPC error, where it is
    /// still waiting.
    pub(super) async fn reject_elicitation(
        &self,
        request_id: &Value,
        code: i64,
        message: &str,
    ) -> Result<bool, ProviderError> {
        let Some(request_id) = self.channel.state.take_elicitation(request_id) else {
            return Ok(false);
        };
        self.channel
            .write(
                &OutgoingError::new(&request_id, code, message),
                "elicitation/create",
            )
            .await?;
        Ok(true)
    }

    /// Drops any `elicitation/create` IDs left unanswered once their Turn's events have been
    /// processed in order.
    pub(super) fn forget_elicitations(&self) {
        self.channel.state.take_elicitations();
    }

    /// The running Turn has settled: its cancel no longer stands, and a permission it asked and
    /// never had answered is no longer waited on.
    pub(super) fn end_turn(&self) {
        let state = &self.channel.state;
        state.cancelling.store(false, Ordering::Release);
        state.take_permissions();
    }

    /// A sender into the same ordered stream the Provider's own messages arrive on.
    pub(super) fn incoming(&self) -> mpsc::UnboundedSender<AcpIncoming> {
        self.channel.state.incoming.clone()
    }

    /// Ends the connection as Shaman means to: every request still out fails without the
    /// connection reading as lost, and the Provider's stdin closes so it can exit on its own.
    pub(super) async fn close(&self) {
        close_transport(&self.channel.state);
        self.channel.close_stdin().await;
    }
}

/// The IDs of requests the Provider made that wait on the user, taken to be answered.
pub(super) struct WaitingRequests {
    permissions: Vec<Value>,
    elicitations: Vec<Value>,
}

/// Fails every request still out with `error`.
fn fail_pending(state: &TransportState, error: &ProviderError) {
    let pending = std::mem::take(
        &mut *state
            .pending
            .lock()
            .expect("ACP pending request lock is not poisoned"),
    );
    for (_, pending) in pending {
        let _ = state
            .forget(pending)
            .send(Answer::of(Err(RpcFailure::local(error.clone()))));
    }
    state.take_permissions();
    state.take_elicitations();
}

fn close_transport(state: &TransportState) {
    state.closed.store(true, Ordering::Release);
    if state.ended.swap(true, Ordering::AcqRel) {
        return;
    }
    fail_pending(
        state,
        &ProviderError::new(format!("the connection to {} was closed", state.name)),
    );
    let _ = state.incoming.send(AcpIncoming::Closed);
}

fn terminate_transport(state: &TransportState, error: ProviderError) {
    if state.ended.swap(true, Ordering::AcqRel) {
        return;
    }
    fail_pending(state, &error);
    let _ = state
        .incoming
        .send(if state.closed.load(Ordering::Acquire) {
            AcpIncoming::Closed
        } else {
            AcpIncoming::Lost(error)
        });
}

async fn read_stdout(
    stdout: ChildStdout,
    channel: Channel,
    mut exit: watch::Receiver<Option<ProviderError>>,
) {
    let state = &channel.state;
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) => {
                let error = exit_after_output_ended(&mut exit).await.unwrap_or_else(|| {
                    ProviderError::new(format!("{} closed its output unexpectedly", state.name))
                        .mark_session_lost()
                });
                terminate_transport(state, error);
                return;
            }
            Ok(_) => {}
            Err(error) => {
                terminate_transport(
                    state,
                    ProviderError::new(format!(
                        "could not read what {} wrote: {error}",
                        state.name
                    ))
                    .mark_session_lost(),
                );
                return;
            }
        }
        let text = line.trim_ascii();
        if text.is_empty() {
            continue;
        }
        let Some(message) = serde_json::from_slice::<Value>(text)
            .ok()
            .filter(Value::is_object)
            .and_then(|value| serde_json::from_value::<IncomingMessage>(value).ok())
        else {
            tracing::warn!(
                provider = %state.name,
                bytes = text.len(),
                "ACP Provider wrote a line that is not JSON-RPC; passed over"
            );
            continue;
        };
        if let Err(error) = route(message, &channel).await {
            terminate_transport(state, error);
            return;
        }
    }
}

async fn route(message: IncomingMessage, channel: &Channel) -> Result<(), ProviderError> {
    let state = &channel.state;
    match (message.method, message.id) {
        (Some(method), Some(id)) => serve_request(method, id, message.params, channel).await,
        (Some(method), None) => {
            take_notification(&method, message.params, channel).await;
            Ok(())
        }
        (None, Some(id)) => {
            if let Some(in_line) = answer_pending(&id, message.result, message.error, state) {
                // Read on only once the Turn this answer ends is in line.
                let _ = in_line.await;
            }
            Ok(())
        }
        (None, None) => {
            tracing::warn!(
                provider = %state.name,
                "ACP Provider wrote a message with neither a method nor an ID; passed over"
            );
            Ok(())
        }
    }
}

/// Serves one request the Provider made of Shaman. Only `session/request_permission` and
/// `elicitation/create` are served; everything else — `fs/*`, `terminal/*`, or a method from a
/// later protocol — was never offered, and is refused `-32601` with the Session left running.
async fn serve_request(
    method: String,
    id: Value,
    params: Option<Value>,
    channel: &Channel,
) -> Result<(), ProviderError> {
    let state = &channel.state;
    match method.as_str() {
        "session/request_permission" => {
            let Some(params) = params.and_then(|params| serde_json::from_value(params).ok()) else {
                tracing::warn!(
                    provider = %state.name,
                    "ACP Provider asked permission in a request that does not read; refused"
                );
                return channel
                    .write(
                        &OutgoingError::new(&id, INVALID_PARAMS, "Invalid params"),
                        &method,
                    )
                    .await;
            };
            if !state.waits(&state.permissions, &id) {
                channel.answer_permission_cancelled(&id).await;
                return Ok(());
            }
            let _ = state.incoming.send(AcpIncoming::PermissionRequested {
                request_id: id,
                params,
            });
            Ok(())
        }
        "elicitation/create" if state.accepts_elicitations.load(Ordering::Acquire) => {
            let Some(params) = params
                .and_then(|params| serde_json::from_value::<CreateElicitationParams>(params).ok())
            else {
                tracing::warn!(
                    provider = %state.name,
                    "ACP Provider sent an elicitation request that does not read; refused"
                );
                return channel
                    .write(
                        &OutgoingError::new(&id, INVALID_PARAMS, "Invalid params"),
                        &method,
                    )
                    .await;
            };
            if params.mode != super::wire::ElicitationMode::Form {
                return channel
                    .write(
                        &OutgoingError::new(
                            &id,
                            INVALID_PARAMS,
                            "Only form-mode elicitation is supported",
                        ),
                        &method,
                    )
                    .await;
            }
            if !state.waits(&state.elicitations, &id) {
                channel.answer_elicitation_cancelled(&id).await;
                return Ok(());
            }
            let _ = state.incoming.send(AcpIncoming::ElicitationRequested {
                request_id: id,
                params,
            });
            Ok(())
        }
        _ => {
            tracing::warn!(
                provider = %state.name,
                method = %method,
                "ACP Provider made a request Shaman does not serve; refused as not found"
            );
            channel
                .write(
                    &OutgoingError::new(&id, METHOD_NOT_FOUND, "Method not found"),
                    &method,
                )
                .await
        }
    }
}

async fn take_notification(method: &str, params: Option<Value>, channel: &Channel) {
    let state = &channel.state;
    if method == "$/cancel_request" {
        let Some(params) =
            params.and_then(|params| serde_json::from_value::<CancelRequestParams>(params).ok())
        else {
            tracing::warn!(
                provider = %state.name,
                "ACP Provider sent $/cancel_request without a requestId; passed over"
            );
            return;
        };
        if let Some(request_id) = state.take_elicitation(&params.request_id) {
            channel.answer_elicitation_cancelled(&request_id).await;
            let _ = state
                .incoming
                .send(AcpIncoming::ElicitationCancelled { request_id });
        }
        return;
    }
    if method != "session/update" {
        tracing::warn!(
            provider = %state.name,
            method = %method,
            "ACP Provider sent a notification Shaman does not read; passed over"
        );
        return;
    }
    let Some(notification) = SessionNotification::decode(params) else {
        tracing::warn!(
            provider = %state.name,
            "ACP Provider sent a session update naming no session; passed over"
        );
        return;
    };
    if state.restoring.load(Ordering::Acquire) > 0 {
        tracing::debug!(
            provider = %state.name,
            update = notification.update.tag(),
            "passed over a session update replayed while the session was restored"
        );
        return;
    }
    if notification.update.changes_selection()
        && let Some(observe) = state.selection.get()
    {
        observe(&notification);
    }
    if let SessionUpdate::Unknown { tag } = &notification.update {
        tracing::warn!(
            provider = %state.name,
            update = %tag,
            "ACP Provider sent a session update Shaman does not read; passed over"
        );
        return;
    }
    let _ = state.incoming.send(AcpIncoming::Update(notification));
}

/// Answers the request `id` names, answering for a Turn's what is let go of once its end is in
/// line.
fn answer_pending(
    id: &Value,
    result: Option<Value>,
    error: Option<RpcError>,
    state: &TransportState,
) -> Option<oneshot::Receiver<()>> {
    let key = match id {
        Value::String(id) => id.clone(),
        id => id.to_string(),
    };
    // Taken, ending any suppression of replay it holds, before the answer is handed on, so
    // whatever the Provider sends after it is never taken for part of the replay.
    let (reply, kind) = state.take_pending(&key)?;
    let answer = match error {
        Some(error) => Err(RpcFailure {
            code: Some(error.code),
            error: ProviderError::new(format!(
                "{} refused the request: {}",
                state.name,
                concise_remote_message(&error.message, "no reason given")
            )),
        }),
        None => Ok(result.unwrap_or(Value::Null)),
    };
    if kind != RequestKind::Turn {
        let _ = reply.send(Answer::of(answer));
        return None;
    }
    let (held, released) = oneshot::channel();
    reply
        .send(Answer {
            result: answer,
            in_line: Some(InLine { _held: held }),
        })
        .ok()?;
    Some(released)
}
