//! The runtime: what it reads, what it carries out and what it keeps for
//! one Client.

use std::{
    future::pending, ops::ControlFlow, path::PathBuf, pin::Pin, time::Duration, time::Instant,
};

use anyhow::{Result, anyhow};
use shaman_client_model::{
    entrance::ClientTransition,
    events::SessionEvent,
    remote_access::KnownAccess,
    remotes::{KnownRemotes, RemoteRenames},
};
use shaman_managed_client::{
    ManagedClient, ManagedEvent, SessionCommands, SessionStreamError, SessionSubscription,
};
use shaman_protocol::{Origin, SessionDeleted, SessionId, SessionReference};
use tokio::{
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    time::Sleep,
};

use crate::{
    Ask, Client, Event, Handed, OwnRequestContext, Replies, Reply, RuntimeEvent, RuntimeRequest,
    Ticket, Wants, Whereabouts,
    attach::AttachOperationId,
    spawn::{
        Arrival, Arrivals, ListingOrAttach, SessionOperation, SkillCatalogResult, SubmissionResult,
        ThumbnailArrival, remote_failure_from_session_error, spawn_agent_selection_update,
        spawn_attachment_check, spawn_attachment_upload, spawn_checkout_preparation,
        spawn_context_breakdown_read, spawn_directory_listing, spawn_file_change_diffs_read,
        spawn_identity_notice_dismissal, spawn_insights_read,
        spawn_landing_agent_selection_confirmation, spawn_preview_checkout_removal,
        spawn_prompt_admission, spawn_remove_checkout, spawn_session_creation,
        spawn_session_operation, spawn_session_view, spawn_thumbnail, spawn_usage_metrics_read,
        spawn_workspace_description_set,
    },
    tasks::SessionTasks,
    timers::{
        sync_deadline, sync_reconnect_grace, wait_for_deadline, wait_for_reconnect_grace,
        wait_for_tick,
    },
};

/// How long the runtime's own timers run, which a test sets to milliseconds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuntimeTimings {
    pub invite_review_ttl: Duration,
    /// How long an Origin's loss is held back before showing subdued
    /// `"Reconnecting"` for Remotes (or presenting Local loss) (default 1 s).
    pub reconnect_grace: Duration,
    /// How long a Remote Origin's loss waits without a usable connection before
    /// showing `"Unreachable"` via [`RuntimeEvent::GraceElapsed`] (default 3 s).
    pub unreachable_after: Duration,
    /// How often [`RuntimeEvent::Tick`] comes while the Client is ticking.
    pub tick: Duration,
    pub reference_debounce: Duration,
}

impl Default for RuntimeTimings {
    fn default() -> Self {
        Self {
            invite_review_ttl: Duration::from_secs(shaman_protocol::INVITE_REVIEW_SECONDS),
            reconnect_grace: shaman_protocol::DEFAULT_RECONNECTING_AFTER,
            unreachable_after: shaman_protocol::DEFAULT_UNREACHABLE_AFTER,
            tick: Duration::from_millis(32),
            reference_debounce: Duration::from_millis(250),
        }
    }
}

/// Where an apply helper keeps its journal and lock, and how often a watched
/// apply's journal is read.
#[derive(Clone, Debug)]
pub(crate) struct UpdateFiles {
    pub(crate) dir: PathBuf,
    pub(crate) journal_poll: Duration,
}

/// How an apply this Client asks for is begun: by the Server spawning its
/// helper, or by this Client spawning the helper the Server names, as the
/// desktop app does on macOS so the helper carries the app's signature for
/// App Management (ADR-0100).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ApplySpawn {
    #[default]
    ByServer,
    ByClient,
}

/// What the runtime reads and carries out for one Client, on a tokio
/// runtime: its Servers' streams, what each of its asks comes to, and the
/// timers that wake it. It holds the managed Client and what the Client
/// supplies, and not the Client's model: [`Self::next`] hands the Client
/// each event, and [`Self::carry_out`] takes the Client's reply.
pub struct Runtime<C: Client> {
    managed: ManagedClient,
    /// Where this machine's updater keeps an apply helper's journal and lock,
    /// and how often a watched apply's journal is read; none where the Client
    /// does not say, and no journal is read.
    updates: Option<UpdateFiles>,
    /// Which Client run this is, as it claims a rollback's Notice of the
    /// Server: one for the whole run, so a claim asked again is known for the
    /// same one.
    notice_claimant: uuid::Uuid,
    /// Who spawns the helper of an apply this Client asks for.
    apply_spawn: ApplySpawn,
    client: C,
    timings: RuntimeTimings,
    whereabouts: Whereabouts,
    tasks: SessionTasks,
    interactive: Option<crate::interactive::Owner>,
    reference_search: Option<tokio::task::AbortHandle>,
    arrivals: Arrivals,
    arrived: UnboundedReceiver<Arrival>,
    thumbnails: UnboundedSender<ThumbnailArrival<C>>,
    thumbnailed: UnboundedReceiver<ThumbnailArrival<C>>,
    answers: UnboundedSender<C::Answer>,
    answered: UnboundedReceiver<C::Answer>,
    server_run: Option<uuid::Uuid>,
    access_answers: UnboundedSender<C::Answer>,
    access_answered: UnboundedReceiver<C::Answer>,

    /// One 1-second `"Reconnecting"` timer per recovering Remote Origin.
    reconnecting: Vec<(Origin, Pin<Box<Sleep>>)>,
    /// One grace period per Origin presently recovering (1 s for Local, 3 s
    /// for Remotes).
    grace: Vec<(Origin, Pin<Box<Sleep>>)>,
    /// The opening Session's one-shot quiet-period wakeup, with its deadline.
    opening_loading: Option<(Instant, Pin<Box<Sleep>>)>,
    /// The Subagent tree's one-shot quiet-period wakeup, with its deadline.
    tree_loading: Option<(Instant, Pin<Box<Sleep>>)>,
    /// The earliest held outcome Notification's one-shot wakeup, with its deadline.
    notification_hold: Option<(Instant, Pin<Box<Sleep>>)>,
    /// Armed only while the Client is ticking, so a Client still costs no
    /// wakeups (ADR 0009). Re-armed on every fire.
    tick: Option<Pin<Box<Sleep>>>,
    /// What the event being taken leaves for its reply, until it is handed
    /// out.
    taking: Taking,
    /// The event handed out last, and what its reply settles.
    answering: Option<Answering>,
    /// An event a Client refused, to be judged again as it is handed out
    /// again, before anything else is taken.
    again: Option<(Event<C>, Taking)>,
    /// How many events have been handed out, which numbers each ticket.
    handed: u64,
    /// How many replies that move what answers are judged by have been
    /// carried out ([`crate::asks::moves_judgments`]), which is what an
    /// event judged still awaited was judged against.
    carried: u64,
    /// Whether any reply has been carried out yet.
    replied: bool,
    /// The paired Remotes last pushed by the Client's own Server, so in-flight
    /// answers stamped with a pre-rename Remote name still match the renamed
    /// Outlook and Session.
    known_remotes: KnownRemotes,
}

/// Why an answer is still awaited, judged as it is taken against where the
/// Client stood as it last replied, and judged again where its model had
/// replied since and so refused it.
#[derive(Clone, Debug)]
enum Judgment {
    /// An answer from this Server to what the Landing asked of it, awaited
    /// while the Landing stands on it.
    Outlook(Origin),
    /// An answer from this Server for what is in view, awaited while that is
    /// one of its own.
    InView(Origin),
    /// An answer for this Session, awaited while it is open.
    Session(SessionReference),
    /// The answer to this attach, awaited while no other has superseded it
    /// and the reader has not left for elsewhere.
    Attach(AttachOperationId),
    /// What the stream counted so sent, awaited while it is still the
    /// stream held: neither let go of nor replaced since.
    Stream(u64),
}

/// What lets [`Runtime::run`] hand out an event: none goes out while the one
/// before it is unanswered, so the one event awaiting its answer is the one
/// whose answer settles what it left.
#[derive(Default)]
pub(crate) struct Gate {
    unanswered: Option<Ticket>,
}

impl Gate {
    pub(crate) fn open(&self) -> bool {
        self.unanswered.is_none()
    }

    pub(crate) fn handed(&mut self, ticket: Ticket) {
        self.unanswered = Some(ticket);
    }

    pub(crate) fn replied<C: Client>(&mut self, reply: &Reply<C>) {
        if reply.answers.is_some() && reply.answers == self.unanswered {
            self.unanswered = None;
        }
    }
}

/// What the event being taken leaves for the reply that answers it.
#[derive(Default)]
struct Taking {
    judgment: Option<Judgment>,
    settling: Option<Settling>,
}

