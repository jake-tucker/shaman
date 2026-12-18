//! Staged packet transport. Each leg owns its proven HTTPS upgrade for
//! its entire lifetime. Only encrypted datagrams belong at this boundary.
use super::v2::PqDialer;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use shaman_identity::{IdentitySigner, SignContext};
use shaman_relay_protocol::v3::{
    Control, Disposition, Fingerprint, Frame, MAX_PACKET_LEN, Opening, OpeningError, Recovery,
    Refusal, RelayMessage as R, ServerMessage as S, Token,
};
use std::{
    sync::{
        Arc,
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

type Ws = WebSocketStream<reqwest::Upgraded>;
type Result<T> = std::result::Result<T, Refusal>;
const CAPACITY: usize = 32;
type Packet = (Instant, Bytes);

pub struct PacketDialer<'a> {
    dialer: &'a PqDialer,
    address: &'a str,
    budget: Duration,
    age: Duration,
}

impl<'a> PacketDialer<'a> {
    pub fn new(dialer: &'a PqDialer, address: &'a str, budget: Duration) -> Self {
        Self {
            dialer,
            address,
            budget,
            age: Duration::from_millis(250),
        }
    }

    pub fn with_max_age(mut self, age: Duration) -> Self {
        self.age = age;
        self
    }

    async fn open(&self, signer: &IdentitySigner, request: S) -> Result<(Connection, R)> {
        if !crate::canonical_relay(self.address) {
            return Err(Refusal::Unexpected);
        }
        let context = match request {
            S::PacketAccept { .. }
            | S::PacketRecover {
                recovery:
                    Recovery {
                        leg: shaman_relay_protocol::v3::Leg::Serving,
                        ..
                    },
            } => SignContext::inbound(),
            _ => SignContext::local(),
        }
        .with_budget(self.budget);
        let mut ws = self
            .dialer
            .websocket(self.address, &signer.fingerprint(), self.budget)
            .await
            .map_err(|_| Refusal::Unavailable)?
            .socket;
        let (opening, hello) = Opening::start(signer, self.address, true);
        write(&mut ws, &hello).await?;
        let (pending, proof) = opening
            .answer(&read(&mut ws).await?, &context)
            .await
            .map_err(failure)?;
        write(&mut ws, &proof).await?;
        let control = pending.finish(&read(&mut ws).await?).map_err(failure)?;
        if !control.packets() {
            return Err(Refusal::Unavailable);
        }
        let mut connection = Connection { ws, control };
        connection.send(request).await?;
        let reply = connection.read().await?;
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
        self.leg(signer, S::PacketJoin { server }).await
    }

    pub async fn accept(&self, signer: &IdentitySigner, join: Token<32>) -> Result<PacketLeg> {
        self.leg(signer, S::PacketAccept { join }).await
    }

    /// Re-prove a lost leg on a fresh WebSocket. Control verifies the association,
    /// role, next generation and credential rotation before returning the leg.
    pub async fn recover(&self, signer: &IdentitySigner, recovery: Recovery) -> Result<PacketLeg> {
        self.leg(signer, S::PacketRecover { recovery }).await
    }

    async fn leg(&self, signer: &IdentitySigner, request: S) -> Result<PacketLeg> {
        timeout(self.budget, async {
            let (mut connection, R::PacketJoined { recovery } | R::PacketRecovered { recovery }) =
                self.open(signer, request).await?
            else {
                return Err(Refusal::Unexpected);
            };
            connection
                .send(S::Offer {
                    formats: Default::default(),
                })
                .await?;
            let (tx, outgoing) = mpsc::channel(CAPACITY);
            let (incoming, rx) = mpsc::channel(CAPACITY);
            let (stop, release) = oneshot::channel();
            let (selected, ready) = oneshot::channel();
            let terminated = Arc::new(AtomicBool::new(false));
            let driver = Driver {
                terminated: terminated.clone(),
                connection,
                incoming,
                outgoing,
                release,
                age: self.age,
                budget: self.budget,
            };
            let task = tokio::spawn(driver.run(selected));
            let leg = PacketLeg {
                terminated,
                recovery,
                tx,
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
    terminated: Arc<AtomicBool>,
    recovery: Recovery,
    tx: mpsc::Sender<Packet>,
    rx: mpsc::Receiver<Packet>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<Result<()>>,
    age: Duration,
    budget: Duration,
}

impl PacketLeg {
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
    }
}

impl Drop for PacketLeg {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Driver {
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
        let (replies, mut priority) = mpsc::channel(2);
        let mut outgoing = self.outgoing;
        let mut release = self.release;
        // Continue reading even while a write is blocked. A close cancels
        // that write and drops both queues. Never retry a partial frame.
        let read = async {
            let mut selected = Some(selected);
            let mut releasing = false;
            loop {
                let frame = tokio::select! {
                    biased;
                    _ = &mut release, if !releasing => {
                        releasing = true;
                        queue_control(&mut control, &replies, S::PacketRelease)?;
                        continue;
                    }
                    frame = source.next() => frame.and_then(|f| f.ok()).ok_or(Refusal::Unavailable)?,
                };
                match frame {
                    Message::Text(text) => {
                        let reply = R::decode(&text)?;
                        if control.relay(&reply)? == Disposition::Ignore {
                            continue;
                        }
                        match reply {
                            R::Select { selected: None, .. } => selected
                                .take()
                                .ok_or(Refusal::Unexpected)?
                                .send(())
                                .map_err(|_| Refusal::Unavailable)?,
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
                        if let Ok(slot) = self.incoming.try_reserve() {
                            slot.send((Instant::now(), Bytes::copy_from_slice(&bytes)));
                        }
                    }
                    Message::Close(_) | Message::Frame(_) => return Err(Refusal::Unavailable),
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
                    Some((at, bytes)) = outgoing.recv(), if !released => {
                        if at.elapsed() >= self.age {
                            continue;
                        }
                        Message::Binary(bytes)
                    }
                };
                timeout(self.budget, sink.send(frame))
                    .await
                    .map_err(|_| Refusal::Unavailable)?
                    .map_err(|_| Refusal::Unavailable)?;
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

fn queue_control(control: &mut Control, queue: &mpsc::Sender<S>, message: S) -> Result<()> {
    if control.server(&message)? != Disposition::Apply {
        return Err(Refusal::Unexpected);
    }
    queue.try_send(message).map_err(|_| Refusal::Unavailable)
}
