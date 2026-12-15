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

use std::{
    cell::{Cell, RefCell},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

use ratatui::layout::{Position, Rect};
use shaman_client_model::update::{
    Pending, UpdateHeard, UpdateIndicator, UpdateOffer, UpdateStanding, download_percent,
    track_words,
};
pub use shaman_client_model::update::{UpdateAnswer, UpdateAsk, UpdateHandoff};

use crate::protocol::update::{UpdateEligibility, UpdateState};

use super::{
    commands::SemanticCommandId,
    pointer_targets::PointerTargets,
    render::rows::RenderedBodies,
    state::{Application, ApplicationTransition, ScrollDirection, TuiState},
};

/// What the TUI says as it leaves a Server that was updated under it, where
/// it does not start the new build in its place.
pub const UPDATED: &str = "Shaman was updated. Run `shaman` again.";

pub(super) use shaman_client_model::update::{DEV_BUILD, NON_LASTING};

/// What the Settings panel's value column, in lowercase as its values read, says of an updater not yet heard from.
pub(super) fn not_checked() -> String {
    shaman_client_model::update::NOT_CHECKED.to_lowercase()
}

/// How the TUI's run ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RunEnd {
    /// Its reader left, or its Server stopped.
    Left,
    /// Shaman was updated under it: the TUI hands over to the new build,
    /// which is `installed` where the updater said where it is.
    Updated {
        handoff: UpdateHandoff,
        installed: Option<PathBuf>,
    },
}

/// Leaves for the build Shaman was updated to, the terminal already given
/// back: the TUI that asked for the update starts the installed `shaman` in
/// its place where it can — on Unix, replacing this process through `exec`,
/// in the same directory with the same arguments — and every other, or one
/// whose start fails, writes [`UPDATED`] to `out`. `exec` returns only where
/// it failed.
pub fn hand_over(
    handoff: UpdateHandoff,
    installed: Option<&Path>,
    exec: impl FnOnce(&mut Command) -> std::io::Error,
    out: &mut dyn Write,
) {
    if cfg!(unix)
        && handoff.initiated()
        && let Some(installed) = installed
    {
        let mut command = Command::new(installed);
        command.args(std::env::args_os().skip(1));
        let failed = exec(&mut command);
        let _ = writeln!(out, "Could not start {}: {failed}", installed.display());
    }
    let _ = writeln!(out, "{UPDATED}");
}

/// Which of `/update`'s surfaces stands.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum View {
    #[default]
    Closed,
    Inspecting,
    /// The confirmation, stacked over the inspector.
    Confirming,
}

/// What the last action the reader took in `/update` came to, said beneath
/// its actions until another.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Said {
    CopiedCommand,
    CopiedReleaseUrl,
    Snoozed(String),
}

/// What a pointer press inside `/update` acts on: an action or button, or a
/// web link inside the release notes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum UpdateTarget {
    Command(SemanticCommandId),
    Link(String),
}

/// `/update` as the TUI holds it: which of its surfaces stands, and where
/// its keys stand.
#[derive(Clone, Debug, Default)]
pub(super) struct UpdateSurface {
    view: View,
    /// The action focused, by its place among those offered.
    action: usize,
    /// How many rows of release notes are scrolled past.
    notes_scroll: usize,
    /// How many rows of release notes the last frame showed, which a page is.
    pub(super) notes_page: Cell<usize>,
    /// How many rows the release notes came to as the last frame drew them.
    pub(super) notes_rows: Cell<usize>,
    /// Where the last frame drew the release notes pane, for mouse-wheel scrolling.
    pub(super) notes_area: Cell<Rect>,
    /// Release note bodies laid out as Markdown, cached for the last frame's width and Theme.
    pub(super) rendered: RefCell<RenderedBodies>,
    said: Option<Said>,
    /// Where the last frame drew each action, confirmation button, and release-notes link.
    pub(super) targets: PointerTargets<UpdateTarget>,
}

impl UpdateSurface {
    pub(super) fn is_open(&self) -> bool {
        self.view != View::Closed
    }

    pub(super) fn confirming(&self) -> bool {
        self.view == View::Confirming
    }

    pub(super) fn focused_action(&self, offered: usize) -> usize {
        self.action.min(offered.saturating_sub(1))
    }

    pub(super) fn notes_scroll(&self) -> usize {
        self.notes_scroll
    }

