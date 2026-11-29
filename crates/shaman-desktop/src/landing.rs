//! The Landing, where a Session begins, and the Provisional Session its first Prompt shows at once.
//!
//! **Where the Landing stands** is the window's own, as it is the TUI's (`LandingPlace` says why the model is handed
//! it): the Workspace, the Execution Directory and whether it can be worked in, the Worktree it is in with the reading
//! its resolution carried, and a pending Worktree intent. The window asks its Server where it stands as its first run
//! attaches, from its user's home, and takes the answer whole ([`Landing::adopt`]). A Worktree made for the Prompt
//! moves the Landing into it while the claim stands, and once the claim is let go of the Landing goes back where it
//! stood unless `worktree.afterCreation` says to stay, as the TUI reads it ([`Landing::let_go`]).
//!
//! **The Landing** stands the composer in the middle of the main view, [`WIDTH`] wide, the same box as at a Session's
//! foot, with the readings in one line beneath it in the TUI's order: the Remote where the Outlook is turned toward
//! one, the Workspace, the Worktree's Checkout State as a Sidebar row draws it, the subdirectory while it stands in
//! one, and a pending Worktree intent. It has no banner and reads no `appearance.landingPage`, which is the TUI's
//! alone. Which reading opens which picker is the pickers' own issue; here none takes a press.
//!
//! **The Provisional Session** stands in the main view from the first Prompt until the Server answers: the Prompt a
//! bubble at the right of the column, as a Session's own Prompt is, and after it the Working Indicator with no elapsed
//! time, saying "Creating worktree" while one is made. A refusal leaves a row in the indicator's place, with "Try
//! again" on it; the composer's button reads the same while nothing is typed (the model's [`ComposerAct::Retry`]).
//! The composer stands at the column's foot, its button Stop while the claim is on its way. When the Server answers,
//! the Session takes the view's place, its Prompt where the claim's stood.
//!
//! [`ComposerAct::Retry`]: shaman_client_model::keys::ComposerAct::Retry

use std::path::PathBuf;

use rune::{El, ScrollSpec, col, icon, row, text};
use rune_kit::{Button, ButtonVariant, Kit};
use shaman_client_model::checkouts_and_paths::{
    CheckoutStateForm, CheckoutStateLabel, CheckoutStateReading,
};
use shaman_client_model::entrance::{ClientEvent, ReaderAct, SemanticSessionCommand};
use shaman_client_model::submission::{
    ClaimState, LandingPlace, ProvisionalSession, ProvisionalSessionPhase, creation_refused,
};
use shaman_client_model::workspaces::WorkspaceResolutionSurface;
use shaman_client_model::{commands::SemanticCommandId, transcript::UnitKey};
use shaman_client_runtime::{RuntimeRequest, owed};
use shaman_protocol::{
    AfterWorktreeCreation, CheckoutAssociation, CheckoutSummary, ExecutionDirectoryStatus, Outlook,
    PrepareCheckoutRequest, PromptDelivery, ResolveWorkspaceRequest, ResolvedWorkspace,
    SessionSnapshot, Workspace,
};

use crate::run::Ask;
use crate::window::Window;
use crate::{composer, icons, transcript};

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

/// What stands between the Remote the Outlook is turned toward and the Workspace.
pub(crate) const REMOTE_SEPARATOR: &str = "›";

/// What the place a Provisional Session claims says while the Worktree it begins in is still being made.
pub(crate) const NEW_WORKTREE: &str = "new worktree";

/// What asks again for the Session a refused Prompt asked for.
pub(crate) const TRY_AGAIN: &str = "Try again";

/// What a refused Provisional Session says after its reason, of how to retry.
pub(crate) const RETRY_HINT: &str =
    "Try again sends the same prompt, or write a new one to send in its place";

/// How far the Provisional Session's column stands from the pane's sides, in points: as far as a Transcript's.
const INSET: f32 = 20.0;

/// How far the Landing's column stands at least from the pane's sides, in points: little enough that the composer
/// stands its whole [`WIDTH`] in the main view a window has at the size it opens at beside both panes.
const SIDES: f32 = 6.0;

