//! The Landing, where a Session begins, and the Provisional Session its first Prompt shows at once.
//!
//! **Where the Landing stands** is the model's ([`shaman_client_model::landing`]), as it is the TUI's: the Workspace,
//! the Execution Directory and whether it can be worked in, the Worktree it is in, and a pending Worktree intent, with
//! the rules that move it into a Worktree made for the Prompt and back once the claim is let go, as
//! `worktree.afterCreation` says. The window asks its Server where it stands as its first run attaches, from its user's
//! home ([`Resolution`]), and hands the model the answer.
//!
//! **The Landing** stands the composer in the middle of the main view, [`WIDTH`] wide, the same box as at a Session's
//! foot, with the readings the model gives in one line beneath it: the Remote where the Outlook is turned toward one,
//! the Workspace by its presented root, the Worktree's Checkout State as a Sidebar row draws it, the subdirectory while
//! it stands in one, and a pending Worktree intent. It has no banner and reads no `appearance.landingPage`, which is the
//! TUI's alone. Which reading opens which picker is the pickers' own issue; here none takes a press.
//!
//! **The Provisional Session** stands in the main view from the first Prompt until the Server answers: the Prompt a
//! bubble at the right of the column, as a Session's own Prompt is, and after it the Working Indicator with no elapsed
//! time, saying "Creating worktree" while one is made, and "interrupting…" once the reader's interrupt is held for the
//! Session. A refusal leaves a row in the indicator's place, whose "Try again" asks again with the refused Prompt
//! whatever the composer holds; the composer's button reads the same while nothing is typed (the model's
//! [`ComposerAct::Retry`]). The composer stands at the column's foot, its button Stop while the claim is on its way.
//! When the Server answers, the Session takes the view's place, its Prompt where the claim's stood.
//!
//! [`ComposerAct::Retry`]: shaman_client_model::keys::ComposerAct::Retry

use rune::{El, ScrollSpec, col, icon, row, text};
use rune_kit::{Button, ButtonVariant, Kit, Spinner};
use shaman_client_model::checkouts_and_paths::{CheckoutStateForm, CheckoutStateLabel};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::entrance::{ClientEvent, ReaderAct, SemanticSessionCommand};
use shaman_client_model::landing::LandingReading;
use shaman_client_model::submission::{
    ClaimState, PreparationAttempt, ProvisionalSession, creation_refused,
};
use shaman_client_model::transcript::UnitKey;
use shaman_client_model::workspaces::WorkspaceResolutionSurface;
use shaman_client_runtime::{RuntimeRequest, owed};
use shaman_protocol::{
    Outlook, PrepareCheckoutResult, PromptId, ResolvedWorkspace, SessionSnapshot,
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

/// The window's asking its Server where its Landing stands: how many times it has asked, which numbers the next, and
/// the answer it awaits.
#[derive(Clone, Debug, Default)]
pub(crate) struct Resolution {
    asked: u64,
    awaiting: Option<u64>,
}

impl Resolution {
    /// Whether the window has ever asked.
    pub(crate) fn has_asked(&self) -> bool {
        self.asked > 0
    }

    /// Whether its Server has answered what it last asked.
    #[cfg(test)]
    pub(crate) fn is_answered(&self) -> bool {
        self.has_asked() && self.awaiting.is_none()
    }

    /// Numbers a new ask, the one awaited.
    fn ask(&mut self) -> u64 {
        self.asked += 1;
        self.awaiting = Some(self.asked);
        self.asked
    }

    /// Whether the answer numbered `request_id` is the one awaited, which it no longer is once answered.
    fn answers(&mut self, request_id: u64) -> bool {
        if self.awaiting == Some(request_id) {
            self.awaiting = None;
            return true;
        }
        false
    }
}

/// One reading of the line beneath the Landing's composer, keyed, with the glyph it leads with: the model's reading
/// in the window's hand.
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

    /// The model's `reading`, as the window draws it.
    fn of(reading: LandingReading<'_>) -> Reading {
        match reading {
            LandingReading::Remote(remote) => {
                Reading::new("reading-remote", Some(shaman_icons::MONITOR), remote)
            }
            LandingReading::Workspace { workspace, label } => Reading::new(
                "reading-workspace",
                Some(
                    workspace
                        .icon
                        .as_deref()
                        .and_then(shaman_icons::glyph)
                        .unwrap_or(shaman_icons::FOLDER),
                ),
                label,
            ),
            LandingReading::Resolving => Reading::new("reading-resolving", None, ""),
            LandingReading::Unavailable => Reading::new("reading-unavailable", None, UNAVAILABLE),
            LandingReading::Checkout(reading) => Reading::new(
                "reading-checkout",
                reading.glyph(),
                CheckoutStateLabel::spell(reading, CheckoutStateForm::Standing).text(),
            ),
            LandingReading::Subdirectory(path) => {
                Reading::new("reading-subdirectory", Some(shaman_icons::FOLDER), path)
            }
            LandingReading::WorktreeIntent => Reading::new(
                "reading-worktree-intent",
                Some(shaman_icons::WORKTREE),
                NEW_WORKTREE_ON_SUBMIT,
            ),
            LandingReading::ChooseWorkingCopy => {
                Reading::new("reading-choose-working-copy", None, CHOOSE_WORKING_COPY)
            }
        }
    }
}

