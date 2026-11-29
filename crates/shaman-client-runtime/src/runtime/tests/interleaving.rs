//! The runtime driven as [`Runtime::run`] drives it — through its [`Gate`],
//! handing out one event at a time and carrying out each reply in the order
//! the model made them — against a real [`ClientModel`] on the model's side
//! keeping the documented contract and nothing more: every reply through its
//! one [`Replier`], every handed event taken only where the `Replier` says
//! so and refused otherwise. What `run` leaves to chance, which of a reply
//! and an event goes first, and what the model's thread and the Server do
//! meanwhile, is chosen here by a seeded schedule, many times over.
//!
//! At every quiet moment, and once the run is let settle, what the reader
//! last asked for is what stands: the model has a Session open only where
//! the runtime holds or is subscribing its stream, and only the one asked
//! for; a route still loading has its attach awaited; nothing is open,
//! held, attached or subscribed for a Session left; no answer was taken
//! twice; no handed event was one the model could not take; and the run
//! settled rather than going round for ever.
//!
//! What a schedule does: the reader opens either of two Sessions, begins a
//! new Session, turns the Outlook away and back (from the Landing sometimes
//! telling the runtime only where it now is, a reply that asks nothing),
//! begins a Session from the Landing and follows a link; the Server answers
//! an attach or fails it, answers a creation, connects a subscription asked
//! for, sends a change on every open stream of a Session or ends one, says
//! how it stands on the lifecycle stream and something of its catalog; and
//! one of the Client's own requests is answered.
//!
//! What it does not do, and so does not hold: say what is wanted kept on a
//! reply, and so no tick, grace or loading delay; fail a stream with an
//! error, or delete a Session; answer for a Session judged by the Session
//! (an Agent Selection's); answer a creation from the second Outlook; list
//! Sessions or Workspaces; or take a run of a stream's events at once
//! through `ready_session_event`.

use std::collections::{HashMap, HashSet, VecDeque};

use futures_util::FutureExt as _;
use shaman_client_model::{
    client::ClientModel,
    commands::SemanticCommandId,
    entrance::{Applied, ClientEvent, ClientTransition, ReaderAct, SemanticSessionCommand},
    events::SessionEvent,
    keys::Moment,
    submission::LandingPlace,
};
use shaman_managed_client::{ManagedClient, SessionStreamError, SessionSubscription};
use shaman_protocol::{
    ExecutionDirectoryStatus, Outlook, PromptDelivery, PromptId, SessionId, SessionReference,
    SessionRevision, SessionUpdate,
};
use tokio::sync::mpsc::Sender;

use super::{Nothing, snapshot_of};
use crate::{
    Ask, Event, Handed, Replier, Replies, Reply, RuntimeEvent, RuntimeRequest, RuntimeTimings,
    Whereabouts, owed,
    runtime::{Gate, Runtime},
    spawn::{Arrival, ListingOrAttach, SubmissionResult},
};

/// How many schedules a run of the test drives.
const SCHEDULES: u64 = 2_000;
/// How many things the reader does in one schedule.
const ACTS: usize = 12;
/// How many answers the Server gives in one schedule.
const ANSWERS: usize = 12;
/// The steps a schedule chooses among, each as often as it stands here: the
/// reader acting, the Server answering, the model's thread taking what
/// reached it, the runtime handing an event out, and its carrying a reply
/// out.
const WEIGHTED: [usize; 10] = [0, 1, 1, 1, 2, 2, 2, 3, 3, 4];
/// How many steps a schedule may take, settling included, before it is
/// taken to go round for ever.
const STEPS: usize = 2_000;

#[tokio::test(flavor = "current_thread")]
async fn every_schedule_of_reader_server_and_runtime_settles_where_the_reader_last_asked() {
    // A Server that takes every request and answers none, so nothing the
    // runtime spawns answers by itself: every answer is the schedule's.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a silent listener");
    let base_url = format!("http://{}", silent.local_addr().expect("its address"));
    for seed in 1..=SCHEDULES {
        if let Err(broken) = Schedule::new(seed, &base_url).drive() {
            panic!("seed {seed}: {broken}");
        }
    }
}

