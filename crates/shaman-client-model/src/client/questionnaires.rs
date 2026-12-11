//! Questionnaire panel state, unified Intervention presentation/cycling/dismissal,
//! and submission reconciliation on [`ClientModel`] (ADR-0084).

use std::time::Instant;

use shaman_protocol::{
    Activity, Questionnaire, QuestionnaireId, QuestionnaireOutcome, QuestionnaireSubmission,
    SessionReference, SessionSnapshot,
};

use super::ClientModel;
use crate::{
    approval::{self, InterventionId},
    events::SessionEvent,
    file_diffs::FileChangeDiffRequest,
    questionnaire::{self, QuestionnairePanel},
    session::UpdateRefused,
};

impl ClientModel {
    /// Client-local Questionnaire panel state.
    pub fn questionnaire_panel(&self) -> &QuestionnairePanel {
        &self.questionnaires
    }

    /// Every pending, answerable Questionnaire on an active Turn in the open
    /// Session, in Transcript order, or empty when held by an Unreachable Origin.
    pub fn pending_questionnaires(&self) -> Vec<&Activity> {
        if self.interventions_are_out_of_reach() {
            return Vec::new();
        }
        let Some(snapshot) = self.open.snapshot() else {
            return Vec::new();
        };
        questionnaire::pending(snapshot).collect()
    }

    /// How many answerable Questionnaires are pending in the open Session (and
    /// not held by an Unreachable Origin).
    pub fn pending_questionnaire_count(&self) -> usize {
        self.pending_questionnaires().len()
    }

    /// Every pending Intervention (Approval or answerable Questionnaire) in the
    /// open Session, in Transcript order, or empty when held by an Unreachable
    /// Origin.
    pub fn pending_interventions(&self) -> Vec<InterventionId> {
        if self.interventions_are_out_of_reach() {
            return Vec::new();
        }
        let Some(snapshot) = self.open.snapshot() else {
            return Vec::new();
        };
        approval::pending_interventions(snapshot)
    }

    /// Total number of pending Interventions (Approvals and Questionnaires) in
    /// the open Session.
    pub fn pending_intervention_count(&self) -> usize {
        self.pending_interventions().len()
    }

    /// The Questionnaire Activity currently open in the Questionnaire panel for
    /// the open Session, if any and still live (answerable on an active Turn or
    /// submitting).
    pub fn open_questionnaire(&self) -> Option<&Activity> {
        if self.interventions_are_out_of_reach() {
            return None;
        }
        if !self.questionnaires.is_open(self.open.reference()) {
            return None;
        }
        let id = self.questionnaires.id()?;
        let snapshot = self.open.snapshot()?;
        if !questionnaire::is_live_in(snapshot, id) {
            return None;
        }
        snapshot.activities.iter().find(|activity| {
            matches!(
                activity,
                Activity::Questionnaire { questionnaire, .. } if questionnaire.id == id
            )
        })
    }

    /// The Intervention (Approval or Questionnaire) currently open for the open
    /// Session, if any.
    pub fn open_intervention(&self) -> Option<InterventionId> {
        if let Some(Activity::Approval { approval, .. }) = self.open_approval() {
            return Some(InterventionId::Approval(approval.id));
        }
        if let Some(Activity::Questionnaire { questionnaire, .. }) = self.open_questionnaire() {
            return Some(InterventionId::Questionnaire(questionnaire.id));
        }
        None
    }

    /// Whether any Intervention panel (Approval or Questionnaire) is currently
    /// standing in the composer's place for the open Session.
    pub fn has_open_intervention(&self) -> bool {
        self.open_intervention().is_some()
    }

    /// The 1-based position of the open Questionnaire among the open Session's
    /// pending Interventions, and the total count (for cycling indicators).
    pub fn open_questionnaire_position(&self) -> Option<(usize, usize)> {
        let open_id = self.questionnaires.id()?;
        let pending = self.pending_interventions();
        let total = pending.len();
        if total == 0 {
            return None;
        }
        let index = pending
            .iter()
            .position(|intervention| *intervention == InterventionId::Questionnaire(open_id))?;
        Some((index + 1, total))
    }

    /// Reconciles both the Approval and Questionnaire panels and dismissed
    /// Interventions against the open Session's current state.
    pub(crate) fn reconcile_interventions(&mut self) {
        self.reconcile_approvals();
        self.reconcile_questionnaires(false);
    }

