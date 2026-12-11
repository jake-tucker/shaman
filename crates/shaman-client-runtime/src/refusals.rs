//! How what a Remote refused is said to a reader: in the words every Client
//! says it in (`shaman_client_model::remote_access`), by what the Remote was
//! last known to allow.

use std::sync::{Arc, Mutex, MutexGuard};

use shaman_client_model::remote_access::KnownAccess;
use shaman_managed_client::SessionStreamError;
use shaman_protocol::{ApprovalPosture, Outlook, PeerRefusal, SessionError, SessionReference};

use crate::Whereabouts;

/// How a refusal is said. A copy is the same one, so work spawned with it says
/// its refusal by what is known once that comes rather than when it was asked.
#[derive(Clone, Default)]
pub struct Refusals(Arc<Mutex<Standing>>);

/// What a refusal is judged by.
#[derive(Default)]
struct Standing {
    /// What each Remote lets this side do there, as last listed.
    access: KnownAccess,
    /// The Session open, and the Approval Posture it was last seen under.
    held: Option<(SessionReference, ApprovalPosture)>,
}

impl Refusals {
    fn standing(&self) -> MutexGuard<'_, Standing> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Takes what each Remote lets this side do there.
    pub(crate) fn know_access(&self, access: KnownAccess) {
        self.standing().access = access;
    }

    /// Takes where the Client is, its open Session's posture with it.
    pub(crate) fn know_whereabouts(&self, whereabouts: &Whereabouts) {
        self.standing().held = whereabouts
            .session
            .clone()
            .zip(whereabouts.held_posture.clone());
    }

    /// What `origin` refused this side for what it may not do there, where
    /// `error` is such a refusal: what it names that this build does not know
    /// is said in its own words (ADR-0078). `worked_on` is the Session whose
    /// work was asked for, where any was: a refusal for its Posture Ceiling is
    /// said by the posture that Session holds.
    pub(crate) fn not_allowed(
        &self,
        origin: &Outlook,
        worked_on: Option<&SessionReference>,
        error: &anyhow::Error,
    ) -> Option<String> {
        let refusal = peer_refusal(error)?;
        origin.remote_name()?;
        let standing = self.standing();
        let held = standing
            .held
            .as_ref()
            .filter(|(session, _)| Some(session) == worked_on)
            .map(|(_, posture)| posture);
        Some(standing.access.naming(origin).refusal(&refusal, held))
    }

    /// Why `origin` did not do what was asked of it, as a reader is told.
    pub fn said(&self, origin: &Outlook, error: &anyhow::Error) -> String {
        self.not_allowed(origin, None, error)
            .unwrap_or_else(|| error.to_string())
    }

    /// As [`Self::said`], but that what is no refusal of the Server's is said
    /// with all that led to it.
    pub fn said_at_length(&self, origin: &Outlook, error: &anyhow::Error) -> String {
        self.not_allowed(origin, None, error).unwrap_or_else(|| {
            error
                .downcast_ref::<SessionError>()
                .map_or_else(|| format!("{error:#}"), |refusal| refusal.message.clone())
        })
    }

    /// Why `origin`'s Model Catalog could not be refreshed, and why it could not
    /// be read before that, where `listing` says it could not.
    pub fn catalog_said(
        &self,
        origin: &Outlook,
        listing: Option<&anyhow::Error>,
        refresh: &anyhow::Error,
    ) -> String {
        let refresh = self.said(origin, refresh);
        match listing.map(|listing| self.said(origin, listing)) {
            Some(listing) if listing != refresh => format!("{listing}; refresh failed: {refresh}"),
            _ => refresh,
        }
    }

    /// Why `session`'s Server did not do the work asked of `session`.
    pub fn said_of(&self, session: &SessionReference, error: &anyhow::Error) -> String {
        self.not_allowed(&session.origin, Some(session), error)
            .unwrap_or_else(|| error.to_string())
    }
}

/// What a Remote refused this side for what it may not do there, where `error`
/// is such a refusal, however it is wrapped.
pub(crate) fn peer_refusal(error: &anyhow::Error) -> Option<PeerRefusal> {
    error.chain().find_map(|cause| {
        cause
            .downcast_ref::<SessionError>()
            .and_then(SessionError::peer_refusal)
            .or_else(|| {
                let failed = cause.downcast_ref::<SessionStreamError>()?;
                failed.forbidden().cloned()
            })
    })
}
