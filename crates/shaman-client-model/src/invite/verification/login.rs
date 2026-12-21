//! Only a typed refusal of Prepare can open this continuation.
use super::*;
use crate::relays::{CHANGED, Operation, Outcome, Ticket};
use shaman_protocol::{RelayListing, RelayLoginOutcome, RelayState};

#[derive(Clone, Debug)]
pub(super) struct InviteLogin {
    address: String,
    instance: Uuid,
    reviewed: Option<Box<shaman_protocol::Relay>>,
    progress: Progress,
    ticket: Option<Ticket>,
    attempt: Option<Uuid>,
}

/// A private administration reply can precede the corresponding public listing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Progress {
    Listing,
    ReadingAddition,
    AwaitingPush,
    Standing,
}
impl InviteLogin {
    pub(super) fn new(address: String, list: &RelayListing) -> Self {
        let row = list.relays.iter().find(|r| r.address == address);
        let attempt = row
            .and_then(|r| r.login.as_ref())
            .filter(|l| !l.outcome.is_settled())
            .map(|l| l.attempt);
        Self {
            address,
            instance: list.instance,
            reviewed: row.cloned().map(Box::new),
            progress: Progress::Listing,
            ticket: None,
            attempt,
        }
    }
}
impl ClientModel {
    fn invite_login(&self) -> Option<&InviteLogin> {
        self.verification.as_ref()?.login.as_ref()
    }
    pub fn invite_login_open(&self) -> bool {
        self.invite_login().is_some()
    }
    pub fn take_invite_login_problem(
        &mut self,
    ) -> Option<Box<shaman_protocol::IdentityKeyProblem>> {
        self.verification.as_mut()?.login_problem.take()
    }
    pub fn invite_login_action(&self) -> Option<&'static str> {
        let l = self.invite_login()?;
        l.ticket.is_none().then_some(if l.reviewed.is_none() {
            "Add and log in"
        } else if l.attempt.is_some() {
            "Show login"
        } else {
            "Log in"
        })
    }
    pub fn invite_login_display(&self) -> Option<&crate::relays::LoginDisplay> {
        let l = self.invite_login()?;
        self.access_reading.entries.display().filter(|d| {
            d.address == l.address && Some(d.login.attempt) == l.attempt && l.ticket.is_some()
        })
    }
    pub fn invite_login_text(&self) -> Option<String> {
        let l = self.invite_login()?;
        let address = &l.address;
        if l.ticket.is_none() {
            return Some(if l.reviewed.is_none() {
                format!(
                    "This invite needs {address}. Adding it saves the address here, even if you cancel pairing. Serving stays off."
                )
            } else if l.attempt.is_some() {
                format!(
                    "Waiting for the login already in progress at {address}. Back leaves login running."
                )
            } else {
                let warning = self
                    .access_reading
                    .relays
                    .as_ref()
                    .and_then(|list| list.relays.iter().find(|r| r.address == *address))
                    .map(|row| crate::relays::login_warning(row, self.settings().serving.enabled))
                    .unwrap_or_default();
                format!("This invite needs a login at {address}. {warning}")
                    .trim_end()
                    .to_owned()
            });
        }
        if let Some(d) = self.invite_login_display()
            && let Some(i) = &d.login.instructions
        {
            return Some(format!(
                "Relay · {}\nLog in at {} with code {}. {} Back leaves login running.",
                d.address,
                i.verification_uri,
                i.user_code,
                crate::relays::LOGIN_CAUTION
            ));
        }
        Some(format!("Waiting for login at {address}…"))
    }
    pub(super) fn abandon_invite_login(&mut self) {
        if self.invite_login().is_some_and(|l| l.ticket.is_some()) {
            self.hide_relay_login();
        }
    }
    pub(super) fn stop_invite_login(&mut self, message: String) {
        if let Some(v) = &mut self.verification
            && v.login.take().is_some()
        {
            v.result = Some(Box::new(Err(message)));
            self.hide_relay_login();
        }
    }
    pub fn begin_invite_login(&mut self) {
        let Some(l) = self.invite_login().cloned() else {
            return;
        };
        if l.ticket.is_some() || self.access_reading.entries.busy() {
            return;
        }
        if !self.access_reading.relays.as_ref().is_some_and(|list| {
            list.instance == l.instance
                && list.relays.iter().find(|r| r.address == l.address) == l.reviewed.as_deref()
        }) {
            self.stop_invite_login(CHANGED.into());
            return;
        }
        let op = if l.reviewed.is_none() {
            self.relay_addition(&l.address)
        } else {
            self.relay_login_operation(&l.address, false)
        };
        if let Some(op) = op {
            self.ask_invite_relay(op)
        } else {
            self.stop_invite_login(CHANGED.into())
        }
    }
    fn ask_invite_relay(&mut self, op: Operation) {
        let ticket = self.queue_relay(op, crate::relays::Caller::Invite);
        if let Some(l) = self.verification.as_mut().and_then(|v| v.login.as_mut()) {
            l.ticket = Some(ticket)
        }
    }
    pub(crate) fn invite_relay_answer(&mut self, ticket: Ticket, outcome: Outcome) {
        use shaman_protocol::RelayLoginStanding;
        let Some(step) = self
            .verification
            .as_mut()
            .and_then(|v| v.login.as_mut())
            .filter(|l| l.ticket == Some(ticket))
        else {
            return;
        };
        let address = step.address.clone();
        let current = self
            .access_reading
            .relays
            .as_ref()
            .filter(|list| list.instance == step.instance)
            .and_then(|list| list.relays.iter().find(|row| row.address == address));
        let settled = |attempt: Option<Uuid>| {
            current
                .and_then(|row| row.login.as_ref())
                .is_some_and(|login| Some(login.attempt) == attempt && login.outcome.is_settled())
        };
        // Another client may have restored this account without a local
        // device-code attempt. Recheck the draft against that public standing.
        if current.is_some_and(|r| r.state == RelayState::LoggedIn && r.login.is_none()) {
            return;
        }
        let error = match outcome {
            Outcome::Added(Ok(row), refreshed) if row.address == address => {
                let needs_read = refreshed.is_none() && current.is_none();
                let matches = current == Some(row.as_ref());
                step.reviewed = Some(row);
                if needs_read {
                    step.progress = Progress::ReadingAddition;
                    self.ask_invite_relay(Operation::List);
                    return;
                }
                if matches && let Some(op) = self.relay_login_operation(&address, false) {
                    self.ask_invite_relay(op);
                    return;
                }
                CHANGED.into()
            }
            Outcome::List(Ok(_)) if current == step.reviewed.as_deref() => {
                step.progress = Progress::Listing;
                if let Some(op) = self.relay_login_operation(&address, false) {
                    self.ask_invite_relay(op);
                    return;
                }
                CHANGED.into()
            }
            Outcome::List(Err(error)) => {
                format!("Relay saved. Refresh relays before logging in. {error}")
            }
            Outcome::Login(reply) => {
                if settled(step.attempt) {
                    return;
                }
                match reply.result {
                    Ok(
                        RelayLoginStanding::Begun { login }
                        | RelayLoginStanding::UnderWay { login },
                    ) if step.attempt.is_none_or(|a| a == login.attempt) => {
                        if reply.refreshed.is_none() && current == step.reviewed.as_deref() {
                            step.progress = Progress::AwaitingPush;
                        }
                        step.attempt = Some(login.attempt);
                        if settled(step.attempt) {
                            return;
                        }
                        if self.invite_login_display().is_some() {
                            self.ask_invite_relay(Operation::Follow(address, login.attempt));
                            return;
                        }
                        CHANGED.into()
                    }
                    Ok(RelayLoginStanding::Standing { relay })
                        if relay.address == address
                            && relay.state == RelayState::LoggedIn
                            && current.is_some_and(|r| {
                                r == relay.as_ref()
                                    || (reply.refreshed.is_none()
                                        && Some(r) == step.reviewed.as_deref())
                            }) =>
                    {
                        step.progress = Progress::Standing;
                        return;
                    }
                    Err(error) => {
                        if let Some(v) = &mut self.verification {
                            v.login_problem = reply.problem;
                        }
                        error
                    }
                    _ => CHANGED.into(),
                }
            }
            Outcome::Followed { .. } if settled(step.attempt) => return,
            Outcome::Followed {
                result: Ok(login),
                refreshed: None,
            } if Some(login.attempt) == step.attempt => {
                if let Some(end) = crate::relays::login_ended(&address, &login.outcome)
                    && end.failed
                {
                    end.text
                } else {
                    // A successful follower can also beat the public push.
                    return;
                }
            }
            Outcome::Added(Err(error), _)
            | Outcome::Followed {
                result: Err(error), ..
            } => error,
            _ => CHANGED.into(),
        };
        self.stop_invite_login(error)
    }
    /// Called on ordered standing as well as private answers. Success can
    /// precede the follower's reply when a different window finishes first.
    pub fn resume_invite_draft(&mut self) -> Option<Verify> {
        self.invite_login()?;
        let Review::Ready { name, preview, .. } = self.invite_review()? else {
            return None;
        };
        let inputs = (name.clone(), preview.ways.clone());
        if self.take_invite_resume(&inputs.0, &inputs.1) {
            self.verify_draft()
        } else {
            None
        }
    }
    pub fn take_invite_resume(&mut self, name: &str, ways: &[shaman_protocol::Way]) -> bool {
        let Some(l) = self.invite_login() else {
            return false;
        };
        let row = self
            .access_reading
            .relays
            .as_ref()
            .filter(|list| list.instance == l.instance)
            .and_then(|list| list.relays.iter().find(|r| r.address == l.address));
        let Some(row) = row else {
            if (l.reviewed.is_none() || l.progress == Progress::ReadingAddition)
                && self
                    .access_reading
                    .relays
                    .as_ref()
                    .is_some_and(|list| list.instance == l.instance)
            {
                return false;
            }
            self.stop_invite_login(CHANGED.into());
            return false;
        };
        let standing = row.state == RelayState::LoggedIn;
        let login = row.login.as_ref();
        let complete = if l.progress == Progress::Standing {
            true
        } else if let Some(attempt) = l.attempt {
            match login {
                Some(login) if login.attempt == attempt => match &login.outcome {
                    RelayLoginOutcome::Pending => return false,
                    RelayLoginOutcome::Done { account } => {
                        standing && row.account.as_ref() == Some(account)
                    }
                    RelayLoginOutcome::Refused { .. } => {
                        if let Some(end) = crate::relays::login_ended(&l.address, &login.outcome) {
                            self.stop_invite_login(end.text);
                        }
                        return false;
                    }
                },
                None if standing => true,
                _ if l.progress == Progress::AwaitingPush && Some(row) == l.reviewed.as_deref() => {
                    return false;
                }
                _ => false,
            }
        } else if standing && login.is_none() {
            true
        } else {
            return false;
        };
        if !complete {
            self.stop_invite_login(CHANGED.into());
            return false;
        }
        let unchanged = self.verification.as_ref().is_some_and(|v| {
            v.name == name
                && v.ways == ways
                && validate_remote_name(name).is_ok()
                && !self
                    .remotes()
                    .listed()
                    .iter()
                    .any(|r| r.name == name && r.fingerprint != v.fingerprint)
        });
        if !unchanged || self.invite_name_error().is_some() {
            self.stop_invite_login(REVIEW_CHANGED.into());
            return false;
        }
        if !self.pairing.resumed {
            self.pairing.resumed = true;
            self.leave_verification();
            return true;
        }
        self.stop_invite_login("Logged in. Verify the machine again.".into());
        false
    }
}
