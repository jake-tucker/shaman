//! Private offline review. Only the initiating client holds the invitation.
use crate::{client::ClientModel, draft::DraftKey};
use shaman_invite::invite_v2::{InviteErrorKind, MAX_INVITE_ENCODED_BYTES, preview_invite_v2};
use shaman_protocol::{InvitePreview, InviteText, validate_remote_name};
use zeroize::Zeroizing;

pub const TOO_LONG: &str = "Invite exceeds the 32 KiB size limit. Paste again.";
pub fn decode(input: &str) -> Result<InvitePreview, &'static str> {
    if input.len() > MAX_INVITE_ENCODED_BYTES {
        return Err(TOO_LONG);
    }
    if input.trim().is_empty() {
        return Err("Paste an invite first.");
    }
    preview_invite_v2(input, false).map_err(|e| match e.kind() {
        InviteErrorKind::OlderVersion => {
            "Update Shaman on the other machine and create a new invite. Paste again."
        }
        InviteErrorKind::NewerVersion => "Update Shaman on this machine. Paste again.",
        InviteErrorKind::Malformed
            if e.is_incomplete()
                || shaman_invite::invite_v2::INVITE_V2_PREFIX.starts_with(input.trim()) =>
        {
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
pub struct ListedRemote {
    name: String,
    fingerprint: String,
}

#[derive(Clone, Debug)]
pub enum Review {
    Completion(String),
    Entry,
    Error(&'static str),
    Ready {
        invite: Secret,
        original: Vec<shaman_protocol::Way>,
        editing_name: bool,
        listed: Vec<ListedRemote>,
        preview: InvitePreview,
        name: String,
        selected: usize,
    },
}
impl Review {
    fn restore_order(&mut self) {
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
    fn move_selected(&mut self, offset: isize) {
        if let Self::Ready { selected, .. } = self {
            let i = *selected;
            self.move_way(i, offset);
        }
    }
    fn move_way(&mut self, index: usize, offset: isize) {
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

pub struct InviteWay {
    pub address: String,
    pub status: Option<&'static str>,
    pub needs_login: bool,
}
impl std::fmt::Display for InviteWay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.address)?;
        if let Some(status) = self.status {
            write!(f, " · {status}")?;
        }
        Ok(())
    }
}

impl ClientModel {
    pub fn invite_review(&self) -> Option<&Review> {
        self.invite_review.as_ref()
    }
    pub fn open_invite_entry(&mut self) {
        self.close_invite();
        self.invite_review = Some(Review::Entry);
    }
    pub fn close_invite(&mut self) {
        self.pairing.resumed = false;
        self.pairing.dismiss();
        self.leave_verification();
        self.discovery.end();
        self.invite_review = None;
    }
    pub fn take_invite_for_verification(&mut self) -> Option<(InviteText, InvitePreview, String)> {
        if self.has_retarget_warning() || self.invite_name_error().is_some() {
            return None;
        }
        let Review::Ready {
            invite,
            preview,
            name,
            ..
        } = self.invite_review.take()?
        else {
            return None;
        };
        Some((invite.into_invite(), preview, name))
    }
    pub fn editing_invite_name(&self) -> bool {
        matches!(
            self.invite_review(),
            Some(Review::Ready {
                editing_name: true,
                ..
            })
        )
    }
    pub fn focus_next_invite_field(&mut self) {
        if let Some(Review::Ready {
            preview,
            selected,
            editing_name,
            ..
        }) = &mut self.invite_review
        {
            if *editing_name {
                *editing_name = false;
                *selected = 0;
            } else if *selected + 1 < preview.ways.len() {
                *selected += 1;
            } else {
                *editing_name = true;
            }
        }
    }
    pub fn set_invite_name(&mut self, value: &str) {
        if let Some(Review::Ready { name, .. }) = &mut self.invite_review {
            value.clone_into(name);
        }
    }
    pub fn insert_invite_name(&mut self, value: &str) {
        if let Some(Review::Ready {
            name, editing_name, ..
        }) = &mut self.invite_review
        {
            *editing_name = true;
            name.extend(value.chars().filter(|c| !c.is_control()));
        }
    }
    pub fn backspace_invite_name(&mut self) {
        if let Some(Review::Ready {
            name, editing_name, ..
        }) = &mut self.invite_review
        {
            *editing_name = true;
            name.pop();
        }
    }
    pub fn restore_invite_order(&mut self) {
        if let Some(review) = &mut self.invite_review {
            review.restore_order();
        }
    }
    pub fn move_invite_way(&mut self, index: Option<usize>, offset: isize) {
        if let Some(review) = &mut self.invite_review {
            if let Some(i) = index {
                review.move_way(i, offset);
            } else {
                review.move_selected(offset);
            }
        }
    }

    pub fn expect_machine(&mut self, fingerprint: String) {
        self.discovery.expected = Some(fingerprint);
        self.discovery.focus_invite();
    }
    pub fn expect_selected_machine(&mut self) {
        self.discovery.expected = self.discovery.selected_fingerprint().map(str::to_owned);
        self.discovery.focus_invite();
    }
    pub fn has_retarget_warning(&self) -> bool {
        self.discovery.expected.is_some()
            && matches!(self.invite_review(), Some(Review::Ready { .. }))
    }
    pub fn back_to_discovery(&mut self) {
        self.discovery.expected = None;
        self.invite_review = Some(Review::Entry);
    }
    pub fn retarget_warning(&self) -> Option<String> {
        let Review::Ready { preview, .. } = self.invite_review()? else {
            return None;
        };
        let pin = self.discovery.expected.as_ref()?;
        Some(format!(
            "This invite names a different machine. Selected {pin}. Invite {}.",
            preview.fingerprint
        ))
    }
    pub fn accept_invite_target(&mut self) {
        self.discovery.end();
    }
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
        if self
            .discovery
            .expected
            .as_ref()
            .is_some_and(|pin| *pin != preview.fingerprint)
        {
            self.pairing.dismiss();
            self.pairing.resumed = false;
            self.leave_verification();
        } else {
            self.close_invite();
        }
        let listed: Vec<_> = listing
            .iter()
            .map(|r| ListedRemote {
                name: r.name.clone(),
                fingerprint: r.fingerprint.clone(),
            })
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
            editing_name: false,
        });
    }
    fn possible_remote<'a>(
        &'a self,
        p: &InvitePreview,
        listed: &'a [ListedRemote],
    ) -> Option<&'a str> {
        self.remotes()
            .listed()
            .iter()
            .find(|r| r.fingerprint == p.fingerprint)
            .map(|r| r.name.as_str())
            .or_else(|| {
                listed
                    .iter()
                    .find(|r| r.fingerprint == p.fingerprint)
                    .map(|r| r.name.as_str())
            })
    }
    /// Use only cached relay state. Reviewing an offer never refreshes logins.
    pub fn invite_way(
        &self,
        way: &shaman_protocol::Way,
        windows: bool,
        held: Option<shaman_protocol::RelayState>,
    ) -> InviteWay {
        use shaman_protocol::{RelayState, Way};
        let mut needs_login = false;
        let status = match way {
            Way::Relay(address) => {
                let configured = self.access_reading().relays.as_ref();
                let state = held.or_else(|| {
                    configured?
                        .relays
                        .iter()
                        .find(|r| r.address == *address)
                        .map(|r| r.state)
                });
                Some(match state {
                    Some(RelayState::LoggedIn) => "logged in",
                    Some(RelayState::Unreachable) => "unreachable",
                    Some(RelayState::LoginNeeded) => {
                        needs_login = true;
                        "login needed"
                    }
                    None if configured.is_some() => {
                        needs_login = true;
                        "login needed · add this relay first"
                    }
                    None => {
                        needs_login = true;
                        "login needed unless already configured"
                    }
                })
            }
            Way::Wsl { .. } if !windows => Some("unavailable on this machine · requires Windows"),
            Way::Unknown => Some("unsupported way · update Shaman to use it"),
            _ => None,
        };
        InviteWay {
            address: way.to_string(),
            status,
            needs_login,
        }
    }
    pub fn review_lines(&self) -> Vec<String> {
        let Some(Review::Ready {
            preview, listed, ..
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
                .any(|r| r.name == *name && r.fingerprint != preview.fingerprint);
        conflict.then_some("A different machine uses this name. Choose another name.")
    }
    fn reject_input(&mut self, message: &'static str) {
        // Drop any earlier secret or verification, keeping the open search
        // and its selection in place for another paste.
        self.pairing.dismiss();
        self.leave_verification();
        self.invite_review = Some(Review::Error(message));
    }
    pub fn review_raw(&mut self, raw: &str) {
        match decode(raw) {
            Ok(p) => self.review_preview(InviteText(raw.trim().to_owned()), p),
            Err(error) => self.reject_input(error),
        }
    }
    pub fn review_input(&mut self, input: &str) -> bool {
        let Some(raw) =
            argument(input).or_else(|| input.trim_start().starts_with("shaman-v").then_some(input))
        else {
            return false;
        };
        if input.len() > MAX_INVITE_ENCODED_BYTES {
            self.reject_input(TOO_LONG)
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
                self.reject_input(TOO_LONG);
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

mod verification;
pub use verification::*;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejected_input_leaves_the_explicit_search_in_place() {
        let mut model = crate::fixtures::model();
        model.open_invite_entry();
        let request = model.start_discovery(false);
        for input in [
            "shaman-v2-@@@@".to_owned(),
            "shaman-v".repeat(MAX_INVITE_ENCODED_BYTES / 8 + 1),
        ] {
            assert!(model.review_input(&input));
            assert!(matches!(model.invite_review(), Some(Review::Error(_))));
            assert_eq!(model.discovery.request(), Some(request));
        }
    }

    #[test]
    fn preview_refuses_before_trimming_and_never_echoes() {
        assert_eq!(
            decode(&format!("{}shaman-v3-secret", " ".repeat(32768))),
            Err(TOO_LONG)
        );
        for (input, message) in [
            ("shaman-v1-secret", "other machine"),
            ("shaman-v3-secret", "this machine"),
            ("", "Paste an invite"),
            ("sham", "Incomplete"),
            ("shaman-v2-ABCD", "Incomplete"),
            ("shaman-v2-@@@@", "Invalid"),
            ("shaman-v2-", "Incomplete"),
            ("secret", "Invalid"),
        ] {
            let error = decode(input).unwrap_err();
            assert!(error.contains(message), "{error}");
            assert!(!error.contains("secret"));
        }
    }
}
