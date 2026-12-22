//! The Landing, where a Session begins, and the Provisional Session its first Prompt shows at once.
//!
//! **Where the Landing stands** is the model's ([`shaman_client_model::landing`]), as it is the TUI's: the Workspace,
//! the Execution Directory and whether it can be worked in, the Worktree it is in, and a pending Worktree intent, with
//! the rules that move it into a Worktree made for the Prompt and back once the claim is let go, as
//! `worktree.afterCreation` says. A window opened from the operating system has no directory of its own to begin in,
//! so as its first run attaches it asks its Server where it opens ([`Resolution`]): in the Workspace most recently
//! worked in there, or in its user's home where none can be opened. It hands the model the answer, and until then its
//! Landing names no Workspace beside its Spinner and begins no Session.
//!
//! **The Landing** stands the composer in the middle of the main view, [`WIDTH`] wide, the same box as at a Session's
//! foot, with the readings the model gives in one line beneath it: the machine the Landing stands on while there is
//! another to choose, the Workspace by its presented root, the Worktree's Checkout State as a Sidebar row draws it, the
//! subdirectory while it stands in one, and a pending Worktree intent. It has no banner and reads no
//! `appearance.landingPage`, which is the TUI's alone. The command a press on a reading runs is the model's to say too,
//! but for a bare Repository's; the machine's opens its list at the reading itself ([`crate::machine_choice`]).
//!
//! **The Provisional Session** stands in the main view from the first Prompt until the Server answers: the Prompt a
//! bubble at the right of the column and the Working Indicator kept in view below it, with no elapsed
//! time, saying "Creating worktree" while one is made, and "interrupting…" once the reader's interrupt is held for the
//! Session. A refusal leaves a row in the indicator's place, whose "Try again" asks again with the refused Prompt
//! whatever the composer holds; the composer's button reads the same while nothing is typed (the model's
//! [`ComposerAct::Retry`]). The composer stands at the column's foot, its button Stop while the claim is on its way.
//! When the Server answers, the Session takes the view's place, its Prompt where the claim's stood.
//!
//! [`ComposerAct::Retry`]: shaman_client_model::keys::ComposerAct::Retry

use std::collections::HashMap;

use rune::{Cursor, El, Tx, col, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Menu, Spinner,
};
use shaman_client_model::checkouts_and_paths::{
    CheckoutStateForm, CheckoutStateLabel, workspace_icon,
};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::entrance::{ClientEvent, ReaderAct, SemanticSessionCommand};
use shaman_client_model::landing::{CHOOSE_WORKSPACE, LandedBy, LandingReading, LandingWait};
use shaman_client_model::submission::{
    ClaimState, PreparationAttempt, ProvisionalSession, creation_refused,
    creation_stopped_answering,
};
use shaman_client_model::text_binding::TextBindings;
use shaman_client_model::transcript::UnitKey;
use shaman_client_model::workspaces::{LettingGo, WorkspaceResolutionSurface};
use shaman_client_runtime::{RuntimeRequest, owed};
use shaman_protocol::{
    Origin, PrepareCheckoutResult, PromptId, RecentWorkspaceRequest, ResolvedWorkspace,
    SessionSnapshot, Workspace, WorkspacePaths,
};

use crate::machine_choice::{BEGIN_ON, with_access_entries, with_machines};
use crate::run::Ask;
use crate::sessions::remote_icon;
use crate::window::Window;
use crate::{composer, icons, transcript};

#[cfg(test)]
mod apart_tests;
#[cfg(test)]
mod tests;

/// How wide the composer stands on the Landing, in points.
pub(crate) const WIDTH: f32 = 680.0;

/// What a pending Worktree intent reads.
pub(crate) const NEW_WORKTREE_ON_SUBMIT: &str = "New worktree on submit";

/// What a Landing with no working copy to begin in reads, after its Workspace.
pub(crate) const CHOOSE_WORKING_COPY: &str = "Choose a working copy to start a session";

/// What an Execution Directory that cannot be worked in reads, after its Workspace.
pub(crate) const UNAVAILABLE: &str = "unavailable";

/// What stands between the machine the Landing stands on and the Workspace.
pub(crate) const MACHINE_SEPARATOR: &str = "›";

/// What the place a Provisional Session claims says while the Worktree it begins in is still being made.
pub(crate) const NEW_WORKTREE: &str = "new worktree";

/// What asks again for the Session a refused Prompt asked for.
pub(crate) const TRY_AGAIN: &str = "Try again";

/// What a refused Provisional Session says after its reason, of how to retry.
pub(crate) const RETRY_HINT: &str =
    "Try again sends the same prompt, or write a new one to send in its place";

/// How far the Landing's column stands at least from the pane's sides, in points: little enough that the composer
/// stands its whole [`WIDTH`] in the main view a window has at the size it opens at beside both panes.
const SIDES: f32 = 6.0;

