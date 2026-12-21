//! Explicit starts only. A listing is a choice of destination, never proof.
use crate::exchange::*;
use crate::{client::ClientModel, discovery::FoundMachines};
use shaman_protocol::{Way, interactive_pairing::*};
use std::time::Instant;
use uuid::Uuid;

const FIRST_STEP: &str =
    "Receiving invite · Step 1 of 2. Enter the first code from the sending machine.";
const SECOND_STEP: &str = "Receiving invite · Step 2 of 2. Enter this code on the sending machine.";
pub const FRESH_CODES: &str = "Start again on both machines with new codes.";
pub const EARLY_EXPIRY: &str = "The invite may expire sooner.";
pub const UNCERTAIN: &str = "The other machine may have received the invite. Delivery is uncertain. The invite remains usable until redeemed, cancelled, replaced or expired.";
pub const OFF: &str = "Interactive pairing is off in Experimental settings. You can still copy, scan or paste an invite.";
pub const BUSY: &str = "Interactive pairing is in progress in another window or terminal.";
pub const CHECK: &str = "Check that both machines have interactive pairing enabled and use the same account on the same relay. Open an attempt on the sending screen and try again.";
pub const NO_RELAY: &str = "This invite needs a shared relay for interactive pairing. Copy or scan it, or create a replacement with a relay.";
pub const NO_WAITING: &str =
    "No current waiting relay for this machine. Refresh or paste an invite.";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Start {
    Send(OpenInteractiveDesktopRequest),
    Receive(StartInteractiveLaptopRequest),
}
impl Start {
    pub fn owner(&self) -> Uuid {
        match self {
            Self::Send(r) => r.owner_id,
            Self::Receive(r) => r.owner_id,
        }
    }
}
#[derive(Debug)]
pub enum Update {
    SenderAnswer(InteractiveDesktopSubmitAnswer),
    ReceiverAnswer(InteractiveLaptopSubmitAnswer),
    Sending(InteractiveDesktopState),
    Receiving(InteractiveLaptopState),
    Refused {
        sending: bool,
        error: Box<shaman_protocol::SessionError>,
    },
    Cancelled(InteractiveDesktopCancelAnswer),
}

impl FoundMachines {
    pub fn waiting_relays(&self, pin: &str) -> Vec<String> {
        self.selected()
            .filter(|m| m.fingerprint == pin && self.missing().is_none())
            .into_iter()
            .flat_map(|m| &m.waiting_at)
            .filter(|r| !self.refreshing(r))
            .cloned()
            .collect()
    }
}
impl ClientModel {
    pub fn interactive_available(&self) -> Result<(), &'static str> {
        if !self.access_reading().ready {
            Err("Waiting for this server to reconnect.")
        } else if !self.settings().interactive_pairing {
            Err(OFF)
        } else if self.access_reading().interactive_busy {
            Err(BUSY)
        } else {
            Ok(())
        }
    }
    pub fn interactive_offers(
        &self,
        serial: u64,
        now: std::time::SystemTime,
    ) -> Result<Vec<String>, &'static str> {
        self.interactive_available()?;
        let invite = self
            .private_invite(now)
            .filter(|i| i.serial == serial)
            .ok_or("Start from the window or terminal with the live invite.")?;
        let offers: Vec<_> = invite
            .ways
            .iter()
            .filter_map(|way| match way {
                Way::Relay(r) => Some(r.clone()),
                _ => None,
            })
            .collect();
        if offers.is_empty() {
            Err(NO_RELAY)
        } else {
            Ok(offers)
        }
    }
    pub fn send_interactively(
        &self,
        serial: u64,
        now: std::time::SystemTime,
    ) -> Result<OpenInteractiveDesktopRequest, &'static str> {
        let offered_relays = self.interactive_offers(serial, now)?;
        let invite = self
            .private_invite(now)
            .expect("checked live copy")
            .invite
            .clone();
        Ok(OpenInteractiveDesktopRequest {
            owner_id: Uuid::new_v4(),
            invite,
            offered_relays,
        })
    }
    pub fn receive_interactively(
        &self,
        pin: &str,
        relay: &str,
    ) -> Result<StartInteractiveLaptopRequest, &'static str> {
        self.interactive_available()?;
        if !self
            .discovery
            .waiting_relays(pin)
            .iter()
            .any(|r| r == relay)
        {
            return Err(NO_WAITING);
        }
        Ok(StartInteractiveLaptopRequest {
            owner_id: Uuid::new_v4(),
            expected_serving_pin: pin.into(),
            selected_relay: relay.into(),
        })
    }
}

