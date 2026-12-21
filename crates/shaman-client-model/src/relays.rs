//! Local relay management. Public listings carry progress, never instructions.
use shaman_protocol::{
    IdentityKeyProblem, RelayLogin, RelayLoginOutcome, RelayLoginRefusal, RelayLoginStanding,
};
use shaman_protocol::{Relay, RelayListing, RelayRemoval, RelayReview, RelayState};

use crate::{access::AccessFlow, client::ClientModel};
use uuid::Uuid;

/// What is said of a login that ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoginEnded {
    pub text: String,
    /// Whether it says the login formed no Login.
    pub failed: bool,
}

/// What is said of a login at `address` that ended in `outcome`; nothing of one
/// still under way.
pub fn login_ended(address: &str, outcome: &RelayLoginOutcome) -> Option<LoginEnded> {
    let refused = |text: String| LoginEnded { text, failed: true };
    Some(match outcome {
        RelayLoginOutcome::Pending => return None,
        RelayLoginOutcome::Done { account } => LoginEnded {
            text: format!("Logged in at {address} as {}", account.username),
            failed: false,
        },
        RelayLoginOutcome::Refused {
            reason: RelayLoginRefusal::NotAdmitted,
            ..
        } => refused(format!(
            "You are not admitted to {address}; ask the relay's operator to admit you"
        )),
        RelayLoginOutcome::Refused {
            reason: RelayLoginRefusal::LoginsCapReached { limit },
            ..
        } => refused(format!(
            "Your account already has {} logged in at {address}, as many as the relay's \
             operator allows; remove the relay from a server that no longer needs it, or ask \
             the operator to raise the cap",
            servers(*limit)
        )),
        RelayLoginOutcome::Refused { reason, message } => {
            let help = match reason {
                RelayLoginRefusal::Expired => "Code expired. Start new login.",
                RelayLoginRefusal::Denied => "Login denied. Log in again when ready.",
                RelayLoginRefusal::Interrupted => {
                    "Login interrupted. Check the refreshed status before trying again."
                }
                RelayLoginRefusal::Unavailable => "Login temporarily unavailable. Try again later.",
                RelayLoginRefusal::Unrecorded => {
                    "The login may exist at the relay. Fix the local save failure before logging in again."
                }
                _ => unreachable!(),
            };
            refused(format!("The login at {address} ended: {message}. {help}"))
        }
    })
}

pub fn servers(count: u32) -> String {
    if count == 1 {
        "1 server".to_owned()
    } else {
        format!("{count} servers")
    }
}

pub const LOGIN_CAUTION: &str = "Approve only a code you requested for this machine.";
pub const BROWSER_FAILED: &str =
    "Could not open the browser. Visit the website on any device and enter the code.";

pub fn login_label(row: &Relay) -> Option<&'static str> {
    match row.login.as_ref().map(|l| &l.outcome) {
        Some(RelayLoginOutcome::Pending) => Some("Show login"),
        _ if row.state == RelayState::Unreachable => None,
        Some(RelayLoginOutcome::Refused {
            reason: RelayLoginRefusal::Expired,
            ..
        }) => Some("Start new login"),
        _ if row.state == RelayState::LoginNeeded => Some("Log in"),
        _ => Some("Log in again"),
    }
}

pub fn availability(row: &Relay, serving: bool) -> &'static str {
    if !row.serve_through {
        return "Off";
    }
    match (serving, row.state) {
        (false, RelayState::LoginNeeded) => "On after login and when serving starts",
        (true, RelayState::LoginNeeded) => "On after login",
        (false, RelayState::Unreachable) => "On when serving starts · Waiting for relay",
        (true, RelayState::Unreachable) => "On · Waiting for relay",
        (false, RelayState::LoggedIn) => "On when serving starts",
        (true, RelayState::LoggedIn) => "On",
    }
}

pub fn serving_notice(address: &str, status: &str) -> String {
    format!("{address} · Serve through · {status}")
}

pub fn serving_confirmation(address: &str, on: bool) -> String {
    if on {
        format!(
            "Serve through {address}? Paired devices can reach this machine through this relay once serving is on and you’re logged in. Your global serving setting and login stay unchanged."
        )
    } else {
        format!(
            "Stop serving through {address}? Devices may lose connectivity. Other ways and pairings remain."
        )
    }
}

const RESUME_WARNING: &str = "Serving through this relay can resume.";

pub fn resume_warning(row: &Relay, serving: bool) -> Option<&'static str> {
    (serving && row.serve_through && row.state == RelayState::LoginNeeded).then_some(RESUME_WARNING)
}

pub fn login_warning(row: &Relay, serving: bool) -> String {
    let mut message = String::new();
    if let Some(account) = &row.account {
        message = format!(
            "Current account · {} ({}). Renewing can restore its other machines. Approving a different account moves this login and can interrupt connections to machines on the previous account. ",
            account.username, account.provider
        );
    }
    if let Some(warning) = resume_warning(row, serving) {
        message.push_str(warning);
        message.push(' ');
    }
    message.push_str(LOGIN_CAUTION);
    message
}

#[derive(Clone, Debug)]
pub struct LoginAnswer {
    pub address: String,
    pub result: Result<RelayLoginStanding, String>,
    pub problem: Option<Box<IdentityKeyProblem>>,
    pub refreshed: Option<RelayListing>,
}

#[derive(Clone, Debug)]
pub struct LoginDisplay {
    pub address: String,
    pub login: RelayLogin,
}