/// A Workspace the Landing was put in, while its Server resolves it.
#[derive(Clone, Debug)]
pub(crate) struct ChosenWorkspace {
    request_id: u64,
    pub(crate) workspace: Workspace,
    pub(crate) landed_by: LandedBy,
}

/// The window's pending workspace resolutions across surfaces, plus the Workspace chosen in a picker while its Server
/// resolves it so the Landing can name it beside a Spinner and keep Send waiting, and whether its Server has yet to
/// say where the window opens, which keeps Send waiting beside a Spinner with no Workspace to name.
#[derive(Clone, Debug, Default)]
pub(crate) struct Resolution {
    asked: u64,
    landing_asked: bool,
    /// Whether the Landing moved to another Server before this window was told where it opens, which it asks still as
    /// the Landing comes back to this machine.
    opening_owed: bool,
    pending: HashMap<WorkspaceResolutionSurface, u64>,
    chosen_workspace: Option<ChosenWorkspace>,
    /// The ask that says where the window opens, while it is the one awaited: until it is answered the Landing
    /// stands nowhere a reader could be told of.
    opening_place: Option<u64>,
    /// A Remote the Landing moved to whose workspace could not be resolved yet because that Remote was Unreachable, queued
    /// to resolve once that Remote answers.
    deferred_remote_landing: Option<Origin>,
}

impl Resolution {
    /// Whether its Server has answered where the Landing stands on startup.
    pub(crate) fn is_answered(&self) -> bool {
        self.landing_asked
            && !self
                .pending
                .contains_key(&WorkspaceResolutionSurface::Landing)
    }

    /// Numbers a new ask for `surface`, superseding any older ask on the same surface and what
    /// [`WorkspaceResolutionSurface::let_go_by`] says gives way to it.
    pub(crate) fn begin(&mut self, surface: WorkspaceResolutionSurface) -> u64 {
        self.asked += 1;
        if surface == WorkspaceResolutionSurface::Landing {
            self.landing_asked = true;
        }
        self.let_go(LettingGo::AskedAfter(surface));
        self.pending.insert(surface, self.asked);
        self.asked
    }

    /// Numbers the ask that says where the window opens, as its run attaches: the Landing names no Workspace beside
    /// its Spinner and keeps Send waiting until its Server answers, or the reader goes somewhere of their own choosing.
    pub(crate) fn begin_opening_place(&mut self) -> u64 {
        let id = self.begin(WorkspaceResolutionSurface::Landing);
        self.opening_place = Some(id);
        self.opening_owed = false;
        id
    }

    /// The ask that says where the window opens, while its answer is still awaited.
    pub(crate) fn awaited_opening_place(&self) -> Option<u64> {
        self.opening_place
            .filter(|id| self.pending.get(&WorkspaceResolutionSurface::Landing) == Some(id))
    }

    /// Whether the window has yet to learn where it opens: it has asked nothing of where it stands, or what it
    /// waits on is that very ask. Once it has been told, or the reader has gone somewhere of their own choosing, it
    /// never asks again.
    pub(crate) fn has_yet_to_open(&self) -> bool {
        self.opening_owed || !self.landing_asked || self.awaited_opening_place().is_some()
    }

    /// Whether a resolution ask is currently in flight for `surface`.
    pub(crate) fn is_pending(&self, surface: WorkspaceResolutionSurface) -> bool {
        self.pending.contains_key(&surface)
    }

    /// Whether the reader's own choice of where to begin is still to be answered.
    pub(crate) fn awaits_a_choice(&self) -> bool {
        self.pending
            .keys()
            .any(|surface| surface.chooses_where_to_begin())
    }

    /// Numbers a Workspace-choice resolution, remembering `workspace` so the Landing names it beside a Spinner until
    /// its Server answers.
    pub(crate) fn begin_workspace_choice(
        &mut self,
        workspace: Workspace,
        landed_by: LandedBy,
    ) -> u64 {
        let id = self.begin(WorkspaceResolutionSurface::WorkspacePicker);
        self.chosen_workspace = Some(ChosenWorkspace {
            request_id: id,
            workspace,
            landed_by,
        });
        id
    }

    /// Whether the answer numbered `request_id` is the one awaited for `surface`, which it no longer is once answered.
    pub(crate) fn accept(&mut self, surface: WorkspaceResolutionSurface, request_id: u64) -> bool {
        if self.pending.get(&surface) == Some(&request_id) {
            self.pending.remove(&surface);
            return true;
        }
        false
    }

    /// Takes the chosen Workspace remembered for `request_id`, where it matches.
    pub(crate) fn take_chosen_workspace(&mut self, request_id: u64) -> Option<ChosenWorkspace> {
        if self
            .chosen_workspace
            .as_ref()
            .is_some_and(|chosen| chosen.request_id == request_id)
        {
            self.chosen_workspace.take()
        } else {
            None
        }
    }

