//! Packet transport over framed WebSocket or validated UDP. Each leg owns its proven HTTPS upgrade for
//! its entire lifetime. Only encrypted datagrams belong at this boundary.
use super::v2::PqDialer;
mod udp;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use shaman_identity::{IdentitySigner, SignContext};
use shaman_relay_protocol::v3::{
    Control, Disposition, Fingerprint, Frame, Leg, MAX_PACKET_LEN, Opening, OpeningError, Recovery,
    Refusal, RelayMessage as R, ServerMessage as S, Token,
};
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{Instant, timeout},
};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};
pub use udp::{FramedFallback, PacketCarrier, PacketPort};

type FallbackHandler = Arc<OnceLock<Box<dyn Fn(FramedFallback) + Send + Sync>>>;

type Ws = WebSocketStream<reqwest::Upgraded>;
type Result<T> = std::result::Result<T, Refusal>;
const CAPACITY: usize = 32;
type Packet = (Instant, Bytes);

#[derive(Clone, Copy)]
struct UdpTimings {
    interval: Duration,
    size_recheck: Duration,
}

pub struct PacketDialer<'a> {
    dialer: &'a PqDialer,
    address: &'a str,
    budget: Duration,
    age: Duration,
    recovery_grace: Duration,
    udp: UdpTimings,
}

impl<'a> PacketDialer<'a> {
    pub fn new(dialer: &'a PqDialer, address: &'a str, budget: Duration) -> Self {
        Self {
            dialer,
            address,
            budget,
            age: Duration::from_millis(250),
            recovery_grace: Duration::from_secs(15),
            // Each round trip consumes two of eight echo inputs per second.
            // Leave room for immediate grant validation and timer jitter.
            udp: UdpTimings {
                interval: Duration::from_millis(500),
                size_recheck: Duration::from_secs(2),
            },
        }
    }

    pub fn with_udp_check_interval(mut self, interval: Duration) -> Self {
        self.udp.interval = interval.clamp(Duration::from_millis(1), Duration::from_secs(1));
        self
    }

    pub fn with_udp_size_recheck(mut self, interval: Duration) -> Self {
        self.udp.size_recheck = interval;
        self
    }

    pub fn with_max_age(mut self, age: Duration) -> Self {
        self.age = age;
        self
    }

    pub fn with_recovery_grace(mut self, grace: Duration) -> Self {
        self.recovery_grace = grace;
        self
    }

    async fn open(&self, signer: &IdentitySigner, request: S) -> Result<(Connection, R)> {
        use crate::traversal::join_stage;

        if !crate::canonical_relay(self.address) {
            return Err(Refusal::Unexpected);
        }
        let context = match request {
            S::PacketAccept { .. }
            | S::PacketRecover {
                recovery: Recovery {
                    leg: Leg::Serving, ..
                },
            } => SignContext::inbound(),
            _ => SignContext::local(),
        }
        .with_budget(self.budget);
        join_stage("opening WebSocket");
        let mut ws = self
            .dialer
            .websocket(self.address, &signer.fingerprint(), self.budget)
            .await
            .map_err(|_| Refusal::Unavailable)?
            .socket;
        join_stage("WebSocket connected");
        let (opening, hello) = Opening::start(signer, self.address, true);
        write(&mut ws, &hello).await?;
        let challenge = read(&mut ws).await?;
        join_stage("challenge received");
        let (pending, proof) = opening
            .answer(&challenge, &context)
            .await
            .map_err(failure)?;
        write(&mut ws, &proof).await?;
        join_stage("proof sent");
        let control = pending.finish(&read(&mut ws).await?).map_err(failure)?;
        if !control.packets() {
            return Err(Refusal::Unavailable);
        }
        let mut connection = Connection { ws, control };
        connection.send(request).await?;
        join_stage("join requested");
        let reply = connection.read().await?;
        join_stage("join reply received");
        Ok((connection, reply))
    }

    pub async fn wait(&self, signer: &IdentitySigner) -> Result<PacketWait> {
        let (connection, R::PacketWaiting) = timeout(self.budget, self.open(signer, S::PacketWait))
            .await
            .map_err(|_| Refusal::Unavailable)??
        else {
            return Err(Refusal::Unexpected);
        };
        Ok(PacketWait(connection))
    }

