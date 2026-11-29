//! What the window holds of its Server: the shared model (`shaman-client-model`'s [`ClientModel`], the TUI's too),
//! living in Rune's state for the window, how what the run hands over lands in it, and what the reader's acts ask.
//!
//! The model lives on another thread than the runtime, which drives it through what the app supplies the runtime
//! ([`crate::run::Desktop`]). So what lands here keeps the contract [`shaman_client_runtime::Runtime::run`] states for a
//! model held so: every reply goes back through the one [`Replier`] the run handed over
//! ([`StartEvent::Running`](crate::start::StartEvent::Running)); each handed event is taken through [`Replier::take`],
//! which refuses it where the model has moved past it; a reader's act is replied to as it is applied, before the model
//! takes anything else, which Rune's handlers, running one at a time on the window's thread, give for nothing; the asks
//! each of the model's outcomes owes are asked by [`shaman_client_runtime::owed`]; and what the window wants kept rides
//! on every reply, the one that answers an event among them.
//!
//! What the model's entrance takes as the runtime hands it is translated once, by
//! [`shaman_client_runtime::taking::model_event`]. The rest is the window's, as it is any Client's that drives the
//! model's entrance: a listing into the Sidebar's listing the model holds, a stream that ended into a new subscription,
//! a lifecycle event's Session catalog into that listing. What the model does not hold yet the window leaves: the
//! Subagent tree and a Remote's loss held back for a grace are the TUI's still, and the window draws neither. The
//! timers the window waits on with the model are the runtime's, asked for in what the window wants: when a Session on
//! its way open is to say it is loading, and the ticks a running command the reader can see grows into its live tail
//! on, both of which the model keeps.
//!
//! The composer's text, caret and selection are the window's own; the draft it edits is the model's, kept under the
//! Session in view. Each edit is handed to that draft as it is made, and the composer shows that draft afresh whenever
//! the Session in view changes or the model changes the draft itself, as it does when it sends it or gives a Prompt
//! back.

use std::time::Instant;

use rune::Tx;
use shaman_client_model::{
    commands::SemanticCommandId,
    entrance::{Applied, ClientEvent, ReaderAct, SemanticSessionCommand},
    events::ManagedEvent,
    keys::Moment,
    listing::SessionListSurface,
};
use shaman_client_runtime::{
    Event, Reply, RuntimeEvent, RuntimeRequest, Wants, Whereabouts, owed, taking,
};
use shaman_protocol::{Outlook, PromptDelivery, SessionReference};

use crate::run::{Ask, Desktop, Handed, Replier};
use crate::theme::{self, Form};
use crate::window::Window;

/// The moment the model is handed with what it takes: now, with nothing listed beneath the open Session at work,
/// since the window lists nothing beneath it.
pub(crate) fn moment() -> Moment {
    Moment {
        now: Instant::now(),
        sessions_beneath_working: false,
    }
}

impl Window {
    /// The form the window is pinned to paint in, or none, where it paints in the OS's: the one `appearance.mode`
    /// pins in the Server's Settings as the model holds them, and until they arrive the one the window opened pinned
    /// to.
    pub(crate) fn pinned(&self) -> Option<Form> {
        if self.model.settings_received() {
            theme::pinned(Some(self.model.settings().appearance.mode))
        } else {
            self.opened_pinned
        }
    }

    /// Where the window is, as every reply says to the run: the Server it is turned toward and the Session it has
    /// open.
    pub(crate) fn whereabouts(&self) -> Whereabouts {
        Whereabouts {
            outlook: self.model.outlook().clone(),
            session: self.model.open().reference().cloned(),
        }
    }

    /// What the run is to keep as the window stands: the timer that ends the quiet time of a Session on its way open,
    /// and ticks while a running command or Tool Call the reader can see is still owed its growth into its live tail,
    /// which `transcript.commandAutoExpand` gives it on a tick past its delay; nothing else the window draws waits on
    /// a grace or follows a Subagent tree, and what else moves of its own accord, Rune moves.
    fn wants(&self) -> Wants {
        Wants {
            opening_loading: self.model.open().loading_deadline(),
            ticking: self.model.owes_live_output_growth(),
            ..Wants::default()
        }
    }