    /// The Workspace chosen in a picker whose Server has not answered yet, if any.
    pub(crate) fn resolving_workspace(&self) -> Option<&Workspace> {
        let chosen = self.chosen_workspace.as_ref()?;
        (self
            .pending
            .get(&WorkspaceResolutionSurface::WorkspacePicker)
            == Some(&chosen.request_id))
        .then_some(&chosen.workspace)
    }

    /// Drops any pending ask for `surface`, answering whether one was awaited.
    pub(crate) fn cancel(&mut self, surface: WorkspaceResolutionSurface) -> bool {
        if surface == WorkspaceResolutionSurface::WorkspacePicker {
            self.chosen_workspace = None;
        }
        self.pending.remove(&surface).is_some()
    }

    /// Drops every pending ask `by` lets go of and returns the surfaces dropped so the runtime can abort them.
    pub(crate) fn let_go(&mut self, by: LettingGo) -> Vec<WorkspaceResolutionSurface> {
        let dropped = self
            .pending
            .keys()
            .copied()
            .filter(|surface| surface.let_go_by(by))
            .collect::<Vec<_>>();
        for surface in &dropped {
            self.cancel(*surface);
        }
        dropped
    }

    /// Drops every pending ask of the Landing's as it moves to another Server, answering the surfaces dropped so the
    /// runtime can abort them; what the open Session might Move to is asked of its own Server still. Where the window
    /// opens, not answered yet, is asked again as the Landing comes back to this machine; answered, it never is.
    pub(crate) fn landing_moved(&mut self) -> Vec<WorkspaceResolutionSurface> {
        self.opening_owed = self.has_yet_to_open();
        self.deferred_remote_landing = None;
        self.let_go(LettingGo::LandingMoved)
    }

    /// A place the reader chose for the Landing is where it stands now, so where it stood before answers nothing any
    /// longer.
    pub(crate) fn landed(&mut self) {
        self.pending.remove(&WorkspaceResolutionSurface::Landing);
    }

    /// Defers resolving `origin`'s Landing workspace until `origin` answers again.
    pub(crate) fn defer_remote_landing(&mut self, origin: Origin) {
        self.deferred_remote_landing = Some(origin);
    }

    /// Takes the deferred Landing workspace resolution for `origin` when `origin` answers again.
    pub(crate) fn take_deferred_remote_landing(&mut self, origin: &Origin) -> bool {
        if self.deferred_remote_landing.as_ref() == Some(origin) {
            self.deferred_remote_landing = None;
            true
        } else {
            false
        }
    }

    /// Clears a deferred Landing resolution for a removed Remote.
    pub(crate) fn remove_deferred_remote(&mut self, origin: &Origin) {
        if self.deferred_remote_landing.as_ref() == Some(origin) {
            self.deferred_remote_landing = None;
        }
    }

    /// Re-keys any deferred Landing resolution across a pushed Remote rename.
    pub(crate) fn rename_origins(&mut self, renames: &shaman_client_model::remotes::RemoteRenames) {
        if let Some(origin) = &mut self.deferred_remote_landing {
            renames.apply_origin(origin);
        }
    }
}

/// One reading of the line beneath the Landing's composer, keyed, with the glyph it leads with and the command a press
/// opens, if any: the model's reading in the window's hand.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Reading {
    pub(crate) key: &'static str,
    pub(crate) glyph: Option<char>,
    pub(crate) text: String,
    pub(crate) press: Option<SemanticCommandId>,
}

impl Reading {
    fn new(
        key: &'static str,
        glyph: Option<char>,
        text: impl Into<String>,
        press: Option<SemanticCommandId>,
    ) -> Reading {
        Reading {
            key,
            glyph,
            text: text.into(),
            press,
        }
    }

    /// The model's `reading`, as the window draws it.
    fn of(window: &Window, reading: LandingReading<'_>, paths: Option<&WorkspacePaths>) -> Reading {
        let press = match &reading {
            // In the desktop app, a bare Repository's reading opens the Worktree Selector directly.
            LandingReading::ChooseWorkingCopy => Some(SemanticCommandId::WorktreeList),
            other => other.press(),
        };
        match reading {
            LandingReading::Machine { origin, label } => {
                let glyph = origin
                    .remote_name()
                    .map_or(shaman_icons::MONITOR, |name| remote_icon(window, name));
                Reading::new(MACHINE_KEY, Some(glyph), label, press)
            }
            LandingReading::Workspace { workspace, label } => Reading::new(
                "reading-workspace",
                Some(workspace_icon(workspace, paths)),
                label,
                press,
            ),
            LandingReading::Resolving => Reading::new("reading-resolving", None, "", press),
            LandingReading::Unavailable => {
                Reading::new("reading-unavailable", None, UNAVAILABLE, press)
            }
            LandingReading::Checkout(reading) => Reading::new(
                "reading-checkout",
                reading.glyph(),
                CheckoutStateLabel::spell(reading, CheckoutStateForm::Standing).text(),
                press,
            ),
            LandingReading::Subdirectory(path) => Reading::new(
                "reading-subdirectory",
                Some(shaman_icons::FOLDER),
                path,
                press,
            ),
            LandingReading::WorktreeIntent => Reading::new(
                "reading-worktree-intent",
                Some(shaman_icons::WORKTREE),
                NEW_WORKTREE_ON_SUBMIT,
                press,
            ),
            LandingReading::ChooseWorkingCopy => Reading::new(
                "reading-choose-working-copy",
                None,
                CHOOSE_WORKING_COPY,
                press,
            ),
            LandingReading::ChooseWorkspace => {
                Reading::new("reading-choose-workspace", None, CHOOSE_WORKSPACE, press)
            }
        }
    }
}