/// Private progress for the opening screen. Never keep the invite or a code
/// in a status message, including when a late stream event arrives.
pub enum Side {
    Sender(DesktopInteractiveSession),
    Receiver(LaptopInteractiveSession),
}
pub struct Attempt {
    pub side: Side,
    pub countdown: Option<(u64, Option<&'static str>)>,
    pub id: Uuid,
    pub serial: Option<u64>,
    pub status: String,
    pub ended: bool,
    pub target: Option<String>,
}
impl Attempt {
    pub fn opening(start: &Start, serial: Option<u64>) -> Self {
        let status = match start {
            Start::Send(r) => format!(
                "Sending invite · Waiting on {}",
                r.offered_relays.join(", ")
            ),
            Start::Receive(r) => {
                format!("Receiving invite · Connecting through {}", r.selected_relay)
            }
        };
        Self {
            id: start.owner(),
            countdown: None,
            side: match start {
                Start::Send(r) => Side::Sender(DesktopInteractiveSession::opening(
                    r.owner_id,
                    r.offered_relays.clone(),
                )),
                Start::Receive(r) => Side::Receiver(LaptopInteractiveSession::connecting(r)),
            },
            serial,
            status,
            ended: false,
            target: match start {
                Start::Send(_) => None,
                Start::Receive(request) => Some(request.expected_serving_pin.clone()),
            },
        }
    }
    pub fn selected_relay(&self) -> Option<&str> {
        use DesktopInteractivePhase as D;
        use LaptopInteractivePhase as L;
        match &self.side {
            Side::Sender(x) => match &x.phase {
                D::Handshaking { selected_relay, .. }
                | D::ShowingFirstCode { selected_relay, .. } => Some(selected_relay),
                _ => None,
            },
            Side::Receiver(x) => match &x.phase {
                L::Handshaking { selected_relay, .. }
                | L::AwaitingFirstCode { selected_relay, .. }
                | L::ShowingSecondCode { selected_relay, .. } => Some(selected_relay),
                _ => None,
            },
        }
    }
    pub fn sent(&self) -> bool {
        matches!(&self.side,Side::Sender(x) if x.sent())
    }
    pub fn can_retry(&self) -> bool {
        self.ended && !self.sent() && !self.uncertain()
    }
    pub fn deadline(&self) -> Option<Instant> {
        match &self.side {
            Side::Sender(x) => x.deadline(),
            Side::Receiver(x) => x.deadline(),
        }
    }
    pub fn releasing(&self) -> bool {
        matches!(&self.side,Side::Sender(x) if x.releasing())
    }
    pub fn uncertain(&self) -> bool {
        matches!(&self.side,Side::Sender(x) if x.is_uncertain_delivery())
    }
    pub fn submit(&mut self, now: Instant) -> Option<SubmitInteractiveCodeRequest> {
        if self.ended || self.deadline().is_none_or(|end| now >= end) {
            return None;
        }
        match &mut self.side {
            Side::Sender(x) => x.submit_code(),
            Side::Receiver(x) => x.submit_code(),
        }
    }
    pub fn apply(
        &mut self,
        id: Uuid,
        update: Update,
        now: Instant,
    ) -> Option<(shaman_protocol::InviteText, shaman_protocol::InvitePreview)> {
        if self.id != id || self.ended {
            return None;
        }
        use DesktopInteractivePhase as D;
        use LaptopInteractivePhase as L;
        match &mut self.side {
            Side::Sender(x) => {
                match update {
                    Update::Sending(state) => x.apply_state(state, now),
                    Update::SenderAnswer(answer) => x.apply_submit_answer(answer),
                    Update::Cancelled(answer) => x.apply_cancel_answer(answer),
                    Update::Refused { error, .. } => x.apply_open_failed(error.message),
                    _ => return None,
                }
                self.ended = !x.is_live();
                self.status = match &x.phase {
                    D::ShowingFirstCode {
                        submitting: true, ..
                    } => "Sending invite…",
                    D::ShowingFirstCode { .. } => {
                        "Sending invite · Step 1 of 2. Enter this code on the other machine."
                    }
                    D::UncertainDelivery => UNCERTAIN,
                    D::Closed { notice, .. } => notice,
                    D::Handshaking { .. } => "Sending invite · Checking connection",
                    _ => return None,
                }
                .to_owned();
            }
            Side::Receiver(x) => {
                match update {
                    Update::Receiving(InteractiveLaptopState::Delivered {
                        invite,
                        preview,
                        ..
                    }) => {
                        let reason = if x.deadline().is_some_and(|deadline| now >= deadline) {
                            InteractiveLaptopCloseReason::TimedOut
                        } else if matches!(x.phase, L::ShowingSecondCode { .. }) {
                            InteractiveLaptopCloseReason::Delivered
                        } else {
                            InteractiveLaptopCloseReason::ProtocolError
                        };
                        x.apply_state(InteractiveLaptopState::Closed { reason }, now);
                        if reason == InteractiveLaptopCloseReason::Delivered {
                            self.ended = true;
                            return Some((invite, preview));
                        }
                    }
                    Update::Receiving(state) => x.apply_state(state, now),
                    Update::ReceiverAnswer(answer) => x.apply_submit_answer(answer),
                    Update::Refused { error, .. } => x.apply_start_failed(error.message),
                    _ => return None,
                }
                self.ended = !x.is_live();
                self.status = match &x.phase {
                    L::AwaitingFirstCode { .. } => FIRST_STEP,
                    L::ShowingSecondCode { .. } => SECOND_STEP,
                    L::Closed {
                        reason: InteractiveLaptopCloseReason::HandshakeFailed,
                        ..
                    } => CHECK,
                    L::Closed { notice, .. } => notice,
                    _ => return None,
                }
                .to_owned();
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};
    #[test]
    fn only_the_issuer_can_open_all_offered_relays_while_live_and_idle() {
        let mut m = ClientModel::new(shaman_protocol::Workspace::directory(std::env::temp_dir()));
        m.access_reading.ready = true;
        let now = SystemTime::UNIX_EPOCH;
        assert_eq!(m.send_interactively(1, now), Err(OFF));
        let mut settings = shaman_protocol::SettingsSnapshot::default();
        settings.settings.interactive_pairing = true;
        m.take_settings(settings);
        assert!(m.send_interactively(1, now).is_err());
        let relays = ["https://one.example", "https://two.example"];
        let mut ways = vec![Way::Wsl { port: 123 }];
        for serial in 1..=2 {
            let request = shaman_protocol::IssueInviteRequest::offering(ways.clone());
            let id = Uuid::new_v4();
            assert!(m.track_issuance(id, &request));
            assert!(m.finish_issuance(
                id,
                Ok(shaman_protocol::IssuedInvite {
                    direct: vec![],
                    invite: "private".into(),
                    serial,
                    ways: ways.clone(),
                    expires_at: now + Duration::from_secs(10)
                })
            ));
            if serial == 1 {
                assert_eq!(m.send_interactively(1, now), Err(NO_RELAY));
                ways.extend(relays.map(|r| Way::Relay(r.into())));
            }
        }
        assert!(m.send_interactively(1, now).is_err());
        assert_eq!(m.send_interactively(2, now).unwrap().offered_relays, relays);
        m.access_reading.interactive_busy = true;
        assert_eq!(m.send_interactively(2, now), Err(BUSY));
        assert!(m.private_invite(now).is_some());
        m.access_reading.interactive_busy = false;
        assert!(
            m.send_interactively(2, now + Duration::from_secs(10))
                .is_err()
        );
    }

    #[test]
    fn receiving_stays_with_the_selected_pin_and_current_relay() {
        use crate::discovery::{Answer, ConnectRequest, LoginSnapshot};
        use shaman_protocol::{RelayMachine, RelayMachines, RelayMachinesAnswer};
        let mut m = ClientModel::new(shaman_protocol::Workspace::directory(std::env::temp_dir()));
        m.access_reading.ready = true;
        let mut settings = shaman_protocol::SettingsSnapshot::default();
        settings.settings.interactive_pairing = true;
        m.take_settings(settings);
        let relay = "https://home.example";
        let pin = "ab".repeat(32);
        let req = ConnectRequest(2);
        m.discovery.begin(req);
        m.discovery.receive(
            req,
            Answer::Listing(LoginSnapshot::logged_in(vec![relay.into()])),
        );
        m.discovery.answered(
            req,
            RelayMachines {
                address: relay.into(),
                answer: RelayMachinesAnswer::Listed {
                    machines: vec![RelayMachine {
                        fingerprint: pin.clone(),
                        hostname: "home".into(),
                        waiting: true,
                        remote: None,
                    }],
                    cut_short: false,
                },
            },
        );
        m.discovery.select(&pin);
        assert_eq!(m.receive_interactively("different", relay), Err(NO_WAITING));
        assert_eq!(
            m.receive_interactively(&pin, "https://other.example"),
            Err(NO_WAITING)
        );
        let start = Start::Receive(m.receive_interactively(&pin, relay).unwrap());
        m.discovery.look_again(ConnectRequest(3));
        assert_eq!(m.receive_interactively(&pin, relay), Err(NO_WAITING));
        let mut attempt = Attempt::opening(&start, None);
        assert_eq!(attempt.target.as_deref(), Some(pin.as_str()));
        assert!(attempt.status.contains(relay));
        let disconnected = || {
            Update::Receiving(InteractiveLaptopState::Closed {
                reason: InteractiveLaptopCloseReason::Disconnected,
            })
        };
        attempt.apply(Uuid::new_v4(), disconnected(), Instant::now());
        assert!(!attempt.ended);
        attempt.apply(
            start.owner(),
            Update::Receiving(InteractiveLaptopState::Closed {
                reason: InteractiveLaptopCloseReason::HandshakeFailed,
            }),
            Instant::now(),
        );
        attempt.apply(start.owner(), disconnected(), Instant::now());
        assert!(attempt.ended);
        assert_eq!(attempt.status, CHECK);
    }

    #[test]
    fn interactive_delivery_requires_a_live_second_code_before_deadline() {
        let now = Instant::now();
        let relay = "https://relay.example".to_owned();
        for (showing, elapsed) in [(false, 9), (false, 10), (true, 10)] {
            let id = Uuid::new_v4();
            let mut a = Attempt::opening(
                &Start::Receive(StartInteractiveLaptopRequest {
                    owner_id: id,
                    expected_serving_pin: "42".repeat(32),
                    selected_relay: relay.clone(),
                }),
                None,
            );
            let state = if showing {
                InteractiveLaptopState::ShowingSecondCode {
                    role: InteractivePairingRole::LaptopClient,
                    selected_relay: relay.clone(),
                    l_to_d_code: RedactedInteractiveCode::new("K7QF-2MXP"),
                    remaining_ms: 10,
                }
            } else {
                InteractiveLaptopState::AwaitingFirstCode {
                    role: InteractivePairingRole::LaptopClient,
                    selected_relay: relay.clone(),
                    remaining_ms: 10,
                }
            };
            a.apply(id, Update::Receiving(state), now);
            let result = a.apply(
                id,
                Update::Receiving(InteractiveLaptopState::Delivered {
                    invite: shaman_protocol::InviteText("fixture".into()),
                    preview: shaman_protocol::InvitePreview {
                        hostname: "Studio".into(),
                        fingerprint: "42".repeat(32),
                        ways: vec![Way::Relay(relay.clone())],
                        reaches_here: false,
                    },
                    selected_relay: relay.clone(),
                }),
                now + Duration::from_millis(elapsed),
            );
            assert!(result.is_none() && a.ended);
            let expected = if elapsed == 10 {
                InteractiveLaptopCloseReason::TimedOut
            } else {
                InteractiveLaptopCloseReason::ProtocolError
            };
            let Side::Receiver(session) = a.side else {
                unreachable!()
            };
            assert!(
                matches!(session.phase, LaptopInteractivePhase::Closed { reason, .. } if reason == expected)
            );
        }
    }
}