    /// A run began, its client just attached: the window lists this machine's Sessions, asks its Server where its Landing
    /// stands where it has never asked, and stays in the Session it had open, if any, as a run that ended left it,
    /// asking the new run to attach it afresh. A Session keeps its id
    /// across Servers, so it is attached afresh from whichever Server this run's is, and the reading judged as after
    /// the loss the run's end noted: what a stop withdrew comes back to the composer. One this run's Server does not
    /// hold, where that Server is another instance than the one it was read from, sends the reader to the list with
    /// their draft; one deleted from the very Server it was read from answers as any opening that fails does, saying
    /// so where it stood.
    pub(crate) fn begin_run(&mut self, replier: Replier) {
        self.replier = Some(replier);
        self.model.sidebar_mut().ask_for_sessions();
        let mut asks = self.listing_asks();
        if let Some(route) = self.model.open().route() {
            asks.push(owed::opening(route.clone()));
        }
        asks.extend(self.resolve_landing());
        self.reply(asks);
    }

    /// The run ended, as its Server stopped or was of another release, or as it failed: nothing more crosses. The
    /// model stays as it stood, its Settings painting the window still and its open Session open, until the next
    /// run's Server says otherwise, and is told its run ended, which none of the run's streams said: what it holds
    /// waiting there is judged as after a loss when next read, and a Session its claim asked for, unanswered, is asked
    /// again of the next run's Server. An instance the start asked for and no Server
    /// answered is asked for no longer.
    pub(crate) fn end_run(&mut self) {
        self.replier = None;
        self.model.note_run_ended();
        // A start that launched a Server and then failed asked for an instance that will not answer.
        self.model.forget_new_instance_asked();
    }

    /// Notes that a start of this window's launched a Server, as "Start server" after a Manual stop and "Try again" may:
    /// the Server the next run attaches to is one this window asked for, whose answering tells the reader of no
    /// restart.
    pub(crate) fn note_new_instance_asked(&mut self) {
        self.model.note_new_instance_asked();
    }

    /// Hands the run what the reader's act asks, at once, as the act is applied. With no run, there is no Server to
    /// ask anything of, and nothing is.
    pub(crate) fn reply(&mut self, asks: Vec<Ask>) {
        let reply = Reply::asking(self.whereabouts(), asks).wanting(self.wants());
        if let Some(replier) = self.replier.as_mut() {
            replier.send(reply);
        }
    }

    /// Takes one event the run handed over and answers it, or, where the model has replied since the run judged it
    /// still awaited, refuses it, to be judged again.
    pub(crate) fn answer(&mut self, tx: &mut Tx, handed: Handed) {
        let whereabouts = self.whereabouts();
        let Some(replier) = self.replier.as_mut() else {
            // The run this was handed by has ended.
            return;
        };
        let Some((ticket, event)) = replier.take(handed, whereabouts) else {
            return;
        };
        let mut asks = self.take(tx, event);
        if !self.approval_presentation_blocked()
            && self.model.open_approval().is_none()
            && self.model.pending_approval_count() > 0
            && let Some(request) = self
                .model
                .present_approval(false, std::time::Instant::now())
        {
            asks.push(Ask::Runtime(RuntimeRequest::ReadFileChangeDiffs {
                session: request.session,
                activity_id: request.activity_id,
                revision: request.revision,
            }));
        }
        self.sync_diffs();
        let reply = Reply::answering(ticket, self.whereabouts(), asks).wanting(self.wants());
        if let Some(replier) = self.replier.as_mut() {
            replier.send(reply);
        }
        self.show_draft();
    }