/// The event handed out last, and what the reply naming its ticket settles.
struct Answering {
    ticket: Ticket,
    judgment: Option<Judgment>,
    settling: Option<Settling>,
}

/// What an event handed out leaves for the reply that answers it.
enum Settling {
    /// An attach answered: its stream is adopted where the reply has its
    /// Session open.
    Attached {
        reference: SessionReference,
        subscription: SessionSubscription,
    },
    /// A Session created: its stream is subscribed to where the reply has
    /// it open.
    Created {
        outlook: Origin,
        session_id: SessionId,
    },
}

/// Where the runtime's next event comes from.
enum Source<C: Client> {
    Lifecycle(Option<ManagedEvent>),
    Reconnecting(Origin),
    Grace(Origin),
    OpeningLoading,
    TreeLoading,
    NotificationHold,
    Tick,
    Session(Option<Result<SessionEvent, SessionStreamError>>),
    Arrival(Option<Arrival>),
    Thumbnail(Option<ThumbnailArrival<C>>),
    Own(Option<C::Answer>),
}

impl<C: Client> Runtime<C> {
    /// The runtime of a Client supplying `client`, reading its Servers
    /// through `managed`, the Client's whereabouts as `whereabouts` says. It must be
    /// made on the tokio runtime it is to run on.
    pub fn new(
        managed: ManagedClient,
        client: C,
        whereabouts: Whereabouts,
        timings: RuntimeTimings,
    ) -> Self {
        let (arrivals, arrived) = unbounded_channel();
        let (thumbnails, thumbnailed) = unbounded_channel();
        let (answers, answered) = unbounded_channel();
        let (access_answers, access_answered) = unbounded_channel();
        Self {
            managed,
            updates: None,
            notice_claimant: uuid::Uuid::new_v4(),
            apply_spawn: ApplySpawn::ByServer,
            client,
            timings,
            interactive: None,
            reference_search: None,
            whereabouts,
            tasks: SessionTasks::default(),
            arrivals: Arrivals::new(arrivals),
            arrived,
            thumbnails,
            thumbnailed,
            answers,
            answered,
            server_run: None,
            access_answers,
            access_answered,

            reconnecting: Vec::new(),
            grace: Vec::new(),
            opening_loading: None,
            tree_loading: None,
            notification_hold: None,
            tick: None,
            taking: Taking::default(),
            answering: None,
            again: None,
            handed: 0,
            carried: 0,
            replied: false,
            known_remotes: KnownRemotes::default(),
        }
    }

    /// The runtime, reading an apply helper's journal beneath `updates_dir`
    /// every `journal_poll` while an apply is watched.
    pub fn watching_updates(mut self, updates_dir: PathBuf, journal_poll: Duration) -> Self {
        self.updates = Some(UpdateFiles {
            dir: updates_dir,
            journal_poll,
        });
        self
    }

    /// The runtime, claiming a rollback's Notice as the Client run `claimant`: a Client that runs the runtime afresh
    /// for each start of its Server keeps one claimant across them, so a claim whose answer a run's end lost is known
    /// for the same one when asked again.
    pub fn claiming_notices_as(mut self, claimant: uuid::Uuid) -> Self {
        self.notice_claimant = claimant;
        self
    }

    /// The runtime, beginning an apply its Client asks for as `apply_spawn` says.
    pub fn spawning_apply_helper(mut self, apply_spawn: ApplySpawn) -> Self {
        self.apply_spawn = apply_spawn;
        self
    }

    /// The managed Client the runtime reads its Servers through, for a test
    /// that asks of its Server what the runtime would.
    #[cfg(any(test, feature = "test-support"))]
    pub fn managed_for_tests(&self) -> &ManagedClient {
        &self.managed
    }

    /// What the Client supplies, for a test to read.
    #[cfg(any(test, feature = "test-support"))]
    pub fn client_for_tests(&self) -> &C {
        &self.client
    }

    /// What the Client supplies, for a test to change.
    #[cfg(any(test, feature = "test-support"))]
    pub fn client_mut_for_tests(&mut self) -> &mut C {
        &mut self.client
    }

    /// The next event to hand the Client, with the ticket the reply that
    /// answers it names. It is cancel safe: an event is taken only as it is
    /// handed out.
    ///
    /// It fails where the managed Client stops, or the open Session's stream
    /// fails in a way no recovery mends.
    pub async fn next(&mut self) -> Result<Handed<C>> {
        // A refused event is judged afresh as it goes out again, so the count
        // it is stamped with is the one it was judged against; one no longer
        // awaited is dropped whole.
        if let Some((event, taking)) = self.again.take()
            && taking
                .judgment
                .as_ref()
                .is_none_or(|judgment| self.still_awaited(judgment))
        {
            self.taking = taking;
            return Ok(self.hand_out(event));
        }
        loop {
            let source = tokio::select! {
                event = self.managed.next() => Source::Lifecycle(event),
                outlook = wait_for_reconnect_grace(&mut self.reconnecting) => Source::Reconnecting(outlook),
                outlook = wait_for_reconnect_grace(&mut self.grace) => Source::Grace(outlook),
                () = wait_for_deadline(&mut self.opening_loading) => Source::OpeningLoading,
                () = wait_for_deadline(&mut self.tree_loading) => Source::TreeLoading,
                () = wait_for_deadline(&mut self.notification_hold) => Source::NotificationHold,
                () = wait_for_tick(&mut self.tick) => Source::Tick,
                event = next_session_event(&mut self.tasks.subscription) => Source::Session(event),
                arrival = self.arrived.recv() => Source::Arrival(arrival),
                thumbnail = self.thumbnailed.recv() => Source::Thumbnail(thumbnail),
                answer = self.access_answered.recv() => Source::Own(answer),
                answer = self.answered.recv() => Source::Own(answer),
            };
            if let Some(event) = self.take(source)? {
                return Ok(self.hand_out(event));
            }
        }
    }

    /// An event of the open Session's stream that has already arrived, if
    /// any, taken exactly as [`Self::next`] would take it. A Client takes in
    /// a run of them at once this way, to draw them in one frame.
    pub fn ready_session_event(&mut self) -> Result<Option<Handed<C>>> {
        // An event can end the subscription — its stream ending, or the
        // Session it was for going — so it is looked up afresh each time.
        let Some(event) = self
            .tasks
            .subscription
            .as_mut()
            .and_then(SessionSubscription::try_next)
        else {
            return Ok(None);
        };
        Ok(self
            .session_stream(event)?
            .map(|event| self.hand_out(event)))
    }

    /// Carries out what the Client replied, in order: first where it now
    /// stands, which, where the reply answers the event that left it,
    /// settles what that event left — an attach answered is adopted, and a
    /// Session created subscribed to, where the Client has that Session open
    /// — then each ask, and last what it wants kept, where it says. It breaks
    /// at [`Ask::Exit`], carrying out nothing after it.
    pub fn carry_out(&mut self, reply: Reply<C>) -> ControlFlow<()> {
        if crate::asks::moves_judgments(
            self.replied.then_some(&self.whereabouts),
            &reply.whereabouts,
            &reply.asks,
        ) {
            self.carried = self.carried.wrapping_add(1);
        }
        self.replied = true;
        self.arrivals
            .refusals()
            .know_whereabouts(&reply.whereabouts);
        self.whereabouts = reply.whereabouts;
        if let Some(answered) = reply.answers {
            match self
                .answering
                .take_if(|answering| answering.ticket == answered)
            {
                Some(answering) => self.answered(answering, reply.refused),
                None => tracing::warn!(
                    ?answered,
                    "a reply answers no event awaiting its answer; a Client driven by run hands \
                     out nothing more until the event it holds is answered"
                ),
            }
        }
        for ask in reply.asks {
            self.ask(ask)?;
        }
        if let Some(wants) = reply.wants {
            self.keep(&wants);
        }
        ControlFlow::Continue(())
    }

