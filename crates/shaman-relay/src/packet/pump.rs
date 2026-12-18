//! Each socket has a single writer. Only the current pair can enqueue or
//! dequeue, and loss clears both queues before a replacement can take over.
use super::*;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use shaman_relay_protocol::v3::CloseReason;
use shaman_relay_protocol::v3::{Frame, PacketRefusal};
use std::collections::VecDeque;
use tokio::sync::{Notify, oneshot, watch};
use tokio::time::timeout;

const CAPACITY: usize = 32;

pub(super) struct Queue {
    packets: VecDeque<(Instant, Bytes)>,
    ready: Arc<Notify>,
    closed: oneshot::Sender<CloseReason>,
    invalidated: watch::Sender<()>,
}

pub(super) struct Signals {
    ready: Arc<Notify>,
    closed: oneshot::Receiver<CloseReason>,
}

pub(super) fn queue() -> (Queue, Signals) {
    let ready = Arc::new(Notify::new());
    let (tx, closed) = oneshot::channel();
    (
        Queue {
            packets: VecDeque::new(),
            ready: ready.clone(),
            closed: tx,
            invalidated: watch::Sender::new(()),
        },
        Signals { ready, closed },
    )
}

impl Queue {
    pub(super) fn clear(&mut self) {
        self.packets.clear();
        // A writer may already be blocked with a dequeued packet.
        self.invalidated.send_replace(());
    }
}

pub(super) struct Owner {
    state: Weak<Mutex<State>>,
    account: i64,
    key: [u8; 32],
    leg: Leg,
    id: u64,
}

impl Socket {
    pub(super) fn owner(&self, recovery: Recovery) -> Owner {
        Owner {
            state: self.state.clone(),
            account: self.account,
            id: self.id,
            key: recovery.association.0,
            leg: recovery.leg,
        }
    }
}

impl Owner {
    fn with_pair<T>(
        &self,
        f: impl FnOnce(&mut Endpoint, &mut Endpoint) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        let state = self.state.upgrade().ok_or(Refusal::NotWaiting)?;
        let mut locked = state.lock().unwrap();
        let pair = locked
            .accounts
            .get_mut(&self.account)
            .and_then(|s| s.associations.get_mut(&self.key))
            .filter(|a| !a.expired(Instant::now()))
            .ok_or(Refusal::NotWaiting)?;
        let (owner, peer) = match self.leg {
            Leg::Caller => (&mut pair.caller, &mut pair.server),
            Leg::Serving => (&mut pair.server, &mut pair.caller),
        };
        if owner.id != self.id || owner.lost.is_some() {
            return Err(Refusal::NotWaiting);
        }
        f(owner, peer)
    }

    pub(super) fn forward(&self, bytes: &[u8]) -> Result<bool, Refusal> {
        self.with_pair(|owner, peer| {
            if !owner.control.permits_binary(bytes.len()) {
                return Err(Refusal::Unexpected);
            }
            let queue = &mut peer.outbound;
            if peer.lost.is_some() || queue.packets.len() == CAPACITY {
                return Ok(false);
            }
            // A slice from the WebSocket reader could retain its entire buffer.
            queue
                .packets
                .push_back((Instant::now(), Bytes::copy_from_slice(bytes)));
            queue.ready.notify_one();
            Ok(true)
        })
    }

    pub(super) fn take(
        &self,
        age: Duration,
    ) -> Result<Option<(Bytes, watch::Receiver<()>)>, Refusal> {
        self.with_pair(|owner, _| {
            while let Some((arrival, bytes)) = owner.outbound.packets.pop_front() {
                if arrival.elapsed() < age {
                    return Ok(Some((bytes, owner.outbound.invalidated.subscribe())));
                }
            }
            Ok(None)
        })
    }
}

pub(crate) struct Timings {
    pub(crate) age: Duration,
    pub(crate) idle: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            age: Duration::from_millis(250),
            idle: Duration::from_secs(15),
        }
    }
}

async fn read(ws: &mut WebSocket) -> Result<S, Refusal> {
    match ws.recv().await {
        Some(Ok(Message::Text(text))) => S::decode(&text),
        _ => Err(Refusal::Unexpected),
    }
}

fn text(reply: R) -> Result<Message, Refusal> {
    Ok(Message::Text(reply.encode()?.into()))
}

async fn write(ws: &mut WebSocket, reply: R, budget: Duration) -> Result<(), Refusal> {
    timeout(budget, ws.send(text(reply)?))
        .await
        .map_err(|_| Refusal::Unavailable)?
        .map_err(|_| Refusal::Unavailable)
}