    /// Reconciles both panels against an authoritative full snapshot (attach or
    /// authoritative snapshot landing), unlocking any Questionnaire submission
    /// whose authoritative outcome is still answerable.
    pub(crate) fn reconcile_interventions_authoritative(&mut self) {
        self.reconcile_approvals();
        self.reconcile_questionnaires(true);
    }

    /// Reconciles the Questionnaire panel against the open Session's current
    /// state. When the Origin is Unreachable, hides the panel while keeping
    /// staged drafts so the Questionnaire retakes the composer's place intact
    /// once the Remote answers again (spec E14).
    pub(crate) fn reconcile_questionnaires(&mut self, authoritative: bool) {
        if self.interventions_are_out_of_reach() {
            self.questionnaires.hide();
            self.intervention_armed_until = None;
            return;
        }
        let (Some(owner), Some(snapshot)) = (self.open.reference().cloned(), self.open.snapshot())
        else {
            self.questionnaires.hide();
            if !self.approvals.is_open(self.open.reference()) {
                self.intervention_armed_until = None;
            }
            return;
        };
        let snapshot = snapshot.clone();
        if authoritative {
            self.questionnaires
                .reconcile_authoritative_snapshot(&owner, &snapshot);
        } else {
            self.questionnaires.reconcile(&owner, &snapshot);
        }
        if !self.has_open_intervention() {
            self.intervention_armed_until = None;
        }
    }

    /// Presents the open Session's oldest undismissed pending Intervention
    /// (Approval or Questionnaire) when nothing else holds the reader's input
    /// (`!blocked`) and no Intervention is already standing, setting the arming
    /// guard. Returns a File Change diff request when an Approval gates a File
    /// Change with kept diffs.
    pub fn present_intervention(
        &mut self,
        blocked: bool,
        now: Instant,
    ) -> Option<FileChangeDiffRequest> {
        self.reconcile_interventions();
        let owner = self.open.reference()?.clone();
        if self.interventions_are_out_of_reach() || blocked || self.has_open_intervention() {
            return None;
        }
        let snapshot = self.open.snapshot()?;
        let dismissed = self.dismissed_interventions.get(&owner);
        let next = approval::pending_interventions(snapshot)
            .into_iter()
            .find(|intervention| !dismissed.is_some_and(|set| set.contains(intervention)))?;
        match next {
            InterventionId::Approval(id) => {
                self.questionnaires.hide();
                self.approvals.present(owner, id);
                self.intervention_armed_until = now.checked_add(self.intervention_arming_delay);
                self.request_open_approval_diff()
            }
            InterventionId::Questionnaire(id) => {
                let questionnaire = find_questionnaire(snapshot, id)?.clone();
                self.approvals.close();
                self.questionnaires.present(owner, &questionnaire);
                self.intervention_armed_until = now.checked_add(self.intervention_arming_delay);
                None
            }
        }
    }

    /// Opens a specific pending Questionnaire (e.g. from clicking its
    /// Transcript row), recalling dismissed Interventions with no guard.
    pub(crate) fn open_specific_questionnaire(&mut self, id: QuestionnaireId) -> bool {
        if self.interventions_are_out_of_reach()
            || self.approvals.awaits_confirmation()
            || self.questionnaires.awaits_confirmation()
        {
            return false;
        }
        let Some(owner) = self.open.reference().cloned() else {
            return false;
        };
        let Some(questionnaire) = self
            .open
            .snapshot()
            .filter(|snapshot| questionnaire::is_answerable_in(snapshot, id))
            .and_then(|snapshot| find_questionnaire(snapshot, id))
            .cloned()
        else {
            return false;
        };
        self.recall_dismissed_interventions();
        self.approvals.close();
        self.questionnaires.open(owner, &questionnaire);
        true
    }