/// The readings beneath the Landing's composer, as the model reads them: naming a chosen Workspace beside a Spinner
/// while its Server resolves it, and the Spinner alone while its Server has yet to say where the window opens.
pub(crate) fn readings(window: &Window) -> Vec<Reading> {
    let paths = window
        .model
        .checkouts_and_paths()
        .paths_for(window.model.landing_origin());
    let browses = window
        .model
        .why_browsing_not_allowed(window.model.landing_origin())
        .is_none();
    window
        .model
        .landing_readings(window.landing_wait())
        .into_iter()
        .map(|reading| Reading::of(window, reading, paths.as_ref()))
        .map(|mut reading| {
            // The subdirectory opens the Directory Browser, where that may be browsed.
            if reading.press == Some(SemanticCommandId::WorkspaceBrowse) && !browses {
                reading.press = None;
            }
            reading
        })
        .collect()
}

/// Element key of the machine's reading.
pub(crate) const MACHINE_KEY: &str = "reading-machine";

/// Element keys of the issue the next Session begins from, and of what lets go of it.
pub(crate) const ISSUE_KEY: &str = "landing-issue";
pub(crate) const DETACH_ISSUE_KEY: &str = "landing-issue-detach";

/// The Landing: the composer in the middle of the main view, the readings in one line beneath it.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) -> El {
    col()
        .key("landing")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .center()
        .px(SIDES)
        .child(
            col()
                .key("landing-column")
                .w_full()
                .max_w(WIDTH)
                .min_w(0.0)
                .gap(10.0)
                .children(pull_request_pill(window, kit))
                .children(issue_pill(window, kit))
                .child(composer::composer(window, kit))
                .children(readings_line(window, kit, layer)),
        )
}

/// The issue the next Session begins from, over the composer, and what lets go of it.
fn issue_pill(window: &Window, kit: &Kit) -> Option<El> {
    let issue = window.model.landing().issue()?;
    let called = if issue.title.is_empty() {
        issue.key.clone()
    } else {
        format!("{} {}", issue.key, issue.title)
    };
    let pill = row()
        .key(ISSUE_KEY)
        .role("group")
        .label(format!("Starting from {called}"))
        .max_w(WIDTH)
        .min_w(0.0)
        .gap(7.0)
        .pl(10.0)
        .pr(3.0)
        .py(3.0)
        .center_y()
        .radius(999.0)
        .fill(kit.c.layer_02)
        .border(1.0, kit.c.border_base)
        .child(rune::icon(&crate::issues::ISSUES_ICON, 13.0).color(kit.c.icon_base))
        .child(
            text(called)
                .key("landing-issue-words")
                .font(kit.ty.small)
                .color(kit.c.text_base)
                .truncate()
                .min_w(0.0)
                .shrink(),
        )
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(format!("Detach {}", issue.key))
                .help("Detach issue")
                .on_press(|window: &mut Window, tx: &mut Tx| {
                    let _ = window.run_command(SemanticCommandId::LandingIssueDetach, tx);
                })
                .build(kit)
                .key(DETACH_ISSUE_KEY)
                .preserve_focus_on_press(true),
        );
    // As wide as what it says, at the composer's leading edge.
    Some(row().w_full().min_w(0.0).child(pill.shrink()))
}

/// Element keys of the pull request the next Session begins to work on, of what its reader is told of where it is checked
/// out, and of what lets go of it.
pub(crate) const PULL_REQUEST_KEY: &str = "landing-pull-request";
pub(crate) const PULL_REQUEST_NOTE_KEY: &str = "landing-pull-request-note";
pub(crate) const DETACH_PULL_REQUEST_KEY: &str = "landing-pull-request-detach";