async fn open(
    ws: &mut WebSocket,
    relay: &Relay,
    hint: i64,
    role: Role,
    named: Option<&str>,
) -> Result<Socket, Refusal> {
    let hello = read(ws).await?;
    let (challenge, reply) = relay.packet_challenge(hint, named, &hello)?;
    write(ws, reply, relay.send_timeout).await?;
    let (proven, reply) = challenge.prove(read(ws).await?, role).await?;
    write(ws, reply, relay.send_timeout).await?;
    proven.request(read(ws).await?).await
}

/// Staged entry point after the bounded WebSocket upgrade. The hint comes
/// from shard routing and the role from local policy, never the frame.
pub(crate) async fn converse(
    mut ws: WebSocket,
    relay: Arc<Relay>,
    hint: i64,
    role: Role,
    named: Option<String>,
    timings: Timings,
) {
    let mut stopping = relay.stopping.clone();
    let serve = async {
        let opening = open(&mut ws, &relay, hint, role, named.as_deref());
        let mut socket = match timeout(relay.greeting_timeout, opening).await {
            Ok(Ok(socket)) => socket,
            Ok(Err(refusal)) => {
                let reply = R::Refused {
                    refusal,
                    message: "The relay declined this connection.".into(),
                };
                let _ = write(&mut ws, reply, relay.send_timeout).await;
                return;
            }
            Err(_) => return,
        };
        if let Ok(recovery) = await_join(&mut ws, &mut socket, &relay).await {
            joined(ws, socket, recovery, relay.send_timeout, timings).await;
        }
    };
    tokio::select! {
        biased;
        _ = stopping.wait_for(|stop| *stop) => {}
        () = serve => {}
    }
}

// A caller still awaiting acceptance and a dedicated wait must both
// reject data, even if acceptance is ready in the same poll.
async fn await_join(
    ws: &mut WebSocket,
    socket: &mut Socket,
    relay: &Relay,
) -> Result<Recovery, Refusal> {
    let mut waiting = false;
    loop {
        let reply = tokio::select! {
            biased;
            frame = ws.recv() => match frame {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                _ => return Err(Refusal::Unexpected),
            },
            reply = socket.next() => reply,
            _ = tokio::time::sleep(relay.keepalive) => {
                timeout(relay.send_timeout, ws.send(Message::Ping(Bytes::new())))
                    .await.map_err(|_| Refusal::Unavailable)?
                    .map_err(|_| Refusal::Unavailable)?;
                continue;
            }
        };
        match reply {
            Some(R::PacketWaiting) => {
                write(ws, R::PacketWaiting, relay.send_timeout).await?;
                socket.acknowledged()?;
                waiting = true;
            }
            Some(reply @ (R::PacketJoined { recovery } | R::PacketRecovered { recovery })) => {
                write(ws, reply, relay.send_timeout).await?;
                return Ok(recovery);
            }
            Some(reply) => write(ws, reply, relay.send_timeout).await?,
            None if waiting => {
                // PacketWaiting already answered this request.
                let _ = timeout(relay.send_timeout, ws.send(Message::Close(None))).await;
                return Err(Refusal::Unavailable);
            }
            None => {
                let reply = R::PacketRefused {
                    reason: PacketRefusal::Unavailable,
                };
                write(ws, reply, relay.send_timeout).await?;
                return Err(Refusal::Unavailable);
            }
        }
    }
}

enum End {
    Lost,
    Invalid,
    Released,
}

impl End {
    fn websocket(error: axum::Error) -> Self {
        use tokio_tungstenite::tungstenite::{Error, error::ProtocolError};

        // Tungstenite calls EOF without a close handshake a protocol
        // error even when the transport simply disappeared. Only genuine
        // disconnects retain capacity. Fail closed on unknown errors.
        match error.into_inner().downcast_ref::<Error>() {
            Some(
                Error::Io(_)
                | Error::ConnectionClosed
                | Error::Protocol(ProtocolError::ResetWithoutClosingHandshake),
            ) => Self::Lost,
            _ => Self::Invalid,
        }
    }
}

impl Owner {
    fn control(&self, message: S) -> Result<(), End> {
        if matches!(message, S::PacketRelease) {
            return self.release();
        }
        self.with_pair(|owner, _| {
            if owner.control.server(&message)? == Disposition::Ignore {
                return Ok(());
            }
            match message {
                S::Offer { .. } => owner.send(R::Select {
                    formats: Default::default(),
                    selected: None,
                }),
                S::Ping { id } => owner.send(R::Pong { id }),
                S::Pong { .. } => Ok(()),
                _ => Err(Refusal::Unexpected),
            }
        })
        .map_err(|_| End::Invalid)
    }