    /// Lands one event the run handed over in the model, answering what it owes.
    fn take(&mut self, tx: &mut Tx, event: Event<Desktop>) -> Vec<Ask> {
        let event = match event {
            Event::Runtime(event) => event,
            // The window asks for no thumbnail and has no requests of its own.
            Event::Thumbnail { .. } | Event::Own(()) => return Vec::new(),
        };
        let event = match event {
            RuntimeEvent::Lifecycle(event) => return self.take_lifecycle(tx, event),
            RuntimeEvent::SessionStreamEnded => {
                return owed::after_stream_ended(&self.whereabouts())
                    .into_iter()
                    .collect();
            }
            RuntimeEvent::SessionsListed { request, sessions } => {
                if request.surface() == SessionListSurface::Sidebar {
                    self.model.sidebar_mut().load(&request, sessions);
                }
                return self.listing_asks();
            }
            RuntimeEvent::SessionListingFailed { request, error } => {
                if request.surface() == SessionListSurface::Sidebar {
                    self.model.sidebar_mut().fail_listing(&request, error);
                }
                return Vec::new();
            }
            RuntimeEvent::WorkspaceResolved {
                outlook,
                surface,
                request_id,
                result,
            } => {
                if outlook == *self.model.outlook() {
                    self.take_resolution(surface, request_id, result);
                }
                return self.listing_asks();
            }
            RuntimeEvent::WorkspacesListed { request, listing } => {
                if request.outlook() == self.model.outlook() {
                    self.model.workspace_picker_mut().load(&request, listing);
                }
                return Vec::new();
            }
            RuntimeEvent::WorkspaceListingFailed { request, error } => {
                if request.outlook() == self.model.outlook() {
                    self.model
                        .workspace_picker_mut()
                        .fail_listing(&request, error);
                }
                return Vec::new();
            }
            RuntimeEvent::DirectoryListed { listing_id, result } => {
                let ask = self.model.directory_browser_mut().load(listing_id, result);
                let field = self.model.directory_browser().field().to_owned();
                if self.pickers.browser_path.text != field {
                    crate::pickers::sync_edit(&mut self.pickers.browser_path, &field);
                }
                let outlook = self.model.directory_browser().server().clone();
                return ask
                    .into_iter()
                    .map(|ask| {
                        Ask::Runtime(RuntimeRequest::ListDirectory {
                            outlook: outlook.clone(),
                            listing_id: ask.listing_id,
                            request: ask.request,
                        })
                    })
                    .collect();
            }
            RuntimeEvent::WorkspaceDescriptionSaved {
                origin,
                workspace_id,
            } => {
                let was_open = self.model.workspace_picker().description_editor_is_open();
                self.model
                    .workspace_picker_mut()
                    .description_saved(&origin, &workspace_id);
                if was_open && !self.model.workspace_picker().description_editor_is_open() {
                    let query = self.model.workspace_picker().query().to_owned();
                    crate::pickers::sync_edit(&mut self.pickers.workspace_search, &query);
                    self.pickers.workspace_search.focused = true;
                }
                return Vec::new();
            }
            RuntimeEvent::WorkspaceDescriptionSetFailed {
                origin,
                workspace_id,
                error,
            } => {
                if origin == *self.model.outlook() {
                    let reopened = self.model.workspace_picker_mut().description_save_failed(
                        &origin,
                        &workspace_id,
                        error,
                    );
                    if reopened
                        && let Some(draft) = self
                            .model
                            .workspace_picker()
                            .description_editor()
                            .map(|editor| editor.text.to_owned())
                    {
                        crate::pickers::sync_edit(&mut self.pickers.description_edit, &draft);
                        self.pickers.description_edit.focused = true;
                    }
                }
                return Vec::new();
            }
            RuntimeEvent::CheckoutRemoval { request_id, result } => {
                return self.take_checkout_removal(request_id, result.map(|outcome| *outcome));
            }
            RuntimeEvent::CheckoutPrepared {
                attempt,
                prompt_id,
                result,
            } => {
                let mut asks = self.take_preparation(attempt, prompt_id, *result);
                asks.extend(self.listing_asks());
                return asks;
            }
            RuntimeEvent::CheckoutPreparationFailed {
                attempt,
                prompt_id,
                failure,
            } => {
                let mut asks = owed::owed(self.apply(ClientEvent::CheckoutPreparationFailed {
                    attempt,
                    prompt_id,
                    failure,
                }));
                asks.extend(self.listing_asks());
                return asks;
            }
            RuntimeEvent::Catalog { origin, event } => {
                self.model
                    .sidebar_mut()
                    .take_catalog_event(&origin, &event, true);
                RuntimeEvent::Catalog { origin, event }
            }
            event => event,
        };
        // What no surface of the first window asks for, or is still the TUI's to take, the model does not take.
        let Ok(event) = taking::model_event(event, moment()) else {
            return Vec::new();
        };
        let mut asks = owed::owed(self.apply(event));
        asks.extend(self.listing_asks());
        asks
    }