/// The pull request the next Session begins to work on, over the composer, with what lets go of it; and beneath it what
/// its reader is told of the branch, where pushing or where it stands is not what they would take it for.
fn pull_request_pill(window: &Window, kit: &Kit) -> Option<El> {
    let pull_request = window.model.landing().pull_request()?;
    let number = pull_request.number;
    let ink = crate::theme::PullRequestInks::of(kit).look(pull_request.look);
    let title = pull_request.title;
    let pill = row()
        .key(PULL_REQUEST_KEY)
        .role("group")
        .label(format!(
            "Starting from pull request #{number}, checked out: {title}"
        ))
        .max_w(WIDTH)
        .min_w(0.0)
        .gap(7.0)
        .pl(10.0)
        .pr(3.0)
        .py(3.0)
        .center_y()
        .radius(999.0)
        .fill(kit.c.layer_02)
        .border(1.0, kit.c.border_base)
        .child(
            icon(crate::pr::parts::look_icon(pull_request.look), 13.0)
                .color(ink)
                .a11y_hidden(),
        )
        .child(
            text(format!("#{number} · checkout"))
                .key("landing-pull-request-words")
                .font(kit.ty.small_medium)
                .color(ink),
        )
        .child(
            text(title)
                .key("landing-pull-request-title")
                .font(kit.ty.small)
                .color(kit.c.text_base)
                .truncate()
                .min_w(0.0)
                .shrink(),
        )
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(format!("Detach #{number}"))
                .help("Detach pull request")
                .on_press(|window: &mut Window, tx: &mut Tx| {
                    let _ = window.run_command(SemanticCommandId::LandingPullRequestDetach, tx);
                })
                .build(kit)
                .key(DETACH_PULL_REQUEST_KEY)
                .preserve_focus_on_press(true),
        );
    Some(
        col()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .child(row().w_full().min_w(0.0).child(pill.shrink()))
            .children(pull_request.note.map(|note| {
                crate::issues::parts::said(
                    shaman_client_model::status::StatusRole::Warning,
                    note,
                    kit,
                )
                .key(PULL_REQUEST_NOTE_KEY)
            })),
    )
}

/// The readings, one line beneath the composer, each led by its glyph and parted from the next by a dot.
///
/// With no Session to begin, only the machine is said, which is the way to choose another; where one would begin there
/// says nothing.
fn readings_line(window: &Window, kit: &Kit, layer: &mut Vec<El>) -> Option<El> {
    let c = &kit.c;
    let mut readings = readings(window);
    if window.model.why_no_composer().is_some() {
        readings.retain(|reading| reading.key == MACHINE_KEY);
    }
    if readings.is_empty() {
        return None;
    }
    let mut line = row()
        .key("landing-readings")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .px(4.0)
        .center_y();
    for (at, reading) in readings.into_iter().enumerate() {
        if at > 0 {
            let separator = if reading.key == "reading-workspace" {
                MACHINE_SEPARATOR
            } else {
                "·"
            };
            line = line.child(
                text(separator)
                    .font(kit.ty.small)
                    .color(c.text_faint)
                    .a11y_hidden(),
            );
        }
        if reading.key == "reading-resolving" {
            line = line.child(Spinner::new().size(12.0).build(kit).key(reading.key));
            continue;
        }
        let mut item = row()
            .key(reading.key)
            .gap(4.0)
            .center_y()
            .min_w(0.0)
            .shrink()
            .label(reading.text.clone());
        if let Some(command) = reading.press {
            item = item
                .role("button")
                .cursor(Cursor::Pointer)
                .radius(5.0)
                .px(4.0)
                .py(2.0)
                .hover_fill(c.hover)
                .preserve_focus_on_press(true)
                .on_press(move |window: &mut Window, tx: &mut Tx| {
                    let _ = window.run_command(command, tx);
                });
        } else {
            item = item.role("group");
        }
        if let Some(glyph) = reading.glyph {
            item = item.child(icons::glyph(glyph, 13.0, c.icon_muted).a11y_hidden());
        }
        let color = if matches!(
            reading.key,
            "reading-choose-working-copy" | "reading-choose-workspace"
        ) {
            c.text_base
        } else {
            c.text_muted
        };
        let item = item.child(
            text(reading.text)
                .key(format!("{}-text", reading.key))
                .font(kit.ty.small)
                .color(color)
                .truncate()
                .min_w(0.0),
        );
        line = line.child(if reading.key == MACHINE_KEY {
            machine_menu(window, item, kit, layer)
        } else {
            item
        });
    }
    Some(line)
}

/// The machine's reading, the control its list opens at.
fn machine_menu(window: &Window, reading: El, kit: &Kit, layer: &mut Vec<El>) -> El {
    let open = window.choosing_machine_at_the_landing();
    let trigger = reading.focusable(true).press_on_return().expanded(open);
    let menu = Menu::new("landing-machine-menu")
        .label(BEGIN_ON)
        .trigger(trigger)
        .open(open)
        .min_width(220.0)
        .on_close_tx(Window::dismiss_machine_choice);
    with_access_entries(window, with_machines(window, menu, kit))
        .build(kit, layer)
        .min_w(0.0)
        .shrink()
}

