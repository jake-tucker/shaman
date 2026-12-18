use super::{RelayMessage as R, ServerMessage as S, *};

use std::time::Instant;
mod udp;
pub use udp::*;

pub const MAX_PACKET_LEN: usize = 1200;

/// Crossed frames can be valid on the wire but already superseded locally.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Disposition {
    Apply,
    /// Discard without acting, replying or installing credentials.
    Ignore,
}

use Disposition::{Apply, Ignore};

/// Observe both directions in socket order. Each side owns its own state.
/// A failed transition never advances the socket. Reject the offending
/// message before acting on it. A transport failure drops this object.
pub struct Control {
    side: Side,
    pub(super) packets: bool,
    identity: Fingerprint,
    // Relay only. The accepting endpoint need not know the caller's pin.
    peer: Option<Fingerprint>,
    address: String,
    pub(super) logged_in: bool,
    phase: Phase,
}

enum Phase {
    Fresh,
    Idle,
    Login,
    Authorizing,
    Forget,
    Listing,
    ByteWait,
    ByteWaiting,
    ByteJoin,
    ByteStream,
    PacketWait,
    PacketWaiting,
    Calling(Fingerprint),
    Reaching(Fingerprint, Token<32>),
    Taking(Token<32>),
    Matched(Recovery),
    Replacing(Recovery),
    Lost(Recovery, Instant),
    Recovering(Recovery),
    Joined(Recovery, Box<Active>),
    Releasing,
    Closed,
}

#[derive(Default)]
struct Active {
    udp: formats::Negotiation,
    traffic: Option<Box<udp::Traffic>>,
    server_ping: Option<u64>,
    relay_ping: Option<u64>,
}

use Phase::*;

impl Control {
    pub(super) fn new(identity: Fingerprint, packets: bool, relay: &str, side: Side) -> Self {
        Self {
            side,
            packets,
            identity,
            peer: None,
            address: relay.into(),
            logged_in: false,
            phase: Fresh,
        }
    }
    pub fn packets(&self) -> bool {
        self.packets
    }

    /// The packet feature is independent of serving policy. Only a serving
    /// endpoint may register a wait. Phones must never initiate one.
    pub fn server(&mut self, message: &S) -> Result<Disposition, Refusal> {
        if let Joined(_, active) = &mut self.phase {
            return match message {
                S::Offer { formats } => active.udp.offer(self.side, formats),
                S::Withdraw { format } => active.withdraw(self.side, Side::Server, *format),
                S::Rekey { serial } => active.udp.rekey(self.side, *serial),
                S::PacketRelease => {
                    self.phase = Releasing;
                    Ok(Apply)
                }
                S::Ping { id } => ping(&mut active.server_ping, *id),
                S::Pong { id } => pong(&mut active.relay_ping, *id),
                _ => Err(Refusal::Unexpected),
            };
        }
        if !matches!(self.phase, Fresh | Idle) {
            return Err(Refusal::Unexpected);
        }
        let fresh = matches!(self.phase, Fresh);
        self.phase = match message {
            S::BeginLogin { .. } => Login,
            S::Forget => Forget,
            S::Wait
            | S::Join { .. }
            | S::Accept { .. }
            | S::ListLogins
            | S::PacketWait
            | S::PacketJoin { .. }
            | S::PacketAccept { .. }
            | S::PacketRecover { .. }
                if !self.logged_in =>
            {
                return Err(Refusal::LoginNeeded);
            }
            S::ListLogins => Listing,
            S::Wait => ByteWait,
            S::Join { .. } | S::Accept { .. } => ByteJoin,
            S::PacketWait if self.packets => PacketWait,
            S::PacketJoin { server } if self.packets => Calling(*server),
            S::PacketAccept { join } if self.packets && fresh => Taking(*join),
            S::PacketRecover { recovery } if self.packets && fresh => Recovering(*recovery),
            _ => return Err(Refusal::Unexpected),
        };
        Ok(Apply)
    }