/// Where a Landing stands, enough to stand it there again.
#[derive(Clone, Debug)]
pub(crate) struct Place {
    /// The Workspace a Session begun here works in.
    pub(crate) workspace: Workspace,
    /// The Execution Directory it begins in, where the Landing names one.
    pub(crate) execution_directory: Option<PathBuf>,
    /// Whether that directory can be worked in, as its Server last said.
    pub(crate) execution_status: ExecutionDirectoryStatus,
    /// The Worktree the directory is in, as its Server named it, and the reading the Server's answer carried for it,
    /// which stands until the Server's catalog reads it live.
    pub(crate) checkout: Option<CheckoutAssociation>,
    pub(crate) reading: Option<CheckoutSummary>,
}

impl Place {
    /// A directory of `path`, not yet resolved by any Server.
    fn directory(path: PathBuf) -> Place {
        Place::of(ResolvedWorkspace::directory(path))
    }

    /// Where `resolved` says the Landing stands.
    fn of(resolved: ResolvedWorkspace) -> Place {
        let reading = resolved.checkout.as_ref().and_then(|checkout| {
            resolved
                .checkouts
                .iter()
                .find(|reading| reading.association.id == checkout.id)
                .cloned()
        });
        Place {
            workspace: resolved.workspace,
            execution_directory: resolved.execution_directory.map(|directory| directory.path),
            execution_status: resolved.execution_status,
            checkout: resolved.checkout,
            reading,
        }
    }
}

/// Where the Landing stood before it moved into a Worktree made for the claim standing, on the Outlook it stood on.
#[derive(Clone, Debug)]
struct Stood {
    outlook: Outlook,
    place: Place,
}

/// Where the window's Landing stands, and what it waits on its Server for.
#[derive(Clone, Debug)]
pub(crate) struct Landing {
    /// Where it stands.
    pub(crate) place: Place,
    /// The Worktree it intends a Session to begin in, where it intends one.
    pub(crate) new_worktree: Option<PrepareCheckoutRequest>,
    /// Where it returns once the claim it moved for is let go of.
    returns: Option<Stood>,
    /// The resolution of where it stands its Server owes it, by its number.
    awaiting: Option<u64>,
    /// How many resolutions it has asked for, which numbers the next.
    asked: u64,
}

impl Landing {
    /// A Landing standing in `home`, the window's user's, which no Server has resolved.
    pub(crate) fn at(home: PathBuf) -> Landing {
        Landing {
            place: Place::directory(home),
            new_worktree: None,
            returns: None,
            awaiting: None,
            asked: 0,
        }
    }

    /// Where it stands, as the model is handed it for a Prompt submitted from it.
    pub(crate) fn place(&self) -> LandingPlace {
        LandingPlace {
            execution_directory: self.place.execution_directory.clone(),
            execution_status: self.place.execution_status.clone(),
            new_worktree: self.new_worktree.clone(),
            resolving: None,
        }
    }

    /// Whether it has ever asked its Server where it stands.
    pub(crate) fn has_asked(&self) -> bool {
        self.asked > 0
    }

    /// Whether its Server has answered where it stands, as last asked.
    #[cfg(test)]
    pub(crate) fn is_resolved(&self) -> bool {
        self.has_asked() && self.awaiting.is_none()
    }