/// The key the Provisional Session's Prompt is drawn under: the one a Prompt admitted and not yet delivered has, so the
/// row stands as the Session arrives.
pub(crate) fn prompt_key(claim: &ProvisionalSession) -> String {
    UnitKey::Provisional(claim.prompt().id).to_string()
}

/// The Provisional Session keeps the Working Indicator in view above the composer. A refusal stays with the Prompt.
pub(crate) fn provisional(window: &Window, claim: &ProvisionalSession, kit: &Kit) -> El {
    let key = prompt_key(claim);
    let prompt = claim.prompt();
    let bubble = col().key(key.clone()).w_full().min_w(0.0).py(6.0).child(
        transcript::prompt_with_attachments(
            &key,
            &prompt.text,
            &TextBindings::from_prompt(prompt),
            &prompt.attachments,
            None,
            window.model.landing_origin(),
            kit,
            false,
            window,
        ),
    );
    // Only the Server knows when Working began, and it has not said: the indicator counts no time, and says only
    // that the reader's interrupt is held, where it is.
    let interrupting = window.model.interrupt_requested_said();
    let mut column = col().child(bubble);
    let indicator = match claim.state() {
        ClaimState::Refused { error } => {
            let retry = (!claim.is_forbidden()).then(|| {
                if window.model.landing_is_unreachable() {
                    Retry::Waiting
                } else {
                    Retry::Ready
                }
            });
            column = column.child(refused(error, retry, kit));
            None
        }
        ClaimState::WaitingForRemote {
            remote,
            auto_retried,
        } => {
            column = column.child(stopped_answering(
                remote,
                !*auto_retried || window.model.landing_is_unreachable(),
                kit,
            ));
            None
        }
        ClaimState::Claimed { .. } => window.model.working_indicator().map(|indicator| {
            transcript::working_indicator(&indicator, window.session_clock.now(), interrupting, kit)
        }),
    };
    col()
        .key("session")
        .grow(1.0)
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .child(
            transcript::foot::view(
                window,
                transcript::foot::PROVISIONAL,
                column,
                indicator,
                kit,
            )
            .preserve_focus_on_press(true)
            .on_press(|window: &mut Window| {
                window.leave_aside();
                window.composer.focused = true;
            }),
        )
        .child(composer::view(window, kit))
}

/// Whether the way to ask again for a refused Provisional Session can be pressed now.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Retry {
    Ready,
    /// Its Remote does not answer.
    Waiting,
}

/// The row a refused Provisional Session leaves where its Working Indicator was: why, and, where `retry` is offered,
/// how to retry and "Try again". None is where its Remote does not let this side begin one: its Prompt is the draft's
/// again, to send once it does.
fn refused(error: &str, retry: Option<Retry>, kit: &Kit) -> El {
    row()
        .key("provisional-refused")
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .center_y()
        .py(6.0)
        .child(icon(kit.glyph.circle_x, 16.0).color(kit.c.danger.icon))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(format!("Error: {}", creation_refused(error)))
                        .key("provisional-error")
                        .font(kit.ty.body)
                        .color(kit.c.text_base)
                        .selectable(true)
                        .wrap()
                        .min_w(0.0),
                )
                .children(retry.map(|_| {
                    text(RETRY_HINT)
                        .key("provisional-retry-hint")
                        .font(kit.ty.small)
                        .color(kit.c.text_muted)
                        .wrap()
                        .min_w(0.0)
                })),
        )
        .children(retry.map(|retry| {
            Button::new(TRY_AGAIN)
                .variant(ButtonVariant::Contrast)
                .disabled(retry == Retry::Waiting)
                .on_press(Window::try_again)
                .build(kit)
                .key("provisional-retry")
                // The composer stands beneath, and keeps the keys.
                .preserve_focus_on_press(true)
        }))
}

/// The row a Provisional Session caught by an Unreachable Remote leaves where its Working Indicator was:
/// `"<remote> stopped answering before this session began."` with `"Try again"` disabled while the Remote is
/// Unreachable or while the one automatic retry is owed.
fn stopped_answering(remote: &str, retry_disabled: bool, kit: &Kit) -> El {
    row()
        .key("provisional-refused")
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .center_y()
        .py(6.0)
        .child(icon(kit.glyph.circle_x, 16.0).color(kit.c.warning.icon))
        .child(
            col().grow(1.0).min_w(0.0).gap(2.0).child(
                text(creation_stopped_answering(remote))
                    .key("provisional-error")
                    .font(kit.ty.body)
                    .color(kit.c.text_base)
                    .selectable(true)
                    .wrap()
                    .min_w(0.0),
            ),
        )
        .child(
            Button::new(TRY_AGAIN)
                .variant(ButtonVariant::Contrast)
                .disabled(retry_disabled)
                .on_press(Window::try_again)
                .build(kit)
                .key("provisional-retry")
                .preserve_focus_on_press(true),
        )
}