    pub async fn join(&self, signer: &IdentitySigner, server: Fingerprint) -> Result<PacketLeg> {
        self.leg(signer, S::PacketJoin { server })
            .await
            .inspect(|_| crate::traversal::join_stage("packet join ready"))
            .inspect_err(|reason| {
                crate::traversal::join_stage("packet join failed");
                crate::traversal_event!(
                    "packet join failed server={} reason={reason:?}",
                    server.short_hex()
                );
            })
    }

    pub async fn accept(&self, signer: &IdentitySigner, join: Token<32>) -> Result<PacketLeg> {
        self.leg(signer, S::PacketAccept { join })
            .await
            .inspect_err(|reason| {
                crate::traversal_event!("server packet accept failed reason={reason:?}");
            })
    }

    /// Re-prove a lost leg on a fresh WebSocket using a raw recovery credential.
    #[cfg(feature = "test-support")]
    pub async fn recover_credential(
        &self,
        signer: &IdentitySigner,
        recovery: Recovery,
    ) -> Result<PacketLeg> {
        self.leg(signer, S::PacketRecover { recovery }).await
    }

    /// Consume a disconnected leg. The connection owner starts its other
    /// ways synchronously and can cancel this future if another wins.
    /// A new HTTPS upgrade checks the relay address again. Only the QUIC
    /// owner can validate the new end-to-end path, using probes on this
    /// candidate, never by carrying over the old queues or path verdict.
    pub async fn recover(
        &self,
        signer: &IdentitySigner,
        lost: PacketLeg,
        start_alternatives: impl FnOnce(),
        validate: impl AsyncFnOnce(&mut PacketLeg) -> Result<()>,
    ) -> Result<PacketLeg> {
        let mut candidate = self.reprove(signer, lost, start_alternatives).await?;
        let transport = candidate.tx.clone();
        tokio::select! {
            biased;
            _ = transport.closed() => return Err(Refusal::NotWaiting),
            result = timeout(self.budget, validate(&mut candidate)) => {
                result.map_err(|_| Refusal::Unavailable)??;
            }
        }
        if transport.is_closed() {
            return Err(Refusal::NotWaiting);
        }
        candidate.validating = false;
        Ok(candidate)
    }
    async fn reprove(
        &self,
        signer: &IdentitySigner,
        mut lost: PacketLeg,
        start_alternatives: impl FnOnce(),
    ) -> Result<PacketLeg> {
        if !lost.tx.is_closed() {
            return Err(Refusal::Unexpected);
        }
        let (result, ended) = (&mut lost.task).await.map_err(|_| Refusal::Unexpected)?;
        if result != Err(Refusal::Unavailable) {
            return Err(Refusal::NotWaiting);
        }
        start_alternatives();
        // Do not send even a spent credential to another relay or signer.
        if self.address != lost.address || signer.fingerprint() != lost.signer.fingerprint() {
            return Err(Refusal::Unexpected);
        }
        let deadline = ended + lost.recovery_grace;
        let recovery = lost.recovery;
        drop(lost);
        if Instant::now() >= deadline {
            return Err(Refusal::NotWaiting);
        }
        let candidate =
            tokio::time::timeout_at(deadline, self.leg(signer, S::PacketRecover { recovery }))
                .await
                .map_err(|_| Refusal::NotWaiting)??;
        // Tokio can poll a ready operation even at equality. Path validation
        // has its own budget after the ownership transfer.
        if Instant::now() >= deadline {
            return Err(Refusal::NotWaiting);
        }
        Ok(candidate)
    }

