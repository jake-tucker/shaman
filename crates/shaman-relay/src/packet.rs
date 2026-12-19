//! Packet admission for proven connections.
//! Take standing across the store snapshot and commit, then the in-memory
//! lock only for synchronous work. Socket drops and timers need only the
//! latter, so always look up the exact owner again after a database read.

use crate::{
    JOINS_ASKED_PER_SERVER, WAITING_CONNECTIONS_PER_SERVER,
    admission::Verdicts,
    caps::{ActiveJoinGuard, Place},
    connection::{Accepted, Relay, Reserved},
    connection_log::{Carrier, Entry, Kind, Outcome},
    joiner::PacketRequest,
    standing::Held,
    store::{LoginTime, Parties},
};
use shaman_relay_protocol::{
    Cap,
    v3::{
        Control, Disposition, Fingerprint, Leg, Recovery, Refusal, RelayMessage as R,
        ServerMessage as S, Token,
    },
};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex, Weak, atomic::Ordering},
    time::Duration,
};
use tokio::{sync::mpsc, time::Instant};

pub(crate) mod pump;
#[cfg(test)]
mod tests;
pub(crate) mod udp;

/// Local serving choice, never inferred from a routing header or label.
/// The wire carries no phone attestation. A phone is caller-only.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Serving,
    #[cfg(test)]
    CallerOnly,
}

#[cfg(test)]
pub(crate) struct OpeningSocket<'a> {
    relay: &'a Relay,
    address: IpAddr,
    hint: i64,
    challenge: shaman_relay_protocol::v3::Challenge,
}

pub(crate) struct Proven<'a> {
    relay: &'a Relay,
    address: IpAddr,
    account: i64,
    role: Role,
    held: Held,
    identity: Fingerprint,
    control: Control,
}

#[cfg(test)]
impl Relay {
    pub(crate) fn packet_challenge(
        &self,
        address: IpAddr,
        hint: i64,
        header: Option<&str>,
        hello: &S,
    ) -> Result<(OpeningSocket<'_>, R), Refusal> {
        let (challenge, reply) =
            shaman_relay_protocol::v3::Challenge::issue(&self.public_address, header, hello, true)?;
        Ok((
            OpeningSocket {
                relay: self,
                address,
                hint,
                challenge,
            },
            reply,
        ))
    }
}

#[cfg(test)]
impl<'a> OpeningSocket<'a> {
    pub(crate) async fn prove(self, proof: S, role: Role) -> Result<(Proven<'a>, R), Refusal> {
        let relay = self.relay;
        let verified = relay
            .verifier
            .verify_v3(self.challenge, proof, relay.greeting_timeout)
            .await?;
        let identity = verified.identity().fingerprint();
        let standing = relay.standing.lock().await;
        let (account, label) = relay
            .store
            .standing_by_fingerprint(&identity, relay.fresh_since())
            .await
            .map_err(|_| Refusal::Unavailable)?
            .ok_or(Refusal::LoginNeeded)?;
        if account != self.hint {
            return Err(Refusal::Unavailable);
        }
        check_standing(relay, &standing, account)?;
        let held = relay
            .holdings
            .hold(&standing, vec![identity.as_bytes().to_vec()], account);
        let (control, reply) = verified.proven(Some(label));
        Ok((
            Proven {
                relay,
                address: self.address,
                account,
                role,
                held,
                identity,
                control,
            },
            reply,
        ))
    }
}

#[derive(Default)]
pub(crate) struct Shards(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    udp: Weak<udp::Gateway>,
    advertised: Option<String>,
    next: u64,
    recoveries: u64,
    accounts: HashMap<i64, Shard>,
}

#[derive(Default)]
struct Shard {
    waits: Vec<Wait>,
    pending: HashMap<[u8; 32], Pending>,
    associations: HashMap<[u8; 32], Association>,
}

struct Wait {
    endpoint: Endpoint,
    acknowledged: bool,
}

struct Endpoint {
    framed_return: bool,
    address: IpAddr,
    id: u64,
    identity: Fingerprint,
    control: Control,
    replies: mpsc::Sender<R>,
    lost: Option<Expiry>,
    outbound: pump::Queue,
}

/// One socket, including while the caller waits for acceptance. Dropping
/// this lease cancels its work. Never keep a relay alive across shutdown.
pub(crate) struct Socket {
    state: Weak<Mutex<State>>,
    account: i64,
    id: u64,
    replies: mpsc::Receiver<R>,
    signals: pump::Signals,
    recovery_grace: Duration,
}

