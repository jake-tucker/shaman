//! What each Remote lets this side do there, as the model's other parts keep
//! to it (ADR-0106, ADR-0107): which commands are not allowed and why, what
//! may not be sent to a Session, whose Interventions are only shown, and what
//! is let go of where a Remote's Sessions may be read no longer.
//!
//! The words are [`RemoteAccess`]'s. What a Remote allows comes with this
//! machine's Server's listing of its Remotes, and a Remote may refuse its
//! catalog before that listing says why.

use std::{collections::HashSet, time::Instant};

use shaman_protocol::{
    Outlook, PeerCapability, PeerGrant, PostureCeiling, Remote, SessionReference,
    UpdateApprovalPostureRequest,
};

use super::ClientModel;
use crate::{
    commands::SemanticCommandId,
    entrance::Applied,
    events::ManagedEvent,
    remote_access::{AboveCeiling, LandingPosture, RemoteAccess},
};

#[cfg(test)]
mod tests;

impl ClientModel {
    /// What `origin` lets this side do there. This machine's own Server, and
    /// a Remote that says nothing of it, limit nothing.
    pub fn access_on(&self, origin: &Outlook) -> RemoteAccess {
        let Some(remote) = origin
            .remote_name()
            .and_then(|name| self.remotes.named(name))
        else {
            return RemoteAccess::unnamed(None);
        };
        let grant = if self.refusing_reads.contains(origin) {
            let held = remote.grant().unwrap_or_else(|| {
                PeerGrant::new(PeerCapability::ALL, PostureCeiling::Unrestricted)
            });
            Some(PeerGrant::new(
                held.capabilities()
                    .iter()
                    .copied()
                    .filter(|capability| *capability != PeerCapability::SessionsRead),
                held.posture_ceiling(),
            ))
        } else {
            remote.grant()
        };
        RemoteAccess::new(remote.name.clone(), grant)
    }

    /// What the Server the main view is on lets this side do: the open
    /// Session's, or the Outlook's where none is open.
    pub fn access_in_view(&self) -> RemoteAccess {
        self.access_on(self.open_origin())
    }

    /// Whether what is done to a Session on `origin` goes nowhere as things
    /// stand: its Remote does not answer, or does not let this side operate
    /// Sessions.
    pub fn acts_on_origin_are_refused(&self, origin: &Outlook) -> bool {
        self.connection.is_unreachable(origin) || !self.access_on(origin).operates()
    }

    /// Refuses an act on a Session of `origin` where that is an Unreachable
    /// Remote or one that does not let this side operate Sessions, saying why
    /// on the composer line; answers whether it did.
    pub fn refuse_act_on(&mut self, origin: &Outlook) -> bool {
        if self.refuse_origin_if_unreachable(origin).is_some() {
            return true;
        }
        let Some(why) = self.access_on(origin).why_not_operated() else {
            return false;
        };
        self.say(why);
        true
    }

    /// Whether what the open Session waits on its reader for is shown and not
    /// to be answered from here.
    pub fn interventions_are_read_only(&self) -> bool {
        self.open
            .reference()
            .is_some_and(|session| !self.access_on(&session.origin).operates())
    }

    /// Whether no Intervention of the open Session can be answered: held out
    /// of sight, or only shown.
    pub(crate) fn interventions_are_out_of_reach(&self) -> bool {
        self.interventions_are_held() || self.interventions_are_read_only()
    }

    /// Why a Transcript in view is kept up to date no more, its Remote
    /// letting this side read its Sessions no longer.
    pub fn transcript_is_stale(&self) -> Option<String> {
        self.open.projection()?;
        self.access_in_view().why_stale()
    }

    /// What keeps this side from sending to the open Session, where it runs
    /// above this side's Posture Ceiling, and what brings it down.
    pub fn open_above_ceiling(&self) -> Option<AboveCeiling> {
        let session = &self.open.snapshot()?.session;
        let access = self.access_in_view();
        if session.is_subagent() || !access.operates() {
            return None;
        }
        access.above_ceiling(&session.approval_posture.as_ref()?.value)
    }

    /// What to ask to bring the open Session down to this side's Posture
    /// Ceiling, where it is above it, and nothing is being asked of its
    /// posture already.
    pub fn lower_posture_request(
        &self,
    ) -> Option<(SessionReference, UpdateApprovalPostureRequest)> {
        let session = self.open.reference()?;
        if self
            .posture_in_flight
            .as_ref()
            .is_some_and(|(asked_of, _)| asked_of == session)
        {
            return None;
        }
        let lower = self.open_above_ceiling()?.lower?;
        Some((
            session.clone(),
            UpdateApprovalPostureRequest {
                posture: Some(lower.posture),
            },
        ))
    }

    /// The Approval Posture a Session begun from the Landing would run under,
    /// and how the Landing says it: the one chosen there, or what its
    /// Provider's Setting gives, held to this side's Posture Ceiling.
    pub fn landing_posture(&self) -> Option<LandingPosture> {
        let posture = self.landing_approval_posture().or_else(|| {
            self.landing_posture_provider()
                .filter(|provider| self.model_picker.provider_has_approval_posture(provider))
                .and_then(|provider| self.landing_setting_posture(&provider))
        })?;
        Some(self.access_on(&self.outlook).landing_posture(&posture))
    }

