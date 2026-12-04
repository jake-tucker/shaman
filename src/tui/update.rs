//! The TUI's software update (Variant B of the update prototype): a quiet,
//! clickable indicator at the right of the Landing's and a Session's footer,
//! `/update`'s split inspector with the release notes beside what may be done,
//! the confirmation stacked over it, and the overlay an apply is watched
//! through until the TUI hands over to the new build or is told of a
//! rollback.
//!
//! How the updater stands, and what a Client reads of it, is the model's
//! ([`shaman_client_model::update`]); what the TUI asks of this machine's
//! Server for it, and the answers, pass through here as [`UpdateAsk`] and
//! [`UpdateAnswer`], which the run loop carries out.

use std::fmt;

use shaman_client_model::update::{LocalWork, UpdateHandoff, UpdateIndicator, UpdateStanding};
use uuid::Uuid;

use crate::protocol::update::{
    ApplyJournal, ReleaseNotesResponse, UpdateEligibility, UpdateSnapshot, UpdateState,
};

use super::{
    commands::SemanticCommandId,
    pointer_targets::PointerTargets,
    state::{Application, ApplicationTransition, TuiState},
};

/// What the TUI says as it leaves a Server that was updated under it, where
/// it does not start the new build in its place.
pub const UPDATED: &str = "Shaman was updated. Run `shaman` again.";

/// What the TUI asks of this machine's Server's updater, or of the files its
/// apply helper keeps, for the run loop to carry out and answer with an
/// [`UpdateAnswer`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateAsk {
    /// `GET /v1/update`.
    Read,
    /// `POST /v1/update/check`.
    Check,
    /// `POST /v1/update/stage`.
    Stage,
    /// `POST /v1/update/snooze`, for the release named.
    Snooze(String),
    /// `GET /v1/update/release-notes`, for the release named.
    ReleaseNotes(String),
    /// `POST /v1/update/apply`.
    Apply,
    /// `POST /v1/update/rollback-notice/claim`, for the rollback named.
    ClaimRollback(Uuid),
    /// The Sessions with a working Turn on this machine's Server.
    ReadLocalWork,
    /// The apply helper's journal, read after a pause.
    ReadJournal,
}

/// What an [`UpdateAsk`] came to.
#[derive(Clone, Debug)]
pub enum UpdateAnswer {
    /// How the updater stands, as the ask answered it.
    Standing(Box<UpdateSnapshot>),
    /// Why `ask` was refused or failed.
    Refused {
        ask: UpdateAsk,
        message: String,
    },
    ReleaseNotes {
        target: String,
        notes: Result<ReleaseNotesResponse, String>,
    },
    /// The apply asked for is under way.
    Applying,
    RollbackClaimed {
        notice: Uuid,
        claimed: bool,
    },
    /// The Titles of the Sessions working on this machine, none where they
    /// could not be read.
    LocalWork(Option<Vec<String>>),
    /// The apply helper's journal, none where there is none to read.
    Journal(Option<Box<ApplyJournal>>),
}

/// The TUI left because Shaman was updated under it: the error its run ends
/// with, so whatever started it can start the new build in its place, where
/// `initiated` says this TUI asked for the update, or else say [`UPDATED`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UpdatedHandoff {
    pub initiated: bool,
}

impl fmt::Display for UpdatedHandoff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(UPDATED)
    }
}

impl std::error::Error for UpdatedHandoff {}

impl From<UpdateHandoff> for UpdatedHandoff {
    fn from(handoff: UpdateHandoff) -> Self {
        Self {
            initiated: handoff.initiated,
        }
    }
}

