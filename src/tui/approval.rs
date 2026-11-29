//! Terminal presentation of an Approval panel, over the shared
//! [`shaman_client_model::approval`] state and words.

use super::{commands::SemanticCommandId, list_window::ListWindow, state::CommandId};
use crate::{
    protocol::{
        Activity, ApprovalId, ApprovalOutcome, Decision, SessionReference, SessionSnapshot,
    },
    theme::Theme,
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    text::Line,
    widgets::{Block, Borders, Paragraph, Wrap},
};
use shaman_client_model::approval as model;

pub(super) use shaman_client_model::approval::{
    detail_lines, outcome_text, pending, subject_summary,
};

const DECISIONS: [(Decision, &str); 4] = [
    (Decision::Accept, "Accept once"),
    (Decision::AcceptForSession, "Accept for session"),
    (Decision::Decline, "Decline"),
    (Decision::DeclineAndInterrupt, "Decline and Interrupt"),
];

#[derive(Clone, Debug, Default)]
pub(super) struct ApprovalPanel {
    inner: model::ApprovalPanel,
    /// The window over the Decisions, which a terminal too short for all four
    /// shows a few of.
    window: ListWindow,
}

impl ApprovalPanel {
    pub(super) fn open(&mut self, session: SessionReference, id: ApprovalId) {
        let different = self.inner.owner() != Some(&session) || self.inner.id() != Some(id);
        let revealed = self.inner.open(session, id);
        if different {
            self.window.open();
        } else if revealed {
            self.window.reveal();
        }
    }

    /// Re-keys the visible Approval panel's Session in one atomic pass when
    /// Remotes are renamed.
    pub(super) fn rename_origins(&mut self, renames: &shaman_client_model::remotes::RemoteRenames) {
        self.inner.rename_origins(renames);
    }

    /// Closes the visible Approval panel if it belongs to `origin`.
    pub(super) fn forget_origin(&mut self, origin: &crate::protocol::Outlook) {
        self.inner.forget_origin(origin);
    }

    /// Opens the panel the reader did not ask for, with nothing chosen.
    pub(super) fn present(&mut self, session: SessionReference, id: ApprovalId) {
        let different = self.inner.owner() != Some(&session) || self.inner.id() != Some(id);
        self.inner.present(session, id);
        if different {
            self.window.open();
        }
    }

    pub(super) fn awaits_confirmation(&self) -> bool {
        self.inner.awaits_confirmation()
    }

    pub(super) fn hide(&mut self) {
        self.inner.close();
    }

    pub(super) fn is_open(&self, session: Option<&SessionReference>) -> bool {
        self.inner.is_open(session)
    }

    pub(super) fn id(&self) -> Option<ApprovalId> {
        self.inner.id()
    }

    pub(super) fn reconcile(&mut self, session: &SessionReference, snapshot: &SessionSnapshot) {
        self.inner.reconcile(session, snapshot);
    }

    pub(super) fn reconcile_submission(
        &mut self,
        session: &SessionReference,
        id: ApprovalId,
        snapshot: &SessionSnapshot,
    ) {
        self.inner.reconcile_submission(session, id, snapshot);
    }

    pub(super) fn command(&mut self, command: SemanticCommandId) -> Option<(ApprovalId, Decision)> {
        if matches!(
            command,
            SemanticCommandId::ApprovalChoicePrevious | SemanticCommandId::ApprovalChoiceNext
        ) && !self.inner.is_submitting()
        {
            self.window.reveal();
        }
        self.inner.command(command)
    }