    /// Drives the runtime for a Client whose model lives elsewhere: each
    /// event is handed to it through `hand`, which answers whether the model
    /// is still there to take it, and every reply its model makes — to an
    /// event, or for something its reader did — comes back on `replies`, one
    /// route, in the order the model made them, and is carried out in that
    /// order. No event is handed out while the one before it is unanswered,
    /// so what an event leaves is settled by its own reply.
    ///
    /// The rule that keeps this sound with the model elsewhere: an answer is
    /// judged still awaited at one moment only, as it is handed out — an
    /// answer from a Server the Outlook has turned from, one for a Session
    /// left, an attach the reader moved on from, what a stream let go of or
    /// replaced sent — against the replies carried out by then, and goes out
    /// stamped with how many of those moved what answers are judged by. The
    /// model takes it only where its [`crate::Replier`] has made no such
    /// reply since, and otherwise refuses it ([`crate::Reply::refusing`]); a
    /// refused answer waits, and is judged afresh, and stamped afresh, as it
    /// goes out again, or dropped whole where it is no longer awaited. So
    /// whatever the model takes was judged against everything its reader had
    /// done, and a drop is the one the TUI, driving the runtime inline, would
    /// have made had the answer arrived at the moment the runtime judged it.
    ///
    /// A refusal asks for nothing back: whatever the model wants kept rides on
    /// the reply that answers the event, or on any other, and a reply that
    /// only says what is wanted, or that the Client is where it was, is not
    /// counted, so it never makes the model refuse again. Only what the
    /// reader does can, and a refused answer goes out again as soon as the
    /// reader is still. An uncounted reply that answers an event does move
    /// something — it adopts the stream an attach brought, or lets go of the
    /// attach — and that is sound because of the gate: nothing else is out
    /// while the event it answers is, so nothing else was judged before it.
    ///
    /// What a Client driven so owes the runtime, which nothing here can
    /// check for it:
    ///
    /// - **Every reply through its one [`crate::Replier`]**, and each act of
    ///   the reader's replied to as it is applied, before its model takes
    ///   anything else: a reply put off lets the `Replier` say an answer
    ///   judged before the act may still be taken.
    /// - **Each handed event taken through [`crate::Replier::take`]**, which
    ///   answers the event to apply or sends its refusal; a Client asking
    ///   [`crate::Replier::takes`] itself refuses with
    ///   [`crate::Reply::refusing`] where it says no.
    /// - **The asks each of its model's outcomes owes** ([`crate::owed`]): a
    ///   Session ended, `EndSubscription`; one left, `LeaveSession`; one
    ///   opened, `ViewAndAttach`; the Outlook turned, `TurnOutlook`; a
    ///   lifecycle event answered with no Session open, `Detach`; a stream's
    ///   end answered, `Subscribe` for the Session still open; and what the
    ///   entrance asks of a Server.
    /// - **What it wants kept on the reply that answers an event**, as well
    ///   as on any other: a one-shot deadline that has fired is otherwise
    ///   armed again by a reply made before the model took its firing, and
    ///   fires once more.
    ///
    /// It ends when `hand` says the model is gone, a reply says so, or
    /// `replies` closes.
    pub async fn run(
        mut self,
        mut hand: impl FnMut(Handed<C>) -> bool,
        mut replies: Replies<C>,
    ) -> Result<()> {
        let mut gate = Gate::default();
        let ended = loop {
            let flow = tokio::select! {
                handed = self.next(), if gate.open() => match handed {
                    Ok(handed) => {
                        gate.handed(handed.ticket);
                        if hand(handed) {
                            ControlFlow::Continue(())
                        } else {
                            ControlFlow::Break(())
                        }
                    }
                    Err(error) => break Err(error),
                },
                reply = replies.next() => match reply {
                    Some(reply) => {
                        gate.replied(&reply);
                        self.carry_out(reply)
                    }
                    None => ControlFlow::Break(()),
                },
            };
            if flow.is_break() {
                break Ok(());
            }
        };
        self.shutdown();
        ended
    }

    /// Lets go of what the Client holds for the run.
    pub fn shutdown(&mut self) {
        self.client.shutdown();
    }

    /// Takes over `subscription` as the open Session's stream, for a test of
    /// what a Client does with a stream already in hand.
    #[cfg(any(test, feature = "test-support"))]
    pub fn adopt_for_tests(&mut self, subscription: SessionSubscription) {
        self.tasks.adopt(None, subscription);
    }

    /// The open Session's stream, where one is held, for a test to read.
    #[cfg(any(test, feature = "test-support"))]
    pub fn subscription_for_tests(&mut self) -> Option<&mut SessionSubscription> {
        self.tasks.subscription.as_mut()
    }

    /// The Session a subscription is being established for, if any.
    #[cfg(any(test, feature = "test-support"))]
    pub fn subscribing_for_tests(&self) -> Option<&SessionReference> {
        self.tasks.subscribing()
    }

