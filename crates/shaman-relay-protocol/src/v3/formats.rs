//! One negotiation per joined leg. The relay orders the intersection.
//! Withdrawing clears the current keys and requires a new offer. Neither
//! carrier selection nor credential issue proves a path usable.
use super::*;
use Disposition::{Apply, Ignore};
use std::num::NonZeroU16;

/// No carrier is implemented or enabled in phase three.
pub const ENABLED_FORMATS: &[u8] = &[];
pub const MAX_FORMATS: usize = 16;

#[derive(Default, Clone, Serialize, Deserialize, Eq, PartialEq)]
#[serde(try_from = "Vec<u8>")]
pub struct Formats(Vec<u8>);

impl TryFrom<Vec<u8>> for Formats {
    type Error = &'static str;
    fn try_from(ids: Vec<u8>) -> Result<Self, Self::Error> {
        if ids.len() > MAX_FORMATS || ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id)) {
            return Err("too many or duplicate formats");
        }
        Ok(Self(ids))
    }
}

impl Formats {
    pub fn select(&self, offer: &Self) -> Option<u8> {
        self.0.iter().copied().find(|id| offer.0.contains(id))
    }
}

#[derive(Serialize, Deserialize, Eq, PartialEq)]
pub struct Credentials {
    pub format: u8,
    pub serial: NonZeroU64,
    pub host: String,
    pub port: NonZeroU16,
    pub route: Token<11>,
    pub to_relay: Token<32>,
    pub to_endpoint: Token<32>,
    pub expires_unix_seconds: NonZeroU64,
}

#[derive(Default)]
pub(super) struct Negotiation {
    offer: Option<Formats>,
    selected: Option<u8>,
    serial: u64,
    keys: Option<[Token<32>; 2]>,
    // Highest request already seen, or the serial before this selection.
    last_rekey: u64,
    // Only a local withdrawal can cross messages from the opposite direction.
    // Keep the id without retaining any keys until the peer catches up.
    withdrawn: Option<u8>,
    #[cfg(test)]
    pub(super) enabled: &'static [u8],
}

impl Negotiation {
    fn all_enabled(&self, formats: &Formats) -> bool {
        #[cfg(test)]
        let enabled = self.enabled;
        #[cfg(not(test))]
        let enabled = ENABLED_FORMATS;
        formats.0.iter().all(|id| enabled.contains(id))
    }

    pub(super) fn selected(&self) -> Option<u8> {
        self.selected
    }

    pub(super) fn offer(&mut self, side: Side, formats: &Formats) -> Result<Disposition, Refusal> {
        if self.offer.is_some()
            || self.selected.is_some()
            || (side == Side::Server && !self.all_enabled(formats))
        {
            return Err(Refusal::Unexpected);
        }
        // An endpoint offer follows every earlier endpoint request. A relay
        // reply can still cross that offer until the endpoint sees Select.
        if side == Side::Relay {
            self.withdrawn = None;
        }
        self.offer = Some(formats.clone());
        Ok(Apply)
    }

    pub(super) fn select(
        &mut self,
        side: Side,
        formats: &Formats,
        selected: Option<u8>,
    ) -> Result<Disposition, Refusal> {
        let offer = self.offer.as_ref().ok_or(Refusal::Unexpected)?;
        if (side == Side::Relay && !self.all_enabled(formats)) || formats.select(offer) != selected
        {
            return Err(Refusal::Unexpected);
        }
        self.offer = None;
        self.withdrawn = None;
        self.last_rekey = self.serial;
        self.selected = selected;
        Ok(Apply)
    }

    pub(super) fn issue(
        &mut self,
        side: Side,
        grant: &Credentials,
    ) -> Result<Disposition, Refusal> {
        if self.serial.checked_add(1) != Some(grant.serial.get()) || !grant.valid() {
            return Err(Refusal::Unexpected);
        }
        if side == Side::Server && self.withdrawn == Some(grant.format) {
            // The relay spent this serial before it saw our withdrawal.
            self.serial = grant.serial.get();
            return Ok(Ignore);
        }
        let keys = [grant.to_relay, grant.to_endpoint];
        if self.selected != Some(grant.format)
            || self
                .keys
                .is_some_and(|old| keys.iter().any(|key| old.contains(key)))
        {
            return Err(Refusal::Unexpected);
        }
        self.serial = grant.serial.get();
        self.keys = Some(keys);
        Ok(Apply)
    }

    pub(super) fn rekey(&mut self, side: Side, serial: NonZeroU64) -> Result<Disposition, Refusal> {
        let requested = serial.get();
        if requested <= self.last_rekey || requested > self.serial {
            return Err(Refusal::Unexpected);
        }
        // Requests arrive in order. A proactive rotation or our withdrawal
        // may already have retired the keys the endpoint still knew.
        let disposition = if self.keys.is_some() && requested == self.serial {
            Apply
        } else if side == Side::Relay && (self.keys.is_some() || self.withdrawn.is_some()) {
            Ignore
        } else {
            return Err(Refusal::Unexpected);
        };
        self.last_rekey = requested;
        Ok(disposition)
    }

    pub(super) fn withdraw(
        &mut self,
        side: Side,
        sender: Side,
        format: u8,
    ) -> Result<Disposition, Refusal> {
        if side != sender && self.withdrawn == Some(format) {
            self.withdrawn = None;
            return Ok(Ignore);
        }
        if self.selected != Some(format) {
            return Err(Refusal::Unexpected);
        }
        self.withdrawn = (side == sender).then_some(format);
        self.selected = None;
        self.keys = None;
        Ok(Apply)
    }
}

fn valid_host(host: &str) -> bool {
    host.parse::<std::net::IpAddr>().is_ok()
        || (host.len() <= 253
            && host
                .strip_suffix('.')
                .unwrap_or(host)
                .split('.')
                .all(|label| {
                    (1..=63).contains(&label.len())
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                }))
}

impl Credentials {
    pub(super) fn valid(&self) -> bool {
        self.to_relay != self.to_endpoint && valid_host(&self.host)
    }
}
