//! The desktop app's software update (the update prototype's "Hybrid C+B", ADR-0099 / ADR-0100): a quiet pill in the
//! band beside the Command Palette's button, the popover it drops without a scrim, the split sheet the release notes
//! open into, the confirmation an apply is asked through, the overlay it is watched through until the app quits for
//! the new build or reconnects to the old one, and the rollback Notice a failed apply leaves.
//!
//! How the updater stands, and every word a Client reads of it that is not the app's own, is the shared model's
//! ([`shaman_client_model::update`]), the TUI's too. What the window asks of this machine's Server for it is the
//! model's asks, which ride on every reply the window makes ([`Window::update_asks`]) and which the shared runtime
//! carries out — on macOS spawning the apply helper itself, so it carries the app's signature for App Management
//! (`run::run`).
//!
//! Once this machine's Server answers as the build an apply moved to, the window quits through the Quit path so the
//! helper can open the new build in its place ([`Window::hand_over_to_update`]); should it still be open a while
//! later, it says so and offers "Quit". A rollback ends the overlay as the old Server answers again, and the Notice
//! the Server gives this window of it stands in the notice strip with "Show log".

use rune::{Key, KeyEvent, Mods, Tx};
use shaman_client_model::update::{UpdateAnswer, UpdateHandoff, UpdateHeard, UpdateIndicator};
use shaman_protocol::update::UpdateState;

use crate::run::Ask;
use crate::whole_window::ServerStanding;
use crate::window::Window;

mod applying;
pub(crate) mod band;
pub(crate) mod card;
mod confirm;
mod parts;
mod sheet;
#[cfg(test)]
mod tests;

pub(crate) use applying::view as applying_view;
pub(crate) use confirm::view as confirm_view;
pub(crate) use sheet::view as sheet_view;

/// What the window says once Shaman was updated under it and it is still open a while after quitting for the new
/// build.
pub(crate) const UPDATED: &str = "Shaman was updated. Quit and open it again.";

/// Which of the software update's surfaces stands over the window.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Surface {
    #[default]
    Closed,
    /// The popover beneath the band's pill.
    Popover,
    /// The split sheet: the release notes beside what may be done.
    Sheet,
    /// The confirmation an apply is asked through.
    Confirming,
}

/// Shaman updated under the window, which quit for the new build.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Handover {
    /// The version the window quit for, as the apply named it when it was handed over: the apply itself is let go of
    /// once the new build's updater says how it stands.
    pub(crate) target: String,
    /// When, on the frame clock, the window quit; none until the next frame stamps it.
    pub(crate) since: Option<f64>,
    /// Whether the window is still open past [`crate::whole_window::Timings::update_quit_fallback`], so it says
    /// [`UPDATED`] and offers "Quit".
    pub(crate) still_open: bool,
}

/// What the window holds of the software update beside what the model holds.
#[derive(Clone, Debug, Default)]
pub(crate) struct UpdateView {
    pub(crate) surface: Surface,
    /// Whether the manual upgrade command was copied since the surface opened.
    pub(crate) copied: bool,
    /// Where the band's pill was last laid out, `[x, y, width, height]`, which the popover drops beneath.
    pub(crate) pill: Option<[f32; 4]>,
    /// Set once Shaman was updated under the window.
    pub(crate) handover: Option<Handover>,
}

impl UpdateView {
    /// Whether any of the software update's surfaces stands over the window.
    pub(crate) fn is_open(&self) -> bool {
        self.surface != Surface::Closed
    }
}

impl Window {
    /// What the model asks of this machine's Server's updater now, each once, for the run to carry out. A rollback's
    /// Notice is claimed only while the window can show it, attached to its Server's panes.
    pub(crate) fn update_asks(&mut self) -> Vec<Ask> {
        let presentable = matches!(self.server, ServerStanding::Attached);
        shaman_client_runtime::owed::update_asks(&mut self.model, presentable)
    }

