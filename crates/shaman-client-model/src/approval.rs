//! Client-local Approval panel state, pending Intervention ordering, and the
//! shared words used by an Approval's panel and Transcript row (ADR-0084).

use std::path::Path;
use std::time::Duration;

use shaman_protocol::{
    Activity, ActivityId, Approval, ApprovalId, ApprovalOutcome, ApprovalSubject, CommandAction,
    Decision, Outlook, QuestionnaireId, SessionReference, SessionSnapshot, TurnStatus,
};

use crate::commands::SemanticCommandId;
use crate::transcript::transcript_path;

/// How long a self-presented Intervention panel ignores keys and taps, so a
/// reader mid-keystroke or mid-tap cannot answer something they have not read.
pub const INTERVENTION_ARMING_DELAY: Duration = Duration::from_millis(250);

/// Note shown when an Approval's stored subject or reason hit Shaman's cap.
pub const APPROVAL_DETAIL_TRUNCATED: &str = "[Approval detail truncated]";

/// The four Decisions offered to answer an Approval, in their key order 1–4.
pub const DECISIONS: [(Decision, &str); 4] = [
    (Decision::Accept, "Accept once"),
    (Decision::AcceptForSession, "Accept for session"),
    (Decision::Decline, "Decline"),
    (Decision::DeclineAndInterrupt, "Decline and interrupt"),
];

/// One Intervention of the open Session: a pending Approval awaiting a
/// Decision or a pending Questionnaire awaiting an Answer. Presentation and
/// dismissal treat both together in Transcript order.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum InterventionId {
    Approval(ApprovalId),
    Questionnaire(QuestionnaireId),
}

/// Client-local state of an open Approval panel: which Session's Approval is
/// standing, which Decision is highlighted, and whether a Decision is in
/// flight.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ApprovalPanel {
    visible: Option<(SessionReference, ApprovalId)>,
    /// Which Decision the reader is on, if any. A panel the reader asked for
    /// starts on the first (`Some(0)`); one that presented itself starts on
    /// none (`None`), so pressing Return immediately decides nothing.
    selected: Option<usize>,
    submitting: bool,
    awaiting_confirmation: bool,
}

impl ApprovalPanel {
    /// Opens the panel as the reader asked for it, with the first Decision
    /// highlighted and no guard.
    pub fn open(&mut self, session: SessionReference, id: ApprovalId) -> bool {
        self.show(session, id, Some(0))
    }

    /// Presents the panel on its own (unasked), with nothing chosen.
    pub fn present(&mut self, session: SessionReference, id: ApprovalId) -> bool {
        self.show(session, id, None)
    }

    /// Shows `(session, id)` with `selected`, returning `true` when the panel
    /// opened fresh or revealed a selection.
    fn show(&mut self, session: SessionReference, id: ApprovalId, selected: Option<usize>) -> bool {
        let mut revealed = false;
        if self.visible.as_ref() != Some(&(session.clone(), id)) {
            self.selected = selected;
            self.submitting = false;
            self.awaiting_confirmation = false;
            revealed = true;
        } else if selected.is_some() && self.selected.is_none() {
            // The reader asked for the Approval the panel had presented on
            // its own, which is asking for the choice it opened without.
            self.selected = selected;
            revealed = true;
        }
        self.visible = Some((session, id));
        revealed
    }

    /// Whether this Client has sent a Decision it has not seen confirmed.
    /// Such a wait is left alone: Esc neither hides the panel nor dismisses
    /// anything while it stands, because the Decision is already on its way
    /// and a second one would be a second delivery. The panel reconciles
    /// closed when the Server settles it.
    pub const fn awaits_confirmation(&self) -> bool {
        self.awaiting_confirmation
    }

    /// Whether a Decision is currently being submitted.
    pub const fn is_submitting(&self) -> bool {
        self.submitting
    }

    /// The index (`0..4`) of the currently highlighted Decision, if any.
    pub const fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Closes the panel and clears any submission state.
    pub fn close(&mut self) {
        self.visible = None;
        self.submitting = false;
        self.awaiting_confirmation = false;
    }