    async fn leg(&self, signer: &IdentitySigner, request: S) -> Result<PacketLeg> {
        timeout(self.budget, async {
            let (mut connection, reply) = self.open(signer, request).await?;
            let (recovery, validating) = match reply {
                R::PacketJoined { recovery } => (recovery, false),
                R::PacketRecovered { recovery } => (recovery, true),
                _ => return Err(Refusal::Unexpected),
            };
            connection
                .send(S::Offer {
                    formats: connection.control.formats(),
                })
                .await?;
            let (tx, outgoing) = mpsc::channel(CAPACITY);
            let (incoming, rx) = mpsc::channel(CAPACITY);
            let (stop, release) = oneshot::channel();
            let (selected, ready) = oneshot::channel();
            let terminated = Arc::new(AtomicBool::new(false));
            let (carrier, changes) = udp::channel(self.address);
            let on_fallback = FallbackHandler::default();
            let driver = Driver {
                on_fallback: on_fallback.clone(),
                viewers: carrier.viewers(),
                changes,
                udp: self.udp,
                terminated: terminated.clone(),
                connection,
                incoming,
                outgoing,
                release,
                age: self.age,
                budget: self.budget,
            };
            let task = tokio::spawn(async move { (driver.run(selected).await, Instant::now()) });
            let leg = PacketLeg {
                on_fallback,
                udp: self.udp,
                carrier,
                terminated,
                validating,
                signer: signer.clone(),
                dialer: self.dialer.clone(),
                address: self.address.to_owned(),
                recovery_grace: self.recovery_grace,
                recovery,
                tx,
                #[cfg(feature = "test-support")]
                on_rejected: None,
                rx,
                stop: Some(stop),
                task,
                age: self.age,
                budget: self.budget,
            };
            ready.await.map_err(|_| Refusal::Unavailable)?;
            Ok(leg)
        })
        .await
        .map_err(|_| Refusal::Unavailable)?
    }
}

fn failure(error: OpeningError) -> Refusal {
    match error {
        OpeningError::Refused(reason) => reason,
        OpeningError::Sign(_) => Refusal::Unavailable,
        OpeningError::Unexpected => Refusal::Unexpected,
    }
}

async fn read(ws: &mut Ws) -> Result<R> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => return R::decode(&text),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Binary(_))) => return Err(Refusal::Unexpected),
            _ => return Err(Refusal::Unavailable),
        }
    }
}

async fn write(ws: &mut Ws, message: &S) -> Result<()> {
    ws.send(Message::Text(message.encode()?.into()))
        .await
        .map_err(|_| Refusal::Unavailable)
}

struct Connection {
    ws: Ws,
    control: Control,
}

impl Connection {
    async fn send(&mut self, request: S) -> Result<()> {
        if self.control.server(&request)? != Disposition::Apply {
            return Err(Refusal::Unexpected);
        }
        write(&mut self.ws, &request).await
    }

    async fn read(&mut self) -> Result<R> {
        let reply = read(&mut self.ws).await?;
        if self.control.relay(&reply)? != Disposition::Apply {
            return Err(Refusal::Unexpected);
        }
        match reply {
            R::Refused { refusal, .. } => Err(refusal),
            R::PacketRefused { .. } => Err(Refusal::Unavailable),
            _ => Ok(reply),
        }
    }
}

pub struct PacketWait(Connection);
impl PacketWait {
    pub async fn reach(&mut self) -> Result<Token<32>> {
        match self.0.read().await? {
            R::PacketReach { join } => Ok(join),
            _ => Err(Refusal::Unexpected),
        }
    }
}

/// Lossy, bounded queues on both sides of the WebSocket. Neither a slow
/// consumer nor a full transmit queue can block a control reply.
pub struct PacketLeg {
    on_fallback: FallbackHandler,
    udp: UdpTimings,
    carrier: PacketCarrier,
    terminated: Arc<AtomicBool>,
    validating: bool,
    address: String,
    signer: IdentitySigner,
    dialer: PqDialer,
    recovery_grace: Duration,
    recovery: Recovery,
    tx: mpsc::Sender<Packet>,
    #[cfg(feature = "test-support")]
    on_rejected: Option<Arc<tokio::sync::Notify>>,
    rx: mpsc::Receiver<Packet>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<(Result<()>, Instant)>,
    age: Duration,
    budget: Duration,
}

#[cfg(feature = "test-support")]
pub struct HeldQueue {
    _slots: Vec<mpsc::OwnedPermit<Packet>>,
    on_rejected: Arc<tokio::sync::Notify>,
}