    pub fn relay(&mut self, message: &R) -> Result<Disposition, Refusal> {
        self.phase = match (&mut self.phase, message) {
            (Closed | Lost(..) | ByteStream, _) => return Err(Refusal::Unexpected),
            (Login, R::LoginStarted { .. }) => Authorizing,
            (Authorizing, R::LoginDone { .. }) => {
                self.logged_in = true;
                Idle
            }
            (Forget, R::Forgotten) => Closed,
            (Listing, R::Logins { .. }) => Idle,
            (ByteWait, R::Waiting) => ByteWaiting,
            (ByteWaiting, R::Reach { .. }) => ByteWaiting,
            (ByteJoin, R::Joined) => ByteStream,
            (PacketWait, R::PacketWaiting) => PacketWaiting,
            (PacketWaiting, R::PacketReach { .. }) => PacketWaiting,
            (Calling(_), R::PacketJoined { recovery })
                if self.side == Side::Server
                    && recovery.leg == Leg::Caller
                    && recovery.generation.get() == 1 =>
            {
                Joined(*recovery, Box::default())
            }
            (Taking(_), R::PacketJoined { recovery })
                if self.side == Side::Server
                    && recovery.leg == Leg::Serving
                    && recovery.generation.get() == 1 =>
            {
                Joined(*recovery, Box::default())
            }
            (Matched(expected), R::PacketJoined { recovery })
            | (Replacing(expected), R::PacketRecovered { recovery })
                if *expected == *recovery =>
            {
                Joined(*recovery, Box::default())
            }
            (Recovering(old), R::PacketRecovered { recovery })
                if self.side == Side::Server
                    && old.association == recovery.association
                    && old.leg == recovery.leg
                    && old.generation.get().checked_add(1) == Some(recovery.generation.get())
                    && old.credential != recovery.credential =>
            {
                Joined(*recovery, Box::default())
            }
            (Joined(_, active), R::Select { formats, selected }) => {
                return active.udp.select(self.side, formats, *selected);
            }
            (Joined(_, active), R::Withdraw { format }) => {
                return active.withdraw(self.side, Side::Relay, *format);
            }
            (Joined(owner, active), R::Credentials { grant })
                if self.address.starts_with("https://") =>
            {
                // Only UdpRoutes::issue can install a relay route.
                if self.side == Side::Relay && grant.format == UDP_FORMAT {
                    return Err(Refusal::Unexpected);
                }
                let result = active.udp.issue(self.side, grant)?;
                if result == Apply && grant.format == UDP_FORMAT {
                    active.traffic = Some(Box::new(udp::Traffic::endpoint(
                        &self.address,
                        self.identity,
                        owner,
                        grant,
                    )));
                }
                return Ok(result);
            }
            (Joined(_, active), R::Ping { id }) => return ping(&mut active.relay_ping, *id),
            (Joined(_, active), R::Pong { id }) => return pong(&mut active.server_ping, *id),
            (
                Releasing,
                R::Ping { .. }
                | R::Pong { .. }
                | R::Select { .. }
                | R::Withdraw { .. }
                | R::Credentials { .. },
            ) if self.side == Side::Server => return Ok(Ignore),
            (Joined(..) | Releasing, R::PacketClosed { .. }) => Closed,
            (
                PacketWait | Calling(_) | Reaching(..) | Taking(_) | Matched(_) | Recovering(_)
                | Replacing(_),
                R::PacketRefused { .. },
            ) => Closed,
            (
                Fresh | Idle | Login | Authorizing | Listing | ByteWait | ByteJoin,
                R::Refused {
                    refusal: Refusal::LoginNeeded,
                    ..
                },
            ) => {
                self.logged_in = false;
                Idle
            }
            (Login | Authorizing | Listing | ByteWait | ByteJoin, R::Refused { .. }) => Idle,
            // Malformed byte requests neither consume a wait nor end an idle login.
            (
                Fresh | Idle,
                R::Refused {
                    refusal: Refusal::Unexpected,
                    ..
                },
            ) => Idle,
            (
                ByteWaiting,
                R::Refused {
                    refusal: Refusal::Unexpected,
                    ..
                },
            ) => ByteWaiting,
            (_, R::Refused { .. }) => Closed,
            _ => return Err(Refusal::Unexpected),
        };
        Ok(Apply)
    }

    /// Relay only. Reserve capacity and check both current logins and the
    /// serving choice on the account shard before notifying this wait.
    pub fn reach(&mut self, wait: &Control) -> Result<R, Refusal> {
        let Calling(target) = self.phase else {
            return Err(Refusal::Unexpected);
        };
        if self.side != Side::Relay
            || wait.side != Side::Relay
            || self.address != wait.address
            || target != wait.identity
            || !matches!(wait.phase, PacketWaiting)
        {
            return Err(Refusal::NotWaiting);
        }
        let join = random_token()?;
        self.phase = Reaching(target, join);
        Ok(R::PacketReach { join })
    }