/// The Session the Provisional Session claims, as the band and the Aside name it: drawn from the claim and where the
/// Landing stands, held nowhere.
pub(crate) fn claimed(window: &Window) -> Option<SessionSnapshot> {
    let landing = window.model.landing();
    window
        .model
        .provisional_snapshot(landing.workspace(), landing.execution_directory())
}

impl Window {
    /// "New session", from its chord or the Sidebar's affordance: the Landing as it was left, its draft included,
    /// whatever the main view held, a claim standing given up.
    pub(crate) fn new_session(&mut self) {
        self.close_metrics_quietly();
        self.close_issues_quietly();
        self.leave_aside();
        self.model.close_subagent_picker();
        let mut asks = self.let_go_of_resolutions(self.model.beginning_anew());
        let applied = self.apply(ClientEvent::Reader(ReaderAct::Command(
            SemanticSessionCommand::on_view(SemanticCommandId::SessionNew),
        )));
        asks.extend(owed::owed(applied));
        self.reply(asks);
        self.show_draft();
        self.composer.focused = true;
    }

    /// "Try again" on a refused Provisional Session's row: the refused Prompt asked for again, whatever the composer
    /// holds, which stays where it is.
    pub(crate) fn try_again(&mut self) {
        let landing = self.model.landing_place(self.landing_wait());
        self.apply_and_reply(ClientEvent::Reader(ReaderAct::RetryClaim { landing }));
        self.show_draft();
    }