    /// The next event of the open Session's stream alone, taken as
    /// [`Self::next`] takes it, or `None` where no stream is held: for a test
    /// whose managed Client reports no lifecycle.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn next_session_event_for_tests(&mut self) -> Result<Option<Handed<C>>> {
        let Some(subscription) = self.tasks.subscription.as_mut() else {
            return Ok(None);
        };
        let event = subscription.next().await;
        Ok(self
            .session_stream(event)?
            .map(|event| self.hand_out(event)))
    }

    /// Numbers `event` as it is handed out, with what the reply naming its
    /// ticket settles.
    fn hand_out(&mut self, event: Event<C>) -> Handed<C> {
        self.handed = self.handed.wrapping_add(1);
        let ticket = Ticket(self.handed);
        let Taking { judgment, settling } = std::mem::take(&mut self.taking);
        let judged_after = judgment.as_ref().map(|_| self.carried);
        self.answering = Some(Answering {
            ticket,
            judgment,
            settling,
        });
        Handed::new(ticket, event, judged_after)
    }

    /// Settles what an event answered left: where its Client took it, the
    /// attach it answers is let go of and its stream adopted, or the Session
    /// it made subscribed to, as the reply says the Client is; where its
    /// Client refused it, having made a reply since it was judged, it waits
    /// to be judged afresh as it is handed out again.
    fn answered(&mut self, answering: Answering, refused: Option<Event<C>>) {
        let Answering {
            judgment, settling, ..
        } = answering;
        if let Some(event) = refused {
            self.again = Some((event, Taking { judgment, settling }));
            return;
        }
        if let Some(Judgment::Attach(operation)) = judgment {
            let _ = self.tasks.settle_attach(operation);
        }
        if let Some(settling) = settling {
            self.settle(settling);
        }
    }

    /// Whether what `judgment` says an answer answers is still awaited, as
    /// the Client stood as it last replied.
    fn still_awaited(&self, judgment: &Judgment) -> bool {
        match judgment {
            Judgment::Outlook(outlook) => &self.whereabouts.outlook == outlook,
            Judgment::InView(origin) => self.whereabouts.origin_in_view() == origin,
            Judgment::Session(session) => self.whereabouts.session.as_ref() == Some(session),
            Judgment::Attach(operation) => self.tasks.awaits_attach(*operation),
            Judgment::Stream(stream) => self.tasks.stream == *stream,
        }
    }

    /// Takes the answer being taken as still awaited for `judgment`, or
    /// drops it, and what it would have left, where it is not.
    fn judge(&mut self, judgment: Judgment) -> Option<()> {
        if self.still_awaited(&judgment) {
            self.taking.judgment = Some(judgment);
            Some(())
        } else {
            self.taking = Taking::default();
            None
        }
    }

    /// Settles what an answered event left, as the reply answering it says
    /// the Client stands.
    fn settle(&mut self, settling: Settling) {
        match settling {
            Settling::Attached {
                reference,
                subscription,
            } => {
                if self.whereabouts.session.as_ref() == Some(&reference) {
                    self.tasks.adopt(Some(reference), subscription);
                    self.tasks.abort_subscribing();
                }
            }
            // A reader who left this creation for another Session is
            // watching that one. Taking its stream away for a Session they
            // are not in would be the late answer pulling them back by
            // another route.
            Settling::Created {
                outlook,
                session_id,
            } => {
                let open = self
                    .whereabouts
                    .session
                    .as_ref()
                    .map(|session| session.session_id);
                if open == Some(session_id) {
                    self.tasks.resubscribe(
                        self.commands_for(outlook.clone()),
                        SessionReference::new(outlook, session_id),
                        &self.arrivals,
                    );
                }
            }
        }
    }

    /// Keeps the streams the Client follows and the timers that wake it to
    /// what it now wants.
    fn keep(&mut self, wants: &Wants) {
        if let Some(request) = &wants.skills {
            let origin = self.whereabouts.origin_in_view().clone();
            self.tasks.list_skills_if_needed(
                self.commands_for(origin.clone()),
                origin,
                request.clone(),
                &self.arrivals,
            );
        }
        self.tasks
            .follow_subagent_tree(&self.managed, wants.subagent_tree.clone(), &self.arrivals);
        self.tasks.abort_unawaited_thumbnails(&wants.thumbnails);
        self.tasks.abort_unawaited_forge_media(&wants.forge_media);
        self.tasks
            .abort_unawaited_visual_stills(&wants.visual_stills);
        self.tasks
            .abort_unawaited_visual_documents(&wants.visual_documents);
        self.tasks
            .abort_unawaited_visual_exports(&wants.visual_exports);
        sync_reconnect_grace(
            &mut self.reconnecting,
            &wants.awaiting_reconnecting,
            self.timings.reconnect_grace,
        );
        // Local uses `reconnect_grace` (1 s); Remotes use `unreachable_after` (3 s).
        self.grace
            .retain(|(armed, _)| wants.awaiting_grace.contains(armed));
        for outlook in &wants.awaiting_grace {
            if self.grace.iter().any(|(armed, _)| armed == outlook) {
                continue;
            }
            let delay = if *outlook == Origin::Local {
                self.timings.reconnect_grace
            } else {
                self.timings.unreachable_after
            };
            self.grace
                .push((outlook.clone(), Box::pin(tokio::time::sleep(delay))));
        }
        self.grace.sort_by_key(|(_, sleep)| sleep.deadline());
        sync_deadline(&mut self.opening_loading, wants.opening_loading);
        sync_deadline(&mut self.tree_loading, wants.tree_loading);
        sync_deadline(&mut self.notification_hold, wants.notification_hold);
        if !wants.ticking {
            self.tick = None;
        } else if self.tick.is_none() {
            self.tick = Some(Box::pin(tokio::time::sleep(self.timings.tick)));
        }
    }

    fn commands_for(&self, outlook: Origin) -> SessionCommands {
        self.managed.session_commands_for(outlook)
    }

    fn take(&mut self, source: Source<C>) -> Result<Option<Event<C>>> {
        self.taking = Taking::default();
        Ok(match source {
            Source::Lifecycle(event) => {
                let event = event.ok_or_else(|| anyhow!("managed client stopped unexpectedly"))?;
                Some(self.lifecycle(event))
            }
            Source::Reconnecting(outlook) => {
                self.reconnecting.retain(|(armed, _)| armed != &outlook);
                Some(Event::Runtime(RuntimeEvent::ReconnectingElapsed(outlook)))
            }
            Source::Grace(outlook) => {
                self.grace.retain(|(armed, _)| armed != &outlook);
                Some(Event::Runtime(RuntimeEvent::GraceElapsed(outlook)))
            }
            Source::OpeningLoading => {
                self.opening_loading = None;
                Some(Event::Runtime(RuntimeEvent::OpeningLoadingDelayElapsed))
            }
            Source::TreeLoading => {
                self.tree_loading = None;
                Some(Event::Runtime(RuntimeEvent::TreeLoadingDelayElapsed))
            }
            Source::NotificationHold => {
                self.notification_hold = None;
                Some(Event::Runtime(RuntimeEvent::NotificationHoldElapsed))
            }
            Source::Tick => {
                self.tick = Some(Box::pin(tokio::time::sleep(self.timings.tick)));
                Some(Event::Runtime(RuntimeEvent::Tick))
            }
            Source::Session(event) => self.session_stream(event)?,
            Source::Arrival(arrival) => {
                let arrival = arrival.ok_or_else(|| anyhow!("runtime task channel stopped"))?;
                self.arrival(arrival)
            }
            Source::Thumbnail(thumbnail) => {
                let thumbnail =
                    thumbnail.ok_or_else(|| anyhow!("thumbnail task channel stopped"))?;
                Some(Event::Thumbnail {
                    request: thumbnail.request,
                    attachment_id: thumbnail.attachment_id,
                    at: thumbnail.at,
                    drawable: thumbnail.drawable,
                })
            }
            Source::Own(answer) => {
                let answer = answer.ok_or_else(|| anyhow!("Client task channel stopped"))?;
                self.client.answered(&answer, &self.whereabouts);
                Some(Event::Own(answer))
            }
        })
    }

    fn lifecycle(&mut self, event: ManagedEvent) -> Event<C> {
        // A channel belongs to one runtime and one uninterrupted local
        // attachment. Dropping its receiver also discards queued answers,
        // even when the next server reuses a name or request serial.
        match &event {
            ManagedEvent::Connecting
            | ManagedEvent::Connected(_)
            | ManagedEvent::Recovering(_)
            | ManagedEvent::ServerShutdown(_)
            | ManagedEvent::Fatal(_) => {
                self.interactive = None;
                self.server_run = match &event {
                    ManagedEvent::Connected(health) => Some(health.instance_id),
                    _ => None,
                };
                self.client.access_detached();
                (self.access_answers, self.access_answered) = unbounded_channel();
            }

            _ => {}
        }
        if matches!(&event, ManagedEvent::Connecting) {
            self.tasks.reset_skill_listing();
        }
        if let ManagedEvent::Remotes(remotes) = &event {
            let changed = self.known_remotes.hear(remotes.clone());
            self.arrivals
                .refusals()
                .know_access(KnownAccess::of(remotes));
            for name in &changed.removed {
                let removed = Origin::Remote(name.clone());
                self.grace.retain(|(outlook, _)| *outlook != removed);
            }
            let renames = RemoteRenames::from_renamed(&changed.renamed);
            if !renames.is_empty() {
                for (outlook, _) in &mut self.grace {
                    renames.apply_origin(outlook);
                }
            }
        }
        // A Client connecting is what asks the local server to discover the
        // Models it has not yet heard from this process; the answer lands as
        // Model Catalog events, so nothing waits on the request itself.
        if matches!(&event, ManagedEvent::Connected(_)) {
            let commands = self.managed.session_commands();
            tokio::spawn(async move {
                if let Err(error) = commands.warm_models().await {
                    tracing::warn!("could not warm the model catalog on connect: {error:#}");
                }
            });
        }
        Event::Runtime(RuntimeEvent::Lifecycle(event))
    }

    fn session_stream(
        &mut self,
        event: Option<Result<SessionEvent, SessionStreamError>>,
    ) -> Result<Option<Event<C>>> {
        self.taking = Taking::default();
        // Its failure is news of the Session it is of, wherever the Landing
        // stands.
        let origin = self
            .tasks
            .stream_of()
            .or(self.whereabouts.session.as_ref())
            .map_or_else(
                || self.whereabouts.origin_in_view().clone(),
                |session| self.known_remotes.resolve_origin(&session.origin),
            );
        let event = match event {
            Some(Ok(event)) => {
                // What a stream sends is awaited while it is the stream held,
                // which the reader's leaving or opening another Session ends.
                self.taking.judgment = Some(Judgment::Stream(self.tasks.stream));
                RuntimeEvent::Session(event)
            }
            Some(Err(error)) => {
                if let Some(event) = remote_failure_from_session_error(&error) {
                    self.tasks.end_subscription();
                    RuntimeEvent::SessionStreamFailed { origin, event }
                } else if error.is_remote_removed() {
                    // The local Server no longer holds the Remote this Session
                    // stream was opened against (removed or renamed). End the
                    // subscription cleanly without retrying or failing the
                    // Client; the Server's Remotes listing says what became of
                    // it.
                    self.tasks.end_subscription();
                    RuntimeEvent::SessionStreamFailed {
                        origin,
                        event: ManagedEvent::RemoteRemoved,
                    }
                } else if let Some(session_id) = error.deleted_session() {
                    // The stream is finished, whichever Session is open by
                    // now. Its news lands as the catalog's would: the
                    // catalog may be behind it, or never bring it at all.
                    self.tasks.end_subscription();
                    RuntimeEvent::SessionStreamFailed {
                        origin,
                        event: ManagedEvent::SessionDeleted(SessionDeleted { session_id }),
                    }
                } else if !error.is_recoverable() {
                    return Err(error.into());
                } else {
                    self.recover_session_stream()
                }
            }
            None => self.recover_session_stream(),
        };
        Ok(Some(Event::Runtime(event)))
    }

    /// The Session stream dropped: it is let go, and the Client asks for it
    /// again, an attempt already in flight being left to finish rather than
    /// restarted.
    fn recover_session_stream(&mut self) -> RuntimeEvent {
        self.tasks.end_subscription();
        // Its end is still news for the Session open while no other stream
        // has been adopted since, as an attach of another Session would.
        self.taking.judgment = Some(Judgment::Stream(self.tasks.stream));
        RuntimeEvent::SessionStreamEnded
    }

    fn arrival(&mut self, arrival: Arrival) -> Option<Event<C>> {
        let event = match arrival {
            Arrival::Submission(result) => self.submission(result)?,
            Arrival::Picker(result) => self.picker(result)?,
            Arrival::Skills(SkillCatalogResult::Listed {
                outlook,
                request,
                catalog,
            }) => {
                let origin = self.known_remotes.resolve_origin(&outlook);
                self.judge(Judgment::InView(origin))?;
                RuntimeEvent::SkillsListed { request, catalog }
            }
            Arrival::Skills(SkillCatalogResult::Failed {
                outlook,
                request,
                error,
            }) => {
                let origin = self.known_remotes.resolve_origin(&outlook);
                self.judge(Judgment::InView(origin))?;
                RuntimeEvent::SkillListingFailed { request, error }
            }
            Arrival::Workspace(result) => {
                self.tasks
                    .finish_workspace_resolution(result.surface, result.request_id);
                RuntimeEvent::WorkspaceResolved {
                    outlook: self.known_remotes.resolve_origin(&result.outlook),
                    surface: result.surface,
                    request_id: result.request_id,
                    result: result.result,
                }
            }
            Arrival::Catalog { origin, id, event } => {
                if id != 0 && !self.tasks.is_current_catalog_origin(&origin, id) {
                    return None;
                }
                if matches!(
                    event,
                    ManagedEvent::RemoteRemoved | ManagedEvent::RemoteFailed { .. }
                ) {
                    self.tasks.finish_catalog_origin(&origin, id);
                }
                RuntimeEvent::Catalog { origin, event }
            }
            Arrival::CatalogEnded { origin, id } => {
                self.tasks.finish_catalog_origin(&origin, id);
                return None;
            }
            Arrival::Tree { through, event } => RuntimeEvent::SubagentTree { through, event },
            // Adopting a subscription changes nothing a Client shows, so it
            // is the one arrival handed out as nothing at all.
            Arrival::Connected {
                reference,
                subscription,
            } => {
                self.tasks.finish_subscribing(&reference);
                if self.whereabouts.session.as_ref() == Some(&reference) {
                    self.tasks.adopt(Some(reference), subscription);
                }
                return None;
            }
            Arrival::Answer(RuntimeEvent::PairingFinished(run, _, _)) if run != self.server_run => {
                return None;
            }
            Arrival::Answer(mut event) => {
                match &mut event {
                    RuntimeEvent::WorkspaceDescriptionSaved { origin, .. }
                    | RuntimeEvent::WorkspaceIconSet { origin, .. }
                    | RuntimeEvent::WorkspaceIconSetFailed { origin, .. } => {
                        *origin = self.known_remotes.resolve_origin(origin);
                    }
                    RuntimeEvent::ApprovalPostureUpdated { session }
                    | RuntimeEvent::ApprovalPostureUpdateFailed { session, .. }
                    | RuntimeEvent::SessionTitleSaved { session }
                    | RuntimeEvent::SessionTitleSetFailed { session, .. }
                    | RuntimeEvent::SessionDeleted { session }
                    | RuntimeEvent::SessionDeletionFailed { session, .. }
                    | RuntimeEvent::SessionIconSet { session }
                    | RuntimeEvent::SessionIconSetFailed { session, .. } => {
                        session.origin = self.known_remotes.resolve_origin(&session.origin);
                    }
                    _ => {}
                }
                event
            }
        };
        Some(Event::Runtime(event))
    }

    /// What a Session's Server answered, dropped where the Client has
    /// turned from the Server that answered or left the Session it answers
    /// for.
    fn submission(&mut self, result: SubmissionResult) -> Option<RuntimeEvent> {
        Some(match result {
            SubmissionResult::CheckoutPrepared {
                outlook: answered,
                attempt,
                prompt_id,
                result,
            } => {
                let answered = self.known_remotes.resolve_origin(&answered);
                self.judge(Judgment::Outlook(answered))?;
                RuntimeEvent::CheckoutPrepared {
                    attempt,
                    prompt_id,
                    result,
                }
            }
            SubmissionResult::CheckoutPreparationFailed {
                outlook: answered,
                attempt,
                prompt_id,
                failure,
            } => {
                let answered = self.known_remotes.resolve_origin(&answered);
                self.judge(Judgment::Outlook(answered))?;
                RuntimeEvent::CheckoutPreparationFailed {
                    attempt,
                    prompt_id,
                    failure,
                }
            }
            SubmissionResult::SessionCreated {
                outlook: answered,
                snapshot,
            } => {
                self.tasks.finish_creation();
                let answered = self.known_remotes.resolve_origin(&answered);
                self.judge(Judgment::Outlook(answered.clone()))?;
                self.taking.settling = Some(Settling::Created {
                    outlook: answered,
                    session_id: snapshot.session.id,
                });
                RuntimeEvent::SessionCreated(snapshot)
            }
            SubmissionResult::PromptAdmitted { session, prompt_id } => {
                let session = self.known_remotes.resolve_reference(&session);
                RuntimeEvent::PromptAdmitted { session, prompt_id }
            }
            SubmissionResult::PromptDeliveryFailed {
                outlook: answered,
                session,
                creation_attempt,
                prompt_id,
                code,
                error,
            } => {
                match session {
                    // Heard wherever the reader is by now: the Prompt goes
                    // back to the draft of the Session it was written in.
                    Some(session) => RuntimeEvent::PromptAdmissionFailed {
                        session: self.known_remotes.resolve_reference(&session),
                        prompt_id,
                        error,
                    },
                    None => {
                        let answered = self.known_remotes.resolve_origin(&answered);
                        self.judge(Judgment::Outlook(answered))?;
                        let attempt = creation_attempt
                            .expect("session creation failure carries creation attempt");
                        if !self.tasks.take_creation_failure(attempt) {
                            return None;
                        }
                        RuntimeEvent::SessionCreationFailed {
                            attempt,
                            prompt_id,
                            code,
                            error,
                        }
                    }
                }
            }
            // What succeeded reaches every Client on the Session's stream.
            SubmissionResult::OperationSucceeded => return None,
            SubmissionResult::SessionSettled(session) => RuntimeEvent::SessionSettled {
                session: self.known_remotes.resolve_reference(&session),
            },
            // Said beneath the composer it was asked from alone, whichever
            // Server the Session it was asked of lives on.
            SubmissionResult::OperationFailed {
                session: _,
                asked_from,
                error,
            } => {
                let asked_from = asked_from
                    .as_ref()
                    .map(|reference| self.known_remotes.resolve_reference(reference));
                RuntimeEvent::SessionOperationFailed { asked_from, error }
            }
            // Heard wherever the reader is by now: cancelling a queued Prompt
            // for editing tracks per-prompt awaited state that must drop even
            // if the reader opened another Session while the cancel was in
            // flight, while the error is shown only beneath that Session's
            // composer if it is still open.
            SubmissionResult::PromptCancelFailed {
                session,
                prompt_id,
                error,
            } => RuntimeEvent::PromptCancelFailed {
                session: self.known_remotes.resolve_reference(&session),
                prompt_id,
                error,
            },
            // Heard wherever the reader is by now: the answer is what
            // ends the Move's being in flight, and is said only beneath the
            // composer of the Session it was asked of.
            SubmissionResult::SessionMoved { session, outcome } => RuntimeEvent::SessionMoved {
                session: self.known_remotes.resolve_reference(&session),
                outcome,
            },
            SubmissionResult::SessionMoveFailed { session, error } => {
                RuntimeEvent::SessionMoveFailed {
                    session: self.known_remotes.resolve_reference(&session),
                    error,
                }
            }
            SubmissionResult::LandingAgentSelectionConfirmed {
                outlook: answered,
                selection,
            } => {
                let answered = self.known_remotes.resolve_origin(&answered);
                self.judge(Judgment::Outlook(answered))?;
                RuntimeEvent::LandingAgentSelectionConfirmed(selection)
            }
            SubmissionResult::LandingAgentSelectionConfirmationFailed {
                outlook: answered,
                error,
            } => {
                let answered = self.known_remotes.resolve_origin(&answered);
                self.judge(Judgment::Outlook(answered))?;
                RuntimeEvent::LandingAgentSelectionConfirmationFailed(error)
            }
            SubmissionResult::AgentSelectionUpdated {
                session,
                operation_id,
                selection,
            } => {
                let session = self.known_remotes.resolve_reference(&session);
                self.judge(Judgment::Session(session))?;
                RuntimeEvent::AgentSelectionUpdated {
                    operation_id,
                    selection,
                }
            }
            SubmissionResult::AgentSelectionUpdateFailed {
                session,
                operation_id,
                error,
            } => {
                let session = self.known_remotes.resolve_reference(&session);
                self.judge(Judgment::Session(session))?;
                RuntimeEvent::AgentSelectionUpdateFailed {
                    operation_id,
                    error,
                }
            }
            SubmissionResult::ApprovalReconciled {
                session,
                id,
                snapshot,
                error,
            } => RuntimeEvent::ApprovalSubmissionReconciled {
                session,
                id,
                snapshot,
                error,
            },
            SubmissionResult::QuestionnaireReconciled {
                session,
                id,
                snapshot,
                error,
            } => RuntimeEvent::QuestionnaireSubmissionReconciled {
                session,
                id,
                snapshot,
                error,
            },
            SubmissionResult::WorkspaceDescriptionSetFailed {
                origin,
                workspace_id,
                error,
            } => RuntimeEvent::WorkspaceDescriptionSetFailed {
                origin: self.known_remotes.resolve_origin(&origin),
                workspace_id,
                error,
            },
            SubmissionResult::CheckoutRemoval {
                outlook,
                request_id,
                result,
            } => {
                let outlook = self.known_remotes.resolve_origin(&outlook);
                self.judge(Judgment::Outlook(outlook))?;
                RuntimeEvent::CheckoutRemoval { request_id, result }
            }
        })
    }

    fn picker(&mut self, result: ListingOrAttach) -> Option<RuntimeEvent> {
        Some(match result {
            ListingOrAttach::Listed { request, sessions } => {
                self.tasks.finish_listing_sessions(&request);
                RuntimeEvent::SessionsListed { request, sessions }
            }
            ListingOrAttach::ListingFailed { request, error } => {
                self.tasks.finish_listing_sessions(&request);
                RuntimeEvent::SessionListingFailed { request, error }
            }
            ListingOrAttach::WorkspacesListed { request, listing } => {
                self.tasks.finish_listing_workspaces(&request);
                RuntimeEvent::WorkspacesListed { request, listing }
            }
            ListingOrAttach::WorkspaceListingFailed { request, error } => {
                self.tasks.finish_listing_workspaces(&request);
                RuntimeEvent::WorkspaceListingFailed { request, error }
            }
            ListingOrAttach::ModelsListed { request, catalog } => {
                RuntimeEvent::ModelsListed { request, catalog }
            }
            ListingOrAttach::ModelsRefreshed { request, catalog } => {
                self.tasks.finish_listing_models(&request);
                RuntimeEvent::ModelsRefreshed { request, catalog }
            }
            ListingOrAttach::ModelListingFailed { request, error } => {
                self.tasks.finish_listing_models(&request);
                RuntimeEvent::ModelListingFailed { request, error }
            }
            // An attach the reader moved on from is dropped whole, before
            // anything reads it: its snapshot never becomes the open
            // Session, its subscription goes with it rather than replacing
            // the one still open, and its failure is never shown them.
            ListingOrAttach::Attached {
                reference,
                operation,
                snapshot,
                subscription,
            } => {
                self.judge(Judgment::Attach(operation))?;
                self.taking.settling = Some(Settling::Attached {
                    reference: reference.clone(),
                    subscription,
                });
                RuntimeEvent::SessionAttached {
                    reference,
                    snapshot,
                }
            }
            ListingOrAttach::AttachFailed {
                reference,
                operation,
                failure,
            } => {
                self.judge(Judgment::Attach(operation))?;
                RuntimeEvent::SessionAttachFailed { reference, failure }
            }
        })
    }

    fn ask(&mut self, ask: Ask<C>) -> ControlFlow<()> {
        match ask {
            Ask::Exit => return ControlFlow::Break(()),
            Ask::Model(transition) => self.model(transition),
            Ask::Runtime(request) => self.runtime(request),
            Ask::Thumbnail {
                request,
                origin,
                attachment_id,
                at,
            } => {
                let task = spawn_thumbnail::<C>(
                    self.commands_for(origin),
                    request,
                    attachment_id,
                    at,
                    self.thumbnails.clone(),
                );
                self.tasks.fetch_thumbnail(request, task);
            }
            Ask::Own(request) => self.client.carry_out(
                request,
                OwnRequestContext::new(
                    &self.managed,
                    &self.whereabouts,
                    self.arrivals.refusals(),
                    &self.answers,
                    &self.access_answers,
                    self.server_run,
                    self.notice_claimant,
                ),
            ),
        }
        ControlFlow::Continue(())
    }

    fn model(&mut self, transition: ClientTransition) {
        match transition {
            ClientTransition::Continue => {}
            ClientTransition::AdmitPrompt { session, request } => spawn_prompt_admission(
                self.commands_for(session.origin.clone()),
                session,
                request,
                self.arrivals.clone(),
            ),
            ClientTransition::PrepareCheckout {
                attempt,
                prompt_id,
                request,
            } => {
                let outlook = self.whereabouts.outlook.clone();
                spawn_checkout_preparation(
                    self.commands_for(outlook.clone()),
                    outlook,
                    attempt,
                    prompt_id,
                    request,
                    self.arrivals.clone(),
                );
            }
            ClientTransition::CreateSession { attempt, request } => {
                let outlook = self.whereabouts.outlook.clone();
                let handle = spawn_session_creation(
                    self.commands_for(outlook.clone()),
                    outlook,
                    attempt,
                    request,
                    self.arrivals.clone(),
                );
                self.tasks.replace_creation(attempt, handle);
            }
            ClientTransition::PromotePrompt { session, prompt_id } => self.operation(
                session.clone(),
                SessionOperation::PromotePrompt {
                    session_id: session.session_id,
                    prompt_id,
                },
            ),
            ClientTransition::CancelPrompt { session, prompt_id } => self.operation(
                session.clone(),
                SessionOperation::CancelPrompt {
                    session_id: session.session_id,
                    prompt_id,
                },
            ),
            ClientTransition::InterruptSession { session } => {
                let session_id = session.session_id;
                self.operation(session, SessionOperation::InterruptSession { session_id });
            }
            ClientTransition::CompactSession { session, request } => {
                let session_id = session.session_id;
                self.operation(
                    session,
                    SessionOperation::CompactSession {
                        session_id,
                        request,
                    },
                );
            }
            ClientTransition::MoveSession { session, request } => {
                let session_id = session.session_id;
                self.operation(
                    session,
                    SessionOperation::MoveSession {
                        session_id,
                        request,
                    },
                );
            }
            ClientTransition::SettleSession { session, settled } => {
                let session_id = session.session_id;
                self.operation(
                    session,
                    SessionOperation::SettleSession {
                        session_id,
                        settled,
                    },
                );
            }
            ClientTransition::ViewSession(session) => {
                spawn_session_view(self.commands_for(session.origin.clone()), session);
            }
            ClientTransition::ConfirmLandingAgentSelection(selection) => {
                let outlook = self.whereabouts.outlook.clone();
                spawn_landing_agent_selection_confirmation(
                    self.commands_for(outlook.clone()),
                    outlook,
                    selection,
                    self.arrivals.clone(),
                );
            }
            ClientTransition::UpdateAgentSelection { session, request } => {
                spawn_agent_selection_update(
                    self.commands_for(session.origin.clone()),
                    session,
                    request,
                    self.arrivals.clone(),
                );
            }
            ClientTransition::SubmitDecision {
                session,
                id,
                decision,
            } => {
                let session_id = session.session_id;
                self.operation(
                    session,
                    SessionOperation::SubmitDecision {
                        session_id,
                        id,
                        decision,
                    },
                );
            }
            ClientTransition::SubmitQuestionnaire {
                session,
                id,
                submission,
            } => {
                let session_id = session.session_id;
                self.operation(
                    session,
                    SessionOperation::SubmitQuestionnaire {
                        session_id,
                        id,
                        submission,
                    },
                );
            }
        }
    }

    fn operation(&self, session: SessionReference, operation: SessionOperation) {
        spawn_session_operation(
            self.commands_for(session.origin.clone()),
            session,
            self.whereabouts.session.clone(),
            operation,
            self.arrivals.clone(),
        );
    }

    fn discover(
        &self,
        ticket: shaman_client_model::discovery::ConnectRequest,
        address: Option<String>,
    ) {
        let local = self.managed.attached_administration(self.server_run);
        let arrivals = self.arrivals.clone();
        tokio::spawn(async move {
            let answer = crate::relays::discover(local, address).await;
            let _ = arrivals.send(Arrival::Answer(RuntimeEvent::Discovery(ticket, answer)));
        });
    }

    fn runtime(&mut self, request: RuntimeRequest) {
        match request {
            RuntimeRequest::EndSubscription => self.tasks.end_subscription(),
            RuntimeRequest::Detach => self.tasks.detach(),
            RuntimeRequest::LeaveSession => self.tasks.leave_session(),
            RuntimeRequest::Subscribe(reference) => self.tasks.subscribe_if_idle(
                self.commands_for(reference.origin.clone()),
                reference,
                &self.arrivals,
            ),
            RuntimeRequest::Resubscribe(reference) => self.tasks.resubscribe(
                self.commands_for(reference.origin.clone()),
                reference,
                &self.arrivals,
            ),
            RuntimeRequest::Attach(reference) => {
                self.tasks.attach(
                    self.commands_for(reference.origin.clone()),
                    reference,
                    &self.arrivals,
                );
            }
            RuntimeRequest::ViewAndAttach(reference) => {
                let commands = self.commands_for(reference.origin.clone());
                spawn_session_view(commands.clone(), reference.clone());
                self.tasks.attach(commands, reference, &self.arrivals);
            }
            RuntimeRequest::ListSessions(request) => self.list_sessions(request),
            RuntimeRequest::ListWorkspaces(request) => {
                let commands = self.commands_for(request.outlook().clone());
                self.tasks
                    .list_workspaces(commands, request, &self.arrivals);
            }
            RuntimeRequest::ReconcileCatalogOrigins {
                catalog_origins,
                requests,
            } => {
                self.tasks.reconcile_catalog_origins(
                    &self.managed,
                    catalog_origins,
                    &self.arrivals,
                );
                for request in requests {
                    self.list_sessions(request);
                }
            }
            RuntimeRequest::RetryCatalogOrigin(request) => {
                let commands = self.commands_for(request.outlook().clone());
                self.tasks
                    .retry_catalog_origin(&self.managed, commands, request, &self.arrivals);
            }
            RuntimeRequest::TurnOutlook { catalog_origins } => {
                self.tasks.leave_session();
                self.tasks.reset_skill_listing();
                self.tasks.reconcile_catalog_origins(
                    &self.managed,
                    catalog_origins,
                    &self.arrivals,
                );
                self.tasks.reset_workspace_resolutions();
            }
            RuntimeRequest::RefreshSkills { outlook, request } => self.tasks.refresh_skills(
                self.commands_for(outlook.clone()),
                outlook,
                request,
                &self.arrivals,
            ),
            RuntimeRequest::ResolveWorkspace {
                outlook,
                surface,
                request_id,
                request,
            } => self.tasks.resolve_workspace(
                self.commands_for(outlook.clone()),
                outlook,
                surface,
                request_id,
                request,
                &self.arrivals,
            ),
            RuntimeRequest::ResolveRecentWorkspace {
                request_id,
                request,
            } => self.tasks.resolve_recent_workspace(
                self.managed.administration(),
                request_id,
                request,
                &self.arrivals,
            ),
            RuntimeRequest::ResolveSidekickWorkspace {
                outlook,
                request_id,
            } => self.tasks.resolve_sidekick_workspace(
                self.commands_for(outlook.clone()),
                outlook,
                request_id,
                &self.arrivals,
            ),
            RuntimeRequest::CancelWorkspaceResolution(surface) => {
                self.tasks.cancel_workspace_resolution(surface);
            }
            RuntimeRequest::ReadClipboard(paste) => {
                let arrivals = self.arrivals.clone();
                self.client.read_clipboard(Box::new(move |read| {
                    let _ =
                        arrivals.send(Arrival::Answer(RuntimeEvent::ClipboardRead { paste, read }));
                }));
            }
            RuntimeRequest::UploadAttachment { paste, origin, png } => spawn_attachment_upload(
                self.commands_for(origin),
                paste,
                png,
                self.arrivals.clone(),
            ),
            RuntimeRequest::CheckAttachments {
                check,
                origin,
                attachments,
            } => spawn_attachment_check(
                self.commands_for(origin),
                check,
                attachments,
                self.arrivals.clone(),
            ),
            RuntimeRequest::ReadContextBreakdown {
                session,
                request_id,
            } => spawn_context_breakdown_read(
                self.commands_for(session.origin),
                session.session_id,
                request_id,
                self.arrivals.clone(),
            ),
            RuntimeRequest::ReadFileChangeDiffs {
                session,
                activity_id,
                revision,
            } => spawn_file_change_diffs_read(
                self.commands_for(session.origin.clone()),
                session,
                activity_id,
                revision,
                self.arrivals.clone(),
            ),
            RuntimeRequest::Update(ask) => crate::spawn::spawn_update_ask(
                self.managed.administration(),
                self.commands_for(Origin::Local),
                ask,
                self.notice_claimant,
                self.apply_spawn,
                self.updates.clone(),
                self.arrivals.clone(),
            ),
            RuntimeRequest::RemoteEdit(edit) => {
                let local = self.managed.attached_administration(self.server_run);
                let arrivals = self.arrivals.clone();
                tokio::spawn(async move {
                    let event = crate::access::edit_remote(&local, edit).await;
                    let _ = arrivals.send(Arrival::Answer(event));
                });
            }
            RuntimeRequest::Interactive(start) => {
                self.interactive = Some(crate::interactive::spawn(
                    self.managed.attached_administration(self.server_run),
                    start,
                    self.arrivals.clone(),
                ));
            }
            RuntimeRequest::VerifyInteractive(request) => {
                if let Some(owner) = self
                    .interactive
                    .as_ref()
                    .filter(|o| o.id == request.owner_id)
                {
                    owner.verify(
                        self.managed.attached_administration(self.server_run),
                        request,
                        self.arrivals.clone(),
                    );
                }
            }
            RuntimeRequest::EndInteractive(id) => {
                if let Some(owner) = self.interactive.take_if(|o| o.id == id) {
                    owner.cancel(
                        self.managed.attached_administration(self.server_run),
                        self.arrivals.clone(),
                    );
                }
            }
            RuntimeRequest::KeepInteractive(id) => {
                self.interactive.take_if(|o| Some(o.id) != id);
            }
            RuntimeRequest::Discover(ticket) => self.discover(ticket, None),
            RuntimeRequest::SearchRelay(ticket, address) => self.discover(ticket, Some(address)),
            RuntimeRequest::RelayEntries(request) => {
                let local = self.managed.attached_administration(self.server_run);
                let arrivals = self.arrivals.clone();
                tokio::spawn(async move {
                    let answer = crate::relays::run(local, request).await;
                    let _ = arrivals.send(Arrival::Answer(RuntimeEvent::RelayEntries(answer)));
                });
            }
            RuntimeRequest::Pair(command) => {
                let run = self.server_run;
                let commands = self.managed.attached_administration(run);
                let arrivals = self.arrivals.clone();
                let interval = self.timings.tick;
                tokio::spawn(async move {
                    let id = command.reference();
                    let result = complete_pairing(&commands, command, interval).await;
                    let _ = arrivals.send(Arrival::Answer(RuntimeEvent::PairingFinished(
                        run,
                        id,
                        Box::new(result),
                    )));
                });
            }
            RuntimeRequest::VerifyInvite(ask) => {
                let ttl = self.timings.invite_review_ttl;
                let commands = self.managed.attached_administration(self.server_run);
                let arrivals = self.arrivals.clone();
                tokio::spawn(async move {
                    use shaman_client_model::invite::{
                        ReviewLease, VerificationAnswer as Answer, Verified,
                    };
                    struct Lease {
                        _release: tokio::sync::oneshot::Sender<()>,
                    }
                    impl ReviewLease for Lease {}
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    let id = ask.id;
                    let result = commands.verify_invite(ask.prepare).await;
                    if let Err(error) = &result
                        && let Some(e) = error.downcast_ref::<shaman_protocol::SessionError>()
                        && e.code == shaman_protocol::SessionErrorCode::RelayLoginNeeded
                        && let Some(address) =
                            e.unreachable.as_ref().and_then(|r| r.relay_login_needed())
                    {
                        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::InviteVerification(
                            Answer::LoginNeeded(id, address.to_owned()),
                        )));
                        return;
                    }
                    let result = result.map_err(|e| e.to_string());
                    let reference = result.as_ref().ok().map(|v| v.reference);
                    let result = result.map(|review| Verified {
                        review,
                        lease: std::sync::Arc::new(Lease { _release: tx }),
                    });
                    let send = |answer| {
                        arrivals.send(Arrival::Answer(RuntimeEvent::InviteVerification(answer)))
                    };
                    let _ = send(Answer::Prepared(id, Box::new(result)));
                    if let Some(reference) = reference {
                        tokio::select! {
                            _ = rx => {},
                            _ = tokio::time::sleep(ttl) => {let _ = send(Answer::Expired(id));}
                        }
                        let _ = commands.release_invite(reference).await;
                    }
                });
            }
            RuntimeRequest::Identity(ask) => crate::spawn::identity::spawn(
                self.managed.attached_administration(self.server_run),
                ask,
                self.arrivals.clone(),
            ),
            RuntimeRequest::Wsl(ask) => crate::spawn::spawn_wsl_ask(
                self.managed.administration(),
                ask,
                self.arrivals.clone(),
            ),
            RuntimeRequest::Forge(ask) => {
                // A Server's Forge standing is its Session API, read from a
                // Remote through its Pairing as any Peer may; everything else
                // is this machine's administration.
                let reached = match &ask {
                    shaman_client_model::integrations::ForgeAsk::Status { origin } => {
                        origin.clone()
                    }
                    _ => Origin::Local,
                };
                crate::spawn::spawn_forge_ask(
                    self.managed.administration(),
                    self.commands_for(reached),
                    ask,
                    self.arrivals.clone(),
                );
            }
            RuntimeRequest::FetchForgeMedia { request, media } => {
                let task = crate::spawn::spawn_forge_media(
                    self.commands_for(media.origin.clone()),
                    request,
                    media.query(),
                    self.arrivals.clone(),
                );
                self.tasks.fetch_forge_media(request, task);
            }
            RuntimeRequest::FetchVisualStill {
                request,
                session,
                visual_id,
            } => {
                let task = crate::spawn::spawn_visual_still(
                    self.commands_for(session.origin.clone()),
                    request,
                    session.session_id,
                    visual_id,
                    self.arrivals.clone(),
                );
                self.tasks.fetch_visual_still(request, task);
            }
            RuntimeRequest::FetchVisualDocument {
                request,
                session,
                visual_id,
            } => {
                let task = crate::spawn::spawn_visual_document(
                    self.commands_for(session.origin.clone()),
                    request,
                    session.session_id,
                    visual_id,
                    self.arrivals.clone(),
                );
                self.tasks.fetch_visual_document(request, task);
            }
            RuntimeRequest::FetchVisualExport {
                request,
                session,
                visual_id,
            } => {
                let task = crate::spawn::spawn_visual_export(
                    self.commands_for(session.origin.clone()),
                    request,
                    session.session_id,
                    visual_id,
                    self.arrivals.clone(),
                );
                self.tasks.fetch_visual_export(request, task);
            }
            RuntimeRequest::Issues(ask) => crate::spawn::spawn_issues_ask(
                self.managed.administration(),
                self.commands_for(ask.origin.clone()),
                ask,
                self.arrivals.clone(),
            ),
            RuntimeRequest::PullRequestStatuses(ask) => crate::spawn::spawn_pull_request_statuses(
                self.commands_for(ask.origin.clone()),
                ask,
                self.arrivals.clone(),
            ),
            RuntimeRequest::Work(ask) => crate::spawn::spawn_work_ask(
                self.commands_for(ask.origin.clone()),
                *ask,
                self.arrivals.clone(),
                &mut self.reference_search,
                self.timings.reference_debounce,
            ),
            RuntimeRequest::ReadUsageMetrics {
                origin,
                request_id,
                query,
            } => spawn_usage_metrics_read(
                self.commands_for(origin),
                query,
                request_id,
                self.arrivals.clone(),
            ),
            RuntimeRequest::ReadInsightsAndWorkspaces {
                origin,
                request_id,
                query,
                workspaces_request_id,
                workspaces,
            } => {
                spawn_insights_read(
                    self.commands_for(origin.clone()),
                    query,
                    request_id,
                    self.arrivals.clone(),
                );
                spawn_usage_metrics_read(
                    self.commands_for(origin),
                    workspaces,
                    workspaces_request_id,
                    self.arrivals.clone(),
                );
            }
            RuntimeRequest::OpenLink(target) => self.client.open_link(&target),
            RuntimeRequest::ListDirectory {
                outlook,
                listing_id,
                request,
            } => spawn_directory_listing(
                self.commands_for(outlook),
                listing_id,
                request,
                self.arrivals.clone(),
            ),
            RuntimeRequest::DismissIdentitySoftwareNotice(dismissal) => {
                spawn_identity_notice_dismissal(self.managed.administration(), dismissal);
            }
            RuntimeRequest::SetWorkspaceDescription {
                origin,
                workspace_id,
                path,
                description,
            } => spawn_workspace_description_set(
                self.commands_for(origin.clone()),
                origin,
                workspace_id,
                path,
                description,
                self.arrivals.clone(),
            ),
            RuntimeRequest::PreviewCheckoutRemoval {
                outlook,
                request_id,
                target,
            } => spawn_preview_checkout_removal(
                self.commands_for(outlook.clone()),
                outlook,
                request_id,
                *target,
                self.arrivals.clone(),
            ),
            RuntimeRequest::RemoveCheckout {
                outlook,
                request_id,
                request,
            } => spawn_remove_checkout(
                self.commands_for(outlook.clone()),
                outlook,
                request_id,
                *request,
                self.arrivals.clone(),
            ),
            RuntimeRequest::ListModels(request) => {
                let commands = self.commands_for(request.outlook().clone());
                self.tasks.list_models(commands, request, &self.arrivals);
            }
            RuntimeRequest::UpdateApprovalPosture { session, request } => {
                crate::spawn::spawn_approval_posture_update(
                    self.commands_for(session.origin.clone()),
                    session,
                    request,
                    self.arrivals.clone(),
                );
            }
            RuntimeRequest::MutateSetting {
                request_id,
                mutation,
            } => {
                crate::spawn::spawn_setting_mutation(
                    self.managed.administration(),
                    request_id,
                    *mutation,
                    self.arrivals.clone(),
                );
            }
            RuntimeRequest::AskTitleProposalOffer {
                session,
                opening_id,
            } => {
                crate::spawn::spawn_title_proposal_offer(
                    self.commands_for(session.origin),
                    session.session_id,
                    opening_id,
                    self.arrivals.clone(),
                );
            }
            RuntimeRequest::ProposeSessionTitle {
                session,
                request_id,
            } => {
                let task = crate::spawn::spawn_title_proposal(
                    self.commands_for(session.origin.clone()),
                    session,
                    request_id,
                    self.arrivals.clone(),
                );
                self.tasks.replace_title_proposal(task);
            }
            RuntimeRequest::CancelTitleProposal => {
                self.tasks.cancel_title_proposal();
            }
            RuntimeRequest::SetSessionTitle { session, title } => {
                crate::spawn::spawn_session_title_set(
                    self.commands_for(session.origin.clone()),
                    session,
                    title,
                    self.arrivals.clone(),
                );
            }
            RuntimeRequest::DeleteSession { session } => {
                crate::spawn::spawn_session_delete(
                    self.commands_for(session.origin.clone()),
                    session,
                    self.arrivals.clone(),
                );
            }
            RuntimeRequest::SetSessionIcon { session, icon } => {
                crate::spawn::spawn_session_icon_set(
                    self.commands_for(session.origin.clone()),
                    session,
                    icon,
                    self.arrivals.clone(),
                );
            }
            RuntimeRequest::SetWorkspaceIcon {
                origin,
                workspace_id,
                icon,
            } => {
                crate::spawn::spawn_workspace_icon_set(
                    self.commands_for(origin.clone()),
                    origin,
                    workspace_id,
                    icon,
                    self.arrivals.clone(),
                );
            }
        }
    }

    fn list_sessions(&mut self, request: shaman_client_model::listing::SessionListRequest) {
        let commands = self.commands_for(request.outlook().clone());
        self.tasks.list_sessions(commands, request, &self.arrivals);
    }
}

