//! Approval panel state, Intervention guard timing, dismissal, cycling, and
//! submission reconciliation on [`ClientModel`] (ADR-0084).

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use shaman_protocol::{
    Activity, ActivityId, ApprovalId, ApprovalSubject, Decision, SessionReference, SessionSnapshot,
};

use super::ClientModel;
use crate::{
    approval::{self, ApprovalPanel, InterventionId},
    commands::SemanticCommandId,
    events::SessionEvent,
    file_diffs::FileChangeDiffRequest,
    keys::Moment,
    session::UpdateRefused,
};

impl ClientModel {
    /// Client-local Approval panel state.
    pub fn approval_panel(&self) -> &ApprovalPanel {
        &self.approvals
    }

    /// How long a self-presented Intervention ignores keys and taps.
    pub const fn intervention_arming_delay(&self) -> Duration {
        self.intervention_arming_delay
    }

    /// Sets how long a self-presented Intervention ignores keys and taps, for
    /// tests and injectable timings.
    pub fn set_intervention_arming_delay(&mut self, delay: Duration) {
        self.intervention_arming_delay = delay;
    }

    /// When a self-presented Intervention starts taking input, or `None` once
    /// armed or when explicitly opened by the reader.
    pub const fn intervention_armed_until(&self) -> Option<Instant> {
        self.intervention_armed_until
    }

    /// Whether a self-presented Intervention is still inside its arming guard
    /// at `now`.
    pub fn is_intervention_arming(&self, now: Instant) -> bool {
        self.intervention_armed_until
            .is_some_and(|until| now < until)
    }

    /// Marks the arming guard finished (called once the Client's frame clock
    /// passes the arming delay).
    pub fn finish_intervention_arming(&mut self) {
        self.intervention_armed_until = None;
    }

    /// Whether the open Session's Interventions are held out of sight because
    /// its Origin has stopped answering.
    pub fn interventions_are_held(&self) -> bool {
        self.open
            .reference()
            .is_some_and(|session| self.connection.is_unreachable(&session.origin))
    }

    /// Every pending Approval in the open Session, in Transcript order, or
    /// empty when held by an Unreachable Origin.
    pub fn pending_approvals(&self) -> Vec<&Activity> {
        if self.interventions_are_held() {
            return Vec::new();
        }
        let Some(snapshot) = self.open.snapshot() else {
            return Vec::new();
        };
        approval::pending(snapshot).collect()
    }

    /// How many Approvals are pending in the open Session (and not held by an
    /// Unreachable Origin).
    pub fn pending_approval_count(&self) -> usize {
        self.pending_approvals().len()
    }

    /// The Approval Activity currently open in the Approval panel for the open
    /// Session, if any and still live (pending or submitting).
    pub fn open_approval(&self) -> Option<&Activity> {
        if self.interventions_are_held() {
            return None;
        }
        if !self.approvals.is_open(self.open.reference()) {
            return None;
        }
        let id = self.approvals.id()?;
        let snapshot = self.open.snapshot()?;
        if !snapshot.pending_approvals.contains(&id) && !snapshot.submitting_approvals.contains(&id)
        {
            return None;
        }
        snapshot.activities.iter().find(
            |activity| matches!(activity, Activity::Approval { approval, .. } if approval.id == id),
        )
    }

    /// The 1-based position of the open Approval among the open Session's
    /// pending Approvals, and the total count (for cycling indicators).
    pub fn open_approval_position(&self) -> Option<(usize, usize)> {
        let open_id = self.approvals.id()?;
        let pending = self.pending_approvals();
        let total = pending.len();
        if total == 0 {
            return None;
        }
        let index = pending.iter().position(|activity| {
            matches!(activity, Activity::Approval { approval, .. } if approval.id == open_id)
        })?;
        Some((index + 1, total))
    }

    /// The `Activity::FileChange` row gated by the currently open File Change
    /// Approval, when that Approval names a `tool_activity_id` present in the
    /// open Session's snapshot.
    pub fn open_approval_gated_file_change(&self) -> Option<&Activity> {
        let Activity::Approval {
            approval,
            tool_activity_id: Some(activity_id),
            ..
        } = self.open_approval()?
        else {
            return None;
        };
        if !matches!(approval.subject, ApprovalSubject::FileChange { .. }) {
            return None;
        }
        let snapshot = self.open.snapshot()?;
        snapshot.activities.iter().find(
            |activity| matches!(activity, Activity::FileChange { id, .. } if *id == *activity_id),
        )
    }

    /// Whether the currently open Approval gates a File Change whose diff can
    /// be opened in the Diff Sheet (`⌘Return` / `Ctrl+Return`).
    pub fn open_approval_can_open_diff_sheet(&self) -> bool {
        self.open_approval_gated_file_change()
            .is_some_and(|activity| self.file_change_has_showable_diff(activity))
    }

