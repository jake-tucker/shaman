//! Local relay entry management. No login or serving side effects.
use shaman_protocol::{Relay, RelayListing, RelayRemoval, RelayReview, RelayState};

use crate::{access::AccessFlow, client::ClientModel};
use uuid::Uuid;

pub const CHANGED: &str = "Relays changed. Review the entry again.";
pub fn already_listed(address: &str) -> String {
    format!("Already listed · {address}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    List,
    Add(String),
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
    Added(Result<Box<Relay>, String>),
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
        summary(entry)
    )
}

pub fn duplicate(entries: &[Relay], address: &str) -> Option<usize> {
    let canonical = shaman_protocol::holdable_relay_address(address.trim())?;
    entries.iter().position(|entry| entry.address == canonical)
}
pub fn usable(entry: &Relay) -> bool {
    shaman_protocol::holdable_relay_address(&entry.address).as_ref() == Some(&entry.address)
}
pub fn summary(entry: &Relay) -> String {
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
    let serving = if entry.serve_through { "On" } else { "Off" };
    format!(
        "Source · {source}   Account · {account}   Login · {status}{pending}   Serve through · {serving}"
    )
}

#[derive(Clone, Debug)]
struct Pending {
    ticket: Ticket,
    caller: u64,
    operation: Operation,
    observed: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Entries {
    pub review: Option<(String, RelayReview)>,
    pub notice: String,
    pending: Option<Pending>,
    queued: Option<Request>,
    next: u64,
}

impl Entries {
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
        if self.review.take().is_some() {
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
                Operation::List => None,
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
                    entries.pending = None;
                    entries.queued = None;
                    entries.notice = CHANGED.into();
                } else {
                    pending.observed = observed;
                }
            }
        }
        self.relays = Some(listing.public_progress());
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
            self.access_reading.receive_relays(listing);
        }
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
        entries.review = None;
        entries.notice.clear();
        entries.pending = Some(Pending {
            ticket,
            caller,
            operation: operation.clone(),
            observed: false,
        });
        entries.queued = Some(Request { ticket, operation });
    }
    pub fn take_relay_request(&mut self) -> Option<Request> {
        self.access_reading.entries.queued.take()
    }
    pub fn take_relay_answer(&mut self, answer: Answer) -> Option<(u64, Outcome)> {
        let entries = &mut self.access_reading.entries;
        let pending = entries.pending.as_ref()?;
        if pending.ticket != answer.ticket {
            return None;
        }
        let caller = pending.caller;
        entries.pending = None;
        match &answer.outcome {
            Outcome::List(Ok(list)) => {
                if list.instance != answer.ticket.instance && !answer.ticket.instance.is_nil() {
                    return None;
                }
                self.access_reading.receive_relays(list);
            }
            Outcome::Added(Ok(entry)) => entries.notice = format!("Added {}", entry.address),
            Outcome::Removed(Ok(result)) => entries.notice = removal_message(result),
            Outcome::List(Err(error))
            | Outcome::Added(Err(error))
            | Outcome::Removed(Err(error)) => entries.notice.clone_from(error),
        }
        Some((caller, answer.outcome))
    }
}