    /// Takes what one of the model's asks of the updater came to: an apply refused stands the sheet again, saying
    /// why. A rollback the Server gave this window the Notice of is the model's to raise, with its log. A journal
    /// read only once this machine's Server answered as the apply's new build answers the handoff to follow.
    pub(crate) fn take_update_answer(&mut self, answer: UpdateAnswer) -> Option<UpdateHandoff> {
        match self.model.hear_update_answer(answer) {
            UpdateHeard::ApplyRefused(_) => self.open_update_sheet(),
            UpdateHeard::HandedOver(handoff) => return Some(handoff),
            UpdateHeard::Nothing | UpdateHeard::RolledBack(_) => {}
        }
        None
    }

    /// Whether the applying overlay stands over the window: Shaman updated under the window, whatever the window
    /// stands in, or, attached, an apply watched whose helper has not been seen to go.
    pub(crate) fn applying_overlay_open(&self) -> bool {
        self.update.handover.is_some()
            || (matches!(self.server, ServerStanding::Attached)
                && self.model.update().applying_overlay().is_some())
    }

    /// Whether the window may open a software update surface: attached, with nothing modal over it.
    fn may_open_update(&self) -> bool {
        matches!(self.server, ServerStanding::Attached)
            && !self.applying_overlay_open()
            && !self.reconnect_overlay_open()
            && !self.restart_dialog_open()
    }

    /// Opens a surface of the software update, reading what it shows.
    fn stand_update(&mut self, surface: Surface) {
        if !self.may_open_update() {
            return;
        }
        self.composer.focused = false;
        self.sidebar.search.focused = false;
        self.update.surface = surface;
        self.update.copied = false;
        if self.model.update().snapshot().is_none() {
            self.model.update_mut().server_answered();
        }
        self.model.update_mut().want_release_notes();
        self.reply(Vec::new());
    }

    /// The band's pill pressed: drops its popover, or takes it away.
    pub(crate) fn toggle_update_popover(&mut self) {
        if self.update.surface == Surface::Popover {
            self.close_update_surface();
        } else {
            self.stand_update(Surface::Popover);
        }
    }

    /// Opens the split sheet, as "View full release notes →", Settings' "Review" and "Software update…" do.
    pub(crate) fn open_update_sheet(&mut self) {
        if !self.may_open_update() {
            return;
        }
        if self.settings.is_open() {
            self.model.identity_step = Default::default();
            self.settings.close();
        }
        if self.model.command_palette().is_open() {
            self.close_palette_quietly();
        }
        self.stand_update(Surface::Sheet);
    }

    /// Takes away whichever surface of the software update stands, the keys going back to the composer.
    pub(crate) fn close_update_surface(&mut self) {
        if self.update.surface == Surface::Closed {
            return;
        }
        self.update.surface = Surface::Closed;
        self.synced_surface = None;
        if !self.overlay_open() {
            self.composer.focused = true;
        }
    }

    /// Opens the confirmation over whichever surface asked for it, where the staged update may be applied, reading
    /// which Sessions are working on this machine.
    pub(crate) fn open_update_confirm(&mut self) {
        if !self.model.update().can_apply() || !self.may_open_update() {
            return;
        }
        self.update.surface = Surface::Confirming;
        self.model.update_mut().read_local_work();
        self.reply(Vec::new());
    }

    /// Confirms the apply: the window watches it from now, behind the applying overlay.
    pub(crate) fn confirm_update_apply(&mut self) {
        if self.update.surface != Surface::Confirming {
            return;
        }
        if self.model.update_mut().ask_apply() {
            self.update.surface = Surface::Closed;
            self.synced_surface = None;
            self.reply(Vec::new());
        }
    }

    /// Snoozes the release the updater stands at: the pill stays away until a newer one.
    pub(crate) fn snooze_update(&mut self) {
        if self.model.update_mut().ask_snooze() {
            self.close_update_surface();
            self.reply(Vec::new());
        }
    }

    /// Downloads and stages the release the updater stands at.
    pub(crate) fn stage_update(&mut self) {
        if self.model.update_mut().ask_stage() {
            self.reply(Vec::new());
        }
    }

    /// Asks GitHub Releases for a newer Shaman now.
    pub(crate) fn check_for_update(&mut self) {
        if self.model.update_mut().ask_check() {
            self.reply(Vec::new());
        }
    }

