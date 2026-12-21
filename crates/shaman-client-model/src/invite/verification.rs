use super::*;
use crate::paired_peers::{capability_words, ceiling_words};
use shaman_protocol::{
    InviteVerification, PeerGrant, PostureCeiling, PrepareInviteRequest, PreparedInvite,
};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Verify {
    pub id: Uuid,
    pub prepare: PrepareInviteRequest,
}

/// The runtime owns the release action. Dropping even an obsolete answer
/// releases its reference without a second round of UI events.
pub trait ReviewLease: Send + Sync {}
#[derive(Clone)]
pub struct Verified {
    pub review: InviteVerification,
    pub lease: Arc<dyn ReviewLease>,
}
impl std::fmt::Debug for Verified {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Private invite review")
    }
}
#[derive(Debug)]
pub enum VerificationAnswer {
    Prepared(Uuid, Box<Result<Verified, String>>),
    LoginNeeded(Uuid, String),
    Expired(Uuid),
}
pub const REVIEW_CHANGED: &str = "This pairing changed. Verify the machine again.";

#[derive(Clone, Debug)]
pub struct Verification {
    offer: OfferChoice,
    id: Uuid,
    fingerprint: String,
    name: String,
    ways: Vec<shaman_protocol::Way>,
    previous: Vec<shaman_protocol::Remote>,
    login: Option<InviteLogin>,
    login_problem: Option<Box<shaman_protocol::IdentityKeyProblem>>,
    result: Option<Box<Result<Verified, String>>>,
}
/// Shared disclosure for the fixed reverse grant and the ways rebuilt at delivery.
pub const OFFER_TERMS: &str = "The offer alone grants nothing. After pairing back, Operate · routine lets the other machine operate sessions, run commands here, browse directories, see usage and read and write as this machine is signed in to GitHub. Autonomous work is excluded. Delivery includes all eligible live direct addresses, configured hostnames, serving relays with usable logins and applicable host-only WSL access. Connectivity is not guaranteed. Use an ordinary invite for different initial access. You can edit access after pairing.";