    /// Scrolls the release notes when the wheel moves over them; consumes the
    /// wheel while `/update` is open so it never reaches what stands behind.
    pub(super) fn wheel_at(
        &mut self,
        position: Position,
        direction: ScrollDirection,
        rows: usize,
    ) -> bool {
        if !self.is_open() {
            return false;
        }
        if !self.confirming() && self.notes_area.get().contains(position) {
            let step = isize::try_from(rows).unwrap_or(isize::MAX);
            let delta = match direction {
                ScrollDirection::Up => -step,
                ScrollDirection::Down => step,
            };
            self.scroll_notes(delta);
        }
        true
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

    /// What `/update` says beneath its actions of what the reader last did,
    /// or of what it awaits.
    pub(super) fn said(&self, standing: &UpdateStanding) -> Option<String> {
        if let Some(pending) = standing.pending() {
            return Some(
                match pending {
                    Pending::Checking => "Checking GitHub Releases…",
                    Pending::Staging => "Downloading…",
                    Pending::Snoozing => "Snoozing…",
                }
                .to_owned(),
            );
        }
        Some(match self.said.as_ref()? {
            Said::CopiedCommand => "Copied the upgrade command.".to_owned(),
            Said::CopiedReleaseUrl => "Copied the release URL.".to_owned(),
            Said::Snoozed(version) => {
                format!("Snoozed v{version} until a newer release; /update keeps it.")
            }
        })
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

/// The actions `/update` offers as the updater stands, the primary first: what the model offers, in the TUI's words.
pub(super) fn actions(standing: &UpdateStanding) -> Vec<UpdateAction> {
    let version = standing
        .release()
        .map(|release| release.version.clone())
        .unwrap_or_default();
    standing
        .offers()
        .into_iter()
        .map(|offer| match offer {
            UpdateOffer::Apply => {
                UpdateAction::new("Update & restart…", SemanticCommandId::UpdateApplyConfirm)
            }
            UpdateOffer::Download => UpdateAction::new(
                format!("Download & stage v{version}"),
                SemanticCommandId::UpdateStage,
            ),
            UpdateOffer::CopyCommand => {
                UpdateAction::new("Copy upgrade command", SemanticCommandId::UpdateCopyCommand)
            }
            UpdateOffer::RetryDownload => {
                UpdateAction::new("Retry download", SemanticCommandId::UpdateStage)
            }
            UpdateOffer::RetryCheck => {
                UpdateAction::new("Retry check now", SemanticCommandId::UpdateCheck)
            }
            UpdateOffer::Snooze => UpdateAction::new(
                format!("Snooze v{version}"),
                SemanticCommandId::UpdateSnooze,
            ),
            UpdateOffer::Check => {
                UpdateAction::new("Check for updates", SemanticCommandId::UpdateCheck)
            }
            UpdateOffer::CopyReleaseUrl => UpdateAction::new(
                "Copy GitHub release URL",
                SemanticCommandId::UpdateCopyReleaseUrl,
            ),
            UpdateOffer::Close => UpdateAction::new(
                "Close (continues in background)",
                SemanticCommandId::UpdateClose,
            ),
        })
        .collect()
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
        return not_checked();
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
            download_percent(*bytes_downloaded, *total_bytes)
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
        Some((UpdateEligibility::DevBuild, _)) => DEV_BUILD,
        Some((UpdateEligibility::NonLastingPath, _)) => NON_LASTING,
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
    /// Takes how the updater stands, as pushed or answered: the Settings
    /// panel's row follows it, and `/update` asks for the notes of a release
    /// newly in view.
    pub(super) fn after_update_standing(&mut self) {
        let standing = self.model.update();
        let details = standing.snapshot().map_or_else(
            || settings_summary(standing).to_owned(),
            |snapshot| {
                format!(
                    "Shaman v{} · {} · {}. {}",
                    snapshot.current_version,
                    snapshot.install_path.display(),
                    track_words(snapshot.track),
                    settings_summary(standing)
                )
            },
        );
        let row = super::settings_panel::SoftwareUpdateRow {
            status: settings_status(standing),
            details,
        };
        self.settings_panel.hear_software_update(row);
        if self.update.is_open() {
            self.model.update_mut().want_release_notes();
        }
    }

    /// Opens `/update` over whatever is on screen.
    fn open_update(&mut self) {
        self.update.view = View::Inspecting;
        self.update.action = 0;
        self.update.notes_scroll = 0;
        self.update.said = None;
        if self.model.update().snapshot().is_none() {
            self.model.update_mut().server_answered();
        }
        self.model.update_mut().want_release_notes();
    }

    pub(super) fn close_update(&mut self) {
        self.update.view = View::Closed;
    }
}

impl Application {
    /// What the run loop is to ask of this machine's Server's updater, each
    /// once. A rollback's Notice is claimed only once the last frame drawn
    /// could show a Notice, so a Client that cannot leaves it to one that can.
    pub fn take_update_asks(&mut self) -> Vec<UpdateAsk> {
        let presentable = self.state.notice_presentable.get();
        self.state.model.update_mut().take_asks(presentable)
    }

    /// Where Shaman was updated under this TUI, which then leaves: how it
    /// hands over, and the installed `shaman` to hand over to, where the
    /// updater said where it is.
    pub fn update_handoff(&self) -> Option<RunEnd> {
        let handoff = self.state.update_handoff?;
        let installed = self.state.model.update().snapshot().map(|snapshot| {
            crate::managed_client::apply_helper::installed_shaman(
                snapshot.install_kind,
                &snapshot.install_path,
            )
        });
        Some(RunEnd::Updated { handoff, installed })
    }

    /// Carries out the update command `command`, where it is one. An action
    /// runs only where `/update` would offer it as the updater stands.
    pub(super) fn invoke_update_command(
        &mut self,
        command: SemanticCommandId,
    ) -> Option<ApplicationTransition> {
        let state = &mut self.state;
        let offered = actions(state.model.update());
        let offers = |command| offered.iter().any(|action| action.command == command);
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
                if state.model.update_mut().ask_check() {
                    state.update.said = None;
                }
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
            SemanticCommandId::UpdateSnooze if offers(command) => {
                let version = state
                    .model
                    .update()
                    .release()
                    .map(|release| release.version.clone());
                if state.model.update_mut().ask_snooze()
                    && let Some(version) = version
                {
                    state.update.said = Some(Said::Snoozed(version));
                }
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateStage if offers(command) => {
                if state.model.update_mut().ask_stage() {
                    state.update.said = None;
                }
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateApplyConfirm if offers(command) => {
                if state.model.update().can_apply() {
                    state.update.view = View::Confirming;
                    state.model.update_mut().read_local_work();
                }
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateApplyCancel => {
                if state.update.confirming() {
                    state.update.view = View::Inspecting;
                }
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateApply => {
                if state.update.confirming() && state.model.update_mut().ask_apply() {
                    state.close_update();
                }
                ApplicationTransition::Continue
            }
            SemanticCommandId::UpdateCopyCommand if offers(command) => {
                let Some(command) = state
                    .model
                    .update()
                    .manual_guidance()
                    .and_then(|guidance| guidance.suggested_command.clone())
                else {
                    return Some(ApplicationTransition::Continue);
                };
                state.update.said = Some(Said::CopiedCommand);
                ApplicationTransition::CopyToClipboard(command.into())
            }
            SemanticCommandId::UpdateCopyReleaseUrl if offers(command) => {
                let Some(url) = state
                    .model
                    .update()
                    .release()
                    .map(|release| release.release_url.clone())
                else {
                    return Some(ApplicationTransition::Continue);
                };
                state.update.said = Some(Said::CopiedReleaseUrl);
                ApplicationTransition::CopyToClipboard(url.into())
            }
            // An action `/update` does not offer as the updater stands, which
            // its key or a stale press asked for, does nothing.
            SemanticCommandId::UpdateSnooze
            | SemanticCommandId::UpdateStage
            | SemanticCommandId::UpdateApplyConfirm
            | SemanticCommandId::UpdateCopyCommand
            | SemanticCommandId::UpdateCopyReleaseUrl => ApplicationTransition::Continue,
            _ => return None,
        })
    }

    /// Takes what an [`UpdateAsk`] came to: a rollback's Notice raised where
    /// the Server gave this TUI it, and an apply refused said in `/update`,
    /// opened again over the overlay it took down. A journal read only once
    /// this machine's Server answered as the apply's new build leaves to hand
    /// over to it, as hearing the Server answer so does.
    pub(super) fn hear_update_answer(&mut self, answer: UpdateAnswer) -> ApplicationTransition {
        let state = &mut self.state;
        match state.model.hear_update_answer(answer) {
            UpdateHeard::Nothing => {}
            UpdateHeard::RolledBack(notice) => {
                state.application_notice.receive_update_rolled_back(&notice);
            }
            UpdateHeard::ApplyRefused(_) => {
                state.update.view = View::Inspecting;
                state.update.said = None;
            }
            UpdateHeard::HandedOver(handoff) => {
                state.update_handoff = Some(handoff);
                return ApplicationTransition::Exit;
            }
        }
        state.after_update_standing();
        ApplicationTransition::Continue
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use shaman_client_model::update::{ApplyOrigin, UpdateHandoff};

    use super::{UPDATED, hand_over};

    fn handed_over(origin: ApplyOrigin, installed: Option<&Path>) -> (bool, String) {
        let mut out = Vec::new();
        let mut started = false;
        hand_over(
            UpdateHandoff {
                origin,
                install_kind: shaman_protocol::update::InstallKind::Bare,
            },
            installed,
            |command| {
                started = true;
                assert_eq!(command.get_program(), Path::new("installed-shaman"));
                std::io::Error::from(std::io::ErrorKind::NotFound)
            },
            &mut out,
        );
        (started, String::from_utf8(out).unwrap())
    }

    #[test]
    fn the_tui_that_asked_starts_the_installed_shaman_and_says_so_where_that_fails() {
        let (started, said) = handed_over(ApplyOrigin::Asked, Some(Path::new("installed-shaman")));
        assert_eq!(
            started,
            cfg!(unix),
            "only Unix starts the new build in place"
        );
        assert!(said.ends_with(&format!("{UPDATED}\n")), "{said}");
        if cfg!(unix) {
            assert!(
                said.starts_with("Could not start installed-shaman"),
                "{said}"
            );
        }
    }

    #[test]
    fn every_other_tui_leaves_saying_to_run_shaman_again() {
        assert_eq!(
            handed_over(ApplyOrigin::Heard, Some(Path::new("installed-shaman"))),
            (false, format!("{UPDATED}\n"))
        );
        assert_eq!(
            handed_over(ApplyOrigin::Asked, None),
            (false, format!("{UPDATED}\n")),
            "with nowhere named to start, the asking TUI leaves too"
        );
    }
}
