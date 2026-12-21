//! Private offline review. Only the initiating client holds the invitation.
use crate::{client::ClientModel, draft::DraftKey};
use shaman_pairing::invite_v2::{InviteErrorKind, MAX_INVITE_ENCODED_BYTES, preview_invite_v2};
use shaman_protocol::{InvitePreview, InviteText, validate_remote_name};
use zeroize::Zeroizing;

pub const TOO_LONG: &str = "Invite exceeds the 32 KiB size limit. Paste again.";
pub fn decode(input: &str) -> Result<InvitePreview, &'static str> {
    if input.len() > MAX_INVITE_ENCODED_BYTES {
        return Err(TOO_LONG);
    }
    preview_invite_v2(input, false).map_err(|e| match e.kind() {
        InviteErrorKind::OlderVersion => {
            "Update Shaman on the other machine and create a new invite. Paste again."
        }
        InviteErrorKind::NewerVersion => "Update Shaman on this machine. Paste again.",
        InviteErrorKind::Malformed if "shaman-v2-".starts_with(input.trim()) => {
            "Incomplete invite. Paste again."
        }
        InviteErrorKind::Malformed => "Invalid invite. Paste again.",
    })
}

/// A preview can be abandoned at any point. Wipe the token on dismissal;
/// ownership only leaves the review for explicit verification.
#[derive(Clone, Debug)]
pub struct Secret(InviteText);
impl Secret {
    pub fn into_invite(mut self) -> InviteText {
        std::mem::take(&mut self.0)
    }
}
impl Drop for Secret {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0.0);
    }
}