impl Socket {
    pub(crate) async fn next(&mut self) -> Option<R> {
        loop {
            let reply = self.replies.recv().await?;
            let state = self.state.upgrade()?;
            let locked = state.lock().unwrap();
            let shard = locked.accounts.get(&self.account)?;
            if self.replies.is_closed() {
                return None;
            }
            // A caller can go away while its reach is queued on a wait
            // which stays up for other callers.
            if let R::PacketReach { join } = reply
                && !shard
                    .pending
                    .get(&join.0)
                    .is_some_and(|p| p.wait == self.id && Instant::now() < p.expiry.deadline)
            {
                continue;
            }
            return Some(reply);
        }
    }

    /// Called only after the transport has written PacketWaiting.
    pub(crate) fn acknowledged(&self) -> Result<(), Refusal> {
        let state = self.state.upgrade().ok_or(Refusal::NotWaiting)?;
        let mut locked = state.lock().unwrap();
        let wait = locked
            .accounts
            .get_mut(&self.account)
            .and_then(|shard| shard.waits.iter_mut().find(|w| w.endpoint.id == self.id))
            .ok_or(Refusal::NotWaiting)?;
        if wait.acknowledged || !self.replies.is_empty() {
            return Err(Refusal::Unexpected);
        }
        wait.acknowledged = true;
        Ok(())
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        if let Some(state) = self.state.upgrade() {
            state
                .lock()
                .unwrap()
                .edit(self.account, |shard| shard.disconnect(self.id));
        }
    }
}

impl State {
    fn edit<T>(&mut self, account: i64, edit: impl FnOnce(&mut Shard) -> T) -> T {
        let shard = self.accounts.entry(account).or_default();
        let result = edit(shard);
        if shard.empty() {
            self.accounts.remove(&account);
        }
        result
    }
}

impl Shards {
    pub(crate) fn shutdown(&self) {
        self.0.lock().unwrap().accounts.clear();
    }

    pub(crate) fn cut(&self, keys: &[Vec<u8>]) {
        self.0.lock().unwrap().accounts.retain(|_, shard| {
            shard.cut(|fp| keys.iter().any(|key| key == fp.as_bytes()));
            !shard.empty()
        });
    }

    pub(crate) fn cut_account(&self, account: i64) {
        self.0
            .lock()
            .unwrap()
            .edit(account, |shard| shard.cut(|_| true));
    }
}

impl Shard {
    fn empty(&self) -> bool {
        self.waits.is_empty() && self.pending.is_empty() && self.associations.is_empty()
    }

    fn cut(&mut self, removed: impl Fn(Fingerprint) -> bool) {
        self.waits.retain(|wait| !removed(wait.endpoint.identity));
        let keep = |pair: Pair| !removed(pair.caller) && !removed(pair.server);
        self.pending.retain(|_, p| keep(p.pair));
        self.associations
            .retain(|_, a| a.retain(keep(a.pair), Outcome::Cut));
    }

    fn disconnect(&mut self, id: u64) {
        self.waits.retain(|wait| wait.endpoint.id != id);
        self.pending
            .retain(|_, p| p.wait != id && p.caller.id != id);
        self.associations
            .retain(|_, a| a.retain(a.caller.id != id && a.server.id != id, Outcome::Closed));
    }

    fn wait(&mut self, mut endpoint: Endpoint) -> Result<(), Refusal> {
        endpoint.send(R::PacketWaiting)?;
        let mut existing = self
            .waits
            .iter()
            .filter(|wait| wait.endpoint.identity == endpoint.identity);
        if let Some(first) = existing.next()
            && existing.count() + 1 >= WAITING_CONNECTIONS_PER_SERVER
        {
            self.disconnect(first.endpoint.id);
        }
        self.waits.push(Wait {
            endpoint,
            acknowledged: false,
        });
        Ok(())
    }
}

impl Endpoint {
    fn send(&mut self, reply: R) -> Result<(), Refusal> {
        if self.control.relay(&reply)? != Disposition::Apply {
            return Err(Refusal::Unexpected);
        }
        self.replies
            .try_send(reply)
            .map_err(|_| Refusal::Unavailable)
    }
}