    /// Asks `outlook`'s Server where the directory the Landing stands in is: its Workspace, its Worktree and what that
    /// Worktree stands on.
    pub(crate) fn resolve(&mut self, outlook: Outlook) -> Ask {
        self.asked += 1;
        self.awaiting = Some(self.asked);
        Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            outlook,
            surface: WorkspaceResolutionSurface::Outlook,
            request_id: self.asked,
            request: ResolveWorkspaceRequest {
                checkout_id: None,
                remembered_execution_directory: None,
                workspace_id: None,
                base: None,
                path: self
                    .place
                    .execution_directory
                    .clone()
                    .unwrap_or_else(|| self.place.workspace.path.clone()),
            },
        })
    }

    /// Whether the resolution numbered `request_id` is the one the Landing awaits, which it no longer awaits once
    /// answered.
    pub(crate) fn answers(&mut self, request_id: u64) -> bool {
        if self.awaiting == Some(request_id) {
            self.awaiting = None;
            return true;
        }
        false
    }

    /// Takes `resolved` as where the Landing stands. A Worktree intent made elsewhere has nothing left to say there.
    pub(crate) fn adopt(&mut self, resolved: ResolvedWorkspace) {
        let place = Place::of(resolved);
        if place.workspace.id != self.place.workspace.id
            || place.execution_directory != self.place.execution_directory
        {
            self.new_worktree = None;
        }
        self.place = place;
    }

    /// Moves into the Worktree made for the claim standing, where `claimed`, remembering where it stood on `outlook`
    /// to return to; or, the claim given up, only where the Landing `stays` in new Worktrees.
    pub(crate) fn move_into(
        &mut self,
        outlook: &Outlook,
        location: ResolvedWorkspace,
        claimed: bool,
        stays: bool,
    ) {
        if claimed && self.returns.is_none() {
            self.returns = Some(Stood {
                outlook: outlook.clone(),
                place: self.place.clone(),
            });
        }
        if claimed || stays {
            self.place = Place::of(location);
        }
    }

    /// The claim the Landing moved for let go of, however it ended: it goes back where it stood, unless the Landing
    /// stays in new Worktrees, or the Outlook has turned since.
    pub(crate) fn let_go(&mut self, outlook: &Outlook, after_creation: AfterWorktreeCreation) {
        let Some(stood) = self.returns.take() else {
            return;
        };
        if after_creation == AfterWorktreeCreation::Stay || stood.outlook != *outlook {
            return;
        }
        self.place = stood.place;
    }
}

/// One reading of the line beneath the Landing's composer, keyed, with the glyph it leads with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Reading {
    pub(crate) key: &'static str,
    pub(crate) glyph: Option<char>,
    pub(crate) text: String,
}

impl Reading {
    fn new(key: &'static str, glyph: Option<char>, text: impl Into<String>) -> Reading {
        Reading {
            key,
            glyph,
            text: text.into(),
        }
    }
}

/// The readings beneath the Landing's composer, in the order the TUI sets them: the Remote, where the Outlook is
/// turned toward one; the Workspace; `unavailable` where its directory cannot be worked in; the Worktree's Checkout
/// State, where it has one; the subdirectory while it stands in one; and a pending Worktree intent, or, with nowhere to
/// begin, the way to choose a working copy.
pub(crate) fn readings(window: &Window) -> Vec<Reading> {
    let model = &window.model;
    let outlook = model.outlook();
    let landing = &window.landing;
    let place = &landing.place;
    let known = model.checkouts_and_paths();
    let mut readings = Vec::new();
    if let Some(remote) = outlook.remote_name() {
        readings.push(Reading::new(
            "reading-remote",
            Some(shaman_icons::MONITOR),
            remote,
        ));
    }
    readings.push(Reading::new(
        "reading-workspace",
        Some(
            place
                .workspace
                .icon
                .as_deref()
                .and_then(shaman_icons::glyph)
                .unwrap_or(shaman_icons::FOLDER),
        ),
        known.workspace_name(outlook, &place.workspace.path),
    ));
    let intent = || {
        Reading::new(
            "reading-worktree-intent",
            Some(shaman_icons::WORKTREE),
            NEW_WORKTREE_ON_SUBMIT,
        )
    };
    let Some(directory) = &place.execution_directory else {
        readings.push(match landing.new_worktree {
            Some(_) => intent(),
            None => Reading::new("reading-choose-working-copy", None, CHOOSE_WORKING_COPY),
        });
        return readings;
    };
    if matches!(
        place.execution_status,
        ExecutionDirectoryStatus::Unavailable { .. }
    ) {
        readings.push(Reading::new("reading-unavailable", None, UNAVAILABLE));
    }
    // What the next Session would begin on, as a Sidebar row says it, and live: the catalog's reading stands in front
    // of the one the resolution carried.
    let checkout = place.checkout.as_ref().and_then(|association| {
        known
            .checkout_state(outlook, &association.id)
            .or(place.reading.as_ref())
    });
    if let Some(reading) = checkout.and_then(CheckoutStateReading::of) {
        readings.push(Reading::new(
            "reading-checkout",
            reading.glyph(),
            CheckoutStateLabel::spell(reading, CheckoutStateForm::Standing).text(),
        ));
    }
    if let Some(subdirectory) = place.checkout.as_ref().and_then(|association| {
        known
            .paths_for(outlook)?
            .subdirectory(directory, &association.root)
    }) {
        readings.push(Reading::new(
            "reading-subdirectory",
            Some(shaman_icons::FOLDER),
            subdirectory,
        ));
    }
    // A pending intent is said only where there is a Repository to make it in, and only until it has been carried
    // out: a Worktree already made is said by the Checkout State before it.
    if landing.new_worktree.is_some()
        && place.workspace.repository.is_some()
        && !model.intent_already_prepared(Some(directory))
    {
        readings.push(intent());
    }
    readings
}

