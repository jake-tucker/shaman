//! What the runtime hands out of what it was answered, and what a reply
//! settles, at its own seam: answers are put to it as the work it spawned
//! would put them, with no Server behind it.

use shaman_client_model::{attachments::ClipboardRead, submission::PreparationAttempt};
use shaman_managed_client::{ManagedClient, SessionSubscription};
use shaman_protocol::{
    AgentSelection, AgentSelectionOperationId, ModelId, Outlook, PromptId, ProviderId, SessionId,
    SessionReference,
};

use super::Runtime;
use crate::{
    Client, Event, OwnRequestContext, Reply, RuntimeEvent, RuntimeTimings, Standing,
    attach::AttachOperationId,
    spawn::{Arrival, PickerResult, SubmissionResult},
};

/// A Client supplying nothing a test here reaches.
struct Nothing;

impl Client for Nothing {
    type Request = ();
    type Answer = ();
    type DrawnAt = ();
    type Drawable = ();

    fn carry_out(&mut self, (): (), _: OwnRequestContext<'_, ()>) {}

    fn read_clipboard(&mut self, done: Box<dyn FnOnce(ClipboardRead) + Send>) {
        done(ClipboardRead::Empty);
    }

    fn open_link(&mut self, _: &str) {}

    fn drawable(_: &(), _: Vec<u8>) -> anyhow::Result<()> {
        Ok(())
    }
}

fn studio() -> Outlook {
    Outlook::Remote("studio".to_owned())
}

/// A runtime of no Server whose Client stands as `standing`.
fn standing_as(standing: Standing) -> Runtime<Nothing> {
    Runtime::new(
        ManagedClient::offline(),
        Nothing,
        standing,
        RuntimeTimings::default(),
    )
}

fn handed(runtime: &mut Runtime<Nothing>, arrival: Arrival) -> Option<RuntimeEvent> {
    match runtime.arrival(arrival)? {
        Event::Runtime(event) => Some(event),
        Event::Thumbnail { .. } | Event::Own(()) => None,
    }
}

fn selection_updated(session: &SessionReference) -> Arrival {
    Arrival::Submission(SubmissionResult::AgentSelectionUpdated {
        session: session.clone(),
        operation_id: AgentSelectionOperationId::new(),
        selection: AgentSelection {
            provider: ProviderId::new("none"),
            model: ModelId::new("scripted"),
            options: Vec::new(),
        },
    })
}

fn preparation_failed(outlook: Outlook) -> Arrival {
    Arrival::Submission(SubmissionResult::CheckoutPreparationFailed {
        outlook,
        attempt: PreparationAttempt::from_count(1),
        prompt_id: PromptId::new(),
        error: "the Worktree could not be made".to_owned(),
    })
}

/// A Session's Server answering for a Session the Client has left is no
/// answer to it: what it says is dropped, and what it says of the Session
/// open is handed over.
#[tokio::test]
async fn an_answer_for_a_session_left_is_dropped() {
    let (left, open) = (
        SessionReference::new(Outlook::Local, SessionId::new()),
        SessionReference::new(Outlook::Local, SessionId::new()),
    );
    let mut runtime = standing_as(Standing {
        outlook: Outlook::Local,
        session: Some(open.clone()),
    });

    assert!(handed(&mut runtime, selection_updated(&left)).is_none());
    assert!(matches!(
        handed(&mut runtime, selection_updated(&open)),
        Some(RuntimeEvent::AgentSelectionUpdated { .. })
    ));
}

/// A Server the Outlook has turned away from answers nothing the Client
/// still awaits: its answer is dropped, and the Server turned toward is
/// heard.
#[tokio::test]
async fn an_answer_from_a_server_turned_away_from_is_dropped() {
    let mut runtime = standing_as(Standing {
        outlook: studio(),
        session: None,
    });

    assert!(handed(&mut runtime, preparation_failed(Outlook::Local)).is_none());
    assert!(matches!(
        handed(&mut runtime, preparation_failed(studio())),
        Some(RuntimeEvent::CheckoutPreparationFailed { .. })
    ));
}

/// An attach answered is adopted by the reply that answers it, where that
/// reply has its Session open, and by no reply the reader's act made
/// meanwhile, whatever that one says is open.
#[tokio::test]
async fn an_attach_is_settled_by_its_own_reply_and_by_no_act() {
    let session = SessionReference::new(Outlook::Local, SessionId::new());
    let mut runtime = standing_as(Standing::default());
    let (_feed, subscription) = SessionSubscription::fed_by(1);
    let operation = attach_awaited(&mut runtime, &session);
    let event = runtime
        .arrival(Arrival::Picker(PickerResult::Attached {
            reference: session.clone(),
            operation,
            snapshot: Box::new(snapshot_of(session.session_id)),
            subscription,
        }))
        .expect("the attach awaited is handed over");
    let (ticket, _) = runtime.hand_out(event);
    let open = Standing {
        outlook: Outlook::Local,
        session: Some(session),
    };

    let _ = runtime.carry_out(Reply::asking(open.clone(), []));
    assert!(
        runtime.subscription_for_tests().is_none(),
        "an act adopted the attach's stream"
    );

    let _ = runtime.carry_out(Reply::answering(ticket, open, []));
    assert!(
        runtime.subscription_for_tests().is_some(),
        "the attach's own reply adopts its stream"
    );
}

/// An idle Session `session_id`, with nothing in it.
fn snapshot_of(session_id: SessionId) -> shaman_protocol::SessionSnapshot {
    let mut session = shaman_protocol::Session::for_tests(shaman_protocol::Workspace::directory(
        std::env::temp_dir(),
    ));
    session.id = session_id;
    shaman_protocol::SessionSnapshot {
        title: String::new(),
        icon: None,
        session,
        revision: shaman_protocol::SessionRevision::INITIAL,
        prompts: Vec::new(),
        turns: Vec::new(),
        messages: Vec::new(),
        activities: Vec::new(),
        transcript: Vec::new(),
        subagent_interventions: Vec::new(),
        pending_approvals: Vec::new(),
        submitting_approvals: Vec::new(),
        pending_approvals_revision: shaman_protocol::SessionRevision(0),
        watches: Vec::new(),
        waiting_on_subagents: None,
        current_model: None,
        subagent_usage: None,
        total_cost: None,
        own_cost: None,
        attachments: Vec::new(),
    }
}

/// Begins an attach of `session` whose work never answers, and answers the
/// operation it was given, as the answer it awaits names.
fn attach_awaited(runtime: &mut Runtime<Nothing>, session: &SessionReference) -> AttachOperationId {
    let mut begun = None;
    runtime.tasks.attach_with(session.clone(), |_, operation| {
        begun = Some(operation);
        tokio::spawn(std::future::pending())
    });
    begun.expect("the attach began")
}