fn check_standing(relay: &Relay, standing: &Verdicts, account: i64) -> Result<(), Refusal> {
    if *relay.stopping.borrow() || standing.undecided(account) {
        return Err(Refusal::Unavailable);
    }
    if standing.has_lapsed(account) {
        return Err(Refusal::LoginNeeded);
    }
    Ok(())
}

enum Request<T> {
    Wait,
    Join(Fingerprint),
    Accept(Token<32>, T),
    Recover(Recovery),
}

impl<'a> Proven<'a> {
    pub(crate) fn new(
        relay: &'a Relay,
        address: IpAddr,
        held: Held,
        identity: Fingerprint,
        control: Control,
    ) -> Self {
        Self {
            relay,
            address,
            account: held.account,
            held,
            identity,
            control,
            role: Role::Serving,
        }
    }
    #[cfg(test)]
    pub(crate) async fn request(mut self, message: S) -> Result<Socket, Refusal> {
        if self.control.server(&message)? != Disposition::Apply {
            return Err(Refusal::Unexpected);
        }
        self.admit(message).await
    }

    /// The socket observer has already accepted this request.
    pub(crate) async fn admit(self, message: S) -> Result<Socket, Refusal> {
        let relay = self.relay;
        let standing = relay.standing.lock().await;
        check_standing(relay, &standing, self.account)?;
        if self.held.is_cut() {
            return Err(Refusal::LoginNeeded);
        }
        let (request, login) = self.check_target(&standing, message).await?;
        self.register(&standing, request, login)
    }

    async fn check_target(
        &self,
        standing: &Verdicts,
        message: S,
    ) -> Result<(Request<Box<Parties>>, Option<LoginTime>), Refusal> {
        let relay = self.relay;
        let (request, pair) = match message {
            S::PacketWait if self.role == Role::Serving => {
                if relay
                    .store
                    .account_of_fingerprint(&self.identity, relay.fresh_since())
                    .await
                    .map_err(|_| Refusal::Unavailable)?
                    != Some(self.account)
                {
                    return Err(Refusal::LoginNeeded);
                }
                return Ok((Request::Wait, None));
            }
            S::PacketJoin { server } => (
                Request::Join(server),
                Pair {
                    caller: self.identity,
                    server,
                },
            ),
            S::PacketAccept { join } if self.role == Role::Serving => {
                let state = relay.packets.0.lock().unwrap();
                let shard = state
                    .accounts
                    .get(&self.account)
                    .ok_or(Refusal::NotWaiting)?;
                (
                    Request::Accept(join, ()),
                    shard
                        .pending
                        .get(&join.0)
                        .filter(|p| p.pair.server == self.identity)
                        .ok_or(Refusal::NotWaiting)?
                        .pair,
                )
            }
            S::PacketRecover { recovery }
                if recovery.leg == Leg::Caller || self.role == Role::Serving =>
            {
                let state = relay.packets.0.lock().unwrap();
                let shard = state
                    .accounts
                    .get(&self.account)
                    .ok_or(Refusal::NotWaiting)?;
                let pair = shard
                    .associations
                    .get(&recovery.association.0)
                    .ok_or(Refusal::NotWaiting)?
                    .pair;
                let expected = match recovery.leg {
                    Leg::Caller => pair.caller,
                    Leg::Serving => pair.server,
                };
                if self.identity != expected {
                    return Err(Refusal::NotWaiting);
                }
                (Request::Recover(recovery), pair)
            }
            _ => return Err(Refusal::Unexpected),
        };
        let fresh_since = relay.fresh_since();
        let Some((parties, login)) = relay
            .store
            .standing_pair(&pair.caller, &pair.server, self.account, fresh_since)
            .await
            .map_err(|_| Refusal::Unavailable)?
        else {
            // Removal can already be durable before the operator's cut
            // reaches us. Retire the pair now, including any lost owner.
            relay.packets.0.lock().unwrap().edit(self.account, |shard| {
                shard.pending.retain(|_, p| p.pair != pair);
                shard
                    .associations
                    .retain(|_, a| a.retain(a.pair != pair, Outcome::Cut));
            });
            if let Request::Join(server) = request {
                // Only diagnose a refused join here. A later lookup must
                // never turn a failed transaction into an admission.
                let caller = relay
                    .store
                    .account_of_fingerprint(&self.identity, fresh_since)
                    .await
                    .map_err(|_| Refusal::Unavailable)?;
                if caller != Some(self.account) {
                    return Err(Refusal::LoginNeeded);
                }
                let target = relay
                    .store
                    .account_of_fingerprint(&server, fresh_since)
                    .await
                    .map_err(|_| Refusal::Unavailable)?
                    .filter(|id| !standing.has_lapsed(*id))
                    .ok_or(Refusal::UnknownServer)?;
                if standing.undecided(target) || target == self.account {
                    return Err(Refusal::Unavailable);
                }
                return Err(Refusal::DifferentAccounts);
            }
            return Err(Refusal::NotWaiting);
        };
        let request = match request {
            Request::Accept(join, ()) => Request::Accept(join, Box::new(parties)),
            Request::Join(server) => Request::Join(server),
            Request::Recover(claim) => Request::Recover(claim),
            Request::Wait => unreachable!(),
        };
        Ok((request, Some(login)))
    }