/// `/update` as the TUI holds it: whether it is open, where its keys stand,
/// and the confirmation over it.
#[derive(Clone, Debug, Default)]
pub(super) struct UpdateSurface {
    open: bool,
    /// The action focused, by its place among those offered.
    action: usize,
    /// How many rows of release notes are scrolled past.
    notes_scroll: usize,
    /// How many rows of release notes the last frame showed, which a page is.
    pub(super) notes_page: std::cell::Cell<usize>,
    /// How many rows the release notes came to as the last frame drew them.
    pub(super) notes_rows: std::cell::Cell<usize>,
    /// The confirmation, with whether its accepting button holds the keys.
    confirm: Option<bool>,
    /// What the last action the reader took here came to, said beneath the
    /// actions until another.
    said: Option<String>,
    /// Where the last frame drew each action, and the confirmation's buttons.
    pub(super) targets: PointerTargets<SemanticCommandId>,
    asks: Vec<UpdateAsk>,
    /// Whether a read of the apply helper's journal is under way, so one
    /// apply is followed by one read at a time.
    polling: bool,
}

impl UpdateSurface {
    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    pub(super) fn confirming(&self) -> bool {
        self.open && self.confirm.is_some()
    }

    pub(super) fn accept_focused(&self) -> bool {
        self.confirm == Some(true)
    }

    pub(super) fn focused_action(&self, offered: usize) -> usize {
        self.action.min(offered.saturating_sub(1))
    }

    pub(super) fn notes_scroll(&self) -> usize {
        self.notes_scroll
    }

    /// Scrolls the release notes by `rows`, no further than the last frame
    /// had them to show.
    fn scroll_notes(&mut self, rows: isize) {
        let last = self.notes_rows.get().saturating_sub(self.notes_page.get());
        self.notes_scroll = self
            .notes_scroll
            .min(last)
            .saturating_add_signed(rows)
            .min(last);
    }

    pub(super) fn said(&self) -> Option<&str> {
        self.said.as_deref()
    }

    fn ask(&mut self, ask: UpdateAsk) {
        if !self.asks.contains(&ask) {
            self.asks.push(ask);
        }
    }

    /// Reads the apply helper's journal, unless a read is under way.
    fn poll_journal(&mut self) {
        if !std::mem::replace(&mut self.polling, true) {
            self.ask(UpdateAsk::ReadJournal);
        }
    }
}

/// One action `/update` offers: its words, and the command it runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct UpdateAction {
    pub(super) label: String,
    pub(super) command: SemanticCommandId,
}

impl UpdateAction {
    fn new(label: impl Into<String>, command: SemanticCommandId) -> Self {
        Self {
            label: label.into(),
            command,
        }
    }
}

/// The actions `/update` offers as the updater stands, the primary first.
pub(super) fn actions(standing: &UpdateStanding) -> Vec<UpdateAction> {
    let check = || UpdateAction::new("Check for updates", SemanticCommandId::UpdateCheck);
    let copy_url = || {
        UpdateAction::new(
            "Copy GitHub release URL",
            SemanticCommandId::UpdateCopyReleaseUrl,
        )
    };
    let Some(snapshot) = standing.snapshot() else {
        return vec![check()];
    };
    if !snapshot.eligibility.checks() {
        return Vec::new();
    }
    let snooze = |version: &str| {
        (!standing.is_snoozed()).then(|| {
            UpdateAction::new(
                format!("Snooze v{version}"),
                SemanticCommandId::UpdateSnooze,
            )
        })
    };
    let mut offered = Vec::new();
    match &snapshot.state {
        UpdateState::Ready { release, .. } => {
            offered.push(UpdateAction::new(
                "Update & restart…",
                SemanticCommandId::UpdateApplyConfirm,
            ));
            offered.extend(snooze(&release.version));
            offered.extend([check(), copy_url()]);
        }
        UpdateState::Available {
            release,
            manual_only,
        } => {
            match manual_only {
                None => offered.push(UpdateAction::new(
                    format!("Download & stage v{}", release.version),
                    SemanticCommandId::UpdateStage,
                )),
                Some(guidance) if guidance.suggested_command.is_some() => offered.push(
                    UpdateAction::new("Copy upgrade command", SemanticCommandId::UpdateCopyCommand),
                ),
                Some(_) => {}
            }
            offered.extend(snooze(&release.version));
            offered.extend([check(), copy_url()]);
        }
        UpdateState::Failed { release, .. } => {
            offered.push(UpdateAction::new(
                "Retry check now",
                SemanticCommandId::UpdateCheck,
            ));
            if release.is_some() {
                offered.push(copy_url());
            }
        }
        UpdateState::Idle { .. } | UpdateState::UpToDate { .. } => offered.push(check()),
        UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Verifying { .. } => {
            offered.push(UpdateAction::new(
                "Close (continues in background)",
                SemanticCommandId::UpdateClose,
            ));
        }
        UpdateState::Applying { .. } => {}
    }
    offered
}