    /// Relay only. Call inside the shard's admission critical section, after
    /// rechecking standing. Spend the reach once across both sockets.
    pub fn accept(&mut self, other: &mut Control) -> Result<(R, R), Refusal> {
        let (Reaching(target, join), Taking(taken)) = (&self.phase, &other.phase) else {
            return Err(Refusal::Unexpected);
        };
        if other.side != Side::Relay
            || self.address != other.address
            || *target != other.identity
            || join != taken
        {
            return Err(Refusal::Unexpected);
        }
        let caller = Recovery {
            association: random_token()?,
            leg: Leg::Caller,
            generation: NonZeroU64::MIN,
            credential: random_token()?,
        };
        let serving = Recovery {
            leg: Leg::Serving,
            credential: random_token()?,
            ..caller
        };
        self.peer = Some(other.identity);
        other.peer = Some(self.identity);
        self.phase = Matched(caller);
        other.phase = Matched(serving);
        Ok((
            R::PacketJoined { recovery: caller },
            R::PacketJoined { recovery: serving },
        ))
    }

    /// Unexpected relay-side socket loss only. The shard retains the capacity
    /// reservation until this deadline. Explicit cuts drop the owner instead.
    pub fn lost(&mut self, deadline: Instant) -> Result<(), Refusal> {
        let Joined(recovery, _) = self.phase else {
            return Err(Refusal::Unexpected);
        };
        if self.side != Side::Relay {
            return Err(Refusal::Unexpected);
        }
        self.phase = Lost(recovery, deadline);
        Ok(())
    }

    /// Under the account shard lock, after rechecking both current logins,
    /// ownership and policy. Consume the old owner before publishing its
    /// replacement. A failed reply must never resurrect the spent credential.
    pub fn replace(&mut self, fresh: &mut Control, now: Instant) -> Result<R, Refusal> {
        let (Lost(old, deadline), Recovering(claim)) = (&self.phase, &fresh.phase) else {
            return Err(Refusal::Unexpected);
        };
        if now >= *deadline {
            self.phase = Closed;
            return Err(Refusal::NotWaiting);
        }
        if fresh.side != Side::Relay
            || self.address != fresh.address
            || self.identity != fresh.identity
            || old != claim
        {
            return Err(Refusal::Unexpected);
        }
        let recovery = Recovery {
            generation: old.generation.checked_add(1).ok_or(Refusal::Unavailable)?,
            credential: random_token()?,
            ..*old
        };
        self.phase = Closed;
        fresh.peer = self.peer;
        fresh.phase = Replacing(recovery);
        Ok(R::PacketRecovered { recovery })
    }

    /// Internal staging only. Reconfigure between negotiations, after
    /// withdrawing any selection on this proven socket.
    pub fn stage_udp(&mut self, enable: bool) -> Result<(), Refusal> {
        let Joined(_, active) = &mut self.phase else {
            return Err(Refusal::Unexpected);
        };
        if enable && !self.address.starts_with("https://") {
            return Err(Refusal::Unexpected);
        }
        active.udp.stage(enable)
    }

    pub fn formats(&self) -> Formats {
        match &self.phase {
            Joined(_, active) => Formats::local(active.udp.enabled),
            _ => Formats::default(),
        }
    }

    pub fn selection(&self, offer: &Formats) -> R {
        let formats = self.formats();
        R::Select {
            selected: formats.select(offer),
            formats,
        }
    }

    /// A selection still needs fresh credentials and address validation.
    pub fn selected(&self) -> Option<u8> {
        match &self.phase {
            Joined(_, active) => active.udp.selected(),
            _ => None,
        }
    }

    pub fn permits_binary(&self, len: usize) -> bool {
        match self.phase {
            ByteStream => len <= crate::MAX_MESSAGE_LEN,
            Joined(..) => (1..=MAX_PACKET_LEN).contains(&len),
            _ => false,
        }
    }
}

fn random_token() -> Result<Token<32>, Refusal> {
    random_bytes().map(Token)
}

