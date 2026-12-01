//! The JSON-RPC 2.0 transport Shaman speaks over an ACP Provider's stdio.
//!
//! [`AcpTransport::launch`] spawns the Provider in a supervised process tree of its own and
//! starts reading what it writes. Messages are one JSON value a line. Requests Shaman sends
//! correlate by ID; the Provider's notifications, and the one request of it Shaman serves,
//! `session/request_permission`, arrive in order as [`AcpIncoming`]; every other request it makes
//! is refused `-32601` without ending anything. A line that is not JSON-RPC is passed over, and
//! only its length reaches the Log, since a Provider's stray output may hold the conversation.
//! Every path that ends the connection fails the requests still out exactly once.

use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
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

use super::wire::{
    INVALID_PARAMS, IncomingMessage, METHOD_NOT_FOUND, OutgoingError, OutgoingNotification,
    OutgoingRequest, OutgoingResponse, PermissionOutcome, RequestPermissionParams,
    RequestPermissionResponse, RpcError, SessionNotification,
};
use crate::provider::{
    ProviderError, concise_remote_message,
    harness::{
        HarnessLink, HarnessSpec, ProcessGuard, ProcessRegistry, ProcessStdio,
        spawn_harness_process, supervise_harness_process,
    },
};

/// What the Provider said, in the order it said it, for the Session it runs.
#[derive(Debug)]
pub(super) enum AcpIncoming {
    /// A `session/update`, which arrives no later than the answer to the request it belongs to.
    Update(SessionNotification),
    /// A `session/request_permission`, which Shaman holds until it answers it, and which an
    /// interrupt answers `cancelled`. What it asks is for Approvals to read.
    #[allow(dead_code)]
    PermissionRequested {
        request_id: Value,
        params: RequestPermissionParams,
    },
    /// The Session's own word, placed in line behind what the Provider said before it: how a Turn
    /// settles after every update the Provider sent ahead of its answer.
    Settled(crate::provider::ProviderEvent),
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

type Reply = oneshot::Sender<Result<Value, RpcFailure>>;

struct Pending {
    reply: Reply,
    /// The request restores a session, `session/load` or `session/resume`, whose replay of the
    /// conversation is suppressed until its answer arrives.
    restores: bool,
}

struct TransportState {
    /// The Provider as failures name it, such as `Gemini CLI`.
    name: Arc<str>,
    pending: StdMutex<HashMap<String, Pending>>,
    /// Every `session/request_permission` not yet answered, by the Provider's request ID.
    permissions: StdMutex<Vec<Value>>,
    /// How many restoring requests are out, while any of which every `session/update` is a
    /// replay of a conversation the Transcript already holds.
    restoring: AtomicUsize,
    incoming: mpsc::UnboundedSender<AcpIncoming>,
    /// Shaman ended the connection, so its end is reported as closed rather than lost.
    closed: AtomicBool,
    ended: AtomicBool,
}

/// An initialized connection's request channel into one supervised ACP Provider process.
#[derive(Clone)]
pub(super) struct AcpTransport {
    writer: Arc<Mutex<Option<ChildStdin>>>,
    state: Arc<TransportState>,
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
    receiver: oneshot::Receiver<Result<Value, RpcFailure>>,
    state: Arc<TransportState>,
}

impl PendingReply {
    /// Waits for the answer, for at most `bound` where there is one: `session/prompt` waits as
    /// long as its Turn runs.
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
                    if let Some(pending) = state
                        .pending
                        .lock()
                        .expect("ACP pending request lock is not poisoned")
                        .remove(&key)
                        && pending.restores
                    {
                        state.restoring.fetch_sub(1, Ordering::AcqRel);
                    }
                    return Err(RpcFailure::local(ProviderError::new(format!(
                        "{} did not answer `{method}` in time",
                        state.name
                    ))));
                }
            },
            None => receiver.await,
        };
        answer.unwrap_or_else(|_| {
            Err(RpcFailure::local(
                ProviderError::new(format!(
                    "{} ended before it answered `{method}`",
                    state.name
                ))
                .mark_session_lost(),
            ))
        })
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
        let state = Arc::new(TransportState {
            name: Arc::from(spec.name.as_str()),
            pending: StdMutex::new(HashMap::new()),
            permissions: StdMutex::new(Vec::new()),
            restoring: AtomicUsize::new(0),
            incoming: incoming_tx,
            closed: AtomicBool::new(false),
            ended: AtomicBool::new(false),
        });
        let writer = Arc::new(Mutex::new(Some(stdin)));
        let link = TransportLink {
            writer: writer.clone(),
            state: state.clone(),
        };
        let (process, exit) = supervise_harness_process(process, processes, link).await?;
        tokio::spawn(read_stdout(stdout, writer.clone(), state.clone(), exit));
        Ok(AcpLaunch {
            transport: Self {
                writer,
                state,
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
        self.send_request(method, params, false)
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
        self.send_request(method, params, true)
            .await?
            .wait(Some(bound))
            .await
    }

    /// Sends a request without waiting for its answer.
    pub(super) async fn send_request<T: Serialize + ?Sized>(
        &self,
        method: &str,
        params: &T,
        restores: bool,
    ) -> Result<PendingReply, RpcFailure> {
        if self.state.ended.load(Ordering::Acquire) {
            return Err(RpcFailure::local(self.ended_error()));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let key = id.to_string();
        let (reply, receiver) = oneshot::channel();
        if restores {
            self.state.restoring.fetch_add(1, Ordering::AcqRel);
        }
        self.state
            .pending
            .lock()
            .expect("ACP pending request lock is not poisoned")
            .insert(key.clone(), Pending { reply, restores });
        if let Err(error) = self
            .write(&OutgoingRequest::new(id, method, params), method)
            .await
        {
            if let Some(pending) = self
                .state
                .pending
                .lock()
                .expect("ACP pending request lock is not poisoned")
                .remove(&key)
                && pending.restores
            {
                self.state.restoring.fetch_sub(1, Ordering::AcqRel);
            }
            return Err(RpcFailure::local(error));
        }
        Ok(PendingReply {
            method: method.to_owned(),
            key,
            receiver,
            state: self.state.clone(),
        })
    }

    pub(super) async fn notify<T: Serialize + ?Sized>(
        &self,
        method: &str,
        params: &T,
    ) -> Result<(), ProviderError> {
        self.write(&OutgoingNotification::new(method, params), method)
            .await
    }

    /// Answers every `session/request_permission` still waiting `cancelled`, as ACP v1 requires
    /// of a client the moment it sends `session/cancel`.
    pub(super) async fn cancel_permissions(&self) {
        let waiting = std::mem::take(
            &mut *self
                .state
                .permissions
                .lock()
                .expect("ACP permission lock is not poisoned"),
        );
        for request_id in waiting {
            let _ = self
                .write(
                    &OutgoingResponse::new(
                        &request_id,
                        &RequestPermissionResponse {
                            outcome: PermissionOutcome::Cancelled,
                        },
                    ),
                    "session/request_permission",
                )
                .await;
        }
    }

    /// A sender into the same ordered stream the Provider's own messages arrive on.
    pub(super) fn incoming(&self) -> mpsc::UnboundedSender<AcpIncoming> {
        self.state.incoming.clone()
    }

    /// Ends the connection as Shaman means to: every request still out fails without the
    /// connection reading as lost, and the Provider's stdin closes so it can exit on its own.
    pub(super) async fn close(&self) {
        close_transport(&self.state);
        close_stdin(&self.writer).await;
    }

    fn ended_error(&self) -> ProviderError {
        ProviderError::new(format!("the connection to {} has ended", self.state.name))
            .mark_session_lost()
    }

    async fn write<T: Serialize + ?Sized>(
        &self,
        message: &T,
        method: &str,
    ) -> Result<(), ProviderError> {
        write_json_line(&self.writer, &self.state, message, method).await
    }
}

/// The process supervisor's handle to the transport running over the process it owns.
struct TransportLink {
    writer: Arc<Mutex<Option<ChildStdin>>>,
    state: Arc<TransportState>,
}

impl HarnessLink for TransportLink {
    fn close(&self) {
        close_transport(&self.state);
    }

    fn close_stdin(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(close_stdin(&self.writer))
    }

    fn terminate(&self, error: ProviderError) {
        terminate_transport(&self.state, error);
    }
}

async fn close_stdin(writer: &Arc<Mutex<Option<ChildStdin>>>) {
    let stdin = writer.lock().await.take();
    if let Some(mut stdin) = stdin {
        let _ = stdin.shutdown().await;
    }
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
        if pending.restores {
            state.restoring.fetch_sub(1, Ordering::AcqRel);
        }
        let _ = pending.reply.send(Err(RpcFailure::local(error.clone())));
    }
    state
        .permissions
        .lock()
        .expect("ACP permission lock is not poisoned")
        .clear();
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

async fn write_json_line<T: Serialize + ?Sized>(
    writer: &Arc<Mutex<Option<ChildStdin>>>,
    state: &TransportState,
    value: &T,
    method: &str,
) -> Result<(), ProviderError> {
    let mut bytes = serde_json::to_vec(value).map_err(|error| {
        ProviderError::new(format!(
            "could not encode `{method}` for {}: {error}",
            state.name
        ))
    })?;
    bytes.push(b'\n');
    let mut writer = writer.lock().await;
    let ended = || {
        ProviderError::new(format!("the connection to {} has ended", state.name))
            .mark_session_lost()
    };
    let writer = writer.as_mut().ok_or_else(ended)?;
    let written = async {
        writer.write_all(&bytes).await?;
        writer.flush().await
    };
    written.await.map_err(|error| {
        ProviderError::new(format!(
            "could not send `{method}` to {}: {error}",
            state.name
        ))
        .mark_session_lost()
    })
}

async fn read_stdout(
    stdout: ChildStdout,
    writer: Arc<Mutex<Option<ChildStdin>>>,
    state: Arc<TransportState>,
    mut exit: watch::Receiver<Option<ProviderError>>,
) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) => {
                let error = await_exit_error(&mut exit).await.unwrap_or_else(|| {
                    ProviderError::new(format!("{} closed its output unexpectedly", state.name))
                        .mark_session_lost()
                });
                terminate_transport(&state, error);
                return;
            }
            Ok(_) => {}
            Err(error) => {
                terminate_transport(
                    &state,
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
        if let Err(error) = route(message, &writer, &state).await {
            terminate_transport(&state, error);
            return;
        }
    }
}

async fn await_exit_error(
    exit: &mut watch::Receiver<Option<ProviderError>>,
) -> Option<ProviderError> {
    if let Some(error) = exit.borrow().clone() {
        return Some(error);
    }
    timeout(Duration::from_millis(100), async {
        loop {
            exit.changed().await.ok()?;
            if let Some(error) = exit.borrow_and_update().clone() {
                return Some(error);
            }
        }
    })
    .await
    .ok()
    .flatten()
}

async fn route(
    message: IncomingMessage,
    writer: &Arc<Mutex<Option<ChildStdin>>>,
    state: &Arc<TransportState>,
) -> Result<(), ProviderError> {
    match (message.method, message.id) {
        (Some(method), Some(id)) => serve_request(method, id, message.params, writer, state).await,
        (Some(method), None) => {
            take_notification(&method, message.params, state);
            Ok(())
        }
        (None, Some(id)) => {
            answer_pending(&id, message.result, message.error, state);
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

/// Serves one request the Provider made of Shaman. Only `session/request_permission` is served;
/// everything else — `fs/*`, `terminal/*`, `elicitation/*`, or a method from a later protocol —
/// was never offered, and is refused `-32601` with the Session left running.
async fn serve_request(
    method: String,
    id: Value,
    params: Option<Value>,
    writer: &Arc<Mutex<Option<ChildStdin>>>,
    state: &Arc<TransportState>,
) -> Result<(), ProviderError> {
    if method == "session/request_permission" {
        match params
            .map(serde_json::from_value::<RequestPermissionParams>)
            .transpose()
        {
            Ok(Some(params)) => {
                state
                    .permissions
                    .lock()
                    .expect("ACP permission lock is not poisoned")
                    .push(id.clone());
                let _ = state.incoming.send(AcpIncoming::PermissionRequested {
                    request_id: id,
                    params,
                });
                return Ok(());
            }
            Ok(None) | Err(_) => {
                tracing::warn!(
                    provider = %state.name,
                    "ACP Provider asked permission in a request that does not read; refused"
                );
                return write_json_line(
                    writer,
                    state,
                    &OutgoingError::new(&id, INVALID_PARAMS, "Invalid params"),
                    &method,
                )
                .await;
            }
        }
    }
    tracing::warn!(
        provider = %state.name,
        method = %method,
        "ACP Provider made a request Shaman does not serve; refused as not found"
    );
    write_json_line(
        writer,
        state,
        &OutgoingError::new(&id, METHOD_NOT_FOUND, "Method not found"),
        &method,
    )
    .await
}

fn take_notification(method: &str, params: Option<Value>, state: &TransportState) {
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
    if let super::wire::SessionUpdate::Unknown { tag } = &notification.update {
        tracing::warn!(
            provider = %state.name,
            update = %tag,
            "ACP Provider sent a session update Shaman does not read; passed over"
        );
        return;
    }
    let _ = state.incoming.send(AcpIncoming::Update(notification));
}

fn answer_pending(
    id: &Value,
    result: Option<Value>,
    error: Option<RpcError>,
    state: &TransportState,
) {
    let key = match id {
        Value::String(id) => id.clone(),
        id => id.to_string(),
    };
    let Some(pending) = state
        .pending
        .lock()
        .expect("ACP pending request lock is not poisoned")
        .remove(&key)
    else {
        return;
    };
    // Ended before the answer is handed on, so whatever the Provider sends after it is never
    // taken for part of the replay.
    if pending.restores {
        state.restoring.fetch_sub(1, Ordering::AcqRel);
    }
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
    let _ = pending.reply.send(answer);
}