    /// Lands one event of the Server's lifecycle in the model, answering what it owes: the native frame forced into the
    /// form the Settings now pin, where that moved, and the Session catalog it carries taken into the Sidebar's
    /// listing.
    fn take_lifecycle(&mut self, tx: &mut Tx, event: ManagedEvent) -> Vec<Ask> {
        let was = self.pinned();
        let had_settings = self.model.settings_received();
        // The lifecycle stream is this machine's Server's, so the catalog it carries is its own.
        self.model
            .sidebar_mut()
            .take_catalog_event(&Outlook::Local, &event, true);
        let applied = match taking::model_event(RuntimeEvent::Lifecycle(event), moment()) {
            Ok(event) => self.apply(event),
            Err(_) => unreachable!("the model takes every lifecycle event"),
        };
        // The window opens under its Server's Settings as they first arrive.
        if !had_settings && self.model.settings_received() {
            self.take_opening();
        }
        let pinned = self.pinned();
        if pinned != was {
            self.services.appearance.force(tx, pinned);
        }
        let mut asks = owed::owed(applied);
        asks.extend(owed::after_lifecycle(&self.whereabouts()));
        asks.extend(self.listing_asks());
        asks
    }

    /// The listings the Sidebar's listing waits on, handed over once. Everywhere first waits on the Remotes this
    /// machine's Server is paired with, which the window does not ask for until it reaches Remotes at all (the
    /// Outlook's own issue): it answers that it knows of none, so Everywhere lists this machine's Sessions alone.
    pub(crate) fn listing_asks(&mut self) -> Vec<Ask> {
        let sidebar = self.model.sidebar_mut();
        let mut requests = sidebar
            .take_everywhere_remote_request()
            .and_then(|request| sidebar.load_everywhere_remotes(request, Vec::new()))
            .unwrap_or_default();
        requests.extend(sidebar.take_listing_requests());
        requests
            .into_iter()
            .map(|request| Ask::Runtime(RuntimeRequest::ListSessions(request)))
            .collect()
    }

    /// Applies `event` to the model. What it cannot take, a stream's change landing on a Session it no longer holds
    /// as one that runs on past a Session left may send, it passes over, asking nothing. A claim it lets go of, however
    /// it ended, sends the Landing back where it stood before the claim moved it, as `worktree.afterCreation` says.
    pub(crate) fn apply(&mut self, event: ClientEvent) -> Applied {
        let applied = self.model.apply(event).unwrap_or_default();
        if applied.released.is_some() {
            self.model.return_landing();
        }
        applied
    }

    /// Opens `session`, as the reader choosing its row does: the main view is carried into it at once, and its attach
    /// asked for. The Session already open is left as it is.
    pub(crate) fn open_session(&mut self, session: SessionReference) {
        if self.model.open().settled_route() == Some(&session) {
            return;
        }
        let mut asks = self.cancel_route_resolutions();
        asks.extend(owed::owed(self.apply(ClientEvent::Reader(
            ReaderAct::OpenSession(session.clone(), moment()),
        ))));
        asks.push(owed::opening(session));
        self.sync_diffs();
        self.reply(asks);
        self.show_draft();
    }

    /// Leaves the Session the main view has open for the Landing, as the reader beginning anew does, the new-Session
    /// affordance among them; with no run, the next run begins with nothing open.
    pub(crate) fn leave_session(&mut self) {
        let mut asks = self.cancel_route_resolutions();
        asks.extend(owed::owed(self.apply(ClientEvent::Reader(
            ReaderAct::Command(SemanticSessionCommand::on_view(
                SemanticCommandId::SessionNew,
            )),
        ))));
        self.reply(asks);
        self.show_draft();
    }