    /// Draws the panel over the composer, answering the area it covers.
    pub(super) fn render(
        &self,
        frame: &mut Frame<'_>,
        composer: Rect,
        activity: &Activity,
        theme: &Theme,
    ) -> Rect {
        let Activity::Approval {
            approval,
            tool_activity_id,
            detail_truncated,
            outcome,
            ..
        } = activity
        else {
            return Rect::default();
        };
        let selected = self.inner.selected();
        let mut detail = detail_lines(approval, *tool_activity_id)
            .into_iter()
            .map(Line::from)
            .collect::<Vec<_>>();
        if *detail_truncated {
            detail.push(Line::styled(
                model::APPROVAL_DETAIL_TRUNCATED,
                theme.text.subdued,
            ));
        }
        let mut decisions = Vec::with_capacity(DECISIONS.len());
        for (index, (_, label)) in DECISIONS.iter().enumerate() {
            decisions.push(Line::styled(
                format!(
                    "{} {}. {label}",
                    if Some(index) == selected { ">" } else { " " },
                    index + 1
                ),
                if Some(index) == selected {
                    theme.selection.focused
                } else {
                    theme.text.primary
                },
            ));
        }
        let hint = Line::styled(
            "↑/↓ choose · Enter decide · 1–4 decide · Esc hide",
            theme.text.subdued,
        );
        let detail = Paragraph::new(detail)
            .style(theme.text.primary)
            .wrap(Wrap { trim: false });
        let detail_rows = detail.line_count(composer.width.saturating_sub(2));
        // Every Decision and the keys' hint beneath them.
        let wanted_controls = decisions.len() + 1;
        let height = (detail_rows
            .saturating_add(wanted_controls)
            .saturating_add(2)
            .min(u16::MAX as usize) as u16)
            .min(frame.area().height.saturating_sub(4))
            .min(24);
        let bottom = composer.bottom().min(frame.area().bottom());
        let area = Rect::new(
            composer.x,
            bottom.saturating_sub(height),
            composer.width,
            height,
        );
        frame.render_widget(ratatui::widgets::Clear, area);
        let title = if self.inner.is_submitting() || *outcome == ApprovalOutcome::Submitting {
            " Approval · Submitting "
        } else if *outcome == ApprovalOutcome::SubmissionRejected {
            " Approval · decision not delivered; retry "
        } else {
            " Approval · Choose decision "
        };
        let block = Block::default().borders(Borders::ALL).title(title);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        // A panel too short for its controls gives up the keys' hint first,
        // then shows the Decisions through a window that keeps the one the
        // reader is on in view.
        let decision_rows = (decisions.len() as u16).min(inner.height);
        let hint_rows = u16::from(inner.height > decision_rows);
        let mut controls = self
            .window
            .show(decisions, usize::from(decision_rows), selected)
            .collect::<Vec<_>>();
        if hint_rows > 0 {
            controls.push(hint);
        }
        let controls_height = decision_rows + hint_rows;
        let detail_area = Rect::new(
            inner.x,
            inner.y,
            inner.width,
            inner.height.saturating_sub(controls_height),
        );
        let controls_area = Rect::new(inner.x, detail_area.bottom(), inner.width, controls_height);
        frame.render_widget(detail, detail_area);
        frame.render_widget(Paragraph::new(controls), controls_area);
        area
    }
}

pub(super) fn key(event: &Event) -> Option<CommandId> {
    use SemanticCommandId::*;
    let Event::Key(key) = event else {
        return None;
    };
    if key.kind != KeyEventKind::Press {
        return None;
    }
    let semantic = match (key.code, key.modifiers) {
        (KeyCode::Esc, _) => ApprovalHide,
        (KeyCode::Up, KeyModifiers::NONE) => ApprovalChoicePrevious,
        (KeyCode::Down, KeyModifiers::NONE) => ApprovalChoiceNext,
        (KeyCode::Enter, KeyModifiers::NONE) => ApprovalChoose,
        (KeyCode::Char('1'), KeyModifiers::NONE) => ApprovalAccept,
        (KeyCode::Char('2'), KeyModifiers::NONE) => ApprovalAcceptForSession,
        (KeyCode::Char('3'), KeyModifiers::NONE) => ApprovalDecline,
        (KeyCode::Char('4'), KeyModifiers::NONE) => ApprovalDeclineAndInterrupt,
        _ => return None,
    };
    Some(CommandId::InvokeSemantic(semantic))
}