    /// What the Landing waits on its Server to say before a Session may begin from it, where it waits: a Workspace
    /// chosen in a picker still resolving, or where the window opens. A Prompt written to an open Session waits on
    /// nothing of the Landing's.
    pub(crate) fn landing_wait(&self) -> Option<LandingWait<'_>> {
        if self.model.open().route().is_some() {
            return None;
        }
        if let Some(workspace) = self.resolution.resolving_workspace() {
            return Some(LandingWait::Chosen(workspace));
        }
        self.resolution
            .awaited_opening_place()
            .map(|_| LandingWait::Opening)
    }

    /// Drops every resolution `by` lets go of and returns the runtime asks to abort them.
    pub(crate) fn let_go_of_resolutions(&mut self, by: LettingGo) -> Vec<Ask> {
        self.resolution
            .let_go(by)
            .into_iter()
            .map(|surface| Ask::Runtime(RuntimeRequest::CancelWorkspaceResolution(surface)))
            .collect()
    }

    /// A run has attached: until its Server has answered where the Landing stands, it asks. A window that has yet to
    /// learn where it opens asks that, naming where the Landing stands meanwhile, its user's home, as the directory
    /// to open in where no Workspace worked in can be opened. One that opened before this run, whose last run ended
    /// with where its Landing stands unanswered, asks only that again: nothing but its opening moves the Landing to
    /// where work last was.
    pub(crate) fn resolve_landing(&mut self) -> Option<Ask> {
        if self.resolution.is_answered() || *self.model.landing_origin() != Origin::Local {
            return None;
        }
        if self.resolution.has_yet_to_open() {
            return Some(self.ask_where_it_opens());
        }
        Some(Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            origin: Origin::Local,
            surface: WorkspaceResolutionSurface::Landing,
            request_id: self.resolution.begin(WorkspaceResolutionSurface::Landing),
            request: self.model.landing().launch_request(),
        }))
    }

    fn ask_where_it_opens(&mut self) -> Ask {
        Ask::Runtime(RuntimeRequest::ResolveRecentWorkspace {
            request_id: self.resolution.begin_opening_place(),
            request: RecentWorkspaceRequest {
                fallback: self.model.landing().source_directory(),
            },
        })
    }

    /// Asks `origin`'s Server where the Landing stands there now that it has moved to it: this machine's says where the
    /// window opens, where it has yet to.
    pub(crate) fn resolve_landing_on(&mut self, origin: Origin) -> Ask {
        if origin == Origin::Local && self.resolution.has_yet_to_open() {
            return self.ask_where_it_opens();
        }
        let request = self.model.landing().current_request(&origin);
        Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            origin,
            surface: WorkspaceResolutionSurface::Landing,
            request_id: self.resolution.begin(WorkspaceResolutionSurface::Landing),
            request,
        })
    }

    /// Stands the Landing in `resolved` and updates the Sidebar's current Workspace to match.
    pub(crate) fn adopt_resolved_landing(&mut self, resolved: ResolvedWorkspace) {
        self.model.adopt_landing(resolved);
        let workspace = self.model.landing().workspace().clone();
        let origin = self.model.landing_origin().clone();
        self.model.sidebar_mut().adopt_workspace(origin, workspace);
    }

    /// Has this window's own Server remember the Workspace the Landing now stands in, where the reader chose it.
    pub(crate) fn remember_landed(&mut self, landed_by: LandedBy) -> Vec<Ask> {
        match landed_by {
            LandedBy::Choice => {
                owed::owed(self.apply(ClientEvent::Reader(ReaderAct::RememberLandingWorkspace)))
            }
            LandedBy::Beginning => Vec::new(),
        }
    }

    /// Stands the Landing in `resolved`, where its Server says the window opens, and has the Sidebar take that as
    /// where the window opened (see [`shaman_client_model::sidebar::SidebarListing::adopt_opening_workspace`]).
    fn adopt_opening_place(&mut self, resolved: ResolvedWorkspace) {
        self.model.adopt_landing(resolved);
        let workspace = self.model.landing().workspace().clone();
        let origin = self.model.landing_origin().clone();
        self.model
            .sidebar_mut()
            .adopt_opening_workspace(origin, workspace);
    }

    /// What a resolution of a Workspace came to, across every surface the desktop window asks for.
    pub(crate) fn take_resolution(
        &mut self,
        surface: WorkspaceResolutionSurface,
        request_id: u64,
        result: Result<ResolvedWorkspace, String>,
    ) -> Vec<Ask> {
        let opening_place = surface == WorkspaceResolutionSurface::Landing
            && self.resolution.awaited_opening_place() == Some(request_id);
        if !self.resolution.accept(surface, request_id) {
            return Vec::new();
        }
        if result.is_ok() && surface.chooses_where_to_begin() {
            self.resolution.landed();
        }
        match surface {
            WorkspaceResolutionSurface::Landing => match result {
                Ok(resolved) => {
                    self.resolution
                        .take_deferred_remote_landing(&self.model.landing_origin().clone());
                    if opening_place {
                        self.adopt_opening_place(resolved);
                    } else {
                        self.adopt_resolved_landing(resolved);
                    }
                }
                Err(error) => {
                    let origin = self.model.landing_origin().clone();
                    if !self.model.resolves_places_on(&origin) {
                        self.resolution.defer_remote_landing(origin);
                    } else {
                        self.model.say_at_landing(error);
                    }
                }
            },
            WorkspaceResolutionSurface::WorkspacePicker => {
                let chosen = self.resolution.take_chosen_workspace(request_id);
                match result {
                    Ok(resolved) => {
                        self.adopt_resolved_landing(resolved);
                        if let Some(chosen) = chosen {
                            return self.remember_landed(chosen.landed_by);
                        }
                    }
                    Err(error) => {
                        let name = chosen.map(|chosen| {
                            self.model
                                .checkouts_and_paths()
                                .workspace_name(self.model.landing_origin(), &chosen.workspace.path)
                        });
                        match name {
                            Some(name) => self.model.say_at_landing(format!(
                                "Could not open the {name} workspace: {error}"
                            )),
                            None => self.model.say_at_landing(error),
                        }
                    }
                }
            }
            WorkspaceResolutionSurface::WorktreeList => match result {
                Ok(resolved) => {
                    self.adopt_resolved_landing(resolved.clone());
                    self.model.worktree_picker_mut().load(resolved);
                }
                Err(error) => self.model.worktree_picker_mut().fail(error),
            },
            WorkspaceResolutionSurface::WorktreeSelection => match result {
                Ok(resolved) => {
                    self.model.landing_mut().forget_return();
                    self.adopt_resolved_landing(resolved);
                    // A Session opened meanwhile keeps the keys, and whatever is open over it.
                    if self.model.worktree_picker().open {
                        self.close_pickers_and_focus_composer();
                    }
                }
                Err(error) => self.model.worktree_picker_mut().fail(error),
            },
            WorkspaceResolutionSurface::Sidekick => match result {
                Ok(resolved) => {
                    self.adopt_resolved_landing(resolved);
                    self.show_draft();
                    self.composer.focused = true;
                    return self.remember_landed(LandedBy::Choice);
                }
                Err(error) => self.model.say(error),
            },
            WorkspaceResolutionSurface::MovePicker => {
                self.model.worktree_picker_mut().take_move_reading(result);
            }
            WorkspaceResolutionSurface::MoveWorkspace => match result {
                Ok(resolved) => return self.move_to_resolved_workspace(resolved),
                Err(error) => self.refuse_move_choice(error),
            },
        }
        Vec::new()
    }

    /// A Worktree prepared for the Prompt on its way, as its Server answered, which the model takes as the Landing's
    /// rules say.
    pub(crate) fn take_preparation(
        &mut self,
        attempt: PreparationAttempt,
        prompt_id: PromptId,
        result: PrepareCheckoutResult,
    ) -> Vec<Ask> {
        self.model
            .take_checkout_prepared(attempt, prompt_id, result)
            .map(owed::owed)
            .unwrap_or_default()
    }
}