/// The footer indicator's words, and how loudly they read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum IndicatorTone {
    /// Staged and ready: information, bold.
    Ready,
    Primary,
    Warning,
    Info,
    Error,
}

/// What the footer says of `indicator`, the spinner at `spinner_frame`.
pub(super) fn indicator_words(
    indicator: &UpdateIndicator,
    spinner_frame: usize,
) -> (String, IndicatorTone) {
    let spinner = super::spinner::frame(spinner_frame);
    match indicator {
        UpdateIndicator::Ready { version } => (
            format!("↑ v{version} ready (/update)"),
            IndicatorTone::Ready,
        ),
        UpdateIndicator::Available { version } => {
            (format!("↑ v{version} (/update)"), IndicatorTone::Primary)
        }
        UpdateIndicator::ManualOnly { version } => (
            format!("! v{version} manual (/update)"),
            IndicatorTone::Warning,
        ),
        UpdateIndicator::Downloading { version, percent } => (
            format!("{spinner} v{version} {percent}%"),
            IndicatorTone::Info,
        ),
        UpdateIndicator::Verifying { version } => (
            format!("{spinner} verifying v{version}"),
            IndicatorTone::Info,
        ),
        UpdateIndicator::Failed => ("× update failed (/update)".to_owned(), IndicatorTone::Error),
    }
}

/// What the Settings panel's "Software update" row says of the updater, in
/// its value column.
pub(super) fn settings_status(standing: &UpdateStanding) -> String {
    let Some(snapshot) = standing.snapshot() else {
        return "not checked yet".to_owned();
    };
    match &snapshot.eligibility {
        UpdateEligibility::DevBuild => return "development build".to_owned(),
        UpdateEligibility::NonLastingPath => return "temporary location".to_owned(),
        _ => {}
    }
    match &snapshot.state {
        UpdateState::Ready { release, .. } => format!("v{} ready →", release.version),
        UpdateState::Available {
            release,
            manual_only: Some(_),
        } => format!("v{} manual →", release.version),
        UpdateState::Available { release, .. } => format!("v{} available →", release.version),
        UpdateState::Checking => "checking…".to_owned(),
        UpdateState::Downloading {
            bytes_downloaded,
            total_bytes,
            ..
        } => format!(
            "downloading {}%",
            (bytes_downloaded.saturating_mul(100))
                .checked_div(*total_bytes)
                .unwrap_or(0)
                .min(100)
        ),
        UpdateState::Verifying { .. } => "verifying…".to_owned(),
        UpdateState::Applying { target_version } => format!("updating to v{target_version}…"),
        UpdateState::Failed { .. } => "check failed →".to_owned(),
        UpdateState::Idle { .. } | UpdateState::UpToDate { .. } => {
            format!("v{} · up to date", snapshot.current_version)
        }
    }
}

/// What the Settings panel's Details pane says beneath the "Software update"
/// row's heading, as the updater stands.
pub(super) fn settings_summary(standing: &UpdateStanding) -> &'static str {
    match standing
        .snapshot()
        .map(|snapshot| (&snapshot.eligibility, &snapshot.state))
    {
        Some((UpdateEligibility::DevBuild, _)) => {
            "This build is not an official release, so it never checks for updates."
        }
        Some((UpdateEligibility::NonLastingPath, _)) => {
            "Shaman runs from a temporary location, so it never checks for updates. Install it to update it."
        }
        Some((_, UpdateState::Ready { .. })) => {
            "The update is verified and staged. Press Enter to review its release notes and install it."
        }
        Some((_, UpdateState::Idle { .. } | UpdateState::UpToDate { .. })) | None => {
            "Press Enter for the software update view, or c to check GitHub Releases now."
        }
        Some(_) => "Press Enter for the full details, release notes, or upgrade instructions.",
    }
}