/// A seeded source of choices, the same for the same seed.
struct Choices(u64);

impl Choices {
    fn below(&mut self, bound: usize) -> usize {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % bound
    }
}

/// What the reader last asked for.
#[derive(Clone, Debug, PartialEq)]
enum Asked {
    Landing,
    Session(SessionReference),
    /// The Session the Landing's Prompt makes, once its Server says which.
    Created(PromptId),
}

/// What reaches the model's thread, in the order it arrives.
enum Input {
    Handed(Box<Handed<Nothing>>),
    Act(usize),
}

/// One stream the Server holds open, fed by the schedule.
struct Feed {
    session: SessionId,
    sender: Option<Sender<Result<SessionEvent, SessionStreamError>>>,
}

struct Schedule {
    choices: Choices,
    runtime: Runtime<Nothing>,
    lifecycle: Sender<shaman_managed_client::ManagedEvent>,
    gate: Gate,
    replies: Replies<Nothing>,
    // The model's side.
    model: ClientModel,
    replier: Replier<Nothing>,
    inbox: VecDeque<Input>,
    asked: Asked,
    sessions: [SessionReference; 2],
    // The Server's side.
    feeds: Vec<Feed>,
    revisions: HashMap<SessionId, u64>,
    answered_attach: HashSet<crate::attach::AttachOperationId>,
    answered_subscribing: HashSet<SessionReference>,
    creations: Vec<shaman_protocol::InitialPrompt>,
    created: HashMap<PromptId, SessionId>,
    /// How many times the Outlook had turned when each creation was asked.
    creation_asked_at: HashMap<PromptId, usize>,
    /// How many times the reader has turned the Outlook.
    outlook_turns: usize,
    answers: usize,
    // What happened.
    taken_answers: HashSet<String>,
    acts: usize,
    /// How many things the reader does in this schedule.
    acts_asked: usize,
    log: Vec<String>,
}

