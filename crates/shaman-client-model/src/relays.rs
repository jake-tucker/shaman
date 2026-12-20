//! Local relay entry management. No login or serving side effects.
use shaman_protocol::{Relay, RelayListing, RelayRemoval, RelayReview, RelayState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    List,
    Add(String),
    Remove(String, RelayReview),
}

#[derive(Clone, Debug)]
pub enum Answer {
    List(Result<RelayListing, String>),
    Added(Result<String, String>),
    Removed(Result<RelayRemoval, String>),
}

pub fn removal_message(result: &RelayRemoval) -> String {
    let address = &result.address;
    if result.acknowledged {
        return format!("Removed {address}");
    }
    let reason = if result.address_unusable {
        format!("Removed {address}; the relay was not told, because its address is no longer used")
    } else {
        format!("Removed {address} here; the relay did not answer")
    };
    format!(
        "{reason}. Anyone who can prove this identity may still use the login. Ask the relay operator to remove it."
    )
}

pub fn affected_machines(address: &str, remotes: &[shaman_protocol::Remote]) -> String {
    let way = shaman_protocol::Way::Relay(address.to_owned());
    let names = remotes
        .iter()
        .filter(|r| r.ways.contains(&way))
        .map(|r| r.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if names.is_empty() {
        String::new()
    } else {
        format!(" {names} may lose connectivity.")
    }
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

#[derive(Clone, Default)]
pub struct Entries {
    pub listing: Option<RelayListing>,
    pub review: Option<(String, RelayReview)>,
    pub notice: String,
    pub busy: bool,
}
impl Entries {
    pub fn receive(&mut self, list: RelayListing) {
        if let Some(previous) = &self.listing
            && previous.instance == list.instance
            && previous.revision >= list.revision
        {
            return;
        }
        if self.review.take().is_some() {
            self.notice = "Relays changed. Review the entry again.".into();
        }
        self.listing = Some(list);
    }
    pub fn remove(&mut self, address: &str) -> Option<Request> {
        let list = self.listing.as_ref()?;
        let row = list.relays.iter().find(|r| r.address == address)?;
        if self.busy || row.pinned_in.is_some() {
            return None;
        }
        let target = (address.to_owned(), list.review());
        if self.review.as_ref() != Some(&target) {
            self.review = Some(target);
            return None;
        }
        self.review = None;
        Some(Request::Remove(target.0, target.1))
    }
}