#[cfg(feature = "test-support")]
impl HeldQueue {
    pub async fn rejected(&self) {
        self.on_rejected.notified().await;
    }
}

impl PacketLeg {
    /// Register the owning scheduler's nonblocking notifier once per leg.
    pub fn on_framed_fallback(&mut self, notify: impl Fn(FramedFallback) + Send + Sync + 'static) {
        self.on_fallback.get_or_init(|| Box::new(notify));
    }

    /// Reserve the real transmit queue without sending artificial packets.
    #[cfg(feature = "test-support")]
    pub fn hold_transmit_queue(&mut self) -> HeldQueue {
        let on_rejected = Arc::new(tokio::sync::Notify::new());
        self.on_rejected = Some(on_rejected.clone());
        let slots = (0..CAPACITY)
            .map(|_| self.tx.clone().try_reserve_owned().unwrap())
            .collect();
        HeldQueue {
            _slots: slots,
            on_rejected,
        }
    }

    /// The proven relay for this lease, including after reproof.
    pub fn relay_address(&self) -> &str {
        &self.address
    }

    /// Independent control of this socket only. A recovered socket starts
    /// on WebSocket and has its own handle and fresh grant.
    pub fn carrier(&self) -> PacketCarrier {
        self.carrier.clone()
    }

    /// Re-prove only to the original relay, under the original identity.
    /// This is still a candidate. The packet adapter must exchange the
    /// exact previous lease and validate the new path before using it.
    pub async fn reprove(self) -> Result<Self> {
        let signer = self.signer.clone();
        let address = self.address.clone();
        let dialer = self.dialer.clone();
        PacketDialer::new(&dialer, &address, self.budget)
            .with_udp_check_interval(self.udp.interval)
            .with_udp_size_recheck(self.udp.size_recheck)
            .with_max_age(self.age)
            .with_recovery_grace(self.recovery_grace)
            .reprove(&signer, self, || {})
            .await
    }

    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    pub fn association(&self) -> (Token<32>, Leg, u64) {
        (
            self.recovery.association,
            self.recovery.leg,
            self.recovery.generation.get(),
        )
    }

    #[cfg(feature = "test-support")]
    pub fn recovery(&self) -> Recovery {
        self.recovery
    }

    /// A definitive close from the relay precludes recovering this lease.
    /// Transport EOF alone leaves the recovery credential usable.
    pub fn terminated(&self) -> bool {
        self.terminated.load(Ordering::Acquire)
    }

    #[cfg(feature = "test-support")]
    pub fn transport_abort_handle(&self) -> tokio::task::AbortHandle {
        self.task.abort_handle()
    }

    pub fn try_send(&self, bytes: &[u8]) -> bool {
        if !(1..=MAX_PACKET_LEN).contains(&bytes.len()) {
            return false;
        }
        let Ok(slot) = self.tx.try_reserve() else {
            #[cfg(feature = "test-support")]
            if let Some(on_rejected) = &self.on_rejected
                && !self.tx.is_closed()
            {
                on_rejected.notify_one();
            }
            return false;
        };
        slot.send((Instant::now(), Bytes::copy_from_slice(bytes)));
        true
    }

    pub async fn recv(&mut self) -> Option<Bytes> {
        while let Some((at, bytes)) = self.rx.recv().await {
            if self.rx.is_closed() {
                return None;
            }
            if at.elapsed() < self.age {
                return Some(bytes);
            }
        }
        None
    }

    /// The peer may see closure later than the endpoint requesting release.
    pub async fn closed(&self) {
        self.tx.closed().await;
    }

    pub async fn release(mut self) -> Result<()> {
        self.stop
            .take()
            .unwrap()
            .send(())
            .map_err(|_| Refusal::Unavailable)?;
        timeout(self.budget, &mut self.task)
            .await
            .map_err(|_| Refusal::Unavailable)?
            .map_err(|_| Refusal::Unavailable)?
            .0
    }
}

impl Drop for PacketLeg {
    fn drop(&mut self) {
        // Cancellation or a failed probe after replacement is an explicit
        // release. The driver bounds its final write and waits for no reply.
        if self.validating
            && let Some(stop) = self.stop.take()
        {
            self.rx.close();
            let _ = stop.send(());
        } else {
            self.task.abort();
        }
    }
}

