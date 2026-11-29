//! What the window holds of its Server: the shared model (`shaman-client-model`'s [`ClientModel`], the TUI's too),
//! living in Rune's state for the window, and how what the run hands the window lands in it.
//!
//! The window is a Client of `shaman-client-runtime` whose model lives on another thread than the runtime, so it keeps
//! the contract [`shaman_client_runtime::Runtime::run`] states for one: every reply goes back through the one
//! [`Replier`] the run handed it ([`StartEvent::Running`](crate::start::StartEvent::Running)); each handed event is
//! taken through [`Replier::take`], which refuses it for the window where its model has moved past it; a reader's act
//! is replied to as it is applied, before the model takes anything else, which Rune's handlers, running one at a time
//! on the window's thread, give for nothing; the asks each of the model's outcomes owes are asked by
//! [`shaman_client_runtime::owed`]; and what the window wants kept rides on every reply, the one that answers an
//! event among them.
//!
//! A few of the runtime's events the window translates itself, as any Client driving the model's entrance does: a
//! listing into the Sidebar's listing the model holds, a stream that ended into a new subscription, a lifecycle event
//! with no Session open into a detach. What the model does not hold yet the window leaves: the opening's loading state,
//! the Subagent tree, a Remote's loss held back for a grace and the ticks a live output grows on are the TUI's still,
//! and the first window draws none of them.

use std::time::Instant;

use rune::Tx;
use shaman_client_model::{
    entrance::{Applied, ClientEvent, ReaderAct},
    events::ManagedEvent,
    keys::Moment,
    listing::SessionListSurface,
    submission::LandingPlace,
};
use shaman_client_runtime::{Event, Reply, RuntimeEvent, RuntimeRequest, Wants, Whereabouts, owed};
use shaman_protocol::{
    AppearanceMode, ExecutionDirectoryStatus, Outlook, PromptDelivery, SessionReference,
};

use crate::run::{Ask, Desktop, Handed, Replier};
use crate::theme;
use crate::window::Window;

/// The moment the model is handed with what it takes: now, with nothing listed beneath the open Session at work,
/// since the window lists nothing beneath it.
fn moment() -> Moment {
    Moment {
        now: Instant::now(),
        sessions_beneath_working: false,
    }
}

impl Window {
    /// What `appearance.mode` says in the Server's Settings as the model holds them, which picks the form the window
    /// paints in: None until they arrive, when the window paints in the OS's form.
    pub(crate) fn mode(&self) -> Option<AppearanceMode> {
        self.model
            .settings_received()
            .then(|| self.model.settings().appearance.mode)
    }

    /// Where the window is, as every reply says to the run: the Server it is turned toward and the Session it has
    /// open.
    pub(crate) fn whereabouts(&self) -> Whereabouts {
        Whereabouts {
            outlook: self.model.outlook().clone(),
            session: self.model.open().reference().cloned(),
        }
    }

    /// What the run is to keep as the window stands: nothing the first window draws moves of its own accord, waits on
    /// a grace or follows a Subagent tree.
    fn wants(&self) -> Wants {
        Wants::default()
    }

    /// The run's route began: the window lists this machine's Sessions, and asks with it what its model owed before
    /// there was a run to carry it out.
    pub(crate) fn begin_run(&mut self, replier: Replier) {
        self.replier = Some(replier);
        self.model.sidebar_mut().ask_for_sessions();
        let mut asks = std::mem::take(&mut self.unsent);
        asks.extend(self.listing_asks());
        self.reply(asks);
    }

    /// The run ended, as its Server stopped or was of another release, or as it failed: nothing more crosses. The
    /// model stays as it stood, its Settings painting the window still, and takes the next start's Server as it
    /// takes any Server that replaced another.
    pub(crate) fn end_run(&mut self) {
        self.replier = None;
        self.unsent.clear();
    }

