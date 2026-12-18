//! One Server's connection to the Relay: agreeing a version, proving its
//! identity key, and then whatever it asks — to log in, to be forgotten, to
//! wait to be reached, to be joined to a Server that waits, to take up a join
//! asked of it, or to hear which other Logins stand under its Account.
//! Whatever it does on the strength of its Login is cut the
//! moment that Login stops standing.

use std::{
    future::Future,
    net::IpAddr,
    num::NonZeroU32,
    sync::{Arc, atomic::AtomicI64},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    extract::{
        ConnectInfo, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::HeaderMap,
    response::Response,
};
use futures_util::{Sink, SinkExt, Stream, StreamExt};

use shaman_relay_protocol::{self as protocol, Cap, MAX_MESSAGE_LEN, Refusal, Side, Version};
use tokio::sync::{mpsc, oneshot, watch};

use crate::{
    Clock, Peer,
    admission::{Admission, Checks, Verdicts},
    caps::{Idle, Joined, Logins, Place, ProofVerifier, RelayWorkloadCounters},
    connection_log::{ConnectionLog, Entry, Outcome, Party, Room},
    connection_v2,
    forwarded::{self, TrustedProxy},
    identity::{IdentityProvider, LoginRefusal},
    joiner::Joiner,
    listing,
    standing::{Cut, Held, Holdings, Released},
    store::{Parties, Store},
};

/// The most characters of the hostname a Server reports that the Relay keeps
/// as its Login's label.
const MAX_HOSTNAME_CHARS: usize = 255;

/// What every connection to the Relay shares.
pub(crate) struct Relay {
    /// The Relay's own canonical address, which every proof made for it
    /// names.
    pub(crate) public_address: String,
    /// How long a Server may take over each step of proving itself — saying
    /// hello, and answering the challenge — before the Relay stops waiting.
    pub(crate) greeting_timeout: Duration,
    /// How long a Server may take to take in what the Relay says to it
    /// before the Relay gives the connection up.
    pub(crate) send_timeout: Duration,
    /// How long a waiting Server may take to take up a join asked of it
    /// before the Relay gives the join up.
    pub(crate) join_timeout: Duration,
    pub(crate) packet_recovery_grace: Duration,
    /// How long the Relay lets a connection go without sending anything on
    /// it before it pings, so a reverse proxy that closes idle connections
    /// keeps it.
    pub(crate) keepalive: Duration,
    /// How long a Server holding no Login that stands may leave a connection
    /// idle — asking nothing, with no login under way on it — before the
    /// Relay lets it go.
    pub(crate) idle_timeout_without_login: Duration,
    /// The idle connections each Server holds, held to their caps.
    pub(crate) idle: Idle,
    /// How long a connection may go idle before it counts among its Server's
    /// idle connections: no longer than the greeting timeout.
    pub(crate) idle_grace: Duration,
    /// The logins under way, held to their cap, each Server's on one
    /// connection at a time.
    pub(crate) logins: Logins,
    /// The Servers waiting to be reached, and the joins asked of them, each
    /// handing on the connection it is taken up on.
    pub(crate) joiner: Joiner<Accepted>,
    pub(crate) packets: crate::packet::Shards,
    /// Held across each change to a Login or to the standing of its
    /// Account, and across each decision taken on the strength of a Login —
    /// to say it stands, to wait, or to ask or make a join — so none is taken
    /// across a change to a Login it rests on. It guards which asking of the
    /// admission rules last took effect for each identity.
    ///
    /// It is held across the reading or writing of the records each of those
    /// rests on, and across nothing else — never the network, nor the
    /// admission rules — because the reading and what is held or cut on its
    /// strength must be one step: a Login read as standing, and lapsed before
    /// what stands on it is held, would escape the cut. That costs no more
    /// than the store's one connection to its database already does, which
    /// takes its steps one at a time whoever asks, each waiting on SQLite's
    /// own locks no longer than the store's busy timeout.
    pub(crate) standing: tokio::sync::Mutex<Verdicts>,
    /// Everything standing on a Login, to be cut once it stops standing.
    pub(crate) holdings: Holdings,
    pub(crate) store: Store,
    pub(crate) provider: Arc<dyn IdentityProvider>,
    /// The rules the Relay admits by.
    pub(crate) admission: Admission,
    /// Numbers each asking of the rules as it begins.
    pub(crate) checks: Checks,
    /// How often the Relay checks its Accounts against its rules again.
    pub(crate) admission_interval: Duration,
    /// The Account, by its id, at which the Relay's next check of its
    /// Accounts against its rules begins: the first the check before could
    /// not tell about, or none.
    pub(crate) resume_at: AtomicI64,
    /// How long the rules may take to answer each asking.
    pub(crate) admission_timeout: Duration,
    /// How often the Relay tries again to record a lapse it found and could
    /// not record.
    pub(crate) lapse_retry_interval: Duration,
    /// How often the Relay asks again about each Account its rules could not
    /// tell about as it started.
    pub(crate) undecided_recheck_interval: Duration,
    /// Told each time the Relay finds a lapse it cannot record, so it tries
    /// again until it can.
    pub(crate) lapses_unrecorded: tokio::sync::Notify,
    /// How recently an Account must have been logged in as, where its
    /// operator requires a fresh login every so often.
    pub(crate) fresh_login_every: Option<Duration>,
    /// How many Logins may stand under each Account.
    pub(crate) logins_per_account: NonZeroU32,
    /// The connections joined for each Account, held to their cap.
    pub(crate) joined: Joined,
    /// Bounded post-upgrade identity proof verifier (`unstable-3`).
    pub(crate) verifier: ProofVerifier,
    /// Secret-free relay workload counters separated from endpoint signing.
    pub(crate) workload: Arc<RelayWorkloadCounters>,
    /// Configured outer HTTPS handshake cap and connection cap for reporting.
    pub(crate) handshakes_at_once: usize,
    pub(crate) connections_at_once: NonZeroU32,
    pub(crate) versions: Vec<Version>,
    pub(crate) clock: Clock,
    /// The reverse proxies whose word the Relay takes for the address a
    /// Server's connection comes from.
    pub(crate) trusted_proxies: Vec<TrustedProxy>,
    /// Where each connection the Relay joins is logged.
    pub(crate) connection_log: ConnectionLog,
    /// Turns true as the Relay stops, ending every connection.
    pub(crate) stopping: watch::Receiver<bool>,
    /// Held by whatever holds the Relay — its router, and every connection
    /// to it — so a stopping Relay can wait until the last of them is gone.
    pub(crate) _held: mpsc::Sender<()>,
}

/// The connection ended: the Server went away, or said something no
/// conversation could go on from.
pub(crate) struct Ended;

/// What hands the connection a Server took a join up on to the Server that
/// asked for the join.
pub(crate) type Taker = oneshot::Sender<Accepted>;

/// The connection a Server took a join up on, with the two Logins the join
/// is between and the Account they stood under as it did, and the join held
/// as standing on them.
pub(crate) struct Accepted {
    pub(crate) channel: Channel,
    pub(crate) parties: Parties,
    pub(crate) held: Held,
}

/// A join a Server took up, with what hands the connection it took it up on
/// to the Server that asked for it.
pub(crate) struct Handover {
    pub(crate) taker: Taker,
    pub(crate) parties: Parties,
    pub(crate) held: Held,
}

impl Relay {
    /// When an Account must have been logged in as since for its Logins to
    /// stand, where the Relay requires a fresh login every so often.
    pub(crate) fn fresh_since(&self) -> Option<SystemTime> {
        self.fresh_login_every
            .map(|every| self.clock.now().checked_sub(every).unwrap_or(UNIX_EPOCH))
    }

    /// Cuts, for `why`, everything standing on the Logins tied to `keys`, as
    /// they stood, while the standing lock is held, as `standing` shows: the
    /// joins asked between them, the joins carried, and the connections their
    /// Servers hold on the strength of them. Answers what it cut, to be waited
    /// on to let go.
    pub(crate) fn cut(&self, standing: &Verdicts, keys: &[Vec<u8>], why: Cut) -> Released {
        for key in keys {
            self.joiner.give_up_joins_of(key);
        }
        self.packets.cut(keys);
        self.holdings.cut(standing, keys, why)
    }

    /// Cuts, for `why`, everything standing on the Logins under the Account
    /// `account`, while the standing lock is held, as `standing` shows: the
    /// joins asked under it, the joins carried, and the connections its
    /// Servers hold on the strength of them — whether or not the Relay can
    /// read which Logins those are. Answers what it cut, to be waited on to
    /// let go.
    pub(crate) fn cut_account(&self, standing: &Verdicts, account: i64, why: Cut) -> Released {
        self.joiner.give_up_joins_under(account);
        self.packets.cut_account(account);
        self.holdings.cut_account(standing, account, why)
    }
}

pub(crate) async fn connect(
    State(relay): State<Arc<Relay>>,
    ConnectInfo(Peer { address, begun }): ConnectInfo<Peer>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let address = forwarded::network_address(address.ip(), &headers, &relay.trusted_proxies);
    let named = named_fingerprint(&headers);
    // What a Server sends and what it has yet to take in are both held to a
    // bound, so one that pings without reading, or sends without end, costs
    // the Relay no more than that.
    upgrade
        .write_buffer_size(0)
        .max_write_buffer_size(2 * MAX_MESSAGE_LEN)
        .max_message_size(MAX_MESSAGE_LEN)
        .max_frame_size(MAX_MESSAGE_LEN)
        .on_upgrade(move |socket| {
            // Its conversation begun, the connection is held to what the
            // conversation allows from here.
            begun.begin();
            async move {
                connection_v2::converse(socket, relay, address, named, Default::default()).await;
            }
        })
}

/// The fingerprint a Server named as it opened its connection, where it named
/// one, once, as text (ADR-0090).
pub(crate) fn named_fingerprint(headers: &HeaderMap) -> Option<String> {
    let mut named = headers.get_all(protocol::SERVER_FINGERPRINT_HEADER).iter();
    match (named.next(), named.next()) {
        (Some(fingerprint), None) => fingerprint.to_str().ok().map(str::to_owned),
        _ => None,
    }
}

/// What a join holds from just before it is asked until it ends, however it
/// ends: its place against its Account's cap of joined connections, and room
/// for its line in the connection log.
pub(crate) struct Reserved {
    pub(crate) place: Place,
    pub(crate) room: Room,
}

/// Carries the bytes of two joined connections between them, each binary
/// frame passed on as it came, until either side closes, says anything but
/// bytes, or does not take in what is carried to it within `send_timeout`,
/// or `cut` says a Login the join stands on no longer does; then closes
/// both, passing on what either still had queued as it takes that in, and
/// hands `entry`, the join's line in the connection log, to the log once the
/// Relay has let go of all the join carried. A side nothing has been carried
/// to for the keepalive interval is pinged meanwhile.
pub(crate) async fn carry<S: Socket>(
    joining: &mut Channel<S>,
    mut serving: Channel<S>,
    send_timeout: Duration,
    mut entry: Entry,
    cut: impl Future<Output = ()>,
) {
    {
        let keepalive = joining.keepalive;
        let (to_joining, from_joining) = (&mut joining.socket).split();
        let (to_serving, from_serving) = (&mut serving.socket).split();
        // Each way runs on its own, so neither side's backlog stalls what
        // the other sends.
        entry.outcome = tokio::select! {
            outcome = forward(from_joining, to_serving, send_timeout, keepalive, &entry.joining) => outcome,
            outcome = forward(from_serving, to_joining, send_timeout, keepalive, &entry.serving) => outcome,
            () = cut => Outcome::Cut,
        };
    }
    // A frame given up on as the join ended may yet go out as its connection
    // closes, counted the moment it does, so the join ends only once both
    // have closed.
    tokio::join!(
        joining.close(Some(&entry.serving)),
        serving.close(Some(&entry.joining))
    );
    drop(entry);
}

/// Passes each binary frame `from` carries on `to`, unread, until `from`
/// ends or says anything else, or `to` does not take one in within
/// `send_timeout`, telling `sender`, the Server `from` comes from, of each
/// frame as it is queued on `to` and as it is written out of it whole. Where
/// nothing has been passed on for `keepalive`, `to` is pinged, which is no
/// frame of the join's and counted for neither Server, so a reverse proxy
/// that closes idle connections keeps a join idle at either end; the ping is
/// held to `send_timeout` as a frame is.
async fn forward(
    mut from: impl Stream<Item = Result<Message, axum::Error>> + Unpin,
    mut to: impl Sink<Message> + Unpin,
    send_timeout: Duration,
    keepalive: Duration,
    sender: &Party,
) -> Outcome {
    let mut quiet = quiet_for(keepalive);
    loop {
        let message = tokio::select! {
            message = from.next() => message,
            _ = quiet.tick() => {
                let pinged =
                    tokio::time::timeout(send_timeout, to.send(Message::Ping(Default::default())));
                match pinged.await {
                    Ok(Ok(())) => (),
                    Ok(Err(_)) => return Outcome::Transport,
                    Err(_) => return Outcome::SendTimeout,
                }
                continue;
            }
        };
        let message = match message {
            Some(Ok(message)) => message,
            Some(Err(_)) => return Outcome::Transport,
            None => return Outcome::Closed,
        };
        match message {
            Message::Binary(bytes) => {
                let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                let deadline = tokio::time::Instant::now() + send_timeout;
                // Fed, and then ready for more: only then has the connection
                // itself queued the frame, whole, rather than whatever feeds
                // it holding it back.
                let queued = tokio::time::timeout_at(deadline, async {
                    to.feed(Message::Binary(bytes)).await?;
                    std::future::poll_fn(|context| to.poll_ready_unpin(context)).await
                });
                match queued.await {
                    Ok(Ok(())) => sender.queue(length),
                    Ok(Err(_)) => return Outcome::Transport,
                    Err(_) => return Outcome::SendTimeout,
                }
                match tokio::time::timeout_at(deadline, to.flush()).await {
                    Ok(Ok(())) => (),
                    Ok(Err(_)) => return Outcome::Transport,
                    Err(_) => return Outcome::SendTimeout,
                }
                sender.pass_on();
                quiet.reset();
            }
            Message::Ping(_) | Message::Pong(_) => {}
            Message::Text(_) => return Outcome::Protocol,
            Message::Close(_) => return Outcome::Closed,
        }
    }
}

/// Ticks once each `keepalive` from now on, each tick put off by however
/// long the one before was waited on, and by each [`tokio::time::Interval::reset`].
fn quiet_for(keepalive: Duration) -> tokio::time::Interval {
    let mut quiet = tokio::time::interval_at(tokio::time::Instant::now() + keepalive, keepalive);
    quiet.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    quiet
}

/// Returns once `held` has been cut, saying why, where the connection stands
/// on a Login; never, where it stands on none.
pub(crate) async fn cut(held: &mut Option<Held>) -> Cut {
    match held {
        Some(held) => held.cut().await,
        None => std::future::pending().await,
    }
}

pub(crate) const STOPPED_STANDING_V2: &str =
    "this server's login at this relay no longer stands; log in to it again";

pub(crate) fn refused_v2(
    refusal: Refusal,
    message: impl Into<String>,
) -> protocol::v3::RelayMessage {
    protocol::v3::RelayMessage::Refused {
        refusal,
        message: message.into(),
    }
}

pub(crate) fn login_refused_v2(refusal: LoginRefusal) -> protocol::v3::RelayMessage {
    match refusal {
        LoginRefusal::Denied => refused_v2(Refusal::LoginDenied, "the login was refused"),
        LoginRefusal::Expired => refused_v2(
            Refusal::LoginExpired,
            "nobody finished the login before it expired",
        ),
        LoginRefusal::Unavailable(reason) => {
            tracing::warn!("a login could not be made through the identity provider: {reason}");
            refused_v2(
                Refusal::LoginUnavailable,
                format!("the relay cannot log anyone in just now: {reason}"),
            )
        }
    }
}

pub(crate) fn login_needed_v2() -> protocol::v3::RelayMessage {
    refused_v2(
        Refusal::LoginNeeded,
        "this server holds no login at this relay that stands; log in to it",
    )
}

pub(crate) fn logins_capped_v2(
    provider: &str,
    username: &str,
    cap: NonZeroU32,
) -> protocol::v3::RelayMessage {
    refused_v2(
        Refusal::CapReached {
            cap: Cap::Logins,
            limit: u64::from(cap.get()),
        },
        format!(
            "this relay allows {cap} logins under each account, and {username} ({provider}) \
             holds them all; a server of theirs must forget its login, or this relay's \
             operator remove one or raise the cap, before another logs in"
        ),
    )
}

pub(crate) fn joins_capped_v2(cap: NonZeroU32) -> protocol::v3::RelayMessage {
    refused_v2(
        Refusal::CapReached {
            cap: Cap::JoinedConnections,
            limit: u64::from(cap.get()),
        },
        format!(
            "this relay joins up to {cap} connections at once for each account, and this \
             server's has that many; ask again once one ends, or ask this relay's operator to \
             raise the cap"
        ),
    )
}

pub(crate) fn not_admitted_v2(provider: &str, username: &str) -> protocol::v3::RelayMessage {
    refused_v2(
        Refusal::NotAdmitted,
        format!(
            "this relay's rules do not admit {username} ({provider}); only its operator can \
             change that"
        ),
    )
}

pub(crate) fn mismatch_v2(offered: &[Version], spoken: &[Version], behind: Side) -> String {
    let named = |versions: &[Version]| {
        versions
            .iter()
            .max()
            .map_or_else(|| "none".to_owned(), Version::to_string)
    };
    let (offered, spoken) = (named(offered), named(spoken));
    match behind {
        Side::Server => format!(
            "this relay speaks relay protocol {spoken} and the server {offered}: the server is \
             behind, so upgrade Shaman on it"
        ),
        Side::Relay => format!(
            "this relay speaks relay protocol {spoken} and the server {offered}: the relay is \
             behind, so its operator must upgrade it"
        ),
    }
}

/// The hostname a Server reported, as the label its Login keeps: what a
/// reader can see of it, within [`MAX_HOSTNAME_CHARS`].
pub(crate) fn label(hostname: &str) -> String {
    listing::without_controls(hostname, MAX_HOSTNAME_CHARS)
}

/// What a Server's connection runs over: its WebSocket, or in a test a
/// stand-in for one.
pub(crate) trait Socket:
    Stream<Item = Result<Message, axum::Error>> + Sink<Message, Error = axum::Error> + Unpin
{
}

impl<S> Socket for S where
    S: Stream<Item = Result<Message, axum::Error>> + Sink<Message, Error = axum::Error> + Unpin
{
}

/// A Server's WebSocket, carrying one JSON message to a text frame until it
/// carries a join.
pub(crate) struct Channel<S = WebSocket> {
    pub(crate) socket: S,
    /// How long the Server may take to take in what is sent it.
    send_timeout: Duration,
    /// How long the connection may go with nothing sent on it before the
    /// Relay pings while it waits to hear from the Server.
    keepalive: Duration,
    /// The network address the Server's connection comes from.
    address: IpAddr,
    /// Whether the Relay has closed the connection.
    closed: bool,
    pub(crate) control: Option<protocol::v3::Control>,
}

impl<S: Socket> Channel<S> {
    pub(crate) fn new(
        socket: S,
        send_timeout: Duration,
        keepalive: Duration,
        address: IpAddr,
    ) -> Self {
        Self {
            socket,
            send_timeout,
            keepalive,
            address,
            closed: false,
            control: None,
        }
    }

    pub(crate) fn address(&self) -> IpAddr {
        self.address
    }

    pub(crate) async fn send_v2(
        &mut self,
        message: &protocol::v3::RelayMessage,
    ) -> Result<(), Ended> {
        use protocol::v3::{Disposition, Frame};
        if let Some(control) = &mut self.control {
            match control.relay(message) {
                Ok(Disposition::Apply) => {}
                Ok(Disposition::Ignore) => return Ok(()),
                Err(_) => return Err(Ended),
            }
        }
        let text = message.encode().map_err(|_| Ended)?;
        self.deliver(Message::Text(text.into())).await
    }

    /// Sends `message` once whatever is queued ahead of it — answers to
    /// pings among them — has gone, so it fits however much was, all within
    /// the send timeout.
    async fn deliver(&mut self, message: Message) -> Result<(), Ended> {
        let delivered = tokio::time::timeout(self.send_timeout, async {
            SinkExt::flush(&mut self.socket).await?;
            self.socket.send(message).await
        });
        match delivered.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) | Err(_) => Err(Ended),
        }
    }

    /// Closes the connection once whatever is queued ahead of the close has
    /// gone, all within the send timeout, passing on whatever `sender`, the
    /// Server at the other end of a join, had queued on it the moment that
    /// goes. A frame cut off part-way reaches the Server as no frame at all,
    /// and is not passed on. A connection is closed once; closing it again
    /// does nothing.
    pub(crate) async fn close(&mut self, sender: Option<&Party>) {
        if std::mem::replace(&mut self.closed, true) {
            return;
        }
        let deadline = tokio::time::Instant::now() + self.send_timeout;
        let flushed = tokio::time::timeout_at(deadline, SinkExt::flush(&mut self.socket)).await;
        if matches!(flushed, Ok(Ok(()))) {
            if let Some(sender) = sender {
                sender.pass_on();
            }
            let _ = tokio::time::timeout_at(deadline, self.socket.send(Message::Close(None))).await;
        }
    }

    pub(crate) async fn refuse_v2<T>(
        &mut self,
        refusal: Refusal,
        message: impl Into<String>,
    ) -> Result<T, Ended> {
        self.send_v2(&refused_v2(refusal, message)).await?;
        Err(Ended)
    }

    pub(crate) async fn receive_v2(&mut self) -> Result<protocol::v3::ServerMessage, Ended> {
        let mut quiet = quiet_for(self.keepalive);
        loop {
            let frame = tokio::select! {
                frame = self.socket.next() => frame,
                _ = quiet.tick() => {
                    self.deliver(Message::Ping(Default::default())).await?;
                    continue;
                }
            };
            match frame {
                Some(Ok(Message::Text(text))) => {
                    return Ok(serde_json::from_str(text.as_str())
                        .unwrap_or(protocol::v3::ServerMessage::Unrecognized));
                }
                Some(Ok(Message::Binary(_))) => {
                    return Ok(protocol::v3::ServerMessage::Unrecognized);
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(_)) | Err(_)) | None => return Err(Ended),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        net::Ipv4Addr,
        pin::Pin,
        sync::Mutex,
        task::{Context, Poll, Waker},
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::*;
    use crate::store::{Account, Login};

    /// How long the Relay waits on a stand-in Server that takes nothing in.
    const SEND_TIMEOUT: Duration = Duration::from_secs(30);

    /// How long a join to a stand-in Server goes idle before the Relay pings
    /// it: longer than any of these tests waits.
    const KEEPALIVE: Duration = Duration::from_secs(60 * 60);

    /// What a stand-in for a Server's WebSocket has been sent: queued, as a
    /// WebSocket's own buffer holds it, until its Server takes it in.
    #[derive(Default)]
    struct Sent {
        taking_in: bool,
        queued: Vec<Message>,
        taken_in: Vec<Message>,
        waker: Option<Waker>,
    }

    /// A stand-in for a Server's WebSocket, on which what its Server says
    /// arrives from `said`.
    struct Stub {
        said: mpsc::UnboundedReceiver<Message>,
        sent: Arc<Mutex<Sent>>,
    }

    /// The Server at the far end of a [`Stub`].
    struct StubServer {
        says: mpsc::UnboundedSender<Message>,
        sent: Arc<Mutex<Sent>>,
    }

    impl StubServer {
        fn say(&self, bytes: &[u8]) {
            self.says
                .send(Message::Binary(bytes.to_vec().into()))
                .unwrap();
        }

        /// Takes in what it is sent, from here on.
        fn take_in(&self) {
            let mut sent = self.sent.lock().unwrap();
            sent.taking_in = true;
            if let Some(waker) = sent.waker.take() {
                waker.wake();
            }
        }

        /// Whether the last it took in was the Relay closing its connection.
        fn closed(&self) -> bool {
            matches!(
                self.sent.lock().unwrap().taken_in.last(),
                Some(Message::Close(_))
            )
        }

        /// The length of each frame it has taken in.
        fn frames(&self) -> Vec<usize> {
            let sent = self.sent.lock().unwrap();
            sent.taken_in
                .iter()
                .filter_map(|message| match message {
                    Message::Binary(bytes) => Some(bytes.len()),
                    _ => None,
                })
                .collect()
        }
    }

    impl Stream for Stub {
        type Item = Result<Message, axum::Error>;

        fn poll_next(
            mut self: Pin<&mut Self>,
            context: &mut Context<'_>,
        ) -> Poll<Option<Self::Item>> {
            self.said.poll_recv(context).map(|said| said.map(Ok))
        }
    }

    impl Sink<Message> for Stub {
        type Error = axum::Error;

        fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), Self::Error> {
            self.sent.lock().unwrap().queued.push(message);
            Ok(())
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            context: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            let mut sent = self.sent.lock().unwrap();
            if sent.taking_in {
                let queued = std::mem::take(&mut sent.queued);
                sent.taken_in.extend(queued);
                Poll::Ready(Ok(()))
            } else {
                sent.waker = Some(context.waker().clone());
                Poll::Pending
            }
        }

        fn poll_close(
            self: Pin<&mut Self>,
            context: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            self.poll_flush(context)
        }
    }

    /// A connection to a stand-in Server that takes nothing in until told
    /// to.
    fn stub() -> (Channel<Stub>, StubServer) {
        let (says, said) = mpsc::unbounded_channel();
        let sent = Arc::new(Mutex::new(Sent::default()));
        (
            Channel {
                socket: Stub {
                    said,
                    sent: sent.clone(),
                },
                send_timeout: SEND_TIMEOUT,
                keepalive: KEEPALIVE,
                address: Ipv4Addr::LOCALHOST.into(),
                closed: false,
                control: None,
            },
            StubServer { says, sent },
        )
    }

    /// Where a connection log writes, each line handed on as it is written.
    struct Lines(std::sync::mpsc::Sender<Vec<u8>>);

    impl std::io::Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let _ = self.0.send(bytes.to_vec());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A connection log, what it writes, and the time it reads.
    fn connection_log() -> (
        ConnectionLog,
        crate::connection_log::Writing,
        std::sync::mpsc::Receiver<Vec<u8>>,
        Arc<Mutex<SystemTime>>,
    ) {
        let (lines, written) = std::sync::mpsc::channel();
        let now = Arc::new(Mutex::new(UNIX_EPOCH));
        let clock = {
            let now = now.clone();
            Clock::from_fn(move || *now.lock().unwrap())
        };
        let (log, writing) = ConnectionLog::start(
            Arc::new(Mutex::new(Lines(lines))),
            Default::default(),
            4,
            clock,
        )
        .unwrap();
        (log, writing, written, now)
    }

    /// Two Logins under one Account, the laptop's joining the
    /// workstation's.
    fn parties() -> Parties {
        let login = |fingerprint: &str, hostname: &str| Login {
            account: 1,
            fingerprint: fingerprint.to_owned(),
            hostname: hostname.to_owned(),
            formed_at: UNIX_EPOCH,
        };
        Parties {
            account: Account {
                id: 1,
                provider: "scripted".to_owned(),
                subject: "17".to_owned(),
                username: "octo".to_owned(),
                lapsed: false,
            },
            joining: login("laptop-key", "laptop"),
            serving: login("workstation-key", "workstation"),
        }
    }

    /// The next line the log writes.
    fn logged(written: &std::sync::mpsc::Receiver<Vec<u8>>) -> serde_json::Value {
        let line = written
            .recv_timeout(Duration::from_secs(30))
            .expect("the join is logged");
        serde_json::from_slice(&line).unwrap()
    }

    fn bytes_sent(line: &serde_json::Value) -> (u64, u64) {
        (
            line["joining"]["bytes_sent"].as_u64().unwrap(),
            line["serving"]["bytes_sent"].as_u64().unwrap(),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn frames_passed_on_as_a_join_closes_are_counted_and_it_ends_once_they_have_gone() {
        let (log, _writing, written, now) = connection_log();
        let (mut joining, laptop) = stub();
        let (serving, workstation) = stub();
        laptop.say(&[1; 10]);
        workstation.say(&[2; 20]);
        let entry = log.begin(
            log.room().unwrap(),
            parties(),
            Ipv4Addr::LOCALHOST.into(),
            Ipv4Addr::LOCALHOST.into(),
        );
        let carrying = carry(
            &mut joining,
            serving,
            SEND_TIMEOUT,
            entry,
            std::future::pending(),
        );
        tokio::pin!(carrying);

        // Neither Server takes in what is carried to it, so the Relay gives
        // the join up and closes both sides.
        assert!(
            tokio::time::timeout(SEND_TIMEOUT * 3 / 2, &mut carrying)
                .await
                .is_err()
        );
        // Each takes in what was queued for it as its side closes.
        *now.lock().unwrap() = UNIX_EPOCH + Duration::from_secs(60);
        workstation.take_in();
        laptop.take_in();
        carrying.await;
        assert_eq!(
            (workstation.frames(), laptop.frames()),
            (vec![10], vec![20])
        );
        let line = logged(&written);
        assert_eq!(bytes_sent(&line), (10, 20));
        assert_eq!(line["end"], "1970-01-01T00:01:00.000Z");
    }

    #[tokio::test(start_paused = true)]
    async fn a_frame_passed_on_as_one_side_closes_is_counted_though_the_relay_stops_before_the_other_has()
     {
        let (log, _writing, written, _now) = connection_log();
        let (mut joining, laptop) = stub();
        let (serving, workstation) = stub();
        laptop.say(&[1; 10]);
        workstation.say(&[2; 20]);
        let entry = log.begin(
            log.room().unwrap(),
            parties(),
            Ipv4Addr::LOCALHOST.into(),
            Ipv4Addr::LOCALHOST.into(),
        );
        {
            let carrying = carry(
                &mut joining,
                serving,
                SEND_TIMEOUT,
                entry,
                std::future::pending(),
            );
            tokio::pin!(carrying);
            assert!(
                tokio::time::timeout(SEND_TIMEOUT * 3 / 2, &mut carrying)
                    .await
                    .is_err()
            );
            // The serving Server takes in the frame queued for it as its side
            // closes; the joining Server's side has yet to close when the
            // Relay stops, letting go of the join.
            workstation.take_in();
            assert!(
                tokio::time::timeout(SEND_TIMEOUT / 4, &mut carrying)
                    .await
                    .is_err()
            );
            assert_eq!(workstation.frames(), [10]);
        }
        assert_eq!(bytes_sent(&logged(&written)), (10, 0));
        assert!(laptop.frames().is_empty());
    }

    /// A join cut as a Login it stands on stops standing closes both sides
    /// at once, its line counting everything either passed on.
    #[tokio::test(start_paused = true)]
    async fn a_join_cut_closes_both_sides_at_once_counting_what_each_passed_on() {
        let (log, _writing, written, _now) = connection_log();
        let (mut joining, laptop) = stub();
        let (serving, workstation) = stub();
        laptop.take_in();
        workstation.take_in();
        let entry = log.begin(
            log.room().unwrap(),
            parties(),
            Ipv4Addr::LOCALHOST.into(),
            Ipv4Addr::LOCALHOST.into(),
        );
        let (cut, cut_off) = oneshot::channel::<()>();
        let carrying = carry(&mut joining, serving, SEND_TIMEOUT, entry, async {
            let _ = cut_off.await;
        });
        tokio::pin!(carrying);
        laptop.say(&[1; 10]);
        workstation.say(&[2; 20]);
        assert!(
            tokio::time::timeout(SEND_TIMEOUT / 4, &mut carrying)
                .await
                .is_err(),
            "the join is carried until it is cut"
        );

        cut.send(()).unwrap();
        tokio::time::timeout(Duration::from_millis(1), &mut carrying)
            .await
            .expect("a cut join ends at once");
        assert!(laptop.closed() && workstation.closed());
        assert_eq!(
            (workstation.frames(), laptop.frames()),
            (vec![10], vec![20])
        );
        assert_eq!(bytes_sent(&logged(&written)), (10, 20));
    }

    #[test]
    fn a_reported_hostname_is_kept_as_a_reader_can_see_it() {
        assert_eq!(label("  laptop\u{7}\n "), "laptop");
        assert_eq!(label(&"x".repeat(300)).chars().count(), MAX_HOSTNAME_CHARS);
    }

    #[test]
    fn a_mismatch_says_which_side_is_behind() {
        let behind_server = mismatch_v2(
            &[Version::Unstable(1)],
            &[Version::Unstable(2)],
            Side::Server,
        );
        assert!(
            behind_server.contains("the server is behind"),
            "{behind_server}"
        );
        assert!(behind_server.contains("unstable-1") && behind_server.contains("unstable-2"));
        let behind_relay = mismatch_v2(
            &[Version::Unstable(3)],
            &[Version::Unstable(2)],
            Side::Relay,
        );
        assert!(
            behind_relay.contains("the relay is behind"),
            "{behind_relay}"
        );
    }
}
