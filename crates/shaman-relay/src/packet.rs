//! Staged packet admission (#1194). The listener still speaks unstable-2.
//! Take standing across the store snapshot and commit, then the in-memory
//! lock only for synchronous work. Socket drops and timers need only the
//! latter, so always look up the exact owner again after a database read.

use crate::{
    JOINS_ASKED_PER_SERVER, WAITING_CONNECTIONS_PER_SERVER,
    admission::Verdicts,
    caps::ActiveJoinGuard,
    connection::{Accepted, Relay, Reserved},
    joiner::PacketRequest,
    standing::Held,
};
use shaman_relay_protocol::{
    Cap,
    v3::{
        Challenge, Control, Disposition, Fingerprint, Leg, Recovery, Refusal, RelayMessage as R,
        ServerMessage as S, Token,
    },
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak, atomic::Ordering},
    time::Duration,
};
use tokio::{sync::mpsc, time::Instant};

#[cfg(test)]
mod tests;

/// Local serving choice, never inferred from a routing header or label.
/// The wire carries no phone attestation. A phone is caller-only.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Serving,
    CallerOnly,
}

pub(crate) struct OpeningSocket<'a> {
    relay: &'a Relay,
    hint: i64,
    challenge: Challenge,
}

pub(crate) struct Proven<'a> {
    relay: &'a Relay,
    account: i64,
    role: Role,
    held: Held,
    identity: Fingerprint,
    control: Control,
}