    /// Re-keys the visible Approval panel's Session in one atomic pass when
    /// Remotes are renamed.
    pub fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        if let Some((session, _)) = &mut self.visible {
            renames.apply_reference(session);
        }
    }

    /// Closes the panel if it belongs to `origin`, returning whether it closed.
    pub fn forget_origin(&mut self, origin: &Outlook) -> bool {
        if self
            .visible
            .as_ref()
            .is_some_and(|(session, _)| &session.origin == origin)
        {
            self.close();
            true
        } else {
            false
        }
    }

    /// Whether the panel is open for `session`.
    pub fn is_open(&self, session: Option<&SessionReference>) -> bool {
        self.visible
            .as_ref()
            .is_some_and(|(owner, _)| Some(owner) == session)
    }

    /// The Approval currently shown, if any.
    pub fn id(&self) -> Option<ApprovalId> {
        self.visible.as_ref().map(|(_, id)| *id)
    }

    /// The Session owning the currently shown Approval, if any.
    pub fn owner(&self) -> Option<&SessionReference> {
        self.visible.as_ref().map(|(owner, _)| owner)
    }

    /// Reconciles the open panel against a snapshot from the Session stream.
    pub fn reconcile(&mut self, session: &SessionReference, snapshot: &SessionSnapshot) {
        let Some((owner, id)) = &self.visible else {
            return;
        };
        if owner != session {
            return;
        }
        let outcome = snapshot
            .activities
            .iter()
            .find_map(|activity| match activity {
                Activity::Approval {
                    approval, outcome, ..
                } if approval.id == *id => Some(*outcome),
                _ => None,
            });
        match outcome {
            Some(ApprovalOutcome::Submitting) => self.submitting = true,
            Some(ApprovalOutcome::Pending) if self.awaiting_confirmation => {}
            Some(ApprovalOutcome::Pending | ApprovalOutcome::SubmissionRejected) => {
                self.submitting = false;
            }
            _ => self.close(),
        }
    }

    /// Reconciles the authoritative read performed after this Client's
    /// submission attempt. Unlike a potentially stale stream snapshot,
    /// `Pending` here conclusively permits a retry.
    pub fn reconcile_submission(
        &mut self,
        session: &SessionReference,
        id: ApprovalId,
        snapshot: &SessionSnapshot,
    ) {
        if self
            .visible
            .as_ref()
            .is_some_and(|(owner, visible)| owner == session && *visible == id)
        {
            self.awaiting_confirmation = false;
            self.reconcile(session, snapshot);
        }
    }

    /// Applies one Approval panel navigation or decision command, returning
    /// `(id, decision)` when a Decision is to be submitted.
    pub fn command(&mut self, command: SemanticCommandId) -> Option<(ApprovalId, Decision)> {
        use SemanticCommandId::*;
        if self.submitting {
            return None;
        }
        match command {
            ApprovalChoicePrevious => {
                self.selected = Some(self.selected.map_or(0, |index| index.saturating_sub(1)));
            }
            ApprovalChoiceNext => {
                self.selected = Some(
                    self.selected
                        .map_or(0, |index| (index + 1).min(DECISIONS.len() - 1)),
                );
            }
            ApprovalAccept => return self.begin(Decision::Accept),
            ApprovalAcceptForSession => return self.begin(Decision::AcceptForSession),
            ApprovalDecline => return self.begin(Decision::Decline),
            ApprovalDeclineAndInterrupt => return self.begin(Decision::DeclineAndInterrupt),
            ApprovalChoose => return self.begin(DECISIONS[self.selected?].0),
            _ => {}
        }
        None
    }

    /// Begins submitting `decision` directly (e.g. from a button press).
    pub fn submit(&mut self, decision: Decision) -> Option<(ApprovalId, Decision)> {
        if self.submitting {
            return None;
        }
        self.begin(decision)
    }

    fn begin(&mut self, decision: Decision) -> Option<(ApprovalId, Decision)> {
        let id = self.id()?;
        self.submitting = true;
        self.awaiting_confirmation = true;
        Some((id, decision))
    }
}

/// Every pending Approval Activity in `snapshot`, in Transcript order.
pub fn pending(snapshot: &SessionSnapshot) -> impl Iterator<Item = &Activity> {
    snapshot.activities.iter().filter(|activity| {
        matches!(
            activity,
            Activity::Approval { approval, .. }
                if snapshot.pending_approvals.contains(&approval.id)
        )
    })
}

/// Every pending Intervention (Approval or answerable Questionnaire on an
/// active Turn) in `snapshot`, in Transcript order.
pub fn pending_interventions(snapshot: &SessionSnapshot) -> Vec<InterventionId> {
    snapshot
        .activities
        .iter()
        .filter_map(|activity| match activity {
            Activity::Approval { approval, .. }
                if snapshot.pending_approvals.contains(&approval.id) =>
            {
                Some(InterventionId::Approval(approval.id))
            }
            Activity::Questionnaire {
                questionnaire,
                outcome,
                turn_id,
                ..
            } if outcome.is_answerable()
                && snapshot
                    .turns
                    .iter()
                    .any(|turn| turn.id == *turn_id && turn.status == TurnStatus::Active) =>
            {
                Some(InterventionId::Questionnaire(questionnaire.id))
            }
            _ => None,
        })
        .collect()
}