    /// Why `id` is not allowed on the Server its work travels to, where it is
    /// not.
    pub(crate) fn why_command_not_allowed(&self, id: SemanticCommandId) -> Option<String> {
        let access = self.access_on(self.origin_bound_for(id));
        match needed_by(id)? {
            PeerCapability::SessionsOperate => access.why_not_operated(),
            capability => access.why_not_allowed(capability),
        }
    }

    /// Notes what an event of `origin`'s catalog says of its Sessions being
    /// read: it may refuse them before this machine's Server has said it
    /// does, and reading them whole ends that.
    pub(crate) fn note_catalog_access(&mut self, origin: &Outlook, event: &ManagedEvent) -> bool {
        match event {
            ManagedEvent::RemoteForbidden(_) => self.refusing_reads.insert(origin.clone()),
            ManagedEvent::SessionCatalogReconciled(_) => self.refusing_reads.remove(origin),
            _ => false,
        }
    }

    /// Takes this machine's Server's listing of its Remotes as saying what each
    /// allows: one whose Grant is another than `before` had, and now lets its
    /// Sessions be read, refuses them no longer, whatever it last answered.
    pub(crate) fn hear_grants(&mut self, before: &[Remote]) {
        let remotes = &self.remotes;
        self.refusing_reads.retain(|origin| {
            let Some(now) = origin.remote_name().and_then(|name| remotes.named(name)) else {
                return false;
            };
            let moved = before
                .iter()
                .find(|was| was.fingerprint == now.fingerprint)
                .is_none_or(|was| was.grant() != now.grant());
            !(moved && now.allows(PeerCapability::SessionsRead))
        });
    }

    /// Takes that what some Remote allows may have moved: hands it to what
    /// keeps to it, lets go of what may be read no longer, and asks again for
    /// what may be read again.
    pub(crate) fn settle_access(&mut self, now: Instant, applied: &mut Applied) {
        let remotes = self
            .remotes
            .listed()
            .iter()
            .map(|remote| Outlook::Remote(remote.name.clone()))
            .map(|origin| {
                let access = self.access_on(&origin);
                (origin, access)
            })
            .collect::<Vec<_>>();
        let those = |refused: fn(&RemoteAccess) -> bool| {
            remotes
                .iter()
                .filter(|(_, access)| refused(access))
                .map(|(origin, _)| origin.clone())
                .collect::<HashSet<_>>()
        };
        let unreadable = those(|access| !access.reads());
        let unanswerable = those(|access| !access.operates());

        for (origin, access) in &remotes {
            if let Some(chosen) = self.landing.approval_posture(origin)
                && access.why_posture_not_allowed(&chosen).is_some()
            {
                self.landing.clear_approval_posture(origin);
            }
        }
        self.model_picker.know_access(remotes.into_iter().collect());
        self.sidebar.withhold(&unreadable);
        let open = self.open.route().cloned();
        let setting = self.settings.notifications.events;
        applied.notifications.extend(self.notifications.know_access(
            unreadable.clone(),
            unanswerable,
            open.as_ref(),
            setting,
            now,
        ));
        if let Some(open) = open.filter(|open| !unreadable.contains(&open.origin))
            && self.unreadable.contains(&open.origin)
            && let Some(route) = self.open.retry_failed(now + self.opening_loading_delay)
        {
            applied.reattach = Some(route);
        }
        self.unreadable = unreadable;
    }
}

/// What acting on `id` takes of the Server its work travels to, beyond
/// reading its Sessions.
const fn needed_by(id: SemanticCommandId) -> Option<PeerCapability> {
    use SemanticCommandId as Id;
    match id {
        Id::WorkspaceBrowse => Some(PeerCapability::FilesystemRead),
        Id::MetricsShow | Id::MetricsRefresh => Some(PeerCapability::UsageRead),
        Id::SessionNew
        | Id::SessionSidekick
        | Id::SessionSettle
        | Id::SessionUnsettle
        | Id::SessionRename
        | Id::SessionMove
        | Id::SessionDelete
        | Id::SessionCompact
        | Id::SessionIconChoose
        | Id::RenameDerive
        | Id::RenameSave
        | Id::SubagentStop
        | Id::WorktreeList
        | Id::QueuedPromptsOpen
        | Id::ModelList
        | Id::ModelOptions
        | Id::ModelOptionsApply
        | Id::ModelOptionReasoningCycle
        | Id::ApprovalPostureCycle
        | Id::ApprovalPostureOpen
        | Id::ApprovalPostureSelect
        | Id::ApprovalOpen
        | Id::ApprovalChoose
        | Id::ApprovalAccept
        | Id::ApprovalAcceptForSession
        | Id::ApprovalDecline
        | Id::ApprovalDeclineAndInterrupt
        | Id::QuestionnaireOpen
        | Id::QuestionnaireSubmit
        | Id::QuestionnaireDecline => Some(PeerCapability::SessionsOperate),
        _ => None,
    }
}