#[derive(Clone, Debug)]
pub enum Review {
    Error(&'static str),
    Ready {
        invite: Secret,
        original: Vec<shaman_protocol::Way>,
        listed: Vec<(String, String)>,
        preview: InvitePreview,
        name: String,
        selected: usize,
    },
}
impl Review {
    pub fn restore_order(&mut self) {
        if let Self::Ready {
            original,
            preview,
            selected,
            ..
        } = self
        {
            preview.ways.clone_from(original);
            *selected = 0;
        }
    }
    pub fn move_selected(&mut self, offset: isize) {
        if let Self::Ready { selected, .. } = self {
            let i = *selected;
            self.move_way(i, offset);
        }
    }
    pub fn move_way(&mut self, index: usize, offset: isize) {
        if let Self::Ready {
            preview, selected, ..
        } = self
            && let Some(next) = index.checked_add_signed(offset)
            && index < preview.ways.len()
            && next < preview.ways.len()
        {
            preview.ways.swap(index, next);
            *selected = next;
        }
    }
}

fn argument(input: &str) -> Option<&str> {
    let line = input.trim_start();
    let (command, rest) = line.split_at_checked(5)?;
    (command.eq_ignore_ascii_case("/pair") && rest.starts_with(char::is_whitespace)).then_some(rest)
}

impl ClientModel {
    pub fn review_preview(&mut self, invite: InviteText, preview: InvitePreview) {
        self.review_with_listing(invite, preview, &[]);
    }
    /// A local listing may arrive before the attached stream's first snapshot.
    pub fn review_with_listing(
        &mut self,
        invite: InviteText,
        mut preview: InvitePreview,
        listing: &[shaman_protocol::Remote],
    ) {
        let listed: Vec<_> = listing
            .iter()
            .map(|r| (r.name.clone(), r.fingerprint.clone()))
            .collect();
        preview.reaches_here |= self
            .peers()
            .iter()
            .any(|p| p.fingerprint == preview.fingerprint);
        let name = self
            .possible_remote(&preview, &listed)
            .unwrap_or(&preview.hostname)
            .to_owned();
        self.invite_review = Some(Review::Ready {
            invite: Secret(invite),
            original: preview.ways.clone(),
            listed,
            preview,
            name,
            selected: 0,
        });
    }
    fn possible_remote<'a>(
        &'a self,
        p: &InvitePreview,
        listed: &'a [(String, String)],
    ) -> Option<&'a str> {
        self.remotes()
            .listed()
            .iter()
            .find(|r| r.fingerprint == p.fingerprint)
            .map(|r| r.name.as_str())
            .or_else(|| {
                listed
                    .iter()
                    .find(|(_, pin)| pin == &p.fingerprint)
                    .map(|(n, _)| n.as_str())
            })
    }
    pub fn invite_way(&self, way: &shaman_protocol::Way) -> String {
        use shaman_protocol::{RelayState, Way};
        match way {
            Way::Relay(address) => {
                let status = match self.access_reading().relays.as_ref().map(|l| {
                    l.relays
                        .iter()
                        .find(|r| r.address == *address)
                        .map(|r| &r.state)
                }) {
                    None => "login status unknown",
                    Some(Some(RelayState::LoggedIn)) => "logged in",
                    Some(Some(RelayState::Unreachable)) => "unreachable",
                    Some(Some(RelayState::LoginNeeded) | None) => "login needed",
                };
                format!("{way} · {status}")
            }
            _ => way.to_string(),
        }
    }
    pub fn review_lines(&self) -> Vec<String> {
        let Some(Review::Ready {
            preview,
            name,
            listed,
            ..
        }) = &self.invite_review
        else {
            return vec![];
        };
        let mut lines = vec![format!("Unverified hostname: {}", preview.hostname)];
        if let Some(existing) = self.possible_remote(preview, listed) {
            lines.push(format!("Possible match: {existing}"))
        }
        if preview.reaches_here {
            lines.push("Possible match with a paired peer".into())
        }
        lines.push(format!("Local name: {name}"));
        if let Some(error) = self.invite_name_error() {
            lines.push(error.into())
        }
        lines.push("Compare the fingerprint with the issuing machine. Verification checks the invite, which could have been substituted.".into());
        lines.push("Order sets a preference. Shaman can try other ways automatically. None have been tested.".into());
        lines
    }
    pub fn invite_name_error(&self) -> Option<&'static str> {
        let Some(Review::Ready {
            preview,
            name,
            listed,
            ..
        }) = &self.invite_review
        else {
            return None;
        };
        if validate_remote_name(name).is_err() || name.chars().any(char::is_control) {
            return Some("Choose a valid local name.");
        }
        let conflict = self
            .remotes()
            .listed()
            .iter()
            .any(|r| r.name == *name && r.fingerprint != preview.fingerprint)
            || listed
                .iter()
                .any(|(n, pin)| n == name && pin != &preview.fingerprint);
        conflict.then_some("A different machine uses this name. Choose another name.")
    }
    pub fn review_raw(&mut self, raw: &str) {
        match decode(raw) {
            Ok(p) => self.review_preview(InviteText(raw.trim().to_owned()), p),
            Err(error) => self.invite_review = Some(Review::Error(error)),
        }
    }
    pub fn review_input(&mut self, input: &str) -> bool {
        let Some(raw) =
            argument(input).or_else(|| input.trim_start().starts_with("shaman-v").then_some(input))
        else {
            return false;
        };
        if input.len() > MAX_INVITE_ENCODED_BYTES {
            self.invite_review = Some(Review::Error(TOO_LONG))
        } else {
            self.review_raw(raw)
        }
        true
    }
    pub fn review_paste(&mut self, key: DraftKey, text: &str) -> bool {
        let written = self.drafts().text(&key);
        if argument(written).is_some()
            || (written.trim().eq_ignore_ascii_case("/pair")
                && text.starts_with(char::is_whitespace))
        {
            if written.len().saturating_add(text.len()) > MAX_INVITE_ENCODED_BYTES {
                self.drafts_mut().draft_mut(key).clear_private();
                self.invite_review = Some(Review::Error(TOO_LONG));
                return true;
            }
            let line = Zeroizing::new(format!("{written}{text}"));
            self.drafts_mut().draft_mut(key).clear_private();
            return self.review_input(&line);
        }
        self.review_input(text)
    }
    pub fn intercept_invite(&mut self, key: DraftKey) -> bool {
        let Some(draft) = self.drafts().get(&key) else {
            return false;
        };
        let input = Zeroizing::new(draft.expanded_text());
        if !self.review_input(&input) {
            return false;
        }
        self.drafts_mut().draft_mut(key).clear_private();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_refuses_before_trimming_and_never_echoes() {
        assert_eq!(
            decode(&format!("{}shaman-v3-secret", " ".repeat(32768))),
            Err(TOO_LONG)
        );
        for (input, message) in [
            ("shaman-v1-secret", "other machine"),
            ("shaman-v3-secret", "this machine"),
            ("shaman-v2-", "Incomplete"),
            ("secret", "Invalid"),
        ] {
            let error = decode(input).unwrap_err();
            assert!(error.contains(message), "{error}");
            assert!(!error.contains("secret"));
        }
    }
}