    /// Hands the run what the reader's act asks, at once, as the act is applied. Before a run is there to carry it out
    /// it waits for one.
    fn reply(&mut self, asks: Vec<Ask>) {
        let reply = Reply::asking(self.whereabouts(), asks).wanting(self.wants());
        match self.replier.as_mut() {
            Some(replier) => {
                replier.send(reply);
            }
            None => self.unsent.extend(reply.asks),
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
        let asks = self.take(tx, event);
        let reply = Reply::answering(ticket, self.whereabouts(), asks).wanting(self.wants());
        if let Some(replier) = self.replier.as_mut() {
            replier.send(reply);
        }
    }

    /// Lands one event the run handed over in the model, answering what it owes.
    fn take(&mut self, tx: &mut Tx, event: Event<Desktop>) -> Vec<Ask> {
        let event = match event {
            Event::Runtime(event) => event,
            // The window asks for no thumbnail and has no requests of its own.
            Event::Thumbnail { .. } | Event::Own(()) => return Vec::new(),
        };
        let moment = moment();
        let applied = match event {
            RuntimeEvent::Lifecycle(event) => return self.take_lifecycle(tx, event),
            RuntimeEvent::Catalog { origin, event }
            | RuntimeEvent::SessionStreamFailed { origin, event } => {
                let applied = self.apply(ClientEvent::Catalog {
                    origin: origin.clone(),
                    event: Box::new(event.clone()),
                    moment,
                });
                self.model
                    .sidebar_mut()
                    .take_catalog_event(&origin, &event, true);
                applied
            }
            RuntimeEvent::Session(event) => self.apply(ClientEvent::Session { event, moment }),
            RuntimeEvent::SessionStreamEnded => {
                return owed::after_stream_ended(&self.whereabouts())
                    .into_iter()
                    .collect();
            }
            RuntimeEvent::SessionAttached { snapshot, .. } => {
                self.apply(ClientEvent::SessionAttached { snapshot, moment })
            }
            RuntimeEvent::SessionAttachFailed { error, .. } => {
                self.apply(ClientEvent::SessionAttachFailed(error))
            }
            RuntimeEvent::SessionCreated(snapshot) => {
                self.apply(ClientEvent::SessionCreated { snapshot, moment })
            }
            RuntimeEvent::SessionCreationFailed {
                prompt_id,
                code,
                error,
            } => self.apply(ClientEvent::SessionCreationFailed {
                prompt_id,
                code,
                error,
            }),
            RuntimeEvent::PromptAdmitted { session, prompt_id } => {
                self.apply(ClientEvent::PromptAdmitted { session, prompt_id })
            }
            RuntimeEvent::PromptAdmissionFailed {
                session,
                prompt_id,
                error,
            } => self.apply(ClientEvent::PromptAdmissionFailed {
                session,
                prompt_id,
                error,
            }),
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
            RuntimeEvent::SessionOperationFailed { asked_from, error } => {
                self.apply(ClientEvent::SessionOperationFailed { asked_from, error })
            }
            RuntimeEvent::GraceElapsed(origin) => self.apply(ClientEvent::GraceElapsed(origin)),
            RuntimeEvent::Tick => self.apply(ClientEvent::Tick(moment)),
            // What no surface of the first window asks for, or is still the TUI's to take.
            _ => return Vec::new(),
        };
        let mut asks = owed::owed(applied);
        asks.extend(self.listing_asks());
        asks
    }

    /// Lands one event of the Server's lifecycle in the model, as the start hands it over before the run or the run
    /// after it, answering what it owes: the native frame forced into the form the Settings now pin, where that moved,
    /// and the Session catalog it carries taken into the Sidebar's listing.
    pub(crate) fn take_lifecycle(&mut self, tx: &mut Tx, event: ManagedEvent) -> Vec<Ask> {
        let was = theme::pinned(self.mode());
        let applied = self.apply(ClientEvent::Lifecycle {
            event: Box::new(event.clone()),
            worktree_intended: false,
            moment: moment(),
        });
        // The lifecycle stream is this machine's Server's, so the catalog it carries is its own.
        self.model
            .sidebar_mut()
            .take_catalog_event(&Outlook::Local, &event, true);
        let pinned = theme::pinned(self.mode());
        if pinned != was {
            self.services.appearance.force(tx, pinned);
        }
        let mut asks = owed::owed(applied);
        asks.extend(owed::after_lifecycle(&self.whereabouts()));
        asks.extend(self.listing_asks());
        asks
    }

    /// The listings the Sidebar's listing waits on, handed over once.
    fn listing_asks(&mut self) -> Vec<Ask> {
        self.model
            .sidebar_mut()
            .take_listing_requests()
            .into_iter()
            .map(|request| Ask::Runtime(RuntimeRequest::ListSessions(request)))
            .collect()
    }

    /// Applies `event` to the model. What it cannot take, a stream's change landing on a Session it no longer holds
    /// as one that runs on past a Session left may send, it passes over, asking nothing.
    fn apply(&mut self, event: ClientEvent) -> Applied {
        self.model.apply(event).unwrap_or_default()
    }

    /// Opens `session`, as the reader choosing its row does: the main view is carried into it at once, and its attach
    /// asked for. The Session already open is left as it is.
    pub(crate) fn open_session(&mut self, session: SessionReference) {
        if self.model.open().settled_route() == Some(&session) {
            return;
        }
        let mut asks =
            owed::owed(self.apply(ClientEvent::Reader(ReaderAct::OpenSession(session.clone()))));
        asks.push(owed::opening(session));
        self.reply(asks);
    }

    /// Sends what the composer holds to the open Session as a Prompt, as Return asks: the model holds the draft it is
    /// sent from, which is the composer's text as the reader wrote it, and takes it as it is sent, when the composer
    /// is emptied with it. A draft the model refuses stays, and the line beneath the composer says why.
    pub(crate) fn submit(&mut self) {
        let key = self.model.draft_in_view();
        let draft = self.model.drafts_mut().draft_mut(key.clone());
        let end = draft.text().len();
        draft.replace(0..end, &self.composer.text);
        let applied = self.apply(ClientEvent::Reader(ReaderAct::Submit {
            delivery: PromptDelivery::Steer,
            // Only a Session open is written to here, and a Prompt to one goes nowhere a Landing names.
            landing: LandingPlace {
                execution_directory: None,
                execution_status: ExecutionDirectoryStatus::Available,
                new_worktree: None,
                resolving: None,
            },
        }));
        if self.model.drafts().text(&key).is_empty() {
            self.composer.clear();
        }
        self.reply(owed::owed(applied));
    }
}