impl Relay {
    pub(crate) fn packet_challenge(
        &self,
        hint: i64,
        header: Option<&str>,
        hello: &S,
    ) -> Result<(OpeningSocket<'_>, R), Refusal> {
        let (challenge, reply) = Challenge::issue(&self.public_address, header, hello, true)?;
        Ok((
            OpeningSocket {
                relay: self,
                hint,
                challenge,
            },
            reply,
        ))
    }
}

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
            .filter(|(id, _)| *id == self.hint && standing.stands(*id))
            .ok_or(Refusal::LoginNeeded)?;
        let held = relay
            .holdings
            .hold(&standing, vec![identity.as_bytes().to_vec()], account);
        let (control, reply) = verified.proven(Some(label));
        Ok((
            Proven {
                relay,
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
    next: u64,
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
    id: u64,
    identity: Fingerprint,
    control: Control,
    replies: mpsc::Sender<R>,
    lost: Option<Expiry>,
}

/// One socket, including while the caller waits for acceptance. Dropping
/// this lease cancels its work. Never keep a relay alive across shutdown.
pub(crate) struct Socket {
    state: Weak<Mutex<State>>,
    account: i64,
    id: u64,
    replies: mpsc::Receiver<R>,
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
    pub(crate) fn cut(&self, keys: &[Vec<u8>]) {
        self.0.lock().unwrap().accounts.retain(|_, shard| {
            shard.cut(|fp| keys.iter().any(|key| key == fp.as_bytes()));
            !shard.empty()
        });
    }

    pub(crate) fn cut_account(&self, account: i64) {
        self.0.lock().unwrap().accounts.remove(&account);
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
        self.associations.retain(|_, a| keep(a.pair));
    }

    fn disconnect(&mut self, id: u64) {
        self.waits.retain(|wait| wait.endpoint.id != id);
        self.pending
            .retain(|_, p| p.wait != id && p.caller.id != id);
        self.associations
            .retain(|_, a| a.caller.id != id && a.server.id != id);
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

impl Proven<'_> {
    pub(crate) async fn request(mut self, message: S) -> Result<Socket, Refusal> {
        if self.control.server(&message)? != Disposition::Apply {
            return Err(Refusal::Unexpected);
        }
        let relay = self.relay;
        let standing = relay.standing.lock().await;
        if self.held.is_cut() || !standing.stands(self.account) || *relay.stopping.borrow() {
            return Err(Refusal::LoginNeeded);
        }
        self.check_target(&message).await?;
        self.register(&standing, message)
    }

    async fn check_target(&self, message: &S) -> Result<(), Refusal> {
        let relay = self.relay;
        let pair = match *message {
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
                None
            }
            S::PacketJoin { server } => Some(Pair {
                caller: self.identity,
                server,
            }),
            S::PacketAccept { join } if self.role == Role::Serving => {
                let state = relay.packets.0.lock().unwrap();
                let shard = state
                    .accounts
                    .get(&self.account)
                    .ok_or(Refusal::NotWaiting)?;
                Some(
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
                Some(pair)
            }
            _ => return Err(Refusal::Unexpected),
        };
        if let Some(pair) = pair
            && relay
                .store
                .parties_by_fingerprint(
                    &pair.caller,
                    &pair.server,
                    self.account,
                    relay.fresh_since(),
                )
                .await
                .map_err(|_| Refusal::Unavailable)?
                .is_none()
        {
            // Removal can already be durable before the operator's cut
            // reaches us. Retire the pair now, including any lost owner.
            relay.packets.0.lock().unwrap().edit(self.account, |shard| {
                shard.pending.retain(|_, p| p.pair != pair);
                shard.associations.retain(|_, a| a.pair != pair);
            });
            return Err(Refusal::NotWaiting);
        }
        Ok(())
    }

    fn register(self, standing: &Verdicts, message: S) -> Result<Socket, Refusal> {
        let relay = self.relay;
        let (tx, replies) = mpsc::channel(JOINS_ASKED_PER_SERVER + 1);
        let state = Arc::downgrade(&relay.packets.0);
        let mut locked = relay.packets.0.lock().unwrap();
        if *relay.stopping.borrow() {
            return Err(Refusal::Unavailable);
        }
        let id = locked.next;
        locked.next += 1;
        let endpoint = Endpoint {
            id,
            identity: self.identity,
            control: self.control,
            replies: tx,
            lost: None,
        };
        let account = self.account;
        locked.edit(account, |shard| match message {
            S::PacketWait => shard.wait(endpoint),
            S::PacketJoin { server } => shard.ask(relay, standing, account, endpoint, server),
            S::PacketAccept { join } => shard.accept(relay, join, endpoint),
            S::PacketRecover { recovery } => shard.recover(recovery, endpoint),
            _ => unreachable!(),
        })?;
        Ok(Socket {
            state,
            account,
            id,
            replies,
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
    _reserved: Reserved,
    _active: ActiveJoinGuard,
}

/// A dropped reservation cancels its timer. A timer racing cancellation
/// can remove only the exact socket it was armed for.
struct Expiry {
    deadline: Instant,
    task: tokio::task::JoinHandle<()>,
}

impl Expiry {
    fn new(state: Weak<Mutex<State>>, account: i64, id: u64, timeout: Duration) -> Self {
        let deadline = Instant::now() + timeout;
        let task = tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            if let Some(state) = state.upgrade() {
                state.lock().unwrap().edit(account, |shard| {
                    shard.pending.retain(|_, p| {
                        if p.caller.id != id {
                            return true;
                        }
                        p.workload.joins_timed_out.fetch_add(1, Ordering::Relaxed);
                        false
                    });
                    shard.associations.retain(|_, a| !a.expired(Instant::now()));
                });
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
        let expiry = Expiry::new(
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
        self.associations.insert(
            key,
            Association {
                pair: pending.pair,
                caller: pending.caller,
                server,
                _reserved: pending.reserved,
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
        let state = self.state.upgrade().ok_or(Refusal::NotWaiting)?;
        let mut locked = state.lock().unwrap();
        let shard = locked
            .accounts
            .get_mut(&self.account)
            .ok_or(Refusal::NotWaiting)?;
        let owner = shard
            .associations
            .values_mut()
            .flat_map(|a| [&mut a.caller, &mut a.server])
            .find(|e| e.id == self.id)
            .ok_or(Refusal::NotWaiting)?;
        let expiry = Expiry::new(
            self.state.clone(),
            self.account,
            self.id,
            Duration::from_secs(15),
        );
        owner.control.lost(expiry.deadline.into_std())?;
        owner.lost = Some(expiry);
        self.state = Weak::new();
        Ok(())
    }
}

impl Shards {
    /// An explicit withdrawal cuts even recovering associations. Losing a
    /// wait socket alone cancels only the reaches sent to that socket.
    pub(crate) fn stop_serving(&self, account: i64, server: Fingerprint) {
        self.0.lock().unwrap().edit(account, |shard| {
            shard.waits.retain(|w| w.endpoint.identity != server);
            shard.pending.retain(|_, p| p.pair.server != server);
            shard.associations.retain(|_, a| a.pair.server != server);
        });
    }
}

impl Association {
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
            self.associations.remove(&key);
            return Err(Refusal::NotWaiting);
        }
        let owner = association.owner(claim.leg);
        let reply = owner.control.replace(&mut fresh.control, now.into_std())?;
        if let Err(reason) = fresh.send(reply) {
            self.associations.remove(&key);
            return Err(reason);
        }
        *owner = fresh;
        Ok(())
    }
}