/// Whether `activity_id` in `snapshot` is gated by a live (pending or
/// submitting) Approval.
pub(crate) fn is_gated_by_live_approval(
    snapshot: &SessionSnapshot,
    activity_id: ActivityId,
) -> bool {
    snapshot.activities.iter().any(|activity| {
        matches!(
            activity,
            Activity::Approval {
                approval,
                tool_activity_id: Some(gated),
                ..
            } if *gated == activity_id
                && (snapshot.pending_approvals.contains(&approval.id)
                    || snapshot.submitting_approvals.contains(&approval.id))
        )
    })
}

/// Human-readable wording for a recorded Decision.
pub const fn decision_text(decision: Decision) -> &'static str {
    match decision {
        Decision::Accept => "Accepted once",
        Decision::AcceptForSession => "Accepted for session",
        Decision::Decline => "Declined",
        Decision::DeclineAndInterrupt => "Declined and interrupted",
        Decision::Unknown => "Decided",
    }
}

/// Human-readable wording for an Approval's outcome in the Transcript and panel.
pub fn outcome_text(
    outcome: ApprovalOutcome,
    decision: Option<Decision>,
    follow_up_error: Option<&str>,
) -> String {
    if outcome == ApprovalOutcome::Decided
        && let Some(error) = follow_up_error
    {
        return match decision {
            Some(Decision::DeclineAndInterrupt) => {
                format!("Declined; interruption failed: {error}")
            }
            Some(decision) => format!("{}; follow-up failed: {error}", decision_text(decision)),
            None => format!("Decision delivered; follow-up failed: {error}"),
        };
    }
    match (outcome, decision) {
        (ApprovalOutcome::Pending, _) => "Pending".into(),
        (ApprovalOutcome::Submitting, _) => "Submitting".into(),
        (ApprovalOutcome::SubmissionRejected, _) => "Decision not delivered; retry".into(),
        (ApprovalOutcome::Decided, Some(decision)) => decision_text(decision).into(),
        (ApprovalOutcome::Decided, None) => "Decided".into(),
        (ApprovalOutcome::Withdrawn, _) => {
            "Withdrawn; provider no longer requests this action".into()
        }
        (ApprovalOutcome::TurnEnded, _) => "Turn ended before a decision".into(),
        (ApprovalOutcome::Unavailable, _) => {
            "Unavailable; previous provider request is no longer live".into()
        }
        (ApprovalOutcome::DeliveryUncertain, _) => {
            "Delivery uncertain; decision will not be resent".into()
        }
        (ApprovalOutcome::Unknown, _) => "In a state this Shaman does not know".into(),
    }
}

/// Compact one-line summary of an Approval's subject for a Transcript row.
pub fn subject_summary(subject: &ApprovalSubject) -> String {
    subject_summary_with(subject, "Permission Grant", None)
}

/// Accessible description of an Approval's subject for the desktop panel,
/// naming paths relative to `workspace` where inside it.
pub fn subject_description(subject: &ApprovalSubject, workspace: &Path) -> String {
    subject_summary_with(subject, "Permission grant", Some(workspace))
}

fn subject_summary_with(
    subject: &ApprovalSubject,
    permission_label: &str,
    workspace: Option<&Path>,
) -> String {
    let format_path = |path: &Path| match workspace {
        Some(root) if !root.as_os_str().is_empty() => transcript_path(path, root),
        _ => path.to_string_lossy().into_owned(),
    };
    match subject {
        ApprovalSubject::Command { command, .. } => compact_subject("Command", Some(command)),
        ApprovalSubject::FileChange { paths, .. } => paths.first().map_or_else(
            || compact_subject("File change", None),
            |path| compact_subject("File change", Some(&format_path(path))),
        ),
        ApprovalSubject::Read { path } => compact_subject("Read", Some(&format_path(path))),
        ApprovalSubject::Network { host_or_url } => compact_subject("Network", Some(host_or_url)),
        ApprovalSubject::PermissionGrant { .. } => compact_subject(permission_label, None),
        ApprovalSubject::OtherTool { name, .. } => compact_subject("Other tool", Some(name)),
        ApprovalSubject::Unknown => compact_subject("Request", None),
    }
}

/// A Fold header identifies the subject without repeating arbitrary Provider
/// input. Everything omitted here remains available in the expanded detail.
fn compact_subject(kind: &str, detail: Option<&str>) -> String {
    const MAX_CHARS: usize = 40;
    let Some(detail) = detail else {
        return kind.into();
    };
    let prefix = format!("{kind} · ");
    let first_line = detail.split('\n').next().unwrap_or_default();
    let available = MAX_CHARS
        .saturating_sub(prefix.chars().count())
        .saturating_sub(1);
    let mut kept = first_line.chars().take(available).collect::<String>();
    if detail.contains('\n') || first_line.chars().count() > available {
        kept.push('…');
    }
    format!("{prefix}{kept}")
}