impl Schedule {
    fn new(seed: u64, base_url: &str) -> Self {
        let (lifecycle, managed) = ManagedClient::fed_reaching(base_url, 64);
        let runtime = Runtime::new(
            managed,
            Nothing,
            Whereabouts::default(),
            RuntimeTimings::default(),
        );
        let (replier, replies) = crate::replies::<Nothing>();
        let mut choices = Choices(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let acts_asked = 1 + choices.below(ACTS);
        Self {
            choices,
            acts_asked,
            runtime,
            lifecycle,
            gate: Gate::default(),
            replies,
            model: ClientModel::new(shaman_protocol::Workspace::directory(std::env::temp_dir())),
            replier,
            inbox: VecDeque::new(),
            asked: Asked::Landing,
            sessions: [
                SessionReference::new(Outlook::Local, SessionId::new()),
                SessionReference::new(Outlook::Local, SessionId::new()),
            ],
            feeds: Vec::new(),
            revisions: HashMap::new(),
            answered_attach: HashSet::new(),
            answered_subscribing: HashSet::new(),
            creations: Vec::new(),
            created: HashMap::new(),
            creation_asked_at: HashMap::new(),
            outlook_turns: 0,
            answers: 0,
            taken_answers: HashSet::new(),
            acts: 0,
            log: Vec::new(),
        }
    }

    /// Drives the schedule, then lets it settle, and checks what stands
    /// whenever nothing is on its way: neither an event nor a reply in
    /// flight, nor anything the runtime could hand out.
    fn drive(mut self) -> Result<(), String> {
        for _ in 0..STEPS {
            // Looking for a quiet moment hands out whatever is ready, so it is
            // done now and then rather than at every step, lest an answer
            // always go out the moment it arrives.
            if self.choices.below(4) == 0
                && self.inbox.is_empty()
                && self.replies.is_empty()
                && !self.runtime_hands_out()?
            {
                self.settled()?;
            }
            let outside = self.acts < self.acts_asked || self.answers < ANSWERS;
            // Each step is one of what may happen next, chosen by the seed:
            // the reader acts, the Server answers, the model's thread takes
            // what reached it, the runtime hands an event out, or it carries
            // a reply out. Once the reader and the Server are done, only the
            // last three, until none of them can.
            // Carrying a reply out is chosen least often, so replies stay on
            // their way while the reader, the Server and the model go on,
            // which is where an answer is judged before a reply since.
            let start = WEIGHTED[self.choices.below(WEIGHTED.len())];
            let mut stepped = false;
            for offset in 0..5 {
                let step = (start + offset) % 5;
                if !outside && step < 2 {
                    continue;
                }
                if self.step(step)? {
                    stepped = true;
                    break;
                }
            }
            if !stepped {
                return self.settled();
            }
        }
        Err(format!(
            "the run did not settle in {STEPS} steps: {:?}",
            self.log
        ))
    }

    fn step(&mut self, step: usize) -> Result<bool, String> {
        match step {
            0 => Ok(self.reader_acts()),
            1 => Ok(self.server_answers()),
            2 => self.model_takes(),
            3 => self.runtime_hands_out(),
            _ => Ok(self.runtime_carries_out()),
        }
    }

    // The reader.

    fn reader_acts(&mut self) -> bool {
        if self.acts >= self.acts_asked {
            return false;
        }
        // Now and then a few at once, as keys repeating or a model's thread
        // stalled behind a draw would make them.
        for _ in 0..1 + self.choices.below(3) {
            if self.acts < self.acts_asked {
                self.acts += 1;
                self.inbox.push_back(Input::Act(self.choices.below(8)));
            }
        }
        true
    }

    // The Server.

    fn server_answers(&mut self) -> bool {
        if self.answers >= ANSWERS {
            return false;
        }
        let start = self.choices.below(7);
        for offset in 0..7 {
            let answered = match (start + offset) % 7 {
                0 => self.answer_attach(),
                1 => self.answer_creation(),
                2 => self.answer_subscribing(),
                3 => self.speak_on_a_stream(),
                4 => self.speak_of_its_life(),
                5 => self.speak_of_its_catalog(),
                _ => self.answer_the_clients_own(),
            };
            if answered {
                self.answers += 1;
                return true;
            }
        }
        false
    }

    fn answer_attach(&mut self) -> bool {
        let Some((operation, reference)) = self
            .runtime
            .tasks
            .attaching()
            .map(|(operation, reference)| (operation, reference.clone()))
        else {
            return false;
        };
        if !self.answered_attach.insert(operation) {
            return false;
        }
        let arrival = if self.choices.below(4) == 0 {
            self.log
                .push(format!("attach of {} fails", self.name(&reference)));
            ListingOrAttach::AttachFailed {
                reference,
                operation,
                failure: shaman_client_model::session::AttachFailure::other(
                    "the Session could not be read",
                ),
            }
        } else {
            let answer = format!("attach {}", self.answers);
            self.log
                .push(format!("{answer}: {}", self.name(&reference)));
            let snapshot = self.snapshot(reference.session_id, &answer);
            let subscription = self.open_stream(reference.session_id);
            ListingOrAttach::Attached {
                reference,
                operation,
                snapshot: Box::new(snapshot),
                subscription,
            }
        };
        self.arrive(Arrival::Picker(arrival));
        true
    }

    fn answer_creation(&mut self) -> bool {
        if self.creations.is_empty() {
            return false;
        }
        let prompt = self.creations.remove(0);
        let session = SessionId::new();
        self.created.insert(prompt.id, session);
        let answer = format!("creation {}", self.answers);
        self.log.push(answer.clone());
        let mut snapshot = self.snapshot(session, &answer);
        snapshot.prompts.push(shaman_protocol::Prompt {
            id: prompt.id,
            text: prompt.text,
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            delivery: PromptDelivery::Steer,
            admission_order: shaman_protocol::PromptOrder(1),
            status: shaman_protocol::PromptStatus::Delivered,
            withdrawal: None,
            author: None,
            taken: None,
            refused_in: None,
        });
        self.arrive(Arrival::Submission(SubmissionResult::SessionCreated {
            outlook: Outlook::Local,
            snapshot: Box::new(snapshot),
        }));
        true
    }

    fn answer_subscribing(&mut self) -> bool {
        let Some(reference) = self.runtime.subscribing_for_tests().cloned() else {
            return false;
        };
        if !self.answered_subscribing.insert(reference.clone()) {
            return false;
        }
        self.log
            .push(format!("subscribed to {}", self.name(&reference)));
        let subscription = self.open_stream(reference.session_id);
        // A stream begins with the whole Session.
        let snapshot = self.snapshot(reference.session_id, "resubscribed");
        if let Some(feed) = self.feeds.last()
            && let Some(sender) = &feed.sender
        {
            let _ = sender.try_send(Ok(SessionEvent::snapshot(snapshot)));
        }
        self.arrive(Arrival::Connected {
            reference,
            subscription,
        });
        // Another attempt for the same Session may be answered again later.
        true
    }

    fn speak_on_a_stream(&mut self) -> bool {
        let open: Vec<usize> = (0..self.feeds.len())
            .filter(|index| {
                self.feeds[*index]
                    .sender
                    .as_ref()
                    .is_some_and(|sender| !sender.is_closed())
            })
            .collect();
        if open.is_empty() {
            return false;
        }
        let index = open[self.choices.below(open.len())];
        let session = self.feeds[index].session;
        if self.choices.below(5) == 0 {
            self.log.push("a stream ends".to_owned());
            self.feeds[index].sender = None;
            return true;
        }
        // The Server sends each change of a Session on every stream of it
        // still open, each having begun with the whole Session as it stood.
        let revision = self.revisions.entry(session).or_insert(1);
        *revision += 1;
        let update = SessionUpdate {
            session_id: session,
            revision: SessionRevision(*revision),
            changes: Vec::new(),
        };
        for feed in &self.feeds {
            if feed.session == session
                && let Some(sender) = &feed.sender
            {
                let _ = sender.try_send(Ok(SessionEvent::Updated(update.clone())));
            }
        }
        true
    }

    /// The Client's own Server says how it stands, which a Client answers
    /// with nothing of a Session's stream kept where none is open.
    fn speak_of_its_life(&mut self) -> bool {
        use shaman_managed_client::{ManagedEvent, RecoveryStatus};
        let event = match self.choices.below(3) {
            0 => ManagedEvent::Connecting,
            1 => ManagedEvent::Recovering(RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::ZERO,
                unreachable: None,
            }),
            _ => ManagedEvent::ChangeSkipped,
        };
        self.log.push(format!("the Server says {event:?}"));
        self.lifecycle.try_send(event).is_ok()
    }