    /// Tries what failed again: a download downloaded again, a check checked again.
    pub(crate) fn retry_update(&mut self) {
        if self.model.update_mut().ask_retry() {
            self.reply(Vec::new());
        }
    }

    /// Copies the command that upgrades this install by hand.
    pub(crate) fn copy_update_command(&mut self, tx: &mut Tx) {
        let Some(command) = self
            .model
            .update()
            .manual_guidance()
            .and_then(|guidance| guidance.suggested_command.clone())
        else {
            return;
        };
        self.services.clipboard.copy(tx, command);
        self.update.copied = true;
    }

    /// Opens the release on GitHub in the system's browser.
    pub(crate) fn open_update_release_page(&mut self, tx: &mut Tx) {
        let url = match self.model.update().release_notes() {
            Some(shaman_client_model::update::ReleaseNotesReading::Read(notes)) => {
                Some(notes.release_url.clone())
            }
            _ => self
                .model
                .update()
                .release()
                .map(|release| release.release_url.clone()),
        };
        if let Some(url) = url {
            self.services.links.open(tx, &url);
        }
    }

    /// Shaman was updated under the window as `handoff` says: where the apply's helper opens the desktop app again,
    /// the window hands over to it; where it opens none — a bare install's Server updated under it — the window stays
    /// open on the new build, which it is already reconnected to, and lets the apply go.
    pub(crate) fn follow_update(&mut self, tx: &mut Tx, handoff: UpdateHandoff) {
        if handoff.reopens_desktop_app() {
            self.hand_over_to_update(tx);
        } else {
            self.model.update_mut().let_go_of_apply();
        }
    }

    /// Shaman was updated under the window: it quits through the Quit path, so the apply's helper opens the new build
    /// in its place, standing the overlay until it is gone.
    pub(crate) fn hand_over_to_update(&mut self, tx: &mut Tx) {
        if self.update.handover.is_some() {
            return;
        }
        self.update.surface = Surface::Closed;
        let target = self
            .model
            .update()
            .apply()
            .map(|apply| apply.target_version.clone())
            .unwrap_or_default();
        self.update.handover = Some(Handover {
            target,
            ..Handover::default()
        });
        self.quit(tx);
    }

    /// What the software update moves of its own accord at the start of a frame: the handover's fallback, once the
    /// window is still open past its wait.
    pub(crate) fn poll_update(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let wait = self.timings.update_quit_fallback.as_secs_f64();
        let Some(handover) = &mut self.update.handover else {
            return false;
        };
        if handover.still_open {
            return false;
        }
        let since = *handover.since.get_or_insert(clock);
        let waited = clock - since;
        if waited >= wait {
            handover.still_open = true;
            return true;
        }
        tx.wake_after(std::time::Duration::from_secs_f64(wait - waited));
        false
    }

    /// The software update's commands, as a chord, the Command Palette or the menu bar invoke them.
    pub(crate) fn run_update_command(
        &mut self,
        id: shaman_client_model::commands::SemanticCommandId,
    ) -> bool {
        use shaman_client_model::commands::SemanticCommandId;
        match id {
            SemanticCommandId::UpdateOpen => {
                self.open_update_sheet();
                true
            }
            SemanticCommandId::UpdateCheck => {
                self.check_for_update();
                true
            }
            _ => false,
        }
    }
}

/// Keys while a surface of the software update stands: Esc takes it away, and Return confirms the apply in the
/// confirmation.
pub(crate) fn surface_key(window: &mut Window, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        window.close_update_surface();
        return true;
    }
    if ev.key == Key::Enter
        && ev.mods == Mods::default()
        && window.update.surface == Surface::Confirming
    {
        window.confirm_update_apply();
        return true;
    }
    false
}

/// Whether the release the updater stands at is staged and verified.
fn staged(window: &Window) -> bool {
    matches!(
        window
            .model
            .update()
            .snapshot()
            .map(|snapshot| &snapshot.state),
        Some(UpdateState::Ready { .. })
    )
}

/// The pill the band draws, where there is anything to tell and nothing modal stands over the window.
fn indicator(window: &Window) -> Option<UpdateIndicator> {
    if window.applying_overlay_open() {
        return None;
    }
    window.model.update().indicator()
}
