//! One negotiation per joined leg. The relay orders the intersection.
//! Withdrawing clears the current keys and requires a new offer. Neither
//! carrier selection nor credential issue proves a path usable.
use super::*;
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
    rotating: bool,
    #[cfg(test)]
    pub(super) enabled: &'static [u8],
}

impl Negotiation {
    fn local(&self, formats: &Formats) -> bool {
        #[cfg(test)]
        let enabled = self.enabled;
        #[cfg(not(test))]
        let enabled = ENABLED_FORMATS;
        formats.0.iter().all(|id| enabled.contains(id))
    }

    pub(super) fn selected(&self) -> Option<u8> {
        self.selected
    }

    pub(super) fn offer(&mut self, side: Side, formats: &Formats) -> Result<(), Refusal> {
        if self.offer.is_some()
            || self.selected.is_some()
            || (side == Side::Server && !self.local(formats))
        {
            return Err(Refusal::Unexpected);
        }
        self.offer = Some(formats.clone());
        Ok(())
    }

    pub(super) fn select(
        &mut self,
        side: Side,
        formats: &Formats,
        selected: Option<u8>,
    ) -> Result<(), Refusal> {
        let offer = self.offer.as_ref().ok_or(Refusal::Unexpected)?;
        if (side == Side::Relay && !self.local(formats)) || formats.select(offer) != selected {
            return Err(Refusal::Unexpected);
        }
        self.offer = None;
        self.selected = selected;
        Ok(())
    }

    pub(super) fn issue(&mut self, grant: &Credentials) -> Result<(), Refusal> {
        let keys = [grant.to_relay, grant.to_endpoint];
        if self.selected != Some(grant.format)
            || self.serial.checked_add(1) != Some(grant.serial.get())
            || self
                .keys
                .is_some_and(|old| keys.iter().any(|key| old.contains(key)))
            || !grant.valid()
        {
            return Err(Refusal::Unexpected);
        }
        self.serial = grant.serial.get();
        self.keys = Some(keys);
        self.rotating = false;
        Ok(())
    }

    pub(super) fn rekey(&mut self, serial: NonZeroU64) -> Result<(), Refusal> {
        if self.keys.is_none() || self.serial != serial.get() || self.rotating {
            return Err(Refusal::Unexpected);
        }
        self.rotating = true;
        Ok(())
    }

    pub(super) fn withdraw(&mut self, format: u8) -> Result<(), Refusal> {
        if self.selected != Some(format) {
            return Err(Refusal::Unexpected);
        }
        self.selected = None;
        self.keys = None;
        self.rotating = false;
        Ok(())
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