/// The readings beneath the Landing's composer, as the model reads them: no Workspace is chosen in a picker here, so
/// none is resolving.
pub(crate) fn readings(window: &Window) -> Vec<Reading> {
    window
        .model
        .landing_readings(None)
        .into_iter()
        .map(Reading::of)
        .collect()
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
    // Only the Server knows when Working began, and it has not said: the indicator counts no time, and says only
    // that the reader's interrupt is held, where it is.
    let interrupting = window.model.interrupt_requested_said();
    let tail = match claim.state() {
        ClaimState::Refused { error } => refused(error, kit),
        ClaimState::Claimed { .. } => window
            .model
            .working_indicator()
            .map(|indicator| {
                transcript::working_indicator(
                    &indicator,
                    window.session_clock.now(),
                    interrupting,
                    kit,
                )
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
    let landing = window.model.landing();
    window
        .model
        .provisional_snapshot(landing.workspace(), landing.execution_directory())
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

    /// "Try again" on a refused Provisional Session's row: the refused Prompt asked for again, whatever the composer
    /// holds, which stays where it is.
    pub(crate) fn try_again(&mut self) {
        let landing = self.model.landing_place(None);
        self.apply_and_reply(ClientEvent::Reader(ReaderAct::RetryClaim { landing }));
        self.show_draft();
    }

    /// The window's first run has attached: it asks its Server where its Landing stands, once.
    pub(crate) fn resolve_landing(&mut self) -> Option<Ask> {
        if self.resolution.has_asked() || *self.model.outlook() != Outlook::Local {
            return None;
        }
        Some(Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            outlook: Outlook::Local,
            surface: WorkspaceResolutionSurface::Outlook,
            request_id: self.resolution.ask(),
            request: self.model.landing().launch_request(),
        }))
    }

    /// What a resolution of where the Landing stands came to, where it is the one the window awaits: the Landing
    /// stands there, as the reader choosing it would, or the composer line says why it could not.
    pub(crate) fn take_resolution(
        &mut self,
        request_id: u64,
        result: Result<ResolvedWorkspace, String>,
    ) {
        if !self.resolution.answers(request_id) {
            return;
        }
        match result {
            Ok(resolved) => {
                self.model.adopt_landing(resolved);
                let workspace = self.model.landing().workspace().clone();
                self.model.sidebar_mut().adopt_workspace(workspace);
            }
            Err(error) => self.model.say(error),
        }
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