pub const CHANGED: &str = "Relays changed. Review the entry again.";
pub fn already_listed(address: &str) -> String {
    format!("Already listed · {address}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServingReview {
    pub address: String,
    pub on: bool,
    pub listing: shaman_protocol::RelayLoginReview,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    List,
    Add(String),
    Login {
        address: String,
        afresh: bool,
        revision: u64,
    },
    Follow(String, Uuid),
    Serve(ServingReview),
    Remove(String, RelayReview),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub id: u64,
    pub instance: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub ticket: Ticket,
    pub operation: Operation,
}

#[derive(Clone, Debug)]
pub enum Outcome {
    List(Result<RelayListing, String>),
    Login(Box<LoginAnswer>),
    Followed {
        result: Result<RelayLogin, String>,
        refreshed: Option<RelayListing>,
    },
    Added(Result<Box<Relay>, String>, Option<RelayListing>),
    Served(Result<Box<Relay>, String>, Option<RelayListing>),
    Removed(Result<RelayRemoval, String>),
}

#[derive(Clone, Debug)]
pub struct Answer {
    pub ticket: Ticket,
    pub outcome: Outcome,
}

pub fn removed_untold(address: &str) -> String {
    format!("Removed {address}; the relay was not told, because its address is no longer used")
}
pub fn removal_message(result: &RelayRemoval) -> String {
    let address = &result.address;
    if result.acknowledged {
        return format!("Removed {address}");
    }
    let reason = if result.address_unusable {
        removed_untold(address)
    } else {
        format!("Removed {address} here; the relay did not answer")
    };
    format!(
        "{reason}. Anyone who can prove this identity may still use the login. Ask the relay operator to remove it."
    )
}

pub fn confirmation(entry: &Relay, review: &RelayReview) -> String {
    let names = review
        .machines
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let affected = if names.is_empty() {
        String::new()
    } else {
        format!(" {names} may lose connectivity.")
    };
    let pending = if entry
        .login
        .as_ref()
        .is_some_and(|login| !login.outcome.is_settled())
    {
        "Pending login ends."
    } else {
        "No pending login."
    };
    format!(
        "Remove {}? {}. {pending}{affected} Pairings and grants remain. Other ways may work.",
        entry.address,
        summary(entry, None)
    )
}

pub fn duplicate(entries: &[Relay], address: &str) -> Option<usize> {
    let canonical = shaman_protocol::holdable_relay_address(address.trim())?;
    entries.iter().position(|entry| entry.address == canonical)
}
pub fn usable(entry: &Relay) -> bool {
    shaman_protocol::holdable_relay_address(&entry.address).as_ref() == Some(&entry.address)
}
pub fn summary(entry: &Relay, global: Option<bool>) -> String {
    let source = entry.pinned_in.as_deref().unwrap_or("Added locally");
    let account = entry.account.as_ref().map_or_else(
        || "Unknown".into(),
        |a| format!("{} ({})", a.username, a.provider),
    );
    let status = if !usable(entry) {
        "Unusable address".to_owned()
    } else {
        match entry.state {
            RelayState::LoginNeeded => "Login needed".to_owned(),
            RelayState::LoggedIn => "Logged in".to_owned(),
            RelayState::Unreachable => entry.unreachable.as_ref().map_or_else(
                || "Unreachable".to_owned(),
                |why| format!("Unreachable · {}", why.message),
            ),
        }
    };
    let pending = if entry
        .login
        .as_ref()
        .is_some_and(|l| !l.outcome.is_settled())
    {
        " · Login pending"
    } else {
        ""
    };
    let serving = global.map_or(if entry.serve_through { "On" } else { "Off" }, |enabled| {
        availability(entry, enabled)
    });
    format!(
        "Source · {source}   Account · {account}   Login · {status}{pending}   Serve through · {serving}"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Caller {
    Surface(u64),
    Invite,
}

#[derive(Clone, Debug)]
struct Pending {
    ticket: Ticket,
    caller: Caller,
    operation: Operation,
    observed: bool,
    invalidated: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Entries {
    pub serving_review: Option<ServingReview>,
    pub review: Option<(String, RelayReview)>,
    pub notice: String,
    pending: Option<Pending>,
    followers: Vec<Pending>,
    display: Option<LoginDisplay>,
    browser_failure: Option<Uuid>,
    add_login: Option<String>,
    identity_login: Option<(String, shaman_protocol::RelayLoginReview, bool)>,
    queued: Option<Request>,
    next: u64,
}

impl Entries {
    pub fn browser_failed(&self, attempt: Uuid) -> bool {
        self.browser_failure == Some(attempt)
    }
    pub fn display(&self) -> Option<&LoginDisplay> {
        self.display.as_ref()
    }
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub(crate) fn reset(&mut self) {
        *self = Self {
            next: self.next,
            ..Self::default()
        };
    }
    fn changed(&mut self) {
        if self.review.take().is_some() | self.serving_review.take().is_some() {
            self.notice = CHANGED.into();
        }
    }
    pub(crate) fn machines_changed(&mut self, remotes: &[shaman_protocol::Remote]) {
        if let Some((address, review)) = &self.review
            && review.clone().with_machines(address, remotes) != *review
        {
            self.changed();
        }
    }
}

impl AccessFlow {
    pub(crate) fn receive_relays(&mut self, listing: &RelayListing) {
        let entries = &mut self.entries;
        if let Some(old) = &self.relays {
            if old.instance != listing.instance {
                entries.reset();
            } else if old.revision >= listing.revision {
                return;
            } else {
                entries.changed();
            }
        }
        // A removal followed by re-addition is a new target even at the same URL.
        // A skipped revision may hide that transition, so do not apply its answer.
        if let Some(pending) = &mut entries.pending {
            let present = |address: &str| listing.relays.iter().any(|r| r.address == address);
            let observed = match &pending.operation {
                Operation::List
                | Operation::Serve(..)
                | Operation::Login { .. }
                | Operation::Follow(..) => None,
                Operation::Add(address) => Some(present(address)),
                Operation::Remove(address, _) => Some(!present(address)),
            };
            if let Some(observed) = observed {
                if (pending.observed && !observed)
                    || self
                        .relays
                        .as_ref()
                        .is_some_and(|old| listing.revision > old.revision.saturating_add(1))
                {
                    // An add has a waiting form. Retain its caller so that its
                    // answer can close that wait without resuming a stale action.
                    if matches!(pending.operation, Operation::Add(_)) {
                        pending.invalidated = true;
                    } else {
                        entries.pending = None;
                    }
                    entries.add_login = None;
                    entries.queued = None;
                    entries.notice = CHANGED.into();
                } else {
                    pending.observed = observed;
                }
            }
        }
        if let Some(display) = &entries.display {
            let held = listing
                .relays
                .iter()
                .find(|r| r.address == display.address)
                .and_then(|r| r.login.as_ref())
                .filter(|l| l.attempt == display.login.attempt);
            if held.is_none_or(|l| l.outcome.is_settled()) {
                entries.notice = held
                    .and_then(|l| login_ended(&display.address, &l.outcome))
                    .map_or_else(
                        || "Login ended or was replaced. Review the relay again.".into(),
                        |end| end.text,
                    );
                entries.display = None;
            }
        }
        self.relays = Some(listing.public_progress());
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RelayLoginLapse {
    address: String,
    id: Uuid,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Recovery {
    observed: Option<(Uuid, u64)>,
    heard: std::collections::HashSet<RelayLoginLapse>,
    pending: Vec<RelayLoginLapse>,
    claiming: Vec<RelayLoginLapse>,
    logged_in: std::collections::HashSet<String>,
    pub(crate) retries: Vec<(shaman_protocol::Outlook, String)>,
}

pub fn lapse_lasts(relays: &[Relay], address: &str, lapse: Uuid) -> bool {
    relays.iter().any(|r| {
        r.address == address
            && r.state != RelayState::LoggedIn
            && r.login_needed_notice.is_none_or(|id| id == lapse)
    })
}

pub const LOGIN_TO_RECONNECT: &str = "Log in to reconnect";
/// The action supported by local evidence. A transport failure does not
/// authorise creating an entry or replacing an existing account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayRemedy {
    Login,
    Add,
    Review,
    Refresh,
}

impl RelayRemedy {
    pub fn label(self) -> &'static str {
        match self {
            Self::Login => LOGIN_TO_RECONNECT,
            Self::Add => "Review and add relay",
            Self::Review => "Review relay",
            Self::Refresh => "Open relays",
        }
    }
}

/// Local action for an interruption, chosen before either client renders it.
/// Reviewing a different account must never renew credentials automatically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryAction {
    Retry,
    Relay {
        address: String,
        remedy: RelayRemedy,
    },
    Details {
        summary: &'static str,
        explanation: &'static str,
    },
}

impl RecoveryAction {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Retry => "Try again",
            Self::Relay { remedy, .. } => remedy.label(),
            Self::Details { .. } => "Review connection details",
        }
    }
}

pub fn ends_transport_recovery(status: shaman_protocol::RemoteStatus) -> bool {
    use shaman_protocol::RemoteStatus::*;
    matches!(status, Revoked | Behind | Ahead)
}

pub fn login_notice(address: &str) -> String {
    format!("Login needed at {address}")
}

impl ClientModel {
    pub fn relay_remedy(&self, address: &str) -> RelayRemedy {
        let Some(list) = &self.access_reading.relays else {
            return RelayRemedy::Refresh;
        };
        match list.relays.iter().find(|r| r.address == address) {
            None => RelayRemedy::Add,
            Some(row) if row.state == RelayState::LoginNeeded && usable(row) => RelayRemedy::Login,
            Some(_) => RelayRemedy::Review,
        }
    }

    pub fn recovery_action(
        &self,
        origin: &shaman_protocol::Outlook,
        checked: Option<shaman_protocol::RemoteStatus>,
        wrong_pin: bool,
        reason: Option<&shaman_protocol::UnreachableReason>,
    ) -> RecoveryAction {
        use crate::connectivity::{PAUSED_ACCESS_REMEDY, WRONG_PIN_ATTEMPT_MESSAGE};
        use shaman_protocol::{RemoteStatus as Status, UnreachableReason as Reason};
        let remote = origin
            .remote_name()
            .and_then(|name| self.remotes().named(name));
        let status = remote
            .map(|r| r.status)
            .filter(|s| ends_transport_recovery(*s))
            .or(checked);
        let details = |summary, explanation| RecoveryAction::Details {
            summary,
            explanation,
        };
        match status {
            Some(Status::Revoked) => {
                return details(
                    "Pairing ended",
                    "Pair again with a fresh invite in the terminal.",
                );
            }
            Some(Status::Behind) => {
                return details(
                    "Update Shaman there",
                    "Update Shaman on the remote machine. The pairing stays in place.",
                );
            }
            Some(Status::Ahead) => {
                return details(
                    "Update Shaman here",
                    "Update Shaman on this machine. The pairing stays in place.",
                );
            }
            _ => {}
        }
        match self.access_on(origin).barred() {
            Some(crate::remote_access::Barred::Paused) => {
                return details("Access paused", PAUSED_ACCESS_REMEDY);
            }
            Some(crate::remote_access::Barred::SessionsNotAllowed) => {
                return details(
                    "Session access unavailable",
                    "Ask the remote machine’s owner to allow reading sessions.",
                );
            }
            None => {}
        }
        let relay = match reason.and_then(|r| self.current_transport_reason(r)) {
            Some(Reason::RelayDifferentAccounts { relay, .. }) => {
                Some((relay, RelayRemedy::Review))
            }
            Some(Reason::RelayLoginNeeded { relay }) => Some((relay, self.relay_remedy(relay))),
            _ => None,
        };
        if let Some((address, remedy)) = relay
            && (remedy == RelayRemedy::Login || !wrong_pin)
        {
            return RecoveryAction::Relay {
                address: address.clone(),
                remedy,
            };
        }
        if wrong_pin {
            details("Wrong server identity", WRONG_PIN_ATTEMPT_MESSAGE)
        } else {
            RecoveryAction::Retry
        }
    }

    pub fn recovery_reason(
        &self,
        origin: &shaman_protocol::Outlook,
    ) -> Option<&shaman_protocol::UnreachableReason> {
        let reason = self.connection().unreachable_reason(origin)?;
        if origin
            .remote_name()
            .and_then(|name| self.remotes().named(name))
            .is_some_and(|r| ends_transport_recovery(r.status))
        {
            return None;
        }
        self.current_transport_reason(reason)
    }

    pub fn current_transport_reason<'a>(
        &self,
        reason: &'a shaman_protocol::UnreachableReason,
    ) -> Option<&'a shaman_protocol::UnreachableReason> {
        if reason
            .relay_login_needed()
            .is_some_and(|a| self.login_recovery.logged_in.contains(a))
        {
            None
        } else {
            Some(reason)
        }
    }

    pub fn observe_local_relays(&mut self) {
        let Some(list) = self.access_reading.relays.take() else {
            self.reset_login_recovery();
            return;
        };
        if self.login_recovery.observed != Some((list.instance, list.revision)) {
            self.observe_relay_recovery(&list.relays);
            self.login_recovery.observed = Some((list.instance, list.revision));
        }
        self.access_reading.relays = Some(list);
    }

    pub fn reset_login_recovery(&mut self) {
        self.login_recovery = Recovery::default();
    }

    /// Observe only accepted listings. A grant may remove the notice request
    /// before the claim reply arrives, without ending the lapse.
    pub fn observe_relay_recovery(&mut self, rows: &[Relay]) -> bool {
        let mut newly_logged_in = Vec::new();
        let state = &mut self.login_recovery;
        state.pending.retain(|RelayLoginLapse { address, id }| {
            rows.iter()
                .any(|r| r.address == *address && r.login_needed_notice == Some(*id))
        });
        state
            .claiming
            .retain(|l| lapse_lasts(rows, &l.address, l.id));
        state.heard.retain(|l| lapse_lasts(rows, &l.address, l.id));
        let mut fresh = false;
        for row in rows {
            if let Some(id) = row.login_needed_notice
                && state.heard.insert(RelayLoginLapse {
                    address: row.address.clone(),
                    id,
                })
            {
                state.pending.push(RelayLoginLapse {
                    address: row.address.clone(),
                    id,
                });
                fresh = true;
            }
            if row.state == RelayState::LoggedIn && !state.logged_in.contains(&row.address) {
                newly_logged_in.push(&row.address);
            }
        }
        state.logged_in = rows
            .iter()
            .filter(|r| r.state == RelayState::LoggedIn)
            .map(|r| r.address.clone())
            .collect();
        let next = self
            .connection()
            .recoveries()
            .filter_map(|(origin, status)| {
                let relay = status.unreachable.as_ref()?.relay_login_needed()?;
                newly_logged_in
                    .iter()
                    .any(|a| a.as_str() == relay)
                    .then(|| (origin.clone(), relay.to_owned()))
            })
            .collect::<Vec<_>>();
        for pair in next {
            if !self.login_recovery.retries.contains(&pair) {
                self.login_recovery.retries.push(pair);
            }
        }
        fresh
    }

    pub fn pending_login_claim(&self) -> Option<Uuid> {
        self.login_recovery.pending.first().map(|l| l.id)
    }

    pub fn take_login_claims(&mut self) -> Vec<(String, Uuid)> {
        let pending = std::mem::take(&mut self.login_recovery.pending);
        self.login_recovery.claiming.extend(pending.iter().cloned());
        pending.into_iter().map(|l| (l.address, l.id)).collect()
    }

    pub fn accept_login_claim(&mut self, address: &str, id: Uuid, claimed: bool) -> bool {
        let waiting = &mut self.login_recovery.claiming;
        let Some(i) = waiting
            .iter()
            .position(|l| l.address == address && l.id == id)
        else {
            return false;
        };
        waiting.remove(i);
        claimed
    }

    pub fn take_login_retries(&mut self) -> Vec<shaman_protocol::Outlook> {
        std::mem::take(&mut self.login_recovery.retries)
            .into_iter()
            .filter_map(|(origin, address)| {
                (self.login_recovery.logged_in.contains(&address)
                    && self.connection().relay_login_needed(&origin) == Some(address.as_str())
                    && !origin
                        .remote_name()
                        .and_then(|name| self.remotes().named(name))
                        .is_some_and(|r| ends_transport_recovery(r.status))
                    && self.access_on(&origin).barred().is_none()
                    && !self.is_origin_retrying(&origin))
                .then_some(origin)
            })
            .collect()
    }
}
impl ClientModel {
    pub fn relay_listing(&mut self, listing: &RelayListing) {
        if self
            .access_reading
            .relays
            .as_ref()
            .is_none_or(|current| current.instance == listing.instance)
        {
            self.discovery.observe(listing);
            self.access_reading.receive_relays(listing);
        }
    }
    pub fn hide_relay_login(&mut self) -> bool {
        let entries = &mut self.access_reading.entries;
        entries.browser_failure = None;
        let mut hidden = entries.display.take().is_some()
            | entries.add_login.take().is_some()
            | entries.identity_login.take().is_some();
        if matches!(
            entries.pending.as_ref().map(|p| &p.operation),
            Some(Operation::Login { .. })
        ) {
            entries.pending = None;
            entries.queued = None;
            hidden = true;
        }
        hidden
    }
    pub fn relay_browser_failed(&mut self, attempt: Uuid) {
        self.access_reading.entries.browser_failure = Some(attempt);
    }
    pub fn relay_login_operation(&self, address: &str, renew: bool) -> Option<Operation> {
        let list = self.access_reading.relays.as_ref()?;
        let row = list
            .relays
            .iter()
            .find(|r| r.address == address && usable(r))?;
        login_label(row)?;
        Some(Operation::Login {
            address: address.into(),
            revision: list.revision,
            afresh: renew
                && row.state == RelayState::LoggedIn
                && !row.login.as_ref().is_some_and(|l| !l.outcome.is_settled()),
        })
    }
    pub fn defer_relay_login(&mut self, address: &str, renew: bool) {
        if let Some(list) = &self.access_reading.relays {
            self.access_reading.entries.identity_login =
                Some((address.into(), list.login_review(), renew));
        }
    }
    pub fn resume_relay_login(&mut self, address: &str) -> Option<Operation> {
        let (target, review, renew) = self.access_reading.entries.identity_login.take()?;
        let list = self.access_reading.relays.as_ref()?;
        if target != address || review != list.login_review() {
            self.access_reading.entries.notice = CHANGED.into();
            return None;
        }
        self.relay_login_operation(address, renew)
    }
    pub fn add_then_login(&mut self, input: &str) -> Option<Operation> {
        let Operation::Add(address) = self.relay_addition(input)? else {
            return None;
        };
        self.access_reading.entries.add_login = Some(address.clone());
        Some(Operation::Add(address))
    }
    pub fn take_added_login(&mut self, address: &str) -> bool {
        self.access_reading.entries.add_login.take().as_deref() == Some(address)
    }
    pub fn review_relay_serving(&mut self, address: &str, on: bool) -> Option<Operation> {
        let list = self.access_reading.relays.as_ref()?;
        let row = list
            .relays
            .iter()
            .find(|r| r.address == address && usable(r))?;
        if row.serve_through == on {
            return None;
        }
        let target = ServingReview {
            address: address.to_owned(),
            on,
            listing: list.login_review(),
        };
        let entries = &mut self.access_reading.entries;
        entries.review = None;
        entries.notice.clear();
        if entries.serving_review.take().as_ref() == Some(&target) {
            Some(Operation::Serve(target))
        } else {
            entries.serving_review = Some(target);
            None
        }
    }
    pub fn cancel_relay_serving(&mut self) -> bool {
        self.access_reading.entries.serving_review.take().is_some()
    }
    pub fn cancel_relay_review(&mut self) -> bool {
        self.access_reading.entries.review.take().is_some()
    }
    pub fn review_relay_removal(&mut self, address: &str) -> Option<Operation> {
        let listing = self.access_reading.relays.as_ref()?;
        let row = listing.relays.iter().find(|r| r.address == address)?;
        let review = listing
            .review()
            .with_machines(address, self.remotes().listed());
        let entries = &mut self.access_reading.entries;
        entries.serving_review = None;
        if row.pinned_in.is_some() {
            entries.review = None;
            return None;
        }
        let target = (address.to_owned(), review);
        if entries.review.as_ref() != Some(&target) {
            entries.notice.clear();
            entries.review = Some(target);
            return None;
        }
        entries.review = None;
        Some(Operation::Remove(target.0, target.1))
    }
    pub fn relay_addition(&mut self, input: &str) -> Option<Operation> {
        let Some(address) = shaman_protocol::holdable_relay_address(input.trim()) else {
            self.access_reading.entries.notice =
                "Use an HTTPS address or HTTP on loopback only.".into();
            return None;
        };
        if self
            .access_reading
            .relays
            .as_ref()
            .is_some_and(|l| duplicate(&l.relays, &address).is_some())
        {
            self.access_reading.entries.notice = already_listed(&address);
            return None;
        }
        Some(Operation::Add(address))
    }
    /// The caller number routes the accepted answer to a particular terminal surface.
    /// The ticket is local to this model and remains unique across reattachments.
    pub fn ask_relay(&mut self, operation: Operation, caller: u64) {
        self.queue_relay(operation, Caller::Surface(caller));
    }
    pub(crate) fn queue_relay(&mut self, operation: Operation, caller: Caller) -> Ticket {
        let instance = self
            .access_reading
            .relays
            .as_ref()
            .map(|l| l.instance)
            .or_else(|| self.connection().identity().map(|i| i.instance_id))
            .unwrap_or_default();
        let entries = &mut self.access_reading.entries;
        entries.next += 1;
        let ticket = Ticket {
            id: entries.next,
            instance,
        };
        if let Operation::Follow(address, _) = &operation {
            entries
                .followers
                .retain(|p| !matches!(&p.operation,Operation::Follow(a, _) if a == address));
            entries.followers.push(Pending {
                ticket,
                caller,
                operation: operation.clone(),
                observed: false,
                invalidated: false,
            });
            entries.queued = Some(Request { ticket, operation });
            return ticket;
        }
        if !matches!(operation, Operation::Serve(..)) {
            entries.display = None;
            entries.browser_failure = None;
        }
        entries.review = None;
        entries.serving_review = None;
        entries.notice.clear();
        entries.pending = Some(Pending {
            ticket,
            caller,
            operation: operation.clone(),
            observed: false,
            invalidated: false,
        });
        entries.queued = Some(Request { ticket, operation });
        ticket
    }
    pub fn take_relay_request(&mut self) -> Option<Request> {
        self.access_reading.entries.queued.take()
    }
    pub fn take_relay_answer(&mut self, answer: Answer) -> Option<(u64, Outcome)> {
        let ticket = answer.ticket;
        match self.accept_relay_answer(answer)? {
            (Caller::Surface(id), outcome) => Some((id, outcome)),
            (Caller::Invite, outcome) => {
                self.invite_relay_answer(ticket, outcome);
                None
            }
        }
    }
    fn accept_relay_answer(&mut self, answer: Answer) -> Option<(Caller, Outcome)> {
        let entries = &mut self.access_reading.entries;
        if let Outcome::Followed { result, refreshed } = &answer.outcome {
            let index = entries
                .followers
                .iter()
                .position(|p| p.ticket == answer.ticket)?;
            let follower = entries.followers.remove(index);
            let Operation::Follow(address, attempt) = follower.operation else {
                return None;
            };
            if let Some(list) = refreshed {
                self.relay_listing(list);
            }
            let entries = &mut self.access_reading.entries;
            if entries
                .display
                .as_ref()
                .is_some_and(|d| d.address == address && d.login.attempt == attempt)
            {
                match result {
                    Ok(login) if login.attempt == attempt => {
                        if let Some(end) = login_ended(&address, &login.outcome) {
                            entries.display = None;
                            entries.notice = end.text;
                        }
                    }
                    Err(_) if refreshed.is_some() => {}
                    _ => {
                        entries.display = None;
                        entries.notice =
                            "Login progress interrupted. Refresh relays to check the login.".into();
                    }
                }
            }
            if result.as_ref().is_ok_and(|login| login.attempt != attempt) {
                return Some((
                    follower.caller,
                    Outcome::Followed {
                        result: Err(CHANGED.into()),
                        refreshed: refreshed.clone(),
                    },
                ));
            }
            return Some((follower.caller, answer.outcome));
        }
        let pending = entries.pending.as_ref()?;
        if pending.ticket != answer.ticket {
            return None;
        }
        if let Outcome::Login(reply) = &answer.outcome
            && !matches!(&pending.operation, Operation::Login { address, .. } if address == &reply.address)
        {
            return None;
        }
        let caller = pending.caller;
        if let Outcome::Served(result, refreshed) = answer.outcome {
            let Operation::Serve(ServingReview {
                address,
                on,
                listing: review,
            }) = &pending.operation
            else {
                return None;
            };
            let (address, on, review) = (address.clone(), *on, *review);
            entries.pending = None;
            if let Some(list) = &refreshed {
                self.relay_listing(list);
            }
            let list = self
                .access_reading
                .relays
                .as_ref()
                .filter(|l| l.instance == review.instance)?;
            let current = list.relays.iter().find(|r| r.address == address);
            let known = refreshed
                .as_ref()
                .is_some_and(|l| l.instance == review.instance && l.revision >= review.revision)
                || list.revision > review.revision;
            let result = match (result, current) {
                (Ok(row), _) if row.address != address || row.serve_through != on => {
                    Err(CHANGED.into())
                }
                (Ok(row), _) if !known => Ok(row),
                (Ok(_), Some(row)) if row.serve_through == on => Ok(Box::new(row.clone())),
                (Err(error), _) => Err(error),
                _ => Err(CHANGED.into()),
            };
            let status = match (&result, current) {
                (Ok(row), _) => availability(row, self.settings().serving.enabled),
                (Err(_), _) if !known => "Change unconfirmed. Refresh relays.",
                (_, Some(row)) => availability(row, self.settings().serving.enabled),
                (_, None) => "Relay removed. Pairings remain.",
            };
            let notice = serving_notice(&address, status);
            let result = result.map_err(|e| format!("{e} {notice}"));
            self.access_reading.entries.notice = result.as_ref().err().cloned().unwrap_or(notice);
            return Some((caller, Outcome::Served(result, refreshed)));
        }
        let reviewed_revision = match pending.operation {
            Operation::Login { revision, .. } => Some(revision),
            _ => None,
        };
        if let Outcome::Added(_, Some(list)) = &answer.outcome {
            self.relay_listing(list);
            if self.access_reading.entries.pending.as_ref()?.ticket != answer.ticket {
                return None;
            }
        }
        let entries = &mut self.access_reading.entries;
        if entries.pending.take()?.invalidated {
            entries.notice = CHANGED.into();
            return Some((caller, Outcome::Added(Err(CHANGED.into()), None)));
        }
        match &answer.outcome {
            Outcome::Served(..) | Outcome::Followed { .. } => unreachable!(),
            Outcome::Login(reply) => {
                if let Some(list) = &reply.refreshed {
                    self.relay_listing(list);
                }
                let access = &mut self.access_reading;
                let current = access
                    .relays
                    .as_ref()
                    .filter(|l| l.instance == answer.ticket.instance)
                    .and_then(|l| l.relays.iter().find(|r| r.address == reply.address));
                let entries = &mut access.entries;
                match &reply.result {
                    Ok(
                        RelayLoginStanding::Begun { login }
                        | RelayLoginStanding::UnderWay { login },
                    ) => {
                        let progress = current
                            .and_then(|r| r.login.as_ref())
                            .filter(|l| l.attempt == login.attempt);
                        // The PUT can reach us before the public push even if
                        // the GET failed. A newer snapshot still takes priority.
                        let awaiting_push = reply.refreshed.is_none()
                            && current.is_some()
                            && access.relays.as_ref().map(|l| l.revision) == reviewed_revision
                            && matches!(reply.result, Ok(RelayLoginStanding::Begun { .. }));
                        if !awaiting_push && progress.is_none_or(|l| l.outcome.is_settled()) {
                            entries.notice = progress
                                .and_then(|l| login_ended(&reply.address, &l.outcome))
                                .map_or_else(|| CHANGED.into(), |l| l.text);
                            if caller == Caller::Invite {
                                return Some((caller, answer.outcome));
                            }
                            let mut ended = reply.clone();
                            ended.result = Err(entries.notice.clone());
                            return Some((caller, Outcome::Login(ended)));
                        }
                        entries.display = Some(LoginDisplay {
                            address: reply.address.clone(),
                            login: login.clone(),
                        });
                    }
                    Ok(RelayLoginStanding::Standing { .. }) => {
                        entries.notice = "Already logged in.".into()
                    }
                    Err(_)
                        if reply.problem.is_some()
                            && (current.is_none()
                                || access.relays.as_ref().map(|l| l.revision)
                                    != reviewed_revision) =>
                    {
                        entries.notice = CHANGED.into();
                        let mut stale = reply.clone();
                        stale.problem = None;
                        stale.result = Err(CHANGED.into());
                        return Some((caller, Outcome::Login(stale)));
                    }
                    Err(error) => entries.notice = error.clone(),
                }
            }
            Outcome::List(Ok(list)) => {
                if list.instance != answer.ticket.instance && !answer.ticket.instance.is_nil() {
                    return None;
                }
                self.access_reading.receive_relays(list);
            }
            Outcome::Added(Ok(entry), _) => entries.notice = format!("Added {}", entry.address),
            Outcome::Removed(Ok(result)) => entries.notice = removal_message(result),
            Outcome::Added(Err(error), _) => {
                entries.add_login = None;
                entries.notice.clone_from(error);
            }
            Outcome::List(Err(error)) | Outcome::Removed(Err(error)) => {
                entries.notice.clone_from(error)
            }
        }
        Some((caller, answer.outcome))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shaman_protocol::{RelayAccount, RelayLoginInstructions};
    fn example() -> (RelayListing, RelayLogin) {
        let address = "https://example.org";
        let login = RelayLogin {
            attempt: Uuid::from_u128(2),
            instructions: Some(RelayLoginInstructions {
                user_code: "PRIVATE".into(),
                verification_uri: "https://example.org/device".into(),
            }),
            outcome: RelayLoginOutcome::Pending,
        };
        let listing = RelayListing {
            instance: Uuid::from_u128(1),
            revision: 1,
            relays: vec![Relay {
                address: address.into(),
                login: None,
                state: RelayState::LoginNeeded,
                account: None,
                serve_through: false,
                unreachable: None,
                pinned_in: None,
                login_needed_notice: None,
            }],
        };
        (listing, login)
    }

    #[test]
    fn serving_review_tracks_enabled_entries_and_expires_when_another_client_changes_one() {
        use crate::identity_step::{IdentityStepAction, RequestingOverlay};
        let (mut list, _) = example();
        let mut client = crate::fixtures::model();
        client.access_reading.ready = true;
        client.relay_listing(&list);
        client.review_serving(RequestingOverlay::Settings);
        assert!(!client.serving_ways().contains("https://example.org"));
        list.revision += 1;
        list.relays[0].serve_through = true;
        client.relay_listing(&list);
        assert!(client.serving_ways().contains("https://example.org"));
        assert!(matches!(
            client.confirm_identity_step(),
            IdentityStepAction::Cancelled { .. }
        ));
        assert!(client.identity_step.ask().is_none());
        client.review_serving(RequestingOverlay::Settings);
        assert_eq!(client.confirm_identity_step(), IdentityStepAction::Activate);
        let ask = client.identity_step.ask().unwrap();
        client.identity_step.cancel();
        client.review_serving(RequestingOverlay::Settings);
        let answer = crate::identity_step::IdentityAnswer {
            id: ask.id,
            result: crate::identity_step::IdentityResult::ServingChanged(Err("late".into())),
        };
        assert_eq!(
            client.identity_step.receive(answer),
            IdentityStepAction::Nothing
        );
        assert_eq!(client.confirm_identity_step(), IdentityStepAction::Activate);
        assert_ne!(client.identity_step.ask().unwrap().id, ask.id);
    }

    #[test]
    fn lost_preference_reply_uses_fresh_state_and_a_removed_entry_is_not_recreated() {
        let (mut list, _) = example();
        let address = list.relays[0].address.clone();
        let mut client = crate::fixtures::model();
        client.relay_listing(&list);
        for on in [true, false] {
            assert!(client.review_relay_serving(&address, on).is_none());
            let op = client.review_relay_serving(&address, on).unwrap();
            client.ask_relay(op, 9);
            let ticket = client.take_relay_request().unwrap().ticket;
            list.revision += 1;
            if on {
                list.relays[0].serve_through = true;
            } else {
                list.relays.clear();
            }
            let (caller, _) = client
                .take_relay_answer(Answer {
                    ticket,
                    outcome: Outcome::Served(Err("Lost reply".into()), Some(list.clone())),
                })
                .unwrap();
            assert_eq!(caller, 9);
            let entries = &client.access_reading().entries;
            assert!(entries.notice.contains(if on {
                "On after login"
            } else {
                "Relay removed"
            }));
            assert!(client.take_relay_request().is_none());
        }
    }

    #[test]
    fn only_a_login_lapse_can_resume_serving_on_approval() {
        let (mut list, login) = example();
        let row = &mut list.relays[0];
        row.login = Some(login);
        for state in [
            RelayState::LoggedIn,
            RelayState::LoginNeeded,
            RelayState::Unreachable,
        ] {
            row.state = state;
            for enabled in [true, false] {
                for on in [true, false] {
                    row.serve_through = on;
                    assert_eq!(
                        login_warning(row, enabled).contains(RESUME_WARNING),
                        enabled && on && state == RelayState::LoginNeeded
                    );
                }
            }
        }
    }

    #[test]
    fn saved_choice_tracks_login_lapse_recovery_and_availability() {
        let (mut list, _) = example();
        let row = &mut list.relays[0];
        for serving in [false, true] {
            row.serve_through = true;
            row.state = RelayState::LoggedIn;
            assert_eq!(
                availability(row, serving),
                if serving {
                    "On"
                } else {
                    "On when serving starts"
                }
            );
            row.state = RelayState::LoginNeeded;
            assert!(availability(row, serving).contains("login"));
            assert_eq!(
                availability(row, serving).contains("serving starts"),
                !serving
            );
            assert_eq!(login_warning(row, serving).contains("can resume"), serving);
            row.state = RelayState::Unreachable;
            assert!(availability(row, serving).contains("Waiting for relay"));
            row.state = RelayState::LoggedIn;
            assert_eq!(availability(row, serving) == "On", serving);
            row.serve_through = false;
            assert_eq!(availability(row, serving), "Off");
        }
    }

    #[test]
    fn an_eligible_login_beats_an_identity_mismatch_but_never_authenticated_removal_or_incompatibility()
     {
        use shaman_protocol::{Outlook, RemoteStatus, UnreachableReason};
        let (list, _) = example();
        let mut client = crate::fixtures::model();
        let origin = Outlook::Remote("studio".into());
        let reason = UnreachableReason::RelayLoginNeeded {
            relay: list.relays[0].address.clone(),
        };
        client.relay_listing(&list);
        let action = |status, reason| client.recovery_action(&origin, Some(status), true, reason);
        assert_eq!(
            action(RemoteStatus::Unavailable, Some(&reason)).label(),
            "Log in to reconnect"
        );
        for (status, expected) in [
            (RemoteStatus::Unavailable, "Wrong server identity"),
            (RemoteStatus::Revoked, "Pairing ended"),
            (RemoteStatus::Behind, "Update Shaman there"),
            (RemoteStatus::Ahead, "Update Shaman here"),
        ] {
            let cause = (status != RemoteStatus::Unavailable).then_some(&reason);
            assert!(
                matches!(action(status,cause),RecoveryAction::Details{summary,..} if summary==expected)
            );
        }
    }

    #[test]
    fn missing_entries_and_unreachable_relays_do_not_request_credentials() {
        let (mut list, _) = example();
        let mut client = crate::fixtures::model();
        let address = list.relays[0].address.clone();
        client.relay_listing(&list);
        assert_eq!(client.relay_remedy(&address), RelayRemedy::Login);
        list.revision += 1;
        list.relays[0].state = RelayState::Unreachable;
        client.relay_listing(&list);
        assert_eq!(client.relay_remedy(&address), RelayRemedy::Review);
        list.revision += 1;
        list.relays.clear();
        client.relay_listing(&list);
        assert_eq!(client.relay_remedy(&address), RelayRemedy::Add);
        assert!(client.take_relay_request().is_none());
    }

    #[test]
    fn a_late_claim_cannot_interrupt_recovered_work() {
        let (mut list, _) = example();
        let mut client = crate::fixtures::model();
        let lapse = Uuid::from_u128(42);
        list.relays[0].login_needed_notice = Some(lapse);
        client.observe_relay_recovery(&list.relays);
        let claims = client.take_login_claims();
        assert_eq!(claims.len(), 1);
        client.observe_relay_recovery(&list.relays);
        assert!(client.take_login_claims().is_empty());
        list.relays[0].state = RelayState::LoggedIn;
        list.relays[0].login_needed_notice = None;
        client.observe_relay_recovery(&list.relays);
        assert!(!client.accept_login_claim(&claims[0].0, lapse, true));
    }

    #[test]
    fn begun_survives_a_failed_refresh_until_newer_progress_arrives() {
        let (mut listing, login) = example();
        let address = listing.relays[0].address.clone();
        let mut client = crate::fixtures::model();
        client.relay_listing(&listing);
        let op = client.relay_login_operation(&address, false).unwrap();
        client.ask_relay(op, 7);
        let ticket = client.take_relay_request().unwrap().ticket;
        let answer = Answer {
            ticket,
            outcome: Outcome::Login(Box::new(LoginAnswer {
                address,
                problem: None,
                refreshed: None,
                result: Ok(RelayLoginStanding::Begun {
                    login: login.clone(),
                }),
            })),
        };
        assert!(
            matches!(client.take_relay_answer(answer), Some((7, Outcome::Login(reply))) if reply.result.is_ok())
        );
        assert_eq!(
            client.access_reading().entries.display().unwrap().login,
            login
        );
        listing.revision += 1;
        listing.relays.clear();
        client.relay_listing(&listing);
        assert!(client.access_reading().entries.display().is_none());
    }

    #[test]
    fn a_revision_gap_ends_the_wait_for_add_without_starting_login() {
        for push_first in [false, true] {
            let (mut listing, _) = example();
            let row = listing.relays.pop().unwrap();
            let mut client = crate::fixtures::model();
            client.relay_listing(&listing);
            let op = client.add_then_login(&row.address).unwrap();
            client.ask_relay(op, 9);
            let ticket = client.take_relay_request().unwrap().ticket;
            listing.revision += 2;
            listing.relays.push(row.clone());
            if push_first {
                client.relay_listing(&listing);
            }
            let answer = Answer {
                ticket,
                outcome: Outcome::Added(Ok(Box::new(row.clone())), Some(listing)),
            };
            assert!(matches!(
                client.take_relay_answer(answer),
                Some((9, Outcome::Added(Err(_), _)))
            ));
            assert!(!client.access_reading().entries.busy());
            assert!(!client.take_added_login(&row.address));
        }
    }

    #[test]
    fn unreachable_never_asks_for_fresh_credentials() {
        let (mut listing, login) = example();
        listing.relays[0].state = RelayState::Unreachable;
        let address = listing.relays[0].address.clone();
        let mut client = crate::fixtures::model();
        client.relay_listing(&listing);
        assert!(client.relay_login_operation(&address, true).is_none());
        listing.revision += 1;
        listing.relays[0].login = Some(login);
        client.relay_listing(&listing);
        assert!(matches!(
            client.relay_login_operation(&address, true),
            Some(Operation::Login { afresh: false, .. })
        ));
    }

    #[test]
    fn lost_reply_refreshes_progress_and_cancelled_reveal_cannot_reopen() {
        let (mut listing, login) = example();
        let address = listing.relays[0].address.clone();
        let mut client = crate::fixtures::model();
        client.relay_listing(&listing);
        let operation = client.relay_login_operation(&address, false).unwrap();
        client.ask_relay(operation, 7);
        let ticket = client.take_relay_request().unwrap().ticket;
        listing.revision += 1;
        listing.relays[0].login = Some(login.clone());
        let mut reply = LoginAnswer {
            address: address.clone(),
            problem: None,
            refreshed: Some(listing.public_progress()),
            result: Err("No reply".into()),
        };
        client.take_relay_answer(Answer {
            ticket,
            outcome: Outcome::Login(Box::new(reply.clone())),
        });
        assert!(client.take_relay_request().is_none());
        assert!(client.access_reading().entries.display().is_none());
        let row = &client.access_reading().relays.as_ref().unwrap().relays[0];
        assert_eq!(login_label(row), Some("Show login"));
        assert!(row.login.as_ref().unwrap().instructions.is_none());
        reply.result = Ok(RelayLoginStanding::UnderWay { login });
        for cancel in [true, false] {
            let op = client.relay_login_operation(&address, true).unwrap();
            assert!(matches!(op, Operation::Login { afresh: false, .. }));
            client.ask_relay(op, 7);
            let ticket = client.take_relay_request().unwrap().ticket;
            if cancel {
                assert!(client.hide_relay_login());
            } else {
                listing.revision += 1;
                listing.relays[0].login.as_mut().unwrap().attempt = Uuid::from_u128(42);
                client.relay_listing(&listing);
            }
            client.take_relay_answer(Answer {
                ticket,
                outcome: Outcome::Login(Box::new(reply.clone())),
            });
            assert!(client.access_reading().entries.display().is_none());
            assert!(client.take_relay_request().is_none());
        }
    }

    #[test]
    fn either_client_can_reveal_one_login_and_only_once_until_settlement() {
        let (mut listing, login) = example();
        let address = "https://example.org";
        let mut clients = [crate::fixtures::model(), crate::fixtures::model()];
        for (index, client) in clients.iter_mut().enumerate() {
            client.relay_listing(&listing);
            assert!(client.access_reading().entries.display().is_none());
            let op = client.relay_login_operation(address, false).unwrap();
            client.ask_relay(op, 7);
            let ticket = client.take_relay_request().unwrap().ticket;
            listing.revision = 2;
            listing.relays[0].login = Some(login.clone());
            let standing = if index == 0 {
                RelayLoginStanding::Begun {
                    login: login.clone(),
                }
            } else {
                RelayLoginStanding::UnderWay {
                    login: login.clone(),
                }
            };
            let answer = Answer {
                ticket,
                outcome: Outcome::Login(Box::new(LoginAnswer {
                    address: address.into(),
                    problem: None,
                    refreshed: Some(listing.public_progress()),
                    result: Ok(standing),
                })),
            };
            assert!(client.take_relay_answer(answer.clone()).is_some());
            assert!(client.take_relay_answer(answer).is_none());
            assert_eq!(
                client.access_reading().entries.display().unwrap().login,
                login
            );
        }
        assert!(clients[0].hide_relay_login());
        let older = listing.clone();
        listing.revision += 1;
        let account = RelayAccount {
            username: "alex".into(),
            provider: "github".into(),
        };
        listing.relays[0].account = Some(account.clone());
        listing.relays[0].state = RelayState::LoggedIn;
        listing.relays[0].login.as_mut().unwrap().outcome = RelayLoginOutcome::Done { account };
        for client in &mut clients {
            client.relay_listing(&listing);
            client.relay_listing(&older);
            assert!(client.access_reading().entries.display().is_none());
            assert!(client.take_relay_request().is_none());
            assert_eq!(
                client.access_reading().relays,
                Some(listing.public_progress())
            );
        }
    }
    fn refuse_invite(client: &mut ClientModel, address: &str) -> Uuid {
        use crate::invite::VerificationAnswer;
        let id = client
            .verify_request(
                shaman_protocol::PrepareInviteRequest {
                    invite: shaman_protocol::InviteText("private".into()),
                    ways: vec![shaman_protocol::Way::Relay(address.into())],
                },
                "issuer".into(),
                "studio".into(),
            )
            .id;
        client
            .receive_verification(VerificationAnswer::LoginNeeded(id, address.into()))
            .unwrap()
            .unwrap_err();
        id
    }
    fn resume(client: &mut ClientModel, list: &RelayListing) -> bool {
        client.take_invite_resume(
            "studio",
            &[shaman_protocol::Way::Relay(list.relays[0].address.clone())],
        )
    }
    fn complete_login(list: &mut RelayListing) {
        list.revision += 1;
        let row = &mut list.relays[0];
        let account = RelayAccount {
            username: "alex".into(),
            provider: "github".into(),
        };
        row.account = Some(account.clone());
        row.state = RelayState::LoggedIn;
        row.login.as_mut().unwrap().outcome = RelayLoginOutcome::Done { account };
    }
    #[test]
    fn invite_login_requires_consent_then_follows_only_the_matching_attempt() {
        let (mut list, login) = example();
        let mut client = crate::fixtures::model();
        let row = list.relays.pop().unwrap();
        client.relay_listing(&list);
        refuse_invite(&mut client, &row.address);
        assert_eq!(client.invite_login_action(), Some("Add and log in"));
        assert!(client.invite_login_text().unwrap().contains(&row.address));
        assert!(client.take_relay_request().is_none());
        client.begin_invite_login();
        let request = client.take_relay_request().unwrap();
        assert_eq!(request.operation, Operation::Add(row.address.clone()));
        list.revision += 1;
        list.relays.push(row.clone());
        client.take_relay_answer(Answer {
            ticket: request.ticket,
            outcome: Outcome::Added(Ok(Box::new(row.clone())), Some(list.clone())),
        });
        let request = client.take_relay_request().unwrap();
        assert!(matches!(
            request.operation,
            Operation::Login { afresh: false, .. }
        ));
        list.revision += 1;
        list.relays[0].login = Some(login.clone());
        client.take_relay_answer(Answer {
            ticket: request.ticket,
            outcome: Outcome::Login(Box::new(LoginAnswer {
                address: row.address.clone(),
                problem: None,
                refreshed: Some(list.public_progress()),
                result: Ok(RelayLoginStanding::Begun {
                    login: login.clone(),
                }),
            })),
        });
        assert!(client.invite_login_text().unwrap().contains("PRIVATE"));
        let follow = client.take_relay_request().unwrap();
        assert_eq!(
            follow.operation,
            Operation::Follow(row.address, login.attempt)
        );
        complete_login(&mut list);
        let answer = Answer {
            ticket: follow.ticket,
            outcome: Outcome::Followed {
                result: Ok(list.relays[0].login.clone().unwrap()),
                refreshed: Some(list.public_progress()),
            },
        };
        client.take_relay_answer(answer.clone());
        assert!(resume(&mut client, &list));
        client.take_relay_answer(answer);
        assert!(!resume(&mut client, &list));
        assert!(client.take_relay_request().is_none());
        assert!(!client.pairing().busy());
        assert!(!client.access_reading().relays.as_ref().unwrap().relays[0].serve_through);
        list.revision += 1;
        list.relays[0].address = "https://second.example.org".into();
        list.relays[0].state = RelayState::LoginNeeded;
        list.relays[0].login = Some(login);
        client.relay_listing(&list);
        refuse_invite(&mut client, &list.relays[0].address);
        assert_eq!(client.invite_login_action(), Some("Show login"));
        assert!(client.take_relay_request().is_none());
        client.begin_invite_login();
        complete_login(&mut list);
        client.relay_listing(&list);
        assert!(!resume(&mut client, &list));
        assert!(client.verification_error().unwrap().contains("Verify"));
    }
    #[test]
    fn invite_login_in_another_client_resumes_only_the_unchanged_open_review() {
        for change in [
            "none",
            "back",
            "closed",
            "expired",
            "records",
            "superseded",
            "removed",
            "new invite",
            "name",
            "ways",
        ] {
            let mut client = crate::fixtures::model();
            let (mut list, login) = example();
            let address = list.relays[0].address.clone();
            list.relays[0].login = Some(login.clone());
            client.relay_listing(&list.public_progress());
            let id = refuse_invite(&mut client, &address);
            assert!(client.take_relay_request().is_none());
            assert_eq!(client.invite_login_action(), Some("Show login"));
            client.begin_invite_login();
            let request = client.take_relay_request().unwrap();
            match change {
                "back" => client.leave_verification(),
                "closed" => client.close_invite(),
                "expired" => {
                    client.receive_verification(crate::invite::VerificationAnswer::Expired(id));
                }
                "records" => client.observe_review(&[crate::fixtures::paired("new", "issuer")]),
                "superseded" => list.relays[0].login.as_mut().unwrap().attempt = Uuid::new_v4(),
                "removed" => {
                    list.revision += 1;
                    let mut empty = list.clone();
                    empty.relays.clear();
                    client.relay_listing(&empty);
                    assert!(!resume(&mut client, &list));
                }
                "new invite" => client.open_invite_entry(),
                _ => {}
            }
            complete_login(&mut list);
            client.relay_listing(&list.public_progress());
            let resumed = match change {
                "name" => client
                    .take_invite_resume("renamed", &[shaman_protocol::Way::Relay(address.clone())]),
                "ways" => client.take_invite_resume("studio", &[]),
                _ => resume(&mut client, &list),
            };
            assert_eq!(resumed, change == "none", "{change}");
            client.take_relay_answer(Answer {
                ticket: request.ticket,
                outcome: Outcome::Login(Box::new(LoginAnswer {
                    address,
                    problem: None,
                    refreshed: None,
                    result: Ok(RelayLoginStanding::UnderWay { login }),
                })),
            });
            assert!(!resume(&mut client, &list));
            assert!(client.invite_login_text().is_none());
            assert!(client.access_reading().entries.display().is_none());
            assert!(client.take_relay_request().is_none());
            assert!(!client.pairing().busy());
            assert_eq!(client.access_reading().relays, Some(list.public_progress()));
        }
    }

    #[test]
    fn invite_login_uses_current_revision_for_unchanged_target_and_accepts_standing_or_restored_accounts()
     {
        for standing in [true, false] {
            let (mut list, login) = example();
            let mut client = crate::fixtures::model();
            let address = list.relays[0].address.clone();
            client.relay_listing(&list);
            refuse_invite(&mut client, &address);
            let mut other = list.relays[0].clone();
            other.address = "https://other.example.org".into();
            list.relays.push(other);
            list.revision += 1;
            client.relay_listing(&list);
            client.begin_invite_login();
            let request = client.take_relay_request().unwrap();
            assert!(matches!(
                request.operation,
                Operation::Login { revision: 2, .. }
            ));
            list.relays[0].login = Some(login);
            complete_login(&mut list);
            list.relays[0].login = None;
            if standing {
                client.take_relay_answer(Answer {
                    ticket: request.ticket,
                    outcome: Outcome::Login(Box::new(LoginAnswer {
                        address,
                        problem: None,
                        refreshed: None,
                        result: Ok(RelayLoginStanding::Standing {
                            relay: Box::new(list.relays[0].clone()),
                        }),
                    })),
                });
            } else {
                client.relay_listing(&list);
            }
            assert!(resume(&mut client, &list));
            assert!(!resume(&mut client, &list));
            assert!(client.take_relay_request().is_none());
        }
    }

    #[test]
    fn invite_login_keeps_identity_recovery_and_refusal_guidance() {
        let (mut list, mut login) = example();
        let address = list.relays[0].address.clone();
        let mut client = crate::fixtures::model();
        client.relay_listing(&list);
        refuse_invite(&mut client, &address);
        client.begin_invite_login();
        let problem = Box::new(IdentityKeyProblem {
            disposition: shaman_protocol::IdentityProblemDisposition::FixableUnlock,
            hardware_backend: None,
            cause: "Locked".into(),
            remediation: "Unlock".into(),
            blast_radius: None,
        });
        let ticket = client.take_relay_request().unwrap().ticket;
        client.take_relay_answer(Answer {
            ticket,
            outcome: Outcome::Login(Box::new(LoginAnswer {
                address: address.clone(),
                problem: Some(problem.clone()),
                refreshed: None,
                result: Err("Locked".into()),
            })),
        });
        assert_eq!(client.take_invite_login_problem(), Some(problem));
        assert!(client.take_invite_login_problem().is_none());
        list.revision += 1;
        list.relays[0].login = Some(login.clone());
        client.relay_listing(&list.public_progress());
        refuse_invite(&mut client, &address);
        login.outcome = RelayLoginOutcome::Refused {
            reason: RelayLoginRefusal::Denied,
            message: "Refused".into(),
        };
        list.revision += 1;
        list.relays[0].login = Some(login);
        client.relay_listing(&list.public_progress());
        assert!(!resume(&mut client, &list));
        assert!(
            client
                .verification_error()
                .unwrap()
                .contains("Login denied.")
        );
    }
}