    /// A Server's catalog says something of a Session, which a Client takes
    /// whichever Session is open.
    fn speak_of_its_catalog(&mut self) -> bool {
        let session_id = self.sessions[self.choices.below(2)].session_id;
        let event = if self.choices.below(2) == 0 {
            shaman_managed_client::ManagedEvent::SessionCatalogInvalidated { session_id }
        } else {
            shaman_managed_client::ManagedEvent::ChangeSkipped
        };
        self.log.push("the catalog speaks".to_owned());
        self.arrive(Arrival::Catalog {
            origin: Outlook::Local,
            id: 0,
            event,
        });
        true
    }

    /// One of the Client's own requests is answered, which no judgment
    /// holds back.
    fn answer_the_clients_own(&mut self) -> bool {
        self.log.push("the Client's own is answered".to_owned());
        self.runtime
            .answers
            .send(())
            .expect("the runtime takes the Client's own answers");
        true
    }

    /// A stream of `session` the Server holds open, for an answer to carry.
    fn open_stream(&mut self, session: SessionId) -> SessionSubscription {
        let (sender, subscription) = SessionSubscription::fed_by(64);
        self.feeds.push(Feed {
            session,
            sender: Some(sender),
        });
        subscription
    }

    /// The Session `session` as its Server holds it now, named `answer`.
    fn snapshot(&mut self, session: SessionId, answer: &str) -> shaman_protocol::SessionSnapshot {
        let mut snapshot = snapshot_of(session);
        snapshot.title = answer.to_owned();
        snapshot.revision = SessionRevision(*self.revisions.entry(session).or_insert(1));
        snapshot
    }

    fn arrive(&self, arrival: Arrival) {
        self.runtime
            .arrivals
            .send(arrival)
            .expect("the runtime takes answers");
    }