    /// Dismisses whichever Intervention (Approval or Questionnaire) is
    /// standing, marking every currently pending Intervention as dismissed and
    /// keeping any staged Questionnaire draft. Does nothing while a submission
    /// awaits confirmation.
    pub(crate) fn dismiss_intervention(&mut self) {
        if self.approvals.awaits_confirmation() || self.questionnaires.awaits_confirmation() {
            return;
        }
        self.approvals.close();
        self.questionnaires.hide();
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

    pub(crate) fn questionnaire_step_choice(&mut self, delta: isize) {
        let Some(questionnaire) = self.open_questionnaire_cloned() else {
            return;
        };
        self.questionnaires.step_choice(&questionnaire, delta);
    }

    pub(crate) fn questionnaire_focus_choice(&mut self, index: usize) {
        let Some(questionnaire) = self.open_questionnaire_cloned() else {
            return;
        };
        self.questionnaires.focus_choice(&questionnaire, index);
    }

    pub(crate) fn questionnaire_toggle_choice(&mut self, index: Option<usize>) {
        let Some(questionnaire) = self.open_questionnaire_cloned() else {
            return;
        };
        self.questionnaires.toggle_choice(&questionnaire, index);
    }

    pub(crate) fn questionnaire_set_text(&mut self, text: String) {
        let Some(questionnaire) = self.open_questionnaire_cloned() else {
            return;
        };
        self.questionnaires.set_text(&questionnaire, text);
    }

    pub(crate) fn questionnaire_omit(&mut self) -> bool {
        let Some(questionnaire) = self.open_questionnaire_cloned() else {
            return false;
        };
        self.questionnaires.omit_current(&questionnaire)
    }

    pub(crate) fn questionnaire_back(&mut self) {
        if self.open_questionnaire().is_none() {
            return;
        }
        self.questionnaires.back();
    }

    pub(crate) fn questionnaire_advance_or_submit(
        &mut self,
    ) -> Option<(SessionReference, QuestionnaireId, QuestionnaireSubmission)> {
        let questionnaire = self.open_questionnaire_cloned()?;
        let (id, submission) = self.questionnaires.advance_or_submit(&questionnaire)?;
        let session = self.open.reference()?.clone();
        Some((session, id, submission))
    }

    pub(crate) fn questionnaire_decline(
        &mut self,
    ) -> Option<(SessionReference, QuestionnaireId, QuestionnaireSubmission)> {
        self.open_questionnaire()?;
        let (id, submission) = self.questionnaires.begin_decline()?;
        let session = self.open.reference()?.clone();
        Some((session, id, submission))
    }

    /// Reconciles an authoritative read performed after this Client submitted a
    /// Questionnaire Answer or Decline.
    pub(crate) fn reconcile_questionnaire_submission(
        &mut self,
        session: SessionReference,
        id: QuestionnaireId,
        snapshot: Option<Box<SessionSnapshot>>,
        error: Option<String>,
        moment: Instant,
    ) -> Result<Vec<FileChangeDiffRequest>, UpdateRefused> {
        let mut diffs = Vec::new();
        if let Some(snapshot) = snapshot {
            if self.open.reference() == Some(&session)
                && let Some(current) = self.open.snapshot().cloned()
                && current.revision.0 > snapshot.revision.0
            {
                self.questionnaires
                    .reconcile_submission(&session, id, &current);
                let confirmed = is_confirmed_in(&current, id);
                self.set_composer_line(if confirmed { None } else { error });
                self.reconcile_interventions();
                return Ok(diffs);
            }
            self.questionnaires
                .reconcile_submission(&session, id, &snapshot);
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
            let confirmed = self
                .open
                .snapshot()
                .is_some_and(|current| is_confirmed_in(current, id));
            self.set_composer_line(if confirmed { None } else { error });
        }
        self.reconcile_interventions();
        Ok(diffs)
    }

    fn open_questionnaire_cloned(&self) -> Option<Questionnaire> {
        match self.open_questionnaire()? {
            Activity::Questionnaire { questionnaire, .. } => Some(questionnaire.clone()),
            _ => None,
        }
    }
}

fn is_confirmed_in(snapshot: &SessionSnapshot, id: QuestionnaireId) -> bool {
    snapshot.activities.iter().any(|activity| {
        matches!(
            activity,
            Activity::Questionnaire {
                questionnaire,
                outcome: QuestionnaireOutcome::Answered | QuestionnaireOutcome::Declined,
                ..
            } if questionnaire.id == id
        )
    })
}

pub(crate) fn find_questionnaire(
    snapshot: &SessionSnapshot,
    id: QuestionnaireId,
) -> Option<&Questionnaire> {
    snapshot
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::Questionnaire { questionnaire, .. } if questionnaire.id == id => {
                Some(questionnaire)
            }
            _ => None,
        })
}

#[cfg(test)]
mod tests;