    /// Hands the model the composer's text as the reader has just edited it, as the draft of the Session in view: as
    /// the span the edit changed, the text the two hold alike before and after it standing, so that what the draft
    /// binds outside the edit (a picture's label, a paste) stands too, as the model's own edits keep it.
    pub(crate) fn composed(&mut self) {
        let key = self.model.draft_in_view();
        let draft = self.model.drafts_mut().draft_mut(key.clone());
        let (changed, written) = edited(draft.text(), &self.composer.text);
        draft.replace(changed, written);
        self.composing = Some(key);
    }

    /// Shows the draft of the Session in view in the composer, where the Session in view is another than the one it
    /// shows or the model has changed that draft since the reader last edited it. The keys stay where they were, and
    /// where the Session in view is another, the view under the field replaced, they are put in the composer again.
    pub(crate) fn show_draft(&mut self) {
        let key = self.model.draft_in_view();
        let replaced = self.composing.as_ref() != Some(&key);
        if replaced || self.model.drafts().text(&key) != self.composer.text {
            self.hand_draft_over(crate::composer::Caret::End);
            if self.model.diff_sheet().is_none() && self.model.open_approval().is_none() {
                self.composer.focused |= replaced;
            }
        }
    }

    /// Applies `event`, one of the reader's acts, to the model and replies with what it owes, at once, as any act is
    /// replied to.
    pub(crate) fn apply_and_reply(&mut self, event: ClientEvent) {
        let applied = self.apply(event);
        self.sync_diffs();
        self.reply(owed::owed(applied));
    }

    /// Sends the draft in view as a Prompt, as Return or Alt+Return asks: to the Session in view, delivered as
    /// `delivery`, or from the Landing, as the first Prompt of a Session begun where the Landing stands, which shows at
    /// once as the Provisional Session. The model takes the draft as it sends it, emptying the composer with it; a
    /// draft it refuses stays, and the composer line says why. A refused Provisional Session is asked for again, with
    /// the same Prompt where nothing is typed.
    pub(crate) fn submit(&mut self, delivery: PromptDelivery) {
        let applied = self.apply(ClientEvent::Reader(ReaderAct::Submit {
            delivery,
            landing: self.model.landing_place(self.resolving_workspace_name()),
        }));
        self.reply(owed::owed(applied));
        self.show_draft();
    }
}

/// The span of `was` an edit that left `is` changed, and what it wrote there: the longest run the two begin with alike
/// and the longest they end with alike, each on a character's boundary, stand.
fn edited<'a>(was: &str, is: &'a str) -> (std::ops::Range<usize>, &'a str) {
    let before = was
        .char_indices()
        .zip(is.chars())
        .find(|((_, was), is)| was != is)
        .map_or(was.len().min(is.len()), |((at, _), _)| at);
    let after = was[before..]
        .chars()
        .rev()
        .zip(is[before..].chars().rev())
        .take_while(|(was, is)| was == is)
        .map(|(was, _)| was.len_utf8())
        .sum::<usize>();
    (before..was.len() - after, &is[before..is.len() - after])
}

#[cfg(test)]
mod tests {
    use super::edited;

    #[test]
    fn an_edit_is_the_span_it_changed_and_what_it_wrote_there() {
        assert_eq!(edited("abc", "abXc"), (2..2, "X"));
        assert_eq!(edited("abc", "ac"), (1..2, ""));
        assert_eq!(edited("abc", "abc"), (3..3, ""));
        assert_eq!(edited("", "hello"), (0..0, "hello"));
        assert_eq!(edited("aaa", "aaaa"), (3..3, "a"));
        assert_eq!(edited("héllo", "hallo"), (1..3, "a"));
        // Where the edit could be told more ways than one, the longest run alike before it stands.
        assert_eq!(edited("one two", "one three two"), (5..5, "hree t"));
    }
}