    // The model's thread.

    fn model_takes(&mut self) -> Result<bool, String> {
        let Some(input) = self.inbox.pop_front() else {
            return Ok(false);
        };
        match input {
            Input::Act(act) => {
                let asks = self.act(act);
                let whereabouts = self.whereabouts();
                self.replier.send(Reply::asking(whereabouts, asks));
            }
            Input::Handed(handed) => {
                let whereabouts = self.whereabouts();
                let Some((ticket, event)) = self.replier.take(*handed, whereabouts) else {
                    self.log.push("refused".to_owned());
                    return Ok(true);
                };
                let asks = self.take(event)?;
                let whereabouts = self.whereabouts();
                self.replier
                    .send(Reply::answering(ticket, whereabouts, asks));
            }
        }
        Ok(true)
    }

    fn act(&mut self, act: usize) -> Vec<Ask<Nothing>> {
        let moment = moment();
        match act {
            0 | 1 => {
                // Each of the two Sessions as the Server turned toward holds it.
                let reference = SessionReference::new(
                    self.model.outlook().clone(),
                    self.sessions[act].session_id,
                );
                self.log
                    .push(format!("reader opens {}", self.name(&reference)));
                self.asked = Asked::Session(reference.clone());
                let mut asks = owed::owed(self.apply(ClientEvent::Reader(ReaderAct::OpenSession(
                    reference.clone(),
                    moment,
                ))));
                asks.push(owed::opening(reference));
                asks
            }
            2 | 3 => {
                self.log.push("reader begins a new Session".to_owned());
                self.asked = Asked::Landing;
                owed::owed(self.apply(ClientEvent::Reader(ReaderAct::Command(
                    SemanticSessionCommand::on_view(SemanticCommandId::SessionNew),
                ))))
            }
            4 | 5 => {
                let outlook = if act == 4 {
                    Outlook::Remote("studio".to_owned())
                } else {
                    Outlook::Local
                };
                if self.model.outlook() == &outlook {
                    return Vec::new();
                }
                self.asked = Asked::Landing;
                self.outlook_turns += 1;
                // On the Landing with nothing to leave, a Client may tell the
                // runtime only where it now is: a reply that moves what an
                // answer is judged by and asks nothing.
                if self.model.open().route().is_none() && self.choices.below(2) == 0 {
                    self.log
                        .push(format!("reader turns to {outlook:?}, saying only so"));
                    return owed::owed(
                        self.apply(ClientEvent::Reader(ReaderAct::TurnOutlook(outlook))),
                    );
                }
                self.log.push(format!("reader turns to {outlook:?}"));
                let mut asks =
                    owed::owed(self.apply(ClientEvent::Reader(ReaderAct::TurnOutlook(outlook))));
                asks.push(owed::turning(HashSet::new()));
                asks
            }
            // Something that moves nothing an answer is judged by, but asks
            // the runtime all the same.
            7 => {
                self.log.push("reader follows a link".to_owned());
                vec![Ask::Runtime(RuntimeRequest::OpenLink(
                    "https://example.invalid".to_owned(),
                ))]
            }
            _ => {
                let on_landing = self.model.open().route().is_none()
                    && self.model.provisional().is_none()
                    && self.model.outlook() == &Outlook::Local;
                if !on_landing {
                    return Vec::new();
                }
                let key = self.model.draft_in_view();
                let draft = self.model.drafts_mut().draft_mut(key);
                let end = draft.text().len();
                let _ = draft.replace(end..end, "Begin");
                let applied = self.apply(ClientEvent::Reader(ReaderAct::Submit {
                    delivery: PromptDelivery::Steer,
                    landing: LandingPlace {
                        execution_directory: Some(std::env::temp_dir()),
                        execution_status: ExecutionDirectoryStatus::Available,
                        new_worktree: None,
                        resolving: None,
                    },
                }));
                if let ClientTransition::CreateSession { request, .. } = &applied.transition {
                    self.log
                        .push("reader begins a Session from the Landing".to_owned());
                    self.asked = Asked::Created(request.prompt.id);
                    self.creation_asked_at
                        .insert(request.prompt.id, self.outlook_turns);
                    self.creations.push(request.prompt.clone());
                }
                let _ = moment;
                owed::owed(applied)
            }
        }
    }

