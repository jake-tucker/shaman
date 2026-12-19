//! Each socket has a single writer. Only the current pair can enqueue or
//! dequeue, and loss clears both queues before a replacement can take over.
use super::*;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use shaman_relay_protocol::v3::{CloseReason, PING_ALLOW_UDP, PING_PREFER_FRAMED};
use shaman_relay_protocol::v3::{Frame, PacketRefusal};
use std::collections::VecDeque;
use tokio::sync::{Notify, oneshot};
use tokio::time::timeout;

const CAPACITY: usize = 32;

pub(super) struct Queue {
    packets: VecDeque<(Instant, Bytes)>,
    ready: Arc<Notify>,
    closed: oneshot::Sender<CloseReason>,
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
        },
        Signals { ready, closed },
    )
}

impl Queue {
    pub(super) fn clear(&mut self) {
        self.packets.clear();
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
    // This writer delivers the opposite leg's traffic. Only count complete
    // writes on the current association, never queue drops or control frames.
    pub(super) fn delivered(&self, bytes: u64) {
        let Some(state) = self.state.upgrade() else {
            return;
        };
        let locked = state.lock().unwrap();
        let Some(join) = locked
            .accounts
            .get(&self.account)
            .and_then(|s| s.associations.get(&self.key))
        else {
            return;
        };
        if self.id == join.caller.id {
            join.entry.serving.forwarded(bytes);
        } else if self.id == join.server.id {
            join.entry.joining.forwarded(bytes);
        }
    }

    fn with_association<T>(
        &self,
        f: impl FnOnce(&mut Association, Option<Arc<udp::Gateway>>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        let state = self.state.upgrade().ok_or(Refusal::NotWaiting)?;
        let mut locked = state.lock().unwrap();
        let gateway = locked.udp.upgrade();
        let pair = locked
            .accounts
            .get_mut(&self.account)
            .and_then(|s| s.associations.get_mut(&self.key))
            .filter(|a| !a.expired(Instant::now()))
            .ok_or(Refusal::NotWaiting)?;
        let owner = pair.owner(self.leg);
        if owner.id != self.id || owner.lost.is_some() {
            return Err(Refusal::NotWaiting);
        }
        f(pair, gateway)
    }

    fn with_pair<T>(
        &self,
        f: impl FnOnce(&mut Endpoint, &mut Endpoint) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        self.with_association(|pair, _| {
            let (owner, peer) = match self.leg {
                Leg::Caller => (&mut pair.caller, &mut pair.server),
                Leg::Serving => (&mut pair.server, &mut pair.caller),
            };
            f(owner, peer)
        })
    }

    pub(super) fn websocket(&self, bytes: &[u8], relay: &Relay) -> Result<bool, Refusal> {
        let standing = relay.standing.try_lock().ok();
        self.with_association(|pair, gateway| {
            let udp = gateway.as_deref().zip(udp::now(relay)).filter(|_| {
                standing
                    .as_ref()
                    .is_some_and(|s| check_standing(relay, s, self.account).is_ok())
            });
            pair.forward(
                self.leg,
                Carrier::Websocket,
                bytes,
                udp.map(|(gateway, now)| (gateway, self.account, now)),
            )
        })
    }

    #[cfg(test)]
    pub(super) fn forward(&self, bytes: &[u8]) -> Result<bool, Refusal> {
        self.with_association(|pair, _| pair.forward(self.leg, Carrier::Websocket, bytes, None))
    }

    pub(super) fn take(&self, age: Duration) -> Result<Option<Bytes>, Refusal> {
        self.with_pair(|owner, _| {
            while let Some((arrival, bytes)) = owner.outbound.packets.pop_front() {
                if arrival.elapsed() < age {
                    return Ok(Some(bytes));
                }
            }
            Ok(None)
        })
    }
}

pub(crate) struct Timings {
    pub(crate) age: Duration,
    pub(crate) idle: Duration,
    pub(crate) udp_maintenance: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            age: Duration::from_millis(250),
            idle: Duration::from_secs(15),
            udp_maintenance: Duration::from_secs(1),
        }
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

pub(crate) async fn run(ws: &mut WebSocket, mut socket: Socket, relay: &Relay, timings: Timings) {
    if let Ok(recovery) = await_join(ws, &mut socket, relay).await {
        joined(ws.split(), socket, recovery, relay, timings).await;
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
    async fn control(&self, message: S, relay: &Relay) -> Result<(), End> {
        if matches!(message, S::PacketRelease) {
            return self.release();
        }
        // Negotiation is reliable control. A concurrent packet holding
        // standing must not look like a refusal to support the format.
        // Wait before taking the shard lock, then recheck the owner.
        let needs_grant = match &message {
            S::Offer { formats } => formats != &Default::default(),
            S::Rekey { .. } => true,
            _ => false,
        };
        let standing = if needs_grant {
            Some(relay.standing.lock().await)
        } else {
            None
        };
        self.with_association(|pair, gateway| {
            let owner = pair.owner(self.leg);
            let gateway = gateway.filter(|_| {
                standing
                    .as_ref()
                    .is_some_and(|s| check_standing(relay, s, self.account).is_ok())
            });
            if matches!(message, S::Offer { .. }) {
                owner
                    .control
                    .stage_udp(gateway.is_some() && relay.public_address.starts_with("https://"))?;
            }
            if owner.control.server(&message)? == Disposition::Ignore {
                return Ok(());
            }
            match message {
                S::Offer { formats } => {
                    owner.send(owner.control.selection(&formats))?;
                    if owner.control.selected().is_none() {
                        return Ok(());
                    }
                }
                S::Rekey { .. } => {}
                S::Withdraw { .. } => return Ok(()),
                S::Ping { id } => {
                    // Only ordered control changes the preference. Neither
                    // late framed data nor reordered UDP can reverse it.
                    match id {
                        PING_PREFER_FRAMED => owner.framed_return = true,
                        PING_ALLOW_UDP => owner.framed_return = false,
                        _ => {}
                    }
                    return owner.send(R::Pong { id });
                }
                S::Pong { .. } => return Ok(()),
                _ => return Err(Refusal::Unexpected),
            }
            match gateway.zip(udp::now(relay)) {
                Some((gateway, now)) => gateway.issue(owner, self.account, now),
                None => owner.send(R::Withdraw {
                    format: shaman_relay_protocol::v3::UDP_FORMAT,
                }),
            }
        })
        .map_err(|_| End::Invalid)
    }

    fn maintain(&self, relay: &Relay) -> Result<(), Refusal> {
        let Ok(standing) = relay.standing.try_lock() else {
            return Ok(());
        };
        self.with_association(|pair, gateway| {
            let owner = pair.owner(self.leg);
            let Some(format) = owner.control.selected() else {
                return Ok(());
            };
            let Some((gateway, now)) = gateway
                .zip(udp::now(relay))
                .filter(|_| check_standing(relay, &standing, self.account).is_ok())
            else {
                return owner.send(R::Withdraw { format });
            };
            if owner.control.udp_rekey_due(now).is_some() {
                gateway.issue(owner, self.account, now)?;
            } else if !gateway.routes.issued_to(&owner.control) {
                owner.send(R::Withdraw { format })?;
            }
            Ok(())
        })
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

    async fn packet(&self, ready: &Notify, age: Duration) -> Result<Message, Refusal> {
        loop {
            if let Some(bytes) = self.take(age)? {
                return Ok(Message::Binary(bytes));
            }
            ready.notified().await;
        }
    }
}

pub(super) async fn joined(
    (mut sink, mut source): (
        impl futures_util::Sink<Message, Error = axum::Error> + Unpin,
        impl futures_util::Stream<Item = Result<Message, axum::Error>> + Unpin,
    ),
    mut socket: Socket,
    recovery: Recovery,
    relay: &Relay,
    timings: Timings,
) {
    let budget = relay.send_timeout;
    let owner = socket.owner(recovery);
    let receive = async {
        let mut maintenance = tokio::time::interval(timings.udp_maintenance);
        maintenance.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let result = tokio::select! {
                result = source.next() => result,
                _ = maintenance.tick() => {
                    if owner.maintain(relay).is_err() { return End::Lost; }
                    continue;
                }
            };
            let Some(result) = result else {
                return End::Lost;
            };
            let frame = match result {
                Ok(frame) => frame,
                Err(error) => return End::websocket(error),
            };
            match frame {
                Message::Text(text) => {
                    let Ok(message) = S::decode(&text) else {
                        return End::Invalid;
                    };
                    if let Err(end) = owner.control(message, relay).await {
                        return end;
                    }
                }
                Message::Binary(bytes) => {
                    if owner.websocket(&bytes, relay).is_err() {
                        return End::Invalid;
                    }
                }
                Message::Ping(_) | Message::Pong(_) => {}
                Message::Close(_) => return End::Lost,
            }
            tokio::task::yield_now().await;
        }
    };
    let Signals { ready, closed } = &mut socket.signals;
    let mut sending = false;
    let send = async {
        let mut id = 0u64;
        loop {
            let frame = tokio::select! {
                biased;
                reply = socket.replies.recv() => match reply {
                    Some(reply) => text(reply),
                    None => return End::Invalid,
                },
                packet = owner.packet(ready, timings.age) => packet,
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
            let forwarded = match &frame {
                Message::Binary(bytes) => Some(bytes.len() as u64),
                _ => None,
            };
            sending = true;
            match timeout(budget, sink.send(frame)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => return End::websocket(error),
                Err(_) => return End::Lost,
            }
            sending = false;
            if let Some(bytes) = forwarded {
                owner.delivered(bytes);
            }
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

impl Association {
    // Both readers feed the same bounded queue. UDP writes happen inline
    // under the owner lock, so no ciphertext survives a control transition.
    pub(super) fn forward(
        &mut self,
        leg: Leg,
        carrier: Carrier,
        bytes: &[u8],
        udp: Option<(&udp::Gateway, i64, u64)>,
    ) -> Result<bool, Refusal> {
        let (owner, peer, sender) = match leg {
            Leg::Caller => (&self.caller, &mut self.server, &mut self.entry.joining),
            Leg::Serving => (&self.server, &mut self.caller, &mut self.entry.serving),
        };
        if !owner.control.permits_binary(bytes.len()) {
            return Err(Refusal::Unexpected);
        }
        sender.carrier(carrier);
        if peer.lost.is_some() {
            return Ok(false);
        }
        if let Some((gateway, account, now)) = udp
            && !peer.framed_return
        {
            let sent = gateway.send(&mut peer.control, bytes, now);
            // Even a failed write spends a nonce.
            gateway.rotate_if_due(peer, account, now);
            if sent.is_some() {
                sender.forwarded(bytes.len() as u64);
                return Ok(true);
            }
        }
        let queue = &mut peer.outbound;
        if queue.packets.len() == CAPACITY {
            return Ok(false);
        }
        queue
            .packets
            .push_back((Instant::now(), Bytes::copy_from_slice(bytes)));
        queue.ready.notify_one();
        Ok(true)
    }
}