    // Consume the release and remove both queues in one critical section.
    fn release(&self) -> Result<(), End> {
        let state = self.state.upgrade().ok_or(End::Invalid)?;
        let mut locked = state.lock().unwrap();
        locked.edit(self.account, |shard| {
            let pair = shard.associations.get_mut(&self.key).ok_or(End::Invalid)?;
            let owner = pair.owner(self.leg);
            if owner.id != self.id
                || !matches!(
                    owner.control.server(&S::PacketRelease),
                    Ok(Disposition::Apply)
                )
            {
                return Err(End::Invalid);
            }
            let pair = shard.associations.remove(&self.key).unwrap();
            for mut endpoint in [pair.caller, pair.server] {
                let reply = R::PacketClosed {
                    reason: CloseReason::Released,
                };
                if endpoint.control.relay(&reply).is_ok() {
                    let _ = endpoint.outbound.closed.send(CloseReason::Released);
                }
            }
            Err(End::Released)
        })
    }

    async fn packet(
        &self,
        ready: &Notify,
        age: Duration,
    ) -> Result<(Bytes, watch::Receiver<()>), Refusal> {
        loop {
            if let Some(packet) = self.take(age)? {
                return Ok(packet);
            }
            ready.notified().await;
        }
    }
}

async fn joined(
    ws: WebSocket,
    mut socket: Socket,
    recovery: Recovery,
    budget: Duration,
    timings: Timings,
) {
    let owner = socket.owner(recovery);
    let (mut sink, mut source) = ws.split();
    let receive = async {
        while let Some(result) = source.next().await {
            let frame = match result {
                Ok(frame) => frame,
                Err(error) => return End::websocket(error),
            };
            match frame {
                Message::Text(text) => {
                    let Ok(message) = S::decode(&text) else {
                        return End::Invalid;
                    };
                    if let Err(end) = owner.control(message) {
                        return end;
                    }
                }
                Message::Binary(bytes) => {
                    if owner.forward(&bytes).is_err() {
                        return End::Invalid;
                    }
                }
                Message::Ping(_) | Message::Pong(_) => {}
                Message::Close(_) => return End::Lost,
            }
            tokio::task::yield_now().await;
        }
        End::Lost
    };
    let Signals { ready, closed } = &mut socket.signals;
    let mut sending = false;
    let send = async {
        let mut id = 0u64;
        loop {
            let (frame, mut fence) = tokio::select! {
                biased;
                reply = socket.replies.recv() => match reply {
                    Some(reply) => (text(reply), None),
                    None => return End::Invalid,
                },
                packet = owner.packet(ready, timings.age) => match packet {
                    Ok((bytes, fence)) => (Ok(Message::Binary(bytes)), Some(fence)),
                    Err(_) => return End::Invalid,
                },
                _ = tokio::time::sleep(timings.idle) => {
                    id = id.wrapping_add(1);
                    if owner.with_pair(|owner, _| owner.send(R::Ping { id })).is_err() {
                        return End::Lost;
                    }
                    continue;
                }
            };
            let Ok(frame) = frame else {
                return End::Invalid;
            };
            sending = true;
            tokio::select! {
                biased;
                // A partial frame cannot be taken back or resumed on the
                // surviving leg. Retire that transport too if interrupted.
                _ = async { fence.as_mut().unwrap().changed().await }, if fence.is_some() => return End::Lost,
                result = timeout(budget, sink.send(frame)) => match result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => return End::websocket(error),
                    Err(_) => return End::Lost,
                }
            }
            sending = false;
            tokio::task::yield_now().await;
        }
    };
    let reason = tokio::select! {
        biased;
        reason = closed => reason.unwrap_or(CloseReason::Revoked),
        end = receive => match end {
            End::Released => CloseReason::Released,
            End::Lost => {
                let _ = socket.lost();
                return;
            }
            End::Invalid => return,
        },
        end = send => {
            if matches!(end, End::Lost) {
                let _ = socket.lost();
            }
            return;
        }
    };
    // Never resume a partially written frame after a cut.
    if !sending && let Ok(frame) = text(R::PacketClosed { reason }) {
        let _ = timeout(budget, sink.send(frame)).await;
    }
}