/// Every detail line the TUI's Approval panel and expanded Transcript row show.
pub fn detail_lines(approval: &Approval, tool_activity_id: Option<ActivityId>) -> Vec<String> {
    detail_lines_with(approval, tool_activity_id, "Permission Grant", None)
}

/// Every detail line the desktop Approval panel and expanded Transcript row
/// show, formatting paths relative to `workspace` where inside it.
pub fn desktop_detail_lines(
    approval: &Approval,
    tool_activity_id: Option<ActivityId>,
    workspace: &Path,
) -> Vec<String> {
    detail_lines_with(
        approval,
        tool_activity_id,
        "Permission grant",
        Some(workspace),
    )
}

fn detail_lines_with(
    approval: &Approval,
    tool_activity_id: Option<ActivityId>,
    permission_label: &str,
    workspace: Option<&Path>,
) -> Vec<String> {
    let format_path = |path: &Path| match workspace {
        Some(root) if !root.as_os_str().is_empty() => transcript_path(path, root),
        _ => path.display().to_string(),
    };
    let mut lines = Vec::new();
    match &approval.subject {
        ApprovalSubject::Command {
            command,
            cwd,
            actions,
        } => {
            lines.push(format!("Command: {command}"));
            if let Some(cwd) = cwd {
                lines.push(format!("Directory: {}", format_path(cwd)));
            }
            for action in actions {
                match action {
                    CommandAction::Read {
                        command,
                        name,
                        path,
                    } => {
                        lines.push(format!("Read action: {command}"));
                        lines.push(format!("Name: {name}"));
                        lines.push(format!("Path: {}", format_path(path)));
                    }
                    CommandAction::ListFiles { command, path } => {
                        lines.push(format!("List files: {command}"));
                        if let Some(path) = path {
                            lines.push(format!("Path: {}", format_path(path)));
                        }
                    }
                    CommandAction::Search {
                        command,
                        query,
                        path,
                    } => {
                        lines.push(format!("Search: {command}"));
                        if let Some(query) = query {
                            lines.push(format!("Query: {query}"));
                        }
                        if let Some(path) = path {
                            lines.push(format!("Path: {}", format_path(path)));
                        }
                    }
                    CommandAction::Unknown { command } => {
                        lines.push(format!("Action: {command}"));
                    }
                    CommandAction::Unrecognized => {
                        lines.push("An action this Shaman does not know".to_owned());
                    }
                }
            }
        }
        ApprovalSubject::FileChange { paths, grant_root } => {
            for (index, path) in paths.iter().enumerate() {
                lines.push(format!(
                    "{}: {}",
                    if index == 0 { "File change" } else { "Path" },
                    format_path(path)
                ));
            }
            if let Some(root) = grant_root {
                lines.push(format!("Grant root: {}", format_path(root)));
            }
        }
        ApprovalSubject::Read { path } => lines.push(format!("Read: {}", format_path(path))),
        ApprovalSubject::Network { host_or_url } => {
            lines.push(format!("Network: {host_or_url}"));
        }
        ApprovalSubject::PermissionGrant { profile } => {
            push_json(&mut lines, permission_label, profile);
        }
        ApprovalSubject::OtherTool { name, input } => {
            lines.push(format!("Other tool: {name}"));
            push_json(&mut lines, "Input", input);
        }
        ApprovalSubject::Unknown => {
            lines.push("Asks for something this Shaman does not know how to show".to_owned());
        }
    }
    if tool_activity_id.is_some() {
        let name = match &approval.subject {
            ApprovalSubject::Command { .. } => "Command",
            ApprovalSubject::FileChange { .. } => "File change",
            _ => "Tool",
        };
        lines.push(format!("Tool row: {name}"));
    }
    if let Some(reason) = &approval.reason {
        lines.push(format!("Reason: {reason}"));
    }
    let mut logical_lines = Vec::new();
    for line in lines {
        logical_lines.extend(line.split('\n').map(str::to_owned));
    }
    logical_lines
}

fn push_json(lines: &mut Vec<String>, label: &str, value: &impl std::fmt::Display) {
    let rendered = format!("{value:#}");
    let mut parts = rendered.lines();
    lines.push(format!("{label}: {}", parts.next().unwrap_or_default()));
    lines.extend(parts.map(|line| format!("  {line}")));
}