struct Driver {
    on_fallback: FallbackHandler,
    viewers: tokio::sync::watch::Receiver<usize>,
    changes: udp::Changes,
    udp: UdpTimings,
    terminated: Arc<AtomicBool>,
    connection: Connection,
    incoming: mpsc::Sender<Packet>,
    outgoing: mpsc::Receiver<Packet>,
    release: oneshot::Receiver<()>,
    age: Duration,
    budget: Duration,
}

impl Driver {
    async fn run(self, selected: oneshot::Sender<()>) -> Result<()> {
        let Connection { ws, mut control } = self.connection;
        let (mut sink, mut source) = ws.split();
        let (replies, mut priority) = mpsc::channel(8);
        let (frames, mut websocket) = mpsc::channel(CAPACITY);
        let mut changes = self.changes;
        let mut viewers = self.viewers;
        let mut udp = udp::Path::default();
        let mut return_path = udp::ReturnPath::default();
        let mut negotiating = true;
        let mut refresh = tokio::time::interval(self.udp.interval);
        refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut outgoing = self.outgoing;
        let mut release = self.release;
        // Continue reading even while a write is blocked. A close cancels
        // that write and drops both queues. Never retry a partial frame.
        let read = async {
            let mut selected = Some(selected);
            let mut releasing = false;
            loop {
                if !releasing {
                    return_path.update(&udp, &mut control, &replies)?;
                }
                if !releasing
                    && udp.enabled()
                    && let Some(serial) = control.udp_rekey_due(udp.rekey_time())
                {
                    queue_control(&mut control, &replies, S::Rekey { serial })?;
                }
                let viewing = *viewers.borrow_and_update() != 0;
                enum Input {
                    WebSocket(Message),
                    Udp(Option<udp::Event>),
                    Outbound(Packet),
                }
                // Release and retirement preempt queued packets. Within the
                // data branch, poll both readers and the producer fairly.
                let input = tokio::select! {
                    biased;
                    _ = &mut release, if !releasing => {
                        releasing = true;
                        udp.clear();
                        queue_control(&mut control, &replies, S::PacketRelease)?;
                        continue;
                    }
                    Some(change) = changes.recv(), if !negotiating && !releasing => {
                        udp.replace(change, &mut control, &replies)?;
                        negotiating = true;
                        continue;
                    }
                    _ = std::future::ready(()), if udp.should_resume(viewing) && !negotiating && !releasing => {
                        udp.resume(&mut control, &replies)?;
                        negotiating = true;
                        continue;
                    }
                    Ok(()) = viewers.changed(), if udp.idle() && !releasing => continue,
                    _ = refresh.tick(), if udp.enabled() && !releasing => {
                        udp.check(&mut control, &replies, self.udp, viewing)?;
                        refresh.reset_after(udp.delay(self.udp.interval));
                        continue;
                    }
                    input = async {
                        tokio::select! {
                            packet = udp.recv(), if udp.receiving() && !releasing => Ok(Input::Udp(packet)),
                            Some(packet) = outgoing.recv(), if !releasing => Ok(Input::Outbound(packet)),
                            frame = source.next() => frame.ok_or(Refusal::Unavailable)?
                                .map(Input::WebSocket).map_err(transport_error),
                        }
                    } => input?,
                };
                let frame = match input {
                    Input::WebSocket(frame) => frame,
                    Input::Udp(None) => {
                        udp.retire(&mut control, &replies)?;
                        continue;
                    }
                    Input::Udp(Some(udp::Event::Resolved)) => {
                        refresh.reset();
                        udp.check(&mut control, &replies, self.udp, viewing)?;
                        continue;
                    }
                    Input::Udp(Some(udp::Event::Datagram(packet))) => {
                        let verified = udp.verified();
                        if let Some(bytes) = udp.receive(&mut control, packet) {
                            let _ = self.incoming.try_send((Instant::now(), bytes));
                        }
                        if !verified && udp.verified() {
                            refresh.reset();
                        }
                        tokio::task::yield_now().await;
                        continue;
                    }
                    Input::Outbound((at, bytes)) => {
                        if at.elapsed() < self.age && !udp.send(&mut control, &bytes) {
                            udp.traffic();
                            let _ = frames.try_send((at, bytes));
                        }
                        tokio::task::yield_now().await;
                        continue;
                    }
                };
                match frame {
                    Message::Text(text) => {
                        let reply = R::decode(&text)?;
                        if control.relay(&reply)? == Disposition::Ignore {
                            continue;
                        }
                        match reply {
                            R::Select {
                                selected: format, ..
                            } => {
                                negotiating = false;
                                crate::traversal_event!("relay negotiated UDP format={format:?}");
                                if format.is_none() {
                                    udp.clear();
                                }
                                if let Some(ready) = selected.take() {
                                    ready.send(()).map_err(|_| Refusal::Unavailable)?;
                                }
                            }
                            R::Withdraw { .. } => {
                                crate::traversal_event!("relay withdrew UDP");
                                udp.clear();
                            }
                            R::Credentials { grant } => {
                                udp.grant(grant, 3 * self.udp.interval);
                            }
                            R::Pong { id } => {
                                #[cfg(feature = "test-support")]
                                if let Some(port) = udp.framed_return_port(id) {
                                    port.framed_return_confirmed();
                                }
                                match return_path.pong(id) {
                                    Some(udp::ReturnRequest::Withdraw) => {
                                        negotiating = false;
                                        udp.acknowledge();
                                    }
                                    Some(udp::ReturnRequest::PreferFramed(Some(fallback)))
                                        if fallback.is_current() && udp.source_live() =>
                                    {
                                        if let Some(notify) = self.on_fallback.get() {
                                            notify(fallback);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            R::Ping { id } => {
                                queue_control(&mut control, &replies, S::Pong { id })?
                            }
                            R::PacketClosed { .. } => {
                                self.terminated.store(true, Ordering::Release);
                                return Ok(());
                            }
                            _ => return Err(Refusal::Unexpected),
                        }
                    }
                    Message::Binary(bytes) if !releasing => {
                        if !control.permits_binary(bytes.len()) {
                            return Err(Refusal::Unexpected);
                        }
                        udp.traffic();
                        if let Ok(slot) = self.incoming.try_reserve() {
                            slot.send((Instant::now(), Bytes::copy_from_slice(&bytes)));
                        }
                    }
                    // A proxy can close the transport without a relay cut.
                    Message::Close(_) => return Err(Refusal::Unavailable),
                    Message::Frame(_) => return Err(Refusal::Unexpected),
                    _ => {}
                }
                tokio::task::yield_now().await;
            }
        };
        let write = async {
            let mut released = false;
            loop {
                let frame = tokio::select! {
                    biased;
                    Some(message) = priority.recv() => {
                        released = matches!(message, S::PacketRelease);
                        Message::Text(message.encode()?.into())
                    }
                    Some((at, bytes)) = websocket.recv(), if !released => {
                        if at.elapsed() >= self.age {
                            continue;
                        }
                        Message::Binary(bytes)
                    }
                };
                timeout(self.budget, sink.send(frame))
                    .await
                    .map_err(|_| Refusal::Unavailable)?
                    .map_err(transport_error)?;
                if released && self.incoming.is_closed() {
                    return Ok(());
                }
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            biased;
            result = read => result,
            result = write => result,
        }
    }
}

fn transport_error(error: tokio_tungstenite::tungstenite::Error) -> Refusal {
    use tokio_tungstenite::tungstenite::{Error, error::ProtocolError};
    match error {
        Error::Io(_)
        | Error::ConnectionClosed
        | Error::Protocol(ProtocolError::ResetWithoutClosingHandshake) => Refusal::Unavailable,
        _ => Refusal::Unexpected,
    }
}

fn queue_control(control: &mut Control, queue: &mpsc::Sender<S>, message: S) -> Result<()> {
    if control.server(&message)? != Disposition::Apply {
        return Err(Refusal::Unexpected);
    }
    queue.try_send(message).map_err(|_| Refusal::Unexpected)
}