    /// Whether `activity_id` in the open Session is currently gated by a live
    /// (pending or submitting) Approval.
    pub fn is_gated_by_live_approval(&self, activity_id: ActivityId) -> bool {
        self.open
            .snapshot()
            .is_some_and(|snapshot| approval::is_gated_by_live_approval(snapshot, activity_id))
    }

    /// Reconciles the Approval panel and dismissed Interventions against the
    /// open Session's current state.
    pub(crate) fn reconcile_approvals(&mut self) {
        self.prune_dismissed_interventions();
        if self.interventions_are_held() {
            self.approvals.close();
            self.intervention_armed_until = None;
            return;
        }
        let (Some(owner), Some(snapshot)) = (self.open.reference().cloned(), self.open.snapshot())
        else {
            self.approvals.close();
            self.intervention_armed_until = None;
            return;
        };
        let snapshot = snapshot.clone();
        self.approvals.reconcile(&owner, &snapshot);
        if !self.approvals.is_open(Some(&owner)) {
            self.intervention_armed_until = None;
        }
    }

    /// Presents the open Session's oldest undismissed pending Approval when
    /// nothing else holds the reader's input (`!blocked`) and no Approval is
    /// already standing, setting the arming guard. Returns a File Change diff
    /// request when the presented Approval gates a File Change with kept diffs.
    pub fn present_approval(
        &mut self,
        blocked: bool,
        now: Instant,
    ) -> Option<FileChangeDiffRequest> {
        self.reconcile_approvals();
        let owner = self.open.reference()?.clone();
        if self.interventions_are_held() || blocked {
            return None;
        }
        if self.approvals.is_open(Some(&owner)) {
            return None;
        }
        let snapshot = self.open.snapshot()?;
        let dismissed = self.dismissed_interventions.get(&owner);
        let next = approval::pending_interventions(snapshot)
            .into_iter()
            .find(|intervention| {
                !dismissed.is_some_and(|set| set.contains(intervention))
                    && matches!(intervention, InterventionId::Approval(_))
            })?;
        let InterventionId::Approval(id) = next else {
            return None;
        };
        self.approvals.present(owner, id);
        self.intervention_armed_until = now.checked_add(self.intervention_arming_delay);
        self.request_open_approval_diff()
    }

    /// Opens the oldest pending Intervention (`⌘I` / `Ctrl+I`), or cycles to
    /// the next pending Intervention when one is already standing. Recalls any
    /// dismissed Interventions and clears the arming guard.
    pub(crate) fn open_or_cycle_intervention(&mut self) -> Option<FileChangeDiffRequest> {
        if self.interventions_are_held() || self.approvals.awaits_confirmation() {
            return None;
        }
        let owner = self.open.reference()?.clone();
        let pending_ids: Vec<ApprovalId> = self
            .pending_approvals()
            .into_iter()
            .filter_map(|activity| match activity {
                Activity::Approval { approval, .. } => Some(approval.id),
                _ => None,
            })
            .collect();
        if pending_ids.is_empty() {
            return None;
        }
        self.recall_dismissed_interventions();
        let target = if self.approvals.is_open(Some(&owner))
            && let Some(current) = self.approvals.id()
            && let Some(index) = pending_ids.iter().position(|&id| id == current)
        {
            if pending_ids.len() > 1 {
                pending_ids[(index + 1) % pending_ids.len()]
            } else {
                current
            }
        } else {
            pending_ids[0]
        };
        self.approvals.open(owner, target);
        self.request_open_approval_diff()
    }

    /// Opens a specific pending Approval (e.g. from clicking its Transcript
    /// row), recalling dismissed Interventions with no guard.
    pub(crate) fn open_specific_approval(
        &mut self,
        id: ApprovalId,
    ) -> Option<FileChangeDiffRequest> {
        if self.interventions_are_held() || self.approvals.awaits_confirmation() {
            return None;
        }
        let owner = self.open.reference()?.clone();
        let is_pending = self.pending_approvals().into_iter().any(
            |activity| matches!(activity, Activity::Approval { approval, .. } if approval.id == id),
        );
        if !is_pending {
            return None;
        }
        self.recall_dismissed_interventions();
        self.approvals.open(owner, id);
        self.request_open_approval_diff()
    }

