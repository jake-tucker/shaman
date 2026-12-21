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
    Expired(Uuid),
}
#[derive(Clone, Debug)]
pub struct Verification {
    id: Uuid,
    fingerprint: String,
    ways: Vec<shaman_protocol::Way>,
    result: Option<Box<Result<Verified, String>>>,
}
impl ClientModel {
    pub fn verify_draft(&mut self) -> Option<Verify> {
        if self.invite_name_error().is_some() || self.verification.is_some() {
            return None;
        }
        let Review::Ready {
            invite, preview, ..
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
        ))
    }
    pub fn verify_request(&mut self, prepare: PrepareInviteRequest, fingerprint: String) -> Verify {
        let id = Uuid::new_v4();
        self.verification = Some(Verification {
            id,
            fingerprint,
            ways: prepare.ways.clone(),
            result: None,
        });
        Verify { id, prepare }
    }
    pub fn verified_invite(&self) -> Option<&Verified> {
        self.verification.as_ref()?.result.as_deref()?.as_ref().ok()
    }
    pub(crate) fn observe_review(&mut self, records: &[shaman_protocol::Remote]) {
        if let Some(x) = self.verified_invite() {
            let matching = records
                .iter()
                .filter(|r| r.fingerprint == x.review.terms.fingerprint);
            if !matching.eq(x.review.previous.iter()) {
                self.verification.as_mut().unwrap().result = Some(Box::new(Err(
                    "This pairing changed. Verify the machine again.".into(),
                )));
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
        self.verification = None
    }
    pub fn receive_verification(
        &mut self,
        answer: VerificationAnswer,
    ) -> Option<Result<PreparedInvite, String>> {
        let v = self.verification.as_mut()?;
        match answer {
            VerificationAnswer::Prepared(id, mut result) if id == v.id && v.result.is_none() => {
                if let Ok(verified) = result.as_ref()
                    && verified.review.terms.fingerprint != v.fingerprint
                {
                    *result = Err("The machine does not match this invite.".into())
                }
                v.result = Some(result);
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
            Err(e) => vec![e.clone()],
            Ok(x) => access_lines(&x.review, name),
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
pub fn access_lines(review: &InviteVerification, name: &str) -> Vec<String> {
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
            }
        } else {
            lines.push("Last-known access unknown. Changes cannot be compared.".into())
        }
    }
    if review.replaces_offer {
        lines.push(
            "Pairing again removes the standing offer to pair back unless you replace it.".into(),
        )
    }
    lines
}