impl TuiState {
    /// Asks for the release notes `/update` shows, where they are wanted.
    fn want_update_notes(&mut self) {
        if !self.update.is_open() {
            return;
        }
        if let Some(target) = self.model.update_mut().wanted_release_notes() {
            self.update.ask(UpdateAsk::ReleaseNotes(target));
        }
    }

    /// Takes what the Server pushed or answered of how the updater stands:
    /// the notes `/update` wants for a release newly in view, and a rollback
    /// to claim once a frame could show its Notice.
    pub(super) fn after_update_standing(&mut self) {
        let standing = self.model.update();
        let details = standing.snapshot().map_or_else(
            || settings_summary(standing).to_owned(),
            |snapshot| {
                format!(
                    "Shaman v{} · {} · stable track. {}",
                    snapshot.current_version,
                    snapshot.install_path.display(),
                    settings_summary(standing)
                )
            },
        );
        let row = super::settings_panel::SoftwareUpdateRow {
            status: settings_status(standing),
            details,
        };
        self.settings_panel.hear_software_update(row);
        self.want_update_notes();
        if self.model.update().apply().is_some() {
            self.update.poll_journal();
        }
    }

    /// Opens `/update` over whatever is on screen.
    fn open_update(&mut self) {
        self.update.open = true;
        self.update.action = 0;
        self.update.notes_scroll = 0;
        self.update.confirm = None;
        self.update.said = None;
        if self.model.update().snapshot().is_none() {
            self.update.ask(UpdateAsk::Read);
        }
        self.want_update_notes();
    }

    pub(super) fn close_update(&mut self) {
        self.update.open = false;
        self.update.confirm = None;
    }
}

impl Application {
    /// What the run loop is to ask of this machine's Server's updater, each
    /// once. A rollback's Notice is claimed only once the last frame drawn
    /// could show a Notice, so a Client that cannot leaves it to one that can.
    pub fn take_update_asks(&mut self) -> Vec<UpdateAsk> {
        let mut asks = std::mem::take(&mut self.state.update.asks);
        if self.state.notice_presentable.get() {
            asks.extend(
                self.state
                    .model
                    .update_mut()
                    .take_rollback_claims()
                    .into_iter()
                    .map(UpdateAsk::ClaimRollback),
            );
        }
        asks
    }

    /// The Client's own Server answered: how its updater stands is read
    /// afresh.
    pub(super) fn update_server_answered(&mut self) {
        self.state.update.ask(UpdateAsk::Read);
    }