/// The Landing: the composer in the middle of the main view, the readings in one line beneath it.
pub(crate) fn view(window: &Window, kit: &Kit) -> El {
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
                .child(composer::composer(window, kit))
                .child(readings_line(window, kit)),
        )
}

/// The readings, one line beneath the composer, each led by its glyph and parted from the next by a dot.
fn readings_line(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let mut line = row()
        .key("landing-readings")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .px(4.0)
        .center_y();
    for (at, reading) in readings(window).into_iter().enumerate() {
        if at > 0 {
            let separator = if reading.key == "reading-workspace" {
                REMOTE_SEPARATOR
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
        let mut item = row()
            .key(reading.key)
            .gap(4.0)
            .center_y()
            .min_w(0.0)
            .shrink()
            .role("group")
            .label(reading.text.clone());
        if let Some(glyph) = reading.glyph {
            item = item.child(icons::glyph(glyph, 13.0, c.icon_muted).a11y_hidden());
        }
        line = line.child(
            item.child(
                text(reading.text)
                    .key(format!("{}-text", reading.key))
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .truncate()
                    .min_w(0.0),
            ),
        );
    }
    line
}

/// The key the Provisional Session's Prompt is drawn under: the one a Prompt admitted and not yet delivered has, so the
/// row stands as the Session arrives.
pub(crate) fn prompt_key(claim: &ProvisionalSession) -> String {
    UnitKey::Provisional(claim.prompt().id).to_string()
}

/// The Provisional Session: its Prompt a bubble, the Working Indicator after it or the refusal in its place, and the
/// composer at the column's foot.
pub(crate) fn provisional(window: &Window, claim: &ProvisionalSession, kit: &Kit) -> El {
    let key = prompt_key(claim);
    let prompt = claim.prompt();
    let bubble = col()
        .key(key.clone())
        .w_full()
        .min_w(0.0)
        .py(6.0)
        .child(transcript::prompt(
            &key,
            &prompt.text,
            prompt.attachments.len(),
            kit,
            false,
        ));
    let tail = match claim.state() {
        ClaimState::Refused { error } => refused(error, kit),
        ClaimState::Claimed { .. } => window
            .model
            .working_indicator()
            .map(|indicator| {
                // Only the Server knows when Working began, and it has not said.
                transcript::working_indicator(&indicator, window.session_clock.now(), kit)
            })
            .unwrap_or_else(rune::el),
    };
    let column = col()
        .key("provisional-rows")
        .w_full()
        .max_w(transcript::COLUMN)
        .min_w(0.0)
        .child(bubble)
        .child(tail);
    col()
        .key("session")
        .grow(1.0)
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .child(
            col()
                .key("provisional")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .px(INSET)
                .items_center()
                .scroll(ScrollSpec::stick_bottom())
                .preserve_focus_on_press(true)
                .on_press(|window: &mut Window| window.composer.focused = true)
                .child(column),
        )
        .child(composer::view(window, kit))
}

/// The row a refused Provisional Session leaves where its Working Indicator was: why, how to retry, and "Try again".
fn refused(error: &str, kit: &Kit) -> El {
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
                .child(
                    text(RETRY_HINT)
                        .key("provisional-retry-hint")
                        .font(kit.ty.small)
                        .color(kit.c.text_muted)
                        .wrap()
                        .min_w(0.0),
                ),
        )
        .child(
            Button::new(TRY_AGAIN)
                .variant(ButtonVariant::Contrast)
                .on_press(Window::try_again)
                .build(kit)
                .key("provisional-retry")
                // The composer stands beneath, and keeps the keys.
                .preserve_focus_on_press(true),
        )
}

/// The Session the Provisional Session claims, as the band and the Aside name it: drawn from the claim and where the
/// Landing stands, held nowhere.
pub(crate) fn claimed(window: &Window) -> Option<SessionSnapshot> {
    let place = &window.landing.place;
    window
        .model
        .provisional_snapshot(&place.workspace, place.execution_directory.as_deref())
}

/// Whether the Worktree the claim standing begins in is still being made: its place is a new Worktree until it is.
pub(crate) fn making_worktree(window: &Window) -> bool {
    window.model.provisional().is_some_and(|claim| {
        claim.phase() == ProvisionalSessionPhase::PreparingWorktree
            && matches!(claim.state(), ClaimState::Claimed { .. })
    })
}

impl Window {
    /// "New session", from its chord or the Sidebar's affordance: the Landing, with a cleared composer, whatever the
    /// main view held, a claim standing given up.
    pub(crate) fn new_session(&mut self) {
        self.apply_and_reply(ClientEvent::Reader(ReaderAct::Command(
            SemanticSessionCommand::on_view(SemanticCommandId::SessionNew),
        )));
        self.show_draft();
        self.composer.focused = true;
    }

    /// "Try again" on a refused Provisional Session: the same Prompt asked for again where nothing is typed, and what
    /// is typed in its place otherwise, as Return asks.
    pub(crate) fn try_again(&mut self) {
        self.submit(PromptDelivery::Steer);
    }

    /// The window's first run has attached: it asks its Server where its Landing stands, once.
    pub(crate) fn resolve_landing(&mut self) -> Option<Ask> {
        if self.landing.has_asked() || *self.model.outlook() != Outlook::Local {
            return None;
        }
        Some(self.landing.resolve(Outlook::Local))
    }

    /// What a resolution of where the Landing stands came to, where it is the one the Landing awaits.
    pub(crate) fn take_resolution(
        &mut self,
        request_id: u64,
        result: Result<ResolvedWorkspace, String>,
    ) {
        if !self.landing.answers(request_id) {
            return;
        }
        match result {
            Ok(resolved) => {
                self.model
                    .sidebar_mut()
                    .adopt_workspace(resolved.workspace.clone());
                self.landing.adopt(resolved);
            }
            Err(error) => self.model.say(error),
        }
    }

    /// A Worktree prepared for the Prompt on its way, as its Server answered: the Landing moves into it while the claim
    /// stands, and the model asks for the Session there, or the claim is refused with the Server's reason.
    pub(crate) fn take_preparation(
        &mut self,
        attempt: shaman_client_model::submission::PreparationAttempt,
        prompt_id: shaman_protocol::PromptId,
        result: shaman_protocol::PrepareCheckoutResult,
    ) -> Vec<Ask> {
        if !self.model.awaits_preparation(attempt, prompt_id)
            || self
                .landing
                .new_worktree
                .as_ref()
                .is_none_or(|intent| intent.id != result.preparation.id)
        {
            return Vec::new();
        }
        if let Some(location) = result.location {
            let claimed = self.model.provisional().is_some();
            let stays =
                self.model.settings().worktree.after_creation == AfterWorktreeCreation::Stay;
            let outlook = self.model.outlook().clone();
            let intent = self.landing.new_worktree.take();
            self.landing.move_into(&outlook, location, claimed, stays);
            self.landing.new_worktree = intent;
        }
        if result.preparation.checkout_created
            && let Some(intent) = &mut self.landing.new_worktree
        {
            intent.source = result.preparation.destination.clone();
        }
        let applied = self.apply(ClientEvent::CheckoutPrepared {
            attempt,
            prompt_id,
            prepared: shaman_client_model::submission::Prepared {
                id: result.preparation.id,
                destination: result.preparation.destination,
                ready: result.preparation.ready,
            },
            error: result.error,
        });
        owed::owed(applied)
    }
}
