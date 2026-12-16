//! Server-run watches of the open session (ADR-0125).
use super::{
    Pending, PullRequestWork, WorkFailure, WorkOutcome, WorkRequest, WorkResponse, WorkSheet,
};
use crate::issues::plain;
use shaman_protocol::{SessionReference, WatchWorkflowRunRequest};

impl PullRequestWork {
    pub(crate) fn watch_workflow_run(&mut self, session: &SessionReference, url: &str) {
        self.ask(
            &session.origin,
            Pending::WatchWorkflow(session.clone()),
            WorkRequest::WatchWorkflowRun {
                session_id: session.session_id,
                request: WatchWorkflowRunRequest {
                    url: url.to_owned(),
                },
            },
        );
    }

    pub(super) fn take_workflow_watch(
        &mut self,
        session: SessionReference,
        result: Result<WorkResponse, WorkFailure>,
    ) {
        let text = match answered!(result, SessionWatches) {
            Ok(answer) => answer
                .detail
                .as_deref()
                .map(plain::one_line)
                .unwrap_or_else(|| "Watching workflow run · /watches to manage".to_owned()),
            Err(problem) => problem.guidance(&session.origin, None, self.now()).message,
        };
        self.say_elsewhere(Some(session), text);
    }
}

/// Snapshot of all active server-run watches. The list is read from the session,
/// including watches that have gone quiet and no longer hold Monitoring.
#[derive(Clone, Debug, PartialEq)]
pub struct WatchesSheet {
    pub session: SessionReference,
    pub rows: Vec<shaman_protocol::ServerWatchSummary>,
    pub selected: usize,
    pub can_stop: bool,
    can_start: bool,
    waiting: Option<u64>,
    failed: bool,
}

impl WatchesSheet {
    pub fn hint(&self) -> &'static str {
        if self.can_start {
            "Use /watch <run URL> to follow a workflow run"
        } else if self.can_stop {
            "Stopping a watch leaves the run or pull request alone"
        } else {
            "Read-only access"
        }
    }

    pub fn busy(&self) -> bool {
        self.waiting.is_some()
    }

    pub fn empty_message(&self) -> Option<&'static str> {
        if !self.rows.is_empty() || self.failed {
            None
        } else if self.busy() {
            Some("Reading watches…")
        } else {
            Some("No pull requests or workflow runs are being watched")
        }
    }
}

impl PullRequestWork {
    pub(crate) fn open_watches(
        &mut self,
        session: SessionReference,
        access: &crate::remote_access::RemoteAccess,
    ) {
        self.put_away_sheet();
        self.sheet = Some(WorkSheet::Watches(WatchesSheet {
            session,
            rows: Vec::new(),
            selected: 0,
            can_stop: false,
            can_start: false,
            waiting: None,
            failed: false,
        }));
        self.update_watch_access(access);
        self.refresh_watches();
    }

    pub(crate) fn update_watch_access(&mut self, access: &crate::remote_access::RemoteAccess) {
        if let Some(WorkSheet::Watches(sheet)) = &mut self.sheet {
            sheet.can_stop = access.operates();
            sheet.can_start =
                sheet.can_stop && access.allows(shaman_protocol::PeerCapability::ForgeRead);
        }
    }

    pub fn refresh_watches(&mut self) {
        if let Some(WorkSheet::Watches(sheet)) = &self.sheet {
            self.ask_watches(WorkRequest::SessionWatches {
                session_id: sheet.session.session_id,
            });
        }
    }

    pub fn move_watch_focus(&mut self, by: isize) {
        if let Some(WorkSheet::Watches(sheet)) = &mut self.sheet {
            sheet.selected = sheet
                .selected
                .saturating_add_signed(by)
                .min(sheet.rows.len().saturating_sub(1));
        }
    }

    /// A pointer action still refers to the same row after a refresh, or to none.
    pub fn focus_watch(&mut self, id: &str) -> bool {
        if let Some(WorkSheet::Watches(sheet)) = &mut self.sheet
            && let Some(at) = sheet.rows.iter().position(|row| row.id == id)
        {
            sheet.selected = at;
            return true;
        }
        false
    }

    pub fn open_selected_watch(&self) -> WorkOutcome {
        if let Some(WorkSheet::Watches(sheet)) = &self.sheet
            && let Some(url) = sheet
                .rows
                .get(sheet.selected)
                .and_then(|row| row.url.clone())
        {
            return WorkOutcome::OpenLink(url);
        }
        WorkOutcome::Nothing
    }

    pub fn stop_selected_watch(&mut self) {
        if let Some(WorkSheet::Watches(sheet)) = &self.sheet
            && sheet.can_stop
            && let Some(row) = sheet.rows.get(sheet.selected)
        {
            self.ask_watches(WorkRequest::StopServerWatch {
                session_id: sheet.session.session_id,
                request: shaman_protocol::StopServerWatchRequest { id: row.id.clone() },
            });
        }
    }

    fn ask_watches(&mut self, request: WorkRequest) {
        let Some(WorkSheet::Watches(sheet)) = &self.sheet else {
            return;
        };
        if sheet.busy() {
            return;
        }
        self.notice = None;
        let origin = sheet.session.origin.clone();
        let id = self.ask(&origin, Pending::Watches, request);
        if let Some(WorkSheet::Watches(sheet)) = &mut self.sheet {
            sheet.waiting = Some(id);
            sheet.failed = false;
        }
    }

    pub(super) fn take_watches(&mut self, id: u64, result: Result<WorkResponse, WorkFailure>) {
        let now = self.now();
        let Some(WorkSheet::Watches(sheet)) = &mut self.sheet else {
            return;
        };
        if sheet.waiting != Some(id) {
            return;
        }
        sheet.waiting = None;
        match answered!(result, SessionWatches) {
            Ok(mut answer) => {
                for row in &mut answer.watches {
                    row.description = plain::one_line(&row.description);
                    row.status = plain::one_line(&row.status);
                    row.url = row
                        .url
                        .as_deref()
                        .and_then(plain::web_url)
                        .map(str::to_owned);
                }
                let focused = sheet.rows.get(sheet.selected).map(|row| &row.id);
                sheet.selected = answer
                    .watches
                    .iter()
                    .position(|row| Some(&row.id) == focused)
                    .unwrap_or_else(|| sheet.selected.min(answer.watches.len().saturating_sub(1)));
                sheet.rows = answer.watches;
            }
            Err(failure) => {
                sheet.failed = true;
                let guidance = failure.guidance(&sheet.session.origin, None, now);
                self.say(guidance.message, guidance.role);
            }
        }
    }
}