    /// Carries out the update command `command`, where it is one.
    pub(super) fn invoke_update_command(
        &mut self,
        command: SemanticCommandId,
    ) -> Option<ApplicationTransition> {
        let state = &mut self.state;
        let offered = actions(state.model.update());
        Some(match command {
            SemanticCommandId::UpdateOpen => {
                state.close_composer_mode();
                state.open_update();
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateClose => {
                state.close_update();
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateCheck => {
                state.update.said = Some("Checking GitHub Releases…".to_owned());
                state.model.update_mut().note_refusal(None);
                state.update.ask(UpdateAsk::Check);
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateActionPrevious => {
                state.update.action = state.update.focused_action(offered.len()).saturating_sub(1);
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateActionNext => {
                state.update.action = (state.update.focused_action(offered.len()) + 1)
                    .min(offered.len().saturating_sub(1));
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateActionRun => {
                let Some(action) = offered.get(state.update.focused_action(offered.len())) else {
                    return Some(ApplicationTransition::Continue);
                };
                let command = action.command;
                return self.invoke_update_command(command);
            }
            SemanticCommandId::UpdateNotesScrollUp => {
                state.update.scroll_notes(-1);
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateNotesScrollDown => {
                state.update.scroll_notes(1);
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateNotesPageUp => {
                let page = state.update.notes_page.get().max(1);
                state
                    .update
                    .scroll_notes(-isize::try_from(page).unwrap_or(isize::MAX));
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateNotesPageDown => {
                let page = state.update.notes_page.get().max(1);
                state
                    .update
                    .scroll_notes(isize::try_from(page).unwrap_or(isize::MAX));
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateSnooze => {
                if let Some(release) = state.model.update().release()
                    && !state.model.update().is_snoozed()
                {
                    let version = release.version.clone();
                    state.update.said = Some(format!(
                        "Snoozed v{version} until a newer release; /update keeps it."
                    ));
                    state.update.ask(UpdateAsk::Snooze(version));
                }
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateStage => {
                state.update.said = None;
                state.update.ask(UpdateAsk::Stage);
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateApplyConfirm => {
                if matches!(
                    state
                        .model
                        .update()
                        .snapshot()
                        .map(|snapshot| &snapshot.state),
                    Some(UpdateState::Ready { .. })
                ) {
                    state.update.confirm = Some(true);
                    state.model.update_mut().read_local_work();
                    state.update.ask(UpdateAsk::ReadLocalWork);
                }
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateApplyCancel => {
                state.update.confirm = None;
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateApply => {
                if !state.update.confirming() {
                    return Some(ApplicationTransition::Continue);
                }
                state.close_update();
                state.model.update_mut().apply_asked();
                if state.model.update().apply().is_some() {
                    state.update.ask(UpdateAsk::Apply);
                    state.update.poll_journal();
                }
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateCopyCommand => {
                let Some(command) = state
                    .model
                    .update()
                    .manual_guidance()
                    .and_then(|guidance| guidance.suggested_command.clone())
                else {
                    return Some(ApplicationTransition::Continue);
                };
                state.update.said = Some("Copied the upgrade command.".to_owned());
                ApplicationTransition::CopyToClipboard(command.into())
            }
            SemanticCommandId::UpdateCopyReleaseUrl => {
                let Some(url) = state
                    .model
                    .update()
                    .release()
                    .map(|release| release.release_url.clone())
                else {
                    return Some(ApplicationTransition::Continue);
                };
                state.update.said = Some("Copied the release URL.".to_owned());
                ApplicationTransition::CopyToClipboard(url.into())
            }
            _ => return None,
        })
    }

    /// Takes what an [`UpdateAsk`] came to.
    pub(super) fn hear_update_answer(&mut self, answer: UpdateAnswer) {
        let state = &mut self.state;
        match answer {
            UpdateAnswer::Standing(snapshot) => {
                state.model.update_mut().hear(*snapshot);
                if state.update.said.as_deref() == Some("Checking GitHub Releases…") {
                    state.update.said = None;
                }
                state.after_update_standing();
            }
            UpdateAnswer::Refused { ask, message } => match ask {
                UpdateAsk::Apply => state.model.update_mut().apply_answered(Some(message)),
                UpdateAsk::Check | UpdateAsk::Stage | UpdateAsk::Snooze(_) => {
                    state.update.said = None;
                    state.model.update_mut().note_refusal(Some(message));
                }
                // A reading that failed leaves what was held, which a
                // reconnect reads afresh.
                _ => {}
            },
            UpdateAnswer::ReleaseNotes { target, notes } => {
                state.model.update_mut().hear_release_notes(&target, notes);
            }
            UpdateAnswer::Applying => {
                state.model.update_mut().apply_answered(None);
                state.update.poll_journal();
            }
            UpdateAnswer::RollbackClaimed { notice, claimed } => {
                if let Some(text) = state.model.rollback_notice_claimed(notice, claimed) {
                    state
                        .application_notice
                        .receive_update_rolled_back(notice, &text);
                }
            }
            UpdateAnswer::LocalWork(working) => {
                if state.model.update().local_work() == &LocalWork::Reading {
                    state.model.update_mut().hear_local_work(working);
                }
            }
            UpdateAnswer::Journal(journal) => {
                state.update.polling = false;
                if state.model.update().apply().is_some() {
                    state.model.update_mut().hear_journal(journal.as_deref());
                    state.update.poll_journal();
                }
            }
        }
    }
}