/// Older peers receive only the private offer. Both clients attach explicit terms
/// when the verified machine supports reviewing network sharing.
fn apply_offer(
    request: &mut shaman_protocol::RedeemInviteRequest,
    chosen: bool,
    read: bool,
    share: bool,
) {
    let reviewed = chosen && request.network_sharing_reviewed;
    request.pair_back = chosen;
    request.pair_back_reviewed = reviewed;
    request.pair_back_grant = reviewed.then(|| shaman_protocol::pair_back_terms(read).into());
    request.pair_back_network_sharing = reviewed.then_some(share);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReverseAccess {
    Available,
    ServingOff,
    NoWay,
    Overflow,
    Existing,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct OfferChoice {
    selected: bool,
    pub network_read: bool,
    pub network_sharing: bool,
}
impl OfferChoice {
    pub fn selected(self) -> bool {
        self.selected
    }
    pub fn toggle(&mut self, available: bool) {
        if self.selected || !available {
            *self = Self::default()
        } else {
            self.selected = true;
        }
    }
    pub fn redemption(
        self,
        invite: shaman_protocol::InviteText,
        name: String,
        ways: Vec<shaman_protocol::Way>,
        terms: Option<&shaman_protocol::PreparedInvite>,
        share: bool,
    ) -> shaman_protocol::RedeemInviteRequest {
        let mut request =
            shaman_protocol::RedeemInviteRequest::unreviewed(invite, Some(name), ways, false);
        if let Some(terms) = terms.filter(|t| t.supports_network_sharing_review) {
            request.network_sharing_reviewed = true;
            request.network_sharing = Some(share);
            request.acked_serving_share = terms.serving_share;
        }
        apply_offer(
            &mut request,
            self.selected,
            self.network_read,
            self.network_sharing,
        );
        request
    }
}
impl ClientModel {
    pub fn has_reverse_access(&self, fingerprint: &str) -> bool {
        self.peers().iter().any(|p| p.fingerprint == fingerprint)
    }
    pub fn reverse_access_for(
        &self,
        existing: bool,
        ways: &[shaman_protocol::Way],
    ) -> ReverseAccess {
        if existing {
            ReverseAccess::Existing
        } else {
            self.offer_availability(ways)
        }
    }

    pub fn offer_selected(&self) -> bool {
        self.verification
            .as_ref()
            .is_some_and(|v| v.offer.selected())
    }
    pub fn toggle_offer(&mut self) {
        let available = self.reverse_access() == Some(ReverseAccess::Available);
        if let Some(v) = &mut self.verification {
            v.offer.toggle(available);
        }
    }
    pub fn reverse_access(&self) -> Option<ReverseAccess> {
        let verified = self.verified_invite()?;
        let Review::Ready { preview, .. } = self.invite_review()? else {
            return None;
        };
        Some(self.reverse_access_for(
            preview.reaches_here || self.has_reverse_access(&verified.review.terms.fingerprint),
            &preview.ways,
        ))
    }
    pub fn verify_draft(&mut self) -> Option<Verify> {
        if self.has_retarget_warning()
            || self.invite_name_error().is_some()
            || self.verification.is_some()
        {
            return None;
        }
        let Review::Ready {
            invite,
            preview,
            name,
            ..
        } = self.invite_review()?
        else {
            return None;
        };
        Some(self.verify_request(
            PrepareInviteRequest {
                invite: invite.0.clone(),
                ways: preview.ways.clone(),
            },
            preview.fingerprint.clone(),
            name.clone(),
        ))
    }
    pub fn verify_request(
        &mut self,
        prepare: PrepareInviteRequest,
        fingerprint: String,
        name: String,
    ) -> Verify {
        self.abandon_invite_login();
        self.pairing.dismiss();
        let id = Uuid::new_v4();
        self.verification = Some(Verification {
            offer: OfferChoice::default(),
            id,
            previous: self
                .remotes()
                .listed()
                .iter()
                .filter(|r| r.fingerprint == fingerprint)
                .cloned()
                .collect(),
            fingerprint,
            name,
            ways: prepare.ways.clone(),
            login: None,
            login_problem: None,
            result: None,
        });
        Verify { id, prepare }
    }
    pub fn verified_invite(&self) -> Option<&Verified> {
        self.verification.as_ref()?.result.as_deref()?.as_ref().ok()
    }
    pub fn verification_error(&self) -> Option<&str> {
        self.verification
            .as_ref()?
            .result
            .as_deref()?
            .as_ref()
            .err()
            .map(String::as_str)
    }
    pub(crate) fn invalidate_review(&mut self) {
        if let Some(v) = self.verification.as_mut()
            && (v.login.is_some() || !matches!(v.result.as_deref(), Some(Err(_))))
        {
            let waiting = v.login.take().is_some();
            v.result = Some(Box::new(Err(REVIEW_CHANGED.into())));
            if waiting {
                self.hide_relay_login();
            }
        }
    }
    pub(crate) fn observe_review(&mut self, records: &[shaman_protocol::Remote]) {
        if let Some(v) = &self.verification
            && !records
                .iter()
                .filter(|r| r.fingerprint == v.fingerprint)
                .eq(v.previous.iter())
        {
            self.invalidate_review();
        }
    }
    pub(crate) fn observe_review_offers(&mut self, offers: &shaman_protocol::PairBackOffers) {
        if let Some(v) = &self.verification {
            let relevant = |offer: &&shaman_protocol::MadeOffer| {
                v.previous.iter().any(|r| r.name == offer.remote)
            };
            let held = |offer: &&shaman_protocol::HeldOffer| offer.fingerprint == v.fingerprint;
            let prior = &self.access_reading().offers;
            if !prior
                .held
                .iter()
                .filter(held)
                .eq(offers.held.iter().filter(held))
                || !prior
                    .made
                    .iter()
                    .filter(relevant)
                    .eq(offers.made.iter().filter(relevant))
            {
                self.invalidate_review();
            }
        }
    }
    pub fn reviewed_ways(&self) -> Option<&[shaman_protocol::Way]> {
        self.verification.as_ref().map(|v| v.ways.as_slice())
    }
    pub fn verification_open(&self) -> bool {
        self.verification.is_some()
    }
    pub fn leave_verification(&mut self) {
        self.abandon_invite_login();
        self.verification = None
    }
    pub fn receive_verification(
        &mut self,
        answer: VerificationAnswer,
    ) -> Option<Result<PreparedInvite, String>> {
        let stale = if let VerificationAnswer::Prepared(_, result) = &answer
            && let Ok(verified) = result.as_ref()
        {
            !self
                .remotes()
                .listed()
                .iter()
                .filter(|r| r.fingerprint == verified.review.terms.fingerprint)
                .eq(verified.review.previous.iter())
        } else {
            false
        };
        let v = self.verification.as_mut()?;
        match answer {
            VerificationAnswer::Prepared(id, mut result) if id == v.id && v.result.is_none() => {
                if let Ok(verified) = result.as_ref()
                    && verified.review.terms.fingerprint != v.fingerprint
                {
                    *result = Err("The machine does not match this invite.".into())
                }
                if stale && result.is_ok() {
                    *result = Err(REVIEW_CHANGED.into())
                }
                v.result = Some(result);
            }
            VerificationAnswer::LoginNeeded(id, address) if id == v.id && v.result.is_none() => {
                let message = format!("Login needed at {address}.");
                v.result = Some(Box::new(Err(message.clone())));
                if v.ways
                    .contains(&shaman_protocol::Way::Relay(address.clone()))
                    && shaman_protocol::holdable_relay_address(&address).as_ref() == Some(&address)
                    && let Some(list) = &self.access_reading.relays
                {
                    v.login = Some(InviteLogin::new(address, list));
                    // Follow public progress immediately. Only “Show login”
                    // asks the server for private instructions.
                }
                return Some(Err(message));
            }
            VerificationAnswer::Expired(id) if id == v.id && v.login.is_some() => {
                let message = "Invite expired. Ask for a fresh invite.".to_owned();
                self.stop_invite_login(message.clone());
                return Some(Err(message));
            }
            VerificationAnswer::Expired(id)
                if id == v.id && matches!(v.result.as_deref(), Some(Ok(_))) =>
            {
                v.result = Some(Box::new(Err(
                    "Review expired. Verify the machine again.".into()
                )));
            }
            _ => return None,
        }
        Some(
            v.result
                .as_deref()?
                .as_ref()
                .map(|x| x.review.terms.clone())
                .map_err(Clone::clone),
        )
    }
    pub fn verification_lines(&self, name: &str) -> Vec<String> {
        let Some(v) = &self.verification else {
            return vec![];
        };
        let Some(result) = v.result.as_deref() else {
            return vec!["Verifying machine…".into()];
        };
        match result {
            Err(e) => vec![
                e.clone(),
                format!("Expected fingerprint · {}", v.fingerprint),
            ],
            Ok(x) => access_lines(
                &x.review,
                name,
                self.has_reverse_access(&x.review.terms.fingerprint)
                    || self.reverse_access() == Some(ReverseAccess::Existing),
            ),
        }
    }
}

fn rights(grant: &PeerGrant) -> String {
    if grant.is_paused() {
        return "Paused. No access until the issuer resumes it.".into();
    }
    grant
        .capabilities()
        .iter()
        .map(|c| capability_words(*c).label)
        .collect::<Vec<_>>()
        .join(", ")
}
fn access_lines(review: &InviteVerification, name: &str, existing: bool) -> Vec<String> {
    let terms = &review.terms;
    let mut lines = vec![
        format!("Verified against this invite · {}", terms.fingerprint),
        format!("Access from this machine to {name}"),
    ];
    let grant = terms.grant.grant();
    if let Some(g) = &grant {
        lines.push(format!("Offered access · {}", rights(g)));
        let ceiling = ceiling_words(g.posture_ceiling());
        lines.push(format!(
            "Automation limit · {}. {}",
            ceiling.label, ceiling.about
        ));
    } else {
        lines.push("Offered access and automation limit unknown.".into())
    }
    for remote in &review.previous {
        lines.push(format!(
            "Pairing again replaces all access to {}. Reverse access stays unchanged.",
            remote.name
        ));
        if let Some(old) = remote.grant() {
            lines.push(format!(
                "Last known · {} · {}",
                rights(&old),
                ceiling_words(old.posture_ceiling()).label
            ));
            if let Some(g) = &grant {
                for (label, a, b) in [("Added", g, &old), ("Removed", &old, g)] {
                    let changes = a
                        .capabilities()
                        .iter()
                        .filter(|c| !b.allows(**c))
                        .map(|c| capability_words(*c).label)
                        .collect::<Vec<_>>();
                    if !changes.is_empty() {
                        lines.push(format!("{label} · {}", changes.join(", ")))
                    }
                }
                let rank = |g: &PeerGrant| {
                    PostureCeiling::ALL
                        .iter()
                        .position(|c| *c == g.posture_ceiling())
                };
                match (rank(&old), rank(g)) {
                    (Some(a), Some(b)) if a < b => lines.push("Higher automation limit".into()),
                    (Some(a), Some(b)) if a > b => lines.push("Lower automation limit".into()),
                    (None, _) | (_, None) => {
                        lines.push("Change in automation limit unknown".into())
                    }
                    _ => {}
                }
            } else {
                lines.push("Offered access unknown. Changes cannot be compared.".into())
            }
        } else {
            lines.push("Last-known access unknown. Changes cannot be compared.".into())
        }
    }
    if !existing && (review.replaces_offer || !review.previous.is_empty()) {
        lines.push(
            "Pairing again replaces any standing offer with this choice. Leaving it unchecked removes the offer.".into(),
        )
    }
    lines
}

#[derive(Clone, Debug, Default)]
pub struct PairingProgress {
    offered: bool,
    result: Option<String>,
    pending: Option<Uuid>,
    retry: Option<(Uuid, Box<shaman_protocol::Remote>)>,
    saved: Option<Box<shaman_protocol::Remote>>,
    draft: Option<Box<Review>>,
    dismissed: bool,
    pub(super) resumed: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairCommand {
    Confirm(Box<(Verified, shaman_protocol::RedeemInviteRequest)>),
    Save(Uuid, Box<shaman_protocol::Remote>),
}
impl PartialEq for Verified {
    fn eq(&self, other: &Self) -> bool {
        self.review.reference == other.review.reference
    }
}
impl Eq for Verified {}
impl PairCommand {
    pub fn reference(&self) -> Uuid {
        match self {
            Self::Confirm(input) => input.0.review.reference,
            Self::Save(id, _) => *id,
        }
    }
}
impl ClientModel {
    fn pairing_success(&self, remote: &shaman_protocol::Remote, offered: bool) -> String {
        let next = if offered {
            format!(
                "\nYou've offered {} access to this machine. Waiting for an answer.",
                remote.name
            )
        } else if self.has_reverse_access(&remote.fingerprint) {
            String::new()
        } else {
            "\nFor access in the other direction, create another invite here with /serve and use it on the other computer with /pair. Each direction has its own permissions and can be removed separately.".to_owned()
        };
        format!(
            "Paired with {}. Access: {}.{next}",
            remote.name,
            remote
                .grant()
                .as_ref()
                .map(rights)
                .unwrap_or_else(|| "unknown".into())
        )
    }
}
pub const UNSAVED: &str = "Paired, but couldn't save this remote. Retry saving before restarting the local server or you may lose this remote.";
pub const UNCERTAIN: &str = "Access may have changed. A working earlier pairing cannot confirm this attempt. Check access and use a fresh invite.";
impl PairingProgress {
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub fn needs_save(&self) -> bool {
        self.retry.is_some()
    }
    pub(super) fn dismiss(&mut self) {
        self.dismissed = true;
        self.draft = None;
        self.saved = None;
        self.result = None;
        self.retry = None;
    }
    fn retry(&mut self) -> Option<PairCommand> {
        let (id, remote) = self.retry.take()?;
        self.pending = Some(id);
        Some(PairCommand::Save(id, remote))
    }
}
impl ClientModel {
    /// The runtime has already published the result on a completed review.
    /// Direct clients can also land a redemption without a runtime lease.
    pub fn pairing_result(&self, remote: &shaman_protocol::Remote, offered: bool) -> String {
        self.paired_remote()
            .filter(|r| r.fingerprint == remote.fingerprint)
            .and_then(|_| self.pairing.result.clone())
            .unwrap_or_else(|| self.pairing_success(remote, offered))
    }
    pub fn pairing(&self) -> &PairingProgress {
        &self.pairing
    }
    pub fn reset_pairing(&mut self) {
        self.pairing = Default::default();
    }
    pub fn retry_pairing_save(&mut self) -> Option<PairCommand> {
        self.pairing.retry()
    }
    pub fn paired_remote(&self) -> Option<&shaman_protocol::Remote> {
        self.pairing.saved.as_deref()
    }
    pub fn pair_label(&self) -> Option<&'static str> {
        Some(if self.verified_invite()?.review.previous.is_empty() {
            "Pair"
        } else {
            "Pair again"
        })
    }
    pub fn confirm_pairing(
        &mut self,
        request: shaman_protocol::RedeemInviteRequest,
    ) -> Option<PairCommand> {
        if self.pairing.busy() || self.pairing.needs_save() {
            return None;
        }
        let verified = self.verified_invite()?.clone();
        self.pairing.offered = request.pair_back;
        self.pairing.dismissed = false;
        self.pairing.saved = None;
        self.pairing.pending = Some(verified.review.reference);
        self.leave_verification();
        Some(PairCommand::Confirm(Box::new((verified, request))))
    }
    pub fn show_pairing_progress(&mut self) {
        if matches!(self.invite_review, Some(Review::Ready { .. })) {
            self.pairing.draft = self.invite_review.take().map(Box::new);
        }
        self.invite_review = Some(Review::Completion(
            "Closing lets accepted work finish.".into(),
        ));
    }
    pub fn pair_draft(&mut self) -> Option<PairCommand> {
        if self.invite_name_error().is_some() {
            return None;
        }
        let Review::Ready {
            invite,
            preview,
            name,
            ..
        } = self.invite_review()?
        else {
            return None;
        };
        let terms = &self.verified_invite()?.review.terms;
        if self.offer_selected() && self.reverse_access() != Some(ReverseAccess::Available) {
            return None;
        }
        let request = self.verification.as_ref()?.offer.redemption(
            invite.0.clone(),
            name.clone(),
            preview.ways.clone(),
            Some(terms),
            terms.initial_local_share,
        );
        self.confirm_pairing(request)
    }
    pub fn finish_pairing(
        &mut self,
        id: Uuid,
        outcome: Result<&shaman_protocol::InviteCompletion, &shaman_protocol::SessionError>,
    ) -> bool {
        if self.pairing.pending != Some(id) {
            return false;
        }
        self.pairing.pending = None;
        let draft = self.pairing.draft.take();
        let message = match outcome {
            Ok(shaman_protocol::InviteCompletion::Saved(remote)) => {
                if !self.pairing.dismissed {
                    self.pairing.saved = Some(Box::new(remote.clone()));
                }
                let message = self.pairing_success(remote, self.pairing.offered);
                if !self.pairing.dismissed {
                    self.pairing.result = Some(message.clone());
                }
                message
            }
            Ok(shaman_protocol::InviteCompletion::RetrySaving(remote)) => {
                if !self.pairing.dismissed {
                    self.pairing.retry = Some((id, Box::new(remote.clone())));
                }
                UNSAVED.into()
            }
            Err(e) if e.code == shaman_protocol::SessionErrorCode::PairingOutcomeUnknown => {
                UNCERTAIN.into()
            }
            Err(e) => {
                if let Some(draft) = draft {
                    self.invite_review = Some(*draft);
                    if let Some(ask) = self.verify_draft() {
                        self.receive_verification(VerificationAnswer::Prepared(
                            ask.id,
                            Box::new(Err(e.message.clone())),
                        ));
                    }
                }
                e.message.clone()
            }
        };
        if let Some(Review::Completion(text)) = &mut self.invite_review {
            text.clone_from(&message);
        }
        self.say(message);
        true
    }
}

mod login;

use login::InviteLogin;