    fn register(
        self,
        standing: &Verdicts,
        request: Request<Box<Parties>>,
        login: Option<LoginTime>,
    ) -> Result<Socket, Refusal> {
        let relay = self.relay;
        let (tx, replies) = mpsc::channel(JOINS_ASKED_PER_SERVER + 1);
        let state = Arc::downgrade(&relay.packets.0);
        let mut locked = relay.packets.0.lock().unwrap();
        check_standing(relay, standing, self.account)?;
        // Standing serializes cuts across the snapshot and commit, but time
        // can still advance during the read or while waiting for the shard.
        if login.is_some_and(|time| time.is_due(relay.fresh_since())) {
            locked.accounts.remove(&self.account);
            return Err(Refusal::NotWaiting);
        }
        let id = locked.next;
        // A delayed socket drop must never identify a newer owner.
        locked.next = id.checked_add(1).ok_or(Refusal::Unavailable)?;
        let (outbound, signals) = pump::queue();
        let endpoint = Endpoint {
            framed_return: false,
            outbound,
            address: self.address,
            id,
            identity: self.identity,
            control: self.control,
            replies: tx,
            lost: None,
        };
        let account = self.account;
        let recovering = matches!(request, Request::Recover(_));
        locked.edit(account, |shard| match request {
            Request::Wait => shard.wait(endpoint),
            Request::Join(server) => shard.ask(relay, standing, account, endpoint, server),
            Request::Accept(join, parties) => shard.accept(relay, join, endpoint, *parties),
            Request::Recover(recovery) => shard.recover(recovery, endpoint),
        })?;
        if recovering {
            locked.recoveries = locked.recoveries.saturating_add(1);
        }
        Ok(Socket {
            signals,
            state,
            account,
            id,
            replies,
            recovery_grace: relay.packet_recovery_grace,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Pair {
    caller: Fingerprint,
    server: Fingerprint,
}

struct Pending {
    pair: Pair,
    wait: u64,
    caller: Endpoint,
    reserved: Reserved,
    _destination: PacketRequest<Accepted>,
    expiry: Expiry,
    workload: Arc<crate::caps::RelayWorkloadCounters>,
}

struct Association {
    pair: Pair,
    caller: Endpoint,
    server: Endpoint,
    _place: Place,
    entry: Entry,
    _active: ActiveJoinGuard,
}

/// Dropping a reservation cancels its timer. A timer already awake
/// rechecks the pending socket or the current owners' deadlines.
struct Expiry {
    deadline: Instant,
    task: tokio::task::JoinHandle<()>,
}

impl Expiry {
    fn pending(state: Weak<Mutex<State>>, account: i64, id: u64, timeout: Duration) -> Self {
        Self::schedule(state, account, Instant::now() + timeout, move |shard| {
            shard.pending.retain(|_, p| {
                if p.caller.id != id {
                    return true;
                }
                p.workload.joins_timed_out.fetch_add(1, Ordering::Relaxed);
                false
            });
        })
    }

    fn lost(state: Weak<Mutex<State>>, account: i64, deadline: Instant) -> Self {
        Self::schedule(state, account, deadline, |shard| {
            let now = Instant::now();
            shard
                .associations
                .retain(|_, a| a.retain(!a.expired(now), Outcome::RecoveryExpired));
        })
    }

    fn schedule(
        state: Weak<Mutex<State>>,
        account: i64,
        deadline: Instant,
        expire: impl FnOnce(&mut Shard) + Send + 'static,
    ) -> Self {
        let task = tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            if let Some(state) = state.upgrade() {
                state.lock().unwrap().edit(account, expire);
            }
        });
        Self { deadline, task }
    }
}

impl Drop for Expiry {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Shard {
    fn ask(
        &mut self,
        relay: &Relay,
        standing: &Verdicts,
        account: i64,
        mut caller: Endpoint,
        server: Fingerprint,
    ) -> Result<(), Refusal> {
        let wait = self
            .waits
            .iter_mut()
            .rev()
            .filter(|w| w.acknowledged)
            .map(|w| &mut w.endpoint)
            .find(|w| w.identity == server && w.replies.capacity() > 0)
            .ok_or_else(|| {
                relay
                    .workload
                    .joins_not_waiting
                    .fetch_add(1, Ordering::Relaxed);
                Refusal::NotWaiting
            })?;
        let place = relay.joined.take(standing, account).ok_or_else(|| {
            relay
                .workload
                .joins_account_capped
                .fetch_add(1, Ordering::Relaxed);
            Refusal::CapReached {
                cap: Cap::JoinedConnections,
                limit: relay.joined.limit().get().into(),
            }
        })?;
        let room = relay.connection_log.room().ok_or(Refusal::Unavailable)?;
        let destination = relay
            .joiner
            .reserve_packet(server.as_bytes())
            .ok_or_else(|| {
                relay
                    .workload
                    .joins_busy_destination
                    .fetch_add(1, Ordering::Relaxed);
                Refusal::NotWaiting
            })?;
        let reach = caller.control.reach(&wait.control)?;
        let R::PacketReach { join } = reach else {
            unreachable!()
        };
        if self.pending.contains_key(&join.0) {
            return Err(Refusal::Unavailable);
        }
        let expiry = Expiry::pending(
            Arc::downgrade(&relay.packets.0),
            account,
            caller.id,
            relay.join_timeout,
        );
        wait.send(reach)?;
        self.pending.insert(
            join.0,
            Pending {
                pair: Pair {
                    caller: caller.identity,
                    server,
                },
                wait: wait.id,
                caller,
                reserved: Reserved { place, room },
                _destination: destination,
                workload: relay.workload.clone(),
                expiry,
            },
        );
        Ok(())
    }

    fn accept(
        &mut self,
        relay: &Relay,
        join: Token<32>,
        mut server: Endpoint,
        parties: Parties,
    ) -> Result<(), Refusal> {
        let mut pending = self.pending.remove(&join.0).ok_or(Refusal::NotWaiting)?;
        if Instant::now() >= pending.expiry.deadline {
            relay
                .workload
                .joins_timed_out
                .fetch_add(1, Ordering::Relaxed);
            return Err(Refusal::NotWaiting);
        }
        let (left, right) = pending.caller.control.accept(&mut server.control)?;
        let R::PacketJoined { recovery } = left else {
            unreachable!()
        };
        let key = recovery.association.0;
        if self.associations.contains_key(&key) {
            return Err(Refusal::Unavailable);
        }
        pending.caller.send(left)?;
        server.send(right)?;
        let mut entry = relay.connection_log.begin(
            pending.reserved.room,
            parties,
            pending.caller.address,
            server.address,
        );
        entry.kind = Kind::Packet;
        self.associations.insert(
            key,
            Association {
                pair: pending.pair,
                caller: pending.caller,
                server,
                _place: pending.reserved.place,
                entry,
                _active: relay.workload.begin_join(),
            },
        );
        relay
            .workload
            .joins_succeeded
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

impl Socket {
    /// Only unexpected transport loss retains a place. Dropping the socket
    /// normally, including on release or failed handover, closes both legs.
    pub(crate) fn lost(mut self) -> Result<(), Refusal> {
        // Contention for the shard must not extend the grace period.
        let deadline = Instant::now() + self.recovery_grace;
        let state = self.state.upgrade().ok_or(Refusal::NotWaiting)?;
        let mut locked = state.lock().unwrap();
        let shard = locked
            .accounts
            .get_mut(&self.account)
            .ok_or(Refusal::NotWaiting)?;
        let pair = shard
            .associations
            .values_mut()
            .find(|a| a.caller.id == self.id || a.server.id == self.id)
            .ok_or(Refusal::NotWaiting)?;
        // Discard both backlogs. Only the lost socket's pump stops. A
        // surviving writer must finish a frame it has already started.
        pair.caller.outbound.clear();
        pair.server.outbound.clear();
        let (owner, party) = [
            (&mut pair.caller, &mut pair.entry.joining),
            (&mut pair.server, &mut pair.entry.serving),
        ]
        .into_iter()
        .find(|(e, _)| e.id == self.id)
        .ok_or(Refusal::NotWaiting)?;
        let expiry = Expiry::lost(self.state.clone(), self.account, deadline);
        owner.control.lost(expiry.deadline.into_std())?;
        owner.lost = Some(expiry);
        party.carrier(Carrier::Disconnected);
        self.state = Weak::new();
        Ok(())
    }
}

impl Shards {
    /// An explicit withdrawal cuts even recovering associations. Losing a
    /// wait socket alone cancels only the reaches sent to that socket.
    #[cfg(test)]
    pub(crate) fn stop_serving(&self, account: i64, server: Fingerprint) {
        self.0.lock().unwrap().edit(account, |shard| {
            shard.waits.retain(|w| w.endpoint.identity != server);
            shard.pending.retain(|_, p| p.pair.server != server);
            shard
                .associations
                .retain(|_, a| a.retain(a.pair.server != server, Outcome::Cut));
        });
    }
}

impl Association {
    fn retain(&mut self, keep: bool, outcome: Outcome) -> bool {
        if !keep {
            self.entry.outcome = outcome;
        }
        keep
    }

    fn owner(&mut self, leg: Leg) -> &mut Endpoint {
        match leg {
            Leg::Caller => &mut self.caller,
            Leg::Serving => &mut self.server,
        }
    }

    fn expired(&self, now: Instant) -> bool {
        [&self.caller, &self.server]
            .iter()
            .any(|e| e.lost.as_ref().is_some_and(|expiry| now >= expiry.deadline))
    }
}

impl Shard {
    fn recover(&mut self, claim: Recovery, mut fresh: Endpoint) -> Result<(), Refusal> {
        let key = claim.association.0;
        let association = self.associations.get_mut(&key).ok_or(Refusal::NotWaiting)?;
        let now = Instant::now();
        if association.expired(now) {
            association.entry.outcome = Outcome::RecoveryExpired;
            self.associations.remove(&key);
            return Err(Refusal::NotWaiting);
        }
        let owner = association.owner(claim.leg);
        let reply = owner.control.replace(&mut fresh.control, now.into_std())?;
        if let Err(reason) = fresh.send(reply) {
            association.entry.outcome = Outcome::Transport;
            self.associations.remove(&key);
            return Err(reason);
        }
        // Rotation uses OS randomness. Do not publish a result that crossed
        // either lost leg's deadline while preparing the new credential.
        if association.expired(Instant::now()) {
            association.entry.outcome = Outcome::RecoveryExpired;
            self.associations.remove(&key);
            return Err(Refusal::NotWaiting);
        }
        *association.owner(claim.leg) = fresh;
        match claim.leg {
            Leg::Caller => &mut association.entry.joining,
            Leg::Serving => &mut association.entry.serving,
        }
        .carrier(Carrier::Websocket);
        Ok(())
    }
}
#[cfg(any(test, feature = "test-support"))]
mod fixture;

#[derive(Default)]
pub(crate) struct Status {
    pub associations: usize,
    pub pending: usize,
    pub recovering: [usize; 2],
    pub recoveries: u64,
    pub udp_endpoint: Option<std::net::SocketAddr>,
    pub advertised: Option<String>,
    pub last_udp: [usize; 2],
}

impl Shards {
    pub(crate) fn status(&self) -> Status {
        let state = self.0.lock().unwrap();
        let mut status = Status {
            recoveries: state.recoveries,
            advertised: state.advertised.clone(),
            udp_endpoint: state.udp.upgrade().and_then(|gateway| gateway.local_addr()),
            ..Default::default()
        };
        for shard in state.accounts.values() {
            status.pending += shard.pending.len();
            status.associations += shard.associations.len();
            for association in shard.associations.values() {
                status.last_udp[0] += usize::from(association.entry.joining.last_udp());
                status.last_udp[1] += usize::from(association.entry.serving.last_udp());
                status.recovering[0] += usize::from(association.caller.lost.is_some());
                status.recovering[1] += usize::from(association.server.lost.is_some());
            }
        }
        status
    }
}