    /// Takes one handed event, as a Client keeping the contract does, and
    /// answers what to ask.
    fn take(&mut self, event: Event<Nothing>) -> Result<Vec<Ask<Nothing>>, String> {
        let moment = moment();
        let Event::Runtime(event) = event else {
            return Ok(Vec::new());
        };
        let event = match event {
            RuntimeEvent::SessionAttached { snapshot, .. } => {
                self.taken(&snapshot.title)?;
                ClientEvent::SessionAttached { snapshot, moment }
            }
            RuntimeEvent::SessionAttachFailed { failure, .. } => {
                ClientEvent::SessionAttachFailed(failure)
            }
            RuntimeEvent::SessionCreated(snapshot) => {
                self.taken(&snapshot.title)?;
                ClientEvent::SessionCreated { snapshot, moment }
            }
            RuntimeEvent::Session(event) => ClientEvent::Session { event, moment },
            RuntimeEvent::Lifecycle(event) => {
                let applied = self
                    .model
                    .apply(ClientEvent::Lifecycle {
                        event: Box::new(event),
                        moment,
                    })
                    .map_err(|refused| format!("a lifecycle event was refused: {refused:?}"))?;
                let mut asks = owed::owed(applied);
                asks.extend(owed::after_lifecycle(&self.whereabouts()));
                return Ok(asks);
            }
            RuntimeEvent::Catalog { origin, event } => ClientEvent::Catalog {
                origin,
                event: Box::new(event),
                moment,
            },
            RuntimeEvent::SessionStreamEnded => {
                return Ok(owed::after_stream_ended(&self.whereabouts())
                    .into_iter()
                    .collect());
            }
            other => {
                return Err(format!(
                    "the runtime handed {other:?}, which it was never given"
                ));
            }
        };
        match self.model.apply(event) {
            Ok(applied) => Ok(owed::owed(applied)),
            Err(refused) => Err(format!(
                "the model could not take what it was handed: {refused:?}; {:?}",
                self.log
            )),
        }
    }

    fn taken(&mut self, answer: &str) -> Result<(), String> {
        if answer != "resubscribed" && !self.taken_answers.insert(answer.to_owned()) {
            return Err(format!("{answer} was taken twice: {:?}", self.log));
        }
        Ok(())
    }

    fn apply(&mut self, event: ClientEvent) -> Applied {
        self.model.apply(event).expect("the reader's act lands")
    }

    fn whereabouts(&self) -> Whereabouts {
        Whereabouts {
            outlook: self.model.outlook().clone(),
            session: self.model.open().reference().cloned(),
        }
    }

    // The runtime, as `run` drives it.

    fn runtime_hands_out(&mut self) -> Result<bool, String> {
        if !self.gate.open() {
            return Ok(false);
        }
        // Unconstrained, since the schedule never yields to tokio, whose
        // budget would otherwise soon have every channel read as empty.
        match tokio::task::unconstrained(self.runtime.next()).now_or_never() {
            None => Ok(false),
            Some(Err(error)) => Err(format!("the runtime stopped: {error:#}")),
            Some(Ok(handed)) => {
                self.gate.handed(handed.ticket);
                self.inbox.push_back(Input::Handed(Box::new(handed)));
                Ok(true)
            }
        }
    }

    fn runtime_carries_out(&mut self) -> bool {
        let Some(reply) = self.replies.ready() else {
            return false;
        };
        self.gate.replied(&reply);
        let _ = self.runtime.carry_out(reply);
        true
    }

    // What stands.