fn ping(slot: &mut Option<u64>, id: u64) -> Result<Disposition, Refusal> {
    if slot.is_some() {
        return Err(Refusal::Unexpected);
    }
    *slot = Some(id);
    Ok(Apply)
}
fn pong(slot: &mut Option<u64>, id: u64) -> Result<Disposition, Refusal> {
    if *slot != Some(id) {
        return Err(Refusal::Unexpected);
    }
    *slot = None;
    Ok(Apply)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The only nonempty enabled lists are on synthetic joined sockets.
    fn fixture(side: Side, address: &str) -> Control {
        let mut c = Control::new(Fingerprint::from_bytes([1; 32]), true, address, side);
        let recovery = Recovery {
            leg: Leg::Caller,
            generation: NonZeroU64::MIN,
            association: Token([1; 32]),
            credential: Token([2; 32]),
        };
        let mut active = Active::default();
        active.udp.enabled = &[254, 255];
        c.phase = Joined(recovery, Box::new(active));
        c
    }

    #[test]
    fn exhausted_generation_cannot_wrap_and_publish_an_old_owner() {
        let mut old = fixture(Side::Relay, "https://relay.example");
        let mut fresh = fixture(Side::Relay, "https://relay.example");
        let Joined(mut claim, _) = old.phase else {
            unreachable!()
        };
        claim.generation = NonZeroU64::MAX;
        let now = Instant::now();
        old.phase = Lost(claim, now + std::time::Duration::from_millis(1));
        fresh.phase = Recovering(claim);
        assert!(matches!(
            old.replace(&mut fresh, now),
            Err(Refusal::Unavailable)
        ));
        assert!(!old.permits_binary(1));
        assert!(!fresh.permits_binary(1));
    }

    fn negotiate(c: &mut Control, offer: &[u8], formats: &[u8], selected: Option<u8>) {
        c.server(&S::Offer {
            formats: Formats::try_from(offer.to_vec()).unwrap(),
        })
        .unwrap();
        c.relay(&R::Select {
            formats: Formats::try_from(formats.to_vec()).unwrap(),
            selected,
        })
        .unwrap();
        assert_eq!(c.selected(), selected);
    }

    fn grant(format: u8, serial: u64, key: u8) -> R {
        R::Credentials {
            grant: Credentials {
                format,
                serial: serial.try_into().unwrap(),
                host: "relay.example".into(),
                port: 443.try_into().unwrap(),
                route: Token([key; 11]),
                to_relay: Token([key; 32]),
                to_endpoint: Token([key + 1; 32]),
                expires_unix_seconds: 2100000000.try_into().unwrap(),
            },
        }
    }

    #[test]
    fn replacement_and_withdrawal_on_one_leg_leave_the_other_alone() {
        for side in [Side::Server, Side::Relay] {
            let mut one = fixture(side, "https://relay.example");
            let mut other = fixture(side, "https://relay.example");
            negotiate(&mut other, &[255], &[255], Some(255));
            negotiate(&mut one, &[254], &[255], None);
            assert!(one.relay(&grant(254, 1, 1)).is_err());
            negotiate(&mut one, &[255, 254], &[254, 255], Some(254));
            assert!(one.relay(&grant(255, 1, 1)).is_err());
            one.relay(&grant(254, 1, 1)).unwrap();
            one.server(&S::Rekey {
                serial: NonZeroU64::MIN,
            })
            .unwrap();
            assert!(
                one.server(&S::Rekey {
                    serial: NonZeroU64::MIN
                })
                .is_err()
            );
            assert!(one.relay(&grant(254, 2, 1)).is_err());
            one.relay(&grant(254, 2, 3)).unwrap();
            assert!(one.relay(&grant(254, 1, 1)).is_err());
            one.server(&S::Withdraw { format: 254 }).unwrap();
            assert_eq!(one.selected(), None);
            assert!(one.relay(&grant(254, 2, 5)).is_err());
            assert!(one.permits_binary(1200));
            negotiate(&mut one, &[255], &[255], Some(255));
            one.relay(&grant(255, 3, 5)).unwrap();
            one.relay(&R::Withdraw { format: 255 }).unwrap();
            assert_eq!(one.selected(), None);
            assert_eq!(other.selected(), Some(255));
        }
    }

    #[test]
    fn loopback_cleartext_cannot_issue_udp_credentials() {
        for side in [Side::Server, Side::Relay] {
            let mut leg = fixture(side, "http://localhost");
            negotiate(&mut leg, &[254], &[254], Some(254));
            assert!(leg.relay(&grant(254, 1, 1)).is_err());
        }
    }

    fn keyed(side: Side) -> Control {
        let mut leg = fixture(side, "https://relay.example");
        negotiate(&mut leg, &[254], &[254], Some(254));
        leg.relay(&grant(254, 1, 1)).unwrap();
        leg
    }

    #[test]
    fn release_drains_crossed_relay_controls_until_closed() {
        let mut leg = keyed(Side::Server);
        leg.server(&S::PacketRelease).unwrap();
        for frame in [
            R::Ping { id: 1 },
            R::Pong { id: 2 },
            R::Select {
                formats: Formats::default(),
                selected: None,
            },
            R::Withdraw { format: 254 },
            grant(254, 2, 3),
        ] {
            assert_eq!(leg.relay(&frame), Ok(Ignore));
            assert_eq!(leg.selected(), None);
            assert!(!leg.permits_binary(1));
        }
        assert!(leg.relay(&R::Waiting).is_err());
        leg.relay(&R::PacketClosed {
            reason: CloseReason::Released,
        })
        .unwrap();
        assert!(leg.relay(&R::Ping { id: 1 }).is_err());
    }

    #[test]
    fn crossed_withdrawals_retire_the_same_selection_once() {
        let mut endpoint = keyed(Side::Server);
        let mut relay = keyed(Side::Relay);
        let local = S::Withdraw { format: 254 };
        let remote = R::Withdraw { format: 254 };
        endpoint.server(&local).unwrap();
        relay.relay(&remote).unwrap();
        assert_eq!(endpoint.relay(&remote), Ok(Ignore));
        assert_eq!(relay.server(&local), Ok(Ignore));
        for mut leg in [endpoint, relay] {
            assert_eq!(leg.selected(), None);
            assert!(leg.server(&local).is_err());
            assert!(leg.relay(&remote).is_err());
            negotiate(&mut leg, &[255], &[255], Some(255));
        }
    }

    #[test]
    fn withdrawn_grants_advance_the_serial_without_restoring_keys() {
        let mut endpoint = keyed(Side::Server);
        endpoint.server(&S::Withdraw { format: 254 }).unwrap();
        endpoint
            .server(&S::Offer {
                formats: Formats::try_from(vec![255]).unwrap(),
            })
            .unwrap();
        assert!(endpoint.relay(&grant(255, 2, 3)).is_err());
        assert!(endpoint.relay(&grant(254, 3, 3)).is_err());
        assert_eq!(endpoint.relay(&grant(254, 2, 3)), Ok(Ignore));
        assert!(endpoint.relay(&grant(254, 2, 3)).is_err());
        assert_eq!(endpoint.selected(), None);
        assert!(
            endpoint
                .server(&S::Rekey {
                    serial: 2.try_into().unwrap()
                })
                .is_err()
        );
        endpoint
            .relay(&R::Select {
                formats: Formats::try_from(vec![255]).unwrap(),
                selected: Some(255),
            })
            .unwrap();
        assert!(endpoint.relay(&grant(254, 3, 5)).is_err());
        assert_eq!(endpoint.relay(&grant(255, 3, 5)), Ok(Apply));
    }

    #[test]
    fn a_proactive_rotation_satisfies_an_in_flight_rekey() {
        let mut relay = keyed(Side::Relay);
        relay.relay(&grant(254, 2, 3)).unwrap();
        let old = S::Rekey {
            serial: NonZeroU64::MIN,
        };
        assert_eq!(relay.server(&old), Ok(Ignore));
        assert!(relay.server(&old).is_err());
        relay
            .server(&S::Rekey {
                serial: 2.try_into().unwrap(),
            })
            .unwrap();
    }

    #[test]
    fn relay_withdrawal_discards_an_in_flight_rekey() {
        let mut relay = keyed(Side::Relay);
        relay.relay(&R::Withdraw { format: 254 }).unwrap();
        let old = S::Rekey {
            serial: NonZeroU64::MIN,
        };
        assert_eq!(relay.server(&old), Ok(Ignore));
        assert!(relay.server(&old).is_err());
        assert_eq!(relay.selected(), None);
        assert!(relay.relay(&grant(254, 2, 3)).is_err());
    }
}