    /// Dismisses the standing Approval and marks every Intervention currently
    /// pending in the open Session as dismissed (leaving a way back on the
    /// composer line). Does nothing while a submitted Decision awaits
    /// confirmation.
    pub(crate) fn dismiss_approval(&mut self) {
        if self.approvals.awaits_confirmation() {
            return;
        }
        self.approvals.close();
        let Some(owner) = self.open.reference().cloned() else {
            self.intervention_armed_until = None;
            return;
        };
        let Some(snapshot) = self.open.snapshot() else {
            self.intervention_armed_until = None;
            return;
        };
        let pending = approval::pending_interventions(snapshot);
        if !pending.is_empty() {
            self.dismissed_interventions
                .entry(owner)
                .or_default()
                .extend(pending);
        }
        self.intervention_armed_until = None;
    }

    /// Applies an Approval navigation or decision command (`↑`, `↓`, `Return`,
    /// `1`–`4`).
    pub(crate) fn approval_command(
        &mut self,
        command: SemanticCommandId,
    ) -> Option<(SessionReference, ApprovalId, Decision)> {
        self.open_approval()?;
        let (id, decision) = self.approvals.command(command)?;
        let session = self.open.reference()?.clone();
        Some((session, id, decision))
    }

    /// Submits `decision` directly for the open Approval (e.g. button press).
    pub(crate) fn submit_approval_decision(
        &mut self,
        decision: Decision,
    ) -> Option<(SessionReference, ApprovalId, Decision)> {
        self.open_approval()?;
        let (id, decision) = self.approvals.submit(decision)?;
        let session = self.open.reference()?.clone();
        Some((session, id, decision))
    }

    /// Opens the Diff Sheet on the open Approval's gated File Change, when it
    /// gates one with a showable diff.
    pub(crate) fn open_approval_diff_sheet(&mut self) -> Option<FileChangeDiffRequest> {
        let activity_id = self
            .open_approval_gated_file_change()
            .filter(|activity| self.file_change_has_showable_diff(activity))?
            .id();
        self.open_diff_sheet(activity_id)
    }

    /// Requests the gated File Change's proposed diff for the open Approval, if
    /// it gates a File Change with kept diffs not already loaded.
    pub(crate) fn request_open_approval_diff(&mut self) -> Option<FileChangeDiffRequest> {
        let activity_id = self.open_approval_gated_file_change()?.id();
        self.request_file_change_diffs(activity_id, false)
    }

    /// Reconciles an authoritative read performed after this Client submitted
    /// a Decision.
    pub(crate) fn reconcile_approval_submission(
        &mut self,
        session: SessionReference,
        id: ApprovalId,
        snapshot: Option<Box<SessionSnapshot>>,
        error: Option<String>,
        moment: Moment,
    ) -> Result<Vec<FileChangeDiffRequest>, UpdateRefused> {
        let mut diffs = Vec::new();
        if let Some(snapshot) = snapshot {
            if self.open.reference() == Some(&session)
                && let Some(current) = self.open.snapshot().cloned()
                && current.revision.0 > snapshot.revision.0
            {
                // A newer snapshot arrived on the live stream while the
                // authoritative read was in flight: reconcile against the
                // newer snapshot so the panel does not stay wedged in
                // Submitting, and surface the error if the Approval is still
                // live.
                self.approvals.reconcile_submission(&session, id, &current);
                let still_live = current.pending_approvals.contains(&id)
                    || current.submitting_approvals.contains(&id);
                if still_live {
                    self.set_composer_line(error);
                }
                self.reconcile_approvals();
                return Ok(diffs);
            }
            self.approvals.reconcile_submission(&session, id, &snapshot);
            if self.open.reference() == Some(&session)
                && self
                    .open
                    .projection()
                    .is_none_or(|current| current.snapshot().revision.0 <= snapshot.revision.0)
            {
                let taken = self.take_landing(SessionEvent::Snapshot(snapshot))?;
                self.settle_landing(&taken, moment);
                if taken.landed {
                    diffs = self.reconcile_file_change_diffs();
                }
            }
        }
        if self.open.reference() == Some(&session) {
            self.set_composer_line(error);
        }
        self.reconcile_approvals();
        Ok(diffs)
    }

    fn prune_dismissed_interventions(&mut self) {
        if self.dismissed_interventions.is_empty() {
            return;
        }
        let Some(owner) = self.open.reference().cloned() else {
            return;
        };
        let Some(snapshot) = self.open.snapshot() else {
            return;
        };
        let pending: HashSet<_> = approval::pending_interventions(snapshot)
            .into_iter()
            .collect();
        if let Some(dismissed) = self.dismissed_interventions.get_mut(&owner) {
            dismissed.retain(|intervention| pending.contains(intervention));
            if dismissed.is_empty() {
                self.dismissed_interventions.remove(&owner);
            }
        }
    }

    fn recall_dismissed_interventions(&mut self) {
        if let Some(owner) = self.open.reference() {
            self.dismissed_interventions.remove(owner);
        }
        self.intervention_armed_until = None;
    }
}

#[cfg(test)]
mod tests;
