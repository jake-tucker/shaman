//! One return-path check per grant. Dropping Traffic retires both the
//! pending exchange and any validated tuple, including on owner loss.
use super::*;
use std::net::{IpAddr, SocketAddr};

pub(super) const REQUEST: u8 = 0x11;
const CHALLENGE: u8 = 0x12;
const PROOF: u8 = 0x13;
pub(super) const OBSERVATION: u8 = 0x14;
pub(super) const SIZE: usize = 40;

const LARGE: u8 = 4;
pub(super) const LARGE_REQUEST: u8 = REQUEST + LARGE;
pub(super) const LARGE_OBSERVATION: u8 = OBSERVATION + LARGE;

const REFLECT: u8 = 8;
pub(super) const REFLECT_REQUEST: u8 = REQUEST + REFLECT;
pub(super) const REFLECT_OBSERVATION: u8 = OBSERVATION + REFLECT;

fn echo_offset(first: u8) -> u8 {
    if first >= REFLECT_REQUEST {
        REFLECT
    } else if first >= LARGE_REQUEST {
        LARGE
    } else {
        0
    }
}

struct Attempt {
    offset: u8,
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
    reflect_attempt: Option<Attempt>,
    validated: Option<SocketAddr>,
    sized: Option<(SocketAddr, u64)>,
    network: Option<u64>,
    observed: Option<SocketAddr>,
    second: u64,
    count: u8,
}

impl State {
    fn attempt_ref(&self, offset: u8) -> Option<&Attempt> {
        if offset == REFLECT {
            self.reflect_attempt.as_ref()
        } else {
            self.attempt.as_ref()
        }
    }

    fn attempt_slot(&mut self, offset: u8) -> &mut Option<Attempt> {
        if offset == REFLECT {
            &mut self.reflect_attempt
        } else {
            &mut self.attempt
        }
    }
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
        self.begin_check(relay, network, now, 0, write)
    }

    /// A separate, full-sized challenge proves the reverse direction even
    /// when the forward direction alone admits a 1,232-byte datagram.
    pub fn begin_size_check<T>(
        &mut self,
        relay: SocketAddr,
        network: u64,
        now: u64,
        write: impl FnOnce(&[u8]) -> T,
    ) -> Option<T> {
        self.begin_check(relay, network, now, LARGE, write)
    }

    /// Reflection-only echo for a secondary address family on a dual-stack
    /// socket. Never disturbs the active UDP data path or its size check.
    pub fn begin_reflect_echo<T>(
        &mut self,
        relay: SocketAddr,
        network: u64,
        now: u64,
        write: impl FnOnce(&[u8]) -> T,
    ) -> Option<T> {
        self.begin_check(relay, network, now, REFLECT, write)
    }

    pub fn data_path(&mut self, now: u64) -> Option<SocketAddr> {
        let state = &mut self.active()?.live(now)?.echo;
        let (addr, checked) = state.sized?;
        if !now.checked_sub(checked).is_some_and(|age| age < 5) {
            state.sized = None;
            return None;
        }
        Some(addr)
    }

    fn begin_check<T>(
        &mut self,
        relay: SocketAddr,
        network: u64,
        now: u64,
        offset: u8,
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
        if offset != REFLECT
            && (traffic.echo.network != Some(network)
                || traffic.echo.sized.is_some_and(|(addr, _)| addr != relay))
        {
            traffic.echo.sized = None;
            traffic.echo.observed = None;
            traffic.echo.network = Some(network);
        }
        let id = random_bytes().ok()?;
        *traffic.echo.attempt_slot(offset) = Some(Attempt {
            offset,
            remote: relay,
            network,
            started: now,
            id,
            challenge: None,
        });
        let mut body = vec![
            0;
            if offset == LARGE {
                MAX_PACKET_LEN
            } else {
                SIZE
            }
        ];
        body[..16].copy_from_slice(&id);
        self.send_frame(REQUEST + offset, &body, now, write)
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
        let offset = echo_offset(*wire.first()?);
        let attempt = self.active()?.live(now)?.echo.attempt_ref(offset)?;
        if attempt.offset != offset || !attempt.current(relay, network, now) {
            return None;
        }
        let kind = wire.first()?.checked_sub(offset)?;
        match (kind, attempt.challenge) {
            (CHALLENGE, None) | (OBSERVATION, Some(_)) => (),
            _ => return None,
        }
        let data = self.open_frame(wire, now)?;
        let state = &mut self.active()?.live(now)?.echo;
        let attempt = state.attempt_slot(offset).as_mut()?;
        if data[..16] != attempt.id || data[SIZE..].iter().any(|&b| b != 0) {
            return None;
        }
        if kind == CHALLENGE {
            if data[32..SIZE] != [0; 8] {
                return None;
            }
            attempt.challenge = Some(data[16..32].try_into().ok()?);
            self.send_frame(PROOF + offset, &data, now, write)?;
            return None;
        }
        let data = &data[..SIZE];
        let port = u16::from_be_bytes(data[17..19].try_into().ok()?);
        let ip = match data[16] {
            4 if data[23..] == [0; 17] => IpAddr::from(<[u8; 4]>::try_from(&data[19..23]).ok()?),
            6 if data[35..] == [0; 5] => IpAddr::from(<[u8; 16]>::try_from(&data[19..35]).ok()?),
            _ => return None,
        };
        let observed = SocketAddr::new(ip.to_canonical(), port);
        *state.attempt_slot(offset) = None;
        if !usable(observed) {
            return None;
        }
        if offset != REFLECT {
            if state.observed != Some(observed) {
                state.sized = None;
                state.observed = Some(observed);
            }
            if offset == LARGE {
                state.sized = Some((relay, now));
            }
        }
        Some(observed)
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
        let offset = echo_offset(*wire.first()?);
        let kind = wire[0].checked_sub(offset)?;
        if self.side != Side::Relay || !usable(source) || !matches!(kind, REQUEST | PROOF) {
            return None;
        }
        let data = self.open_frame(wire, now)?;
        let state = &mut self.active()?.live(now)?.echo;
        state.allow(now)?;
        let id = data[..16].try_into().ok()?;
        let mut body = vec![0; data.len()];
        if data[SIZE..].iter().any(|&b| b != 0) {
            return None;
        }
        let data = &data[..SIZE];
        body[..16].copy_from_slice(&data[..16]);
        if kind == REQUEST {
            if data[16..] != [0; 24] {
                return None;
            }
            let challenge = random_bytes().ok()?;
            *state.attempt_slot(offset) = Some(Attempt {
                offset,
                remote: source,
                network: 0,
                started: now,
                id,
                challenge: Some(challenge),
            });
            body[16..32].copy_from_slice(&challenge);
            return self.send_frame(CHALLENGE + offset, &body, now, write);
        }
        let attempt = state.attempt_ref(offset)?;
        if attempt.offset != offset
            || !attempt.current(source, 0, now)
            || attempt.id != id
            || data[16..32] != attempt.challenge?
            || data[32..] != [0; 8]
        {
            return None;
        }
        *state.attempt_slot(offset) = None;
        if offset != REFLECT {
            if state.validated != Some(source) {
                state.sized = None;
            }
            state.validated = Some(source);
            if offset == LARGE {
                state.sized = Some((source, now));
            }
        }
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
        self.send_frame(OBSERVATION + offset, &body, now, write)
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