    fn settled(&self) -> Result<(), String> {
        let broken = |what: &str| Err(format!("{what}: {:?}", self.log));
        if !self.gate.open() {
            return broken("an event is still awaiting its answer");
        }
        let route = self.model.open().route().cloned();
        let open = self.model.open().projection().map(|_| {
            self.model
                .open()
                .reference()
                .cloned()
                .expect("an open Session is routed")
        });
        let held = self.runtime.tasks.stream_of().cloned();
        let subscribing = self.runtime.subscribing_for_tests().cloned();
        let attaching = self
            .runtime
            .tasks
            .attaching()
            .map(|(_, reference)| reference.clone());
        if let Some(open) = &open {
            // Open only as the reader's last act asked, but for one rule of
            // the model's own, which predates the runtime: turning the
            // Outlook forgets the creation on its way (`turn_outlook`), so
            // `take_created_session` takes its late answer as a creation no
            // claim waits on and opens it, whatever the reader has done
            // since. A Session the reader began is excused that alone, and
            // only where the Outlook has turned since it was asked for.
            let asked = match &self.asked {
                Asked::Session(asked) => asked == open,
                Asked::Created(prompt) => self.created.get(prompt) == Some(&open.session_id),
                Asked::Landing => false,
            } || self.opened_by_late_creation(open);
            if &open.origin != self.model.outlook() {
                return broken(&format!(
                    "{} is open from a Server the Outlook is turned from",
                    self.name(open)
                ));
            }
            if !asked {
                return broken(&format!(
                    "{} is open, though the reader last asked for {:?}",
                    self.name(open),
                    self.asked
                ));
            }
            if held.as_ref() != Some(open) && subscribing.as_ref() != Some(open) {
                return broken(&format!(
                    "{} is open with no stream held or asked for: held {held:?}, subscribing {subscribing:?}",
                    self.name(open)
                ));
            }
        }
        // A route still loading, with nothing saying it could not, has the
        // attach that loads it awaiting its answer: none is lost.
        if let Some(route) = &route
            && open.is_none()
            && self.model.open().opening_error().is_none()
            && attaching.as_ref() != Some(route)
        {
            return broken(&format!(
                "{} is loading with no attach awaited for it: attaching {attaching:?}",
                self.name(route)
            ));
        }
        if route.is_none() {
            if held.is_some() || subscribing.is_some() || attaching.is_some() {
                return broken(&format!(
                    "the Landing is open, yet held {held:?}, subscribing {subscribing:?}, attaching {attaching:?}"
                ));
            }
            if let Asked::Session(asked) = &self.asked
                && self.model.open().opening_error().is_none()
            {
                return broken(&format!(
                    "the Landing is open, though the reader last asked for {}",
                    self.name(asked)
                ));
            }
        }
        // A created Session opening by that rule leaves whatever attach the
        // reader had begun running, which the model does not say it left;
        // that is the model's to answer, and is the same driven inline.
        let opened_by_creation = open
            .as_ref()
            .is_some_and(|open| self.opened_by_late_creation(open));
        if let Some(attaching) = &attaching
            && route.as_ref() != Some(attaching)
            && !opened_by_creation
        {
            return broken(&format!(
                "an attach of {} is held, though {route:?} is routed",
                self.name(attaching)
            ));
        }
        // While a route loads, the stream of the Session left behind, or the
        // asking for it, stands until the route's own lands, as it always has.
        let loading = route.is_some() && open.is_none();
        if let Some(subscribing) = &subscribing
            && open.as_ref() != Some(subscribing)
            && route.as_ref() != Some(subscribing)
            && !loading
        {
            return broken(&format!(
                "a subscription to {} is being asked for, though {route:?} is routed",
                self.name(subscribing)
            ));
        }
        Ok(())
    }

    /// Whether `open` is a Session the reader began from the Landing, opened
    /// by its late answer after the Outlook turned since it was asked for.
    fn opened_by_late_creation(&self, open: &SessionReference) -> bool {
        self.created.iter().any(|(prompt, made)| {
            *made == open.session_id
                && self
                    .creation_asked_at
                    .get(prompt)
                    .is_some_and(|turns| *turns < self.outlook_turns)
        })
    }

    fn name(&self, reference: &SessionReference) -> String {
        match self
            .sessions
            .iter()
            .position(|session| session.session_id == reference.session_id)
        {
            Some(0) => "X".to_owned(),
            Some(_) => "Y".to_owned(),
            None => format!("created {}", reference.session_id),
        }
    }
}

fn moment() -> Moment {
    Moment {
        now: std::time::Instant::now(),
        sessions_beneath_working: false,
    }
}