async fn next_session_event(
    subscription: &mut Option<SessionSubscription>,
) -> Option<Result<SessionEvent, SessionStreamError>> {
    match subscription {
        Some(subscription) => subscription.next().await,
        None => pending().await,
    }
}

#[cfg(test)]
mod tests;

/// Only the status lookup is repeatable after the local connection breaks.
/// Hold the verification lease across acceptance, even after dialog dismissal.
async fn complete_pairing(
    commands: &shaman_managed_client::Administration,
    command: shaman_client_model::invite::PairCommand,
    interval: Duration,
) -> Result<shaman_protocol::InviteCompletion, shaman_protocol::SessionError> {
    use shaman_client_model::invite::PairCommand;
    use shaman_protocol::{InviteCompletion, SessionError, SessionErrorCode};
    let id = command.reference();
    let local_error =
        |message: &str| SessionError::new(SessionErrorCode::PairingConnectionFailed, message);
    let retry = match command {
        PairCommand::Confirm(input) => {
            let (_lease, request) = *input;
            if let Err(error) = commands.accept_review(id, request).await
                && !shaman_managed_client::Administration::may_have_sent(&error)
            {
                return Err(error.downcast::<SessionError>().unwrap_or_else(|_| {
                    local_error("Could not reach the local server. Verify the machine again.")
                }));
            }
            None
        }
        PairCommand::Save(_, remote) => match commands.retry_save_confirmation(id).await {
            Ok(answer) => return Ok(answer),
            Err(error) => match error.downcast::<SessionError>() {
                Ok(refusal) => return Err(refusal),
                Err(_) => Some(remote),
            },
        },
    };
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(interval).await;
        }
        match commands.confirmation_status(id).await {
            Ok(answer) => return Ok(answer),
            Err(error) => {
                if let Ok(refusal) = error.downcast::<SessionError>() {
                    return Err(refusal);
                }
            }
        }
    }
    if let Some(remote) = retry {
        return Ok(InviteCompletion::RetrySaving(*remote));
    }
    Err(local_error(
        "Could not recover the result from the local server. Check paired machines before using a fresh invite.",
    ))
}
