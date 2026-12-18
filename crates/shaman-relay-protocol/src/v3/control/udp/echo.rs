//! One return-path check per grant. Dropping Traffic retires both the
//! pending exchange and any validated tuple, including on owner loss.
use super::*;
use std::net::{IpAddr, SocketAddr};

pub(super) const REQUEST: u8 = 0x11;
const CHALLENGE: u8 = 0x12;
const PROOF: u8 = 0x13;
pub(super) const OBSERVATION: u8 = 0x14;
pub(super) const SIZE: usize = 40;

struct Attempt {
    remote: SocketAddr,
    network: u64,
    started: u64,
    id: [u8; 16],
    challenge: Option<[u8; 16]>,
}

impl Attempt {
    fn current(&self, remote: SocketAddr, network: u64, now: u64) -> bool {
        self.remote == remote
            && self.network == network
            && now.checked_sub(self.started).is_some_and(|age| age < 5)
    }
}

#[derive(Default)]
pub(super) struct State {
    attempt: Option<Attempt>,
    validated: Option<SocketAddr>,
    second: u64,
    count: u8,
}

impl State {
    fn allow(&mut self, now: u64) -> Option<()> {
        if now > self.second {
            self.second = now;
            self.count = 0;
        }
        if now < self.second || self.count >= 8 {
            return None;
        }
        self.count += 1;
        Some(())
    }
}

fn usable(addr: SocketAddr) -> bool {
    let ip = addr.ip().to_canonical();
    addr.port() != 0
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !matches!(ip, IpAddr::V4(v) if v.is_broadcast() || v.octets()[0] == 0)
}

impl Control {
    /// Start on a policy-approved resolution of the grant host. Use a fresh
    /// network identifier on every interface, socket or policy change.
    pub fn begin_echo<T>(
        &mut self,
        relay: SocketAddr,
        network: u64,
        now: u64,
        write: impl FnOnce(&[u8]) -> T,
    ) -> Option<T> {
        if self.side != Side::Server || !usable(relay) {
            return None;
        }
        let traffic = self.active()?.live(now)?;
        if relay.port() != traffic.port.get() {
            return None;
        }
        traffic.echo.allow(now)?;
        let id = random_bytes().ok()?;
        traffic.echo.attempt = Some(Attempt {
            remote: relay,
            network,
            started: now,
            id,
            challenge: None,
        });
        let mut body = [0; SIZE];
        body[..16].copy_from_slice(&id);
        self.send_frame(REQUEST, &body, now, write)
    }

    /// Only a challenge causes a write. Only a completed exchange yields
    /// an observation, for immediate use on this network and attempt.
    pub fn receive_echo(
        &mut self,
        relay: SocketAddr,
        network: u64,
        wire: &[u8],
        now: u64,
        write: impl FnOnce(&[u8]),
    ) -> Option<SocketAddr> {
        if self.side != Side::Server {
            return None;
        }
        let attempt = self.active()?.live(now)?.echo.attempt.as_ref()?;
        if !attempt.current(relay, network, now) {
            return None;
        }
        match (*wire.first()?, attempt.challenge) {
            (CHALLENGE, None) | (OBSERVATION, Some(_)) => (),
            _ => return None,
        }
        let data = self.open_frame(wire, now)?;
        let state = &mut self.active()?.live(now)?.echo;
        let attempt = state.attempt.as_mut()?;
        if data[..16] != attempt.id {
            return None;
        }
        if wire[0] == CHALLENGE {
            if data[32..] != [0; 8] {
                return None;
            }
            attempt.challenge = Some(data[16..32].try_into().ok()?);
            self.send_frame(PROOF, &data, now, write)?;
            return None;
        }
        let port = u16::from_be_bytes(data[17..19].try_into().ok()?);
        let ip = match data[16] {
            4 if data[23..] == [0; 17] => IpAddr::from(<[u8; 4]>::try_from(&data[19..23]).ok()?),
            6 if data[35..] == [0; 5] => IpAddr::from(<[u8; 16]>::try_from(&data[19..35]).ok()?),
            _ => return None,
        };
        let observed = SocketAddr::new(ip.to_canonical(), port);
        state.attempt = None;
        usable(observed).then_some(observed)
    }

    /// Called under current shard ownership. Reply synchronously only to
    /// the datagram source on the receiving socket.
    pub fn relay_echo<T>(
        &mut self,
        source: SocketAddr,
        wire: &[u8],
        now: u64,
        write: impl FnOnce(&[u8]) -> T,
    ) -> Option<T> {
        if self.side != Side::Relay || !usable(source) || !matches!(*wire.first()?, REQUEST | PROOF)
        {
            return None;
        }
        let data = self.open_frame(wire, now)?;
        let state = &mut self.active()?.live(now)?.echo;
        state.allow(now)?;
        let id = data[..16].try_into().ok()?;
        let mut body = [0; SIZE];
        body[..16].copy_from_slice(&data[..16]);
        if wire[0] == REQUEST {
            if data[16..] != [0; 24] {
                return None;
            }
            let challenge = random_bytes().ok()?;
            state.attempt = Some(Attempt {
                remote: source,
                network: 0,
                started: now,
                id,
                challenge: Some(challenge),
            });
            body[16..32].copy_from_slice(&challenge);
            return self.send_frame(CHALLENGE, &body, now, write);
        }
        let attempt = state.attempt.as_ref()?;
        if !attempt.current(source, 0, now)
            || attempt.id != id
            || data[16..32] != attempt.challenge?
            || data[32..] != [0; 8]
        {
            return None;
        }
        state.attempt = None;
        state.validated = Some(source);
        body[17..19].copy_from_slice(&source.port().to_be_bytes());
        match source.ip().to_canonical() {
            IpAddr::V4(ip) => {
                body[16] = 4;
                body[19..23].copy_from_slice(&ip.octets());
            }
            IpAddr::V6(ip) => {
                body[16] = 6;
                body[19..35].copy_from_slice(&ip.octets());
            }
        }
        self.send_frame(OBSERVATION, &body, now, write)
    }

    /// A relay data packet may enter the carrier's size and forwarding
    /// checks only on the current return path. A changed tuple must first
    /// finish another exchange, even with an otherwise valid tag.
    pub fn open_validated_udp(
        &mut self,
        source: SocketAddr,
        wire: &[u8],
        now: u64,
    ) -> Option<Vec<u8>> {
        if self.validated_source(now)? != source {
            return None;
        }
        self.open_udp(wire, now)
    }

    /// Return reachability only. The carrier must also check path size.
    pub fn validated_source(&mut self, now: u64) -> Option<SocketAddr> {
        self.active()?.live(now)?.echo.validated
    }
}
