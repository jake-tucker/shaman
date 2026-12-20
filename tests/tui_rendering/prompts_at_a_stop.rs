//! The Prompts a reader left waiting when their Server stopped: the next
//! Server withdraws every Prompt still waiting, queued or steering, and the
//! TUI gives each one it wrote back to the composer it was written in, the
//! earliest admitted into the draft where it is empty and the rest into the
//! composer's Prompt history, sending none again by itself. One the next
//! Server does not hold at all comes back the same way, and a queued Prompt
//! another Client wrote is shown as the Server reports it.

use crate::tui_rendering::support::{
    application_looking_at_studio, enter_active_session, navigable_session_snapshot, ready_health,
    rendered_application_rows, studio_stops_answering, workspace_dir,
};
use shaman::{
    managed_client::{ManagedEvent, SessionEvent},
    protocol::{
        InitialPrompt, Outlook, Prompt, PromptDelivery, PromptId, PromptOrder, PromptStatus,
        SessionChange, SessionId, SessionRevision, SessionSnapshot, SessionStatus,
        SessionTimestamp, SessionUpdate, Turn, TurnId, TurnStatus,
    },
    tui::{Application, ApplicationEvent, ApplicationTransition, CommandId},
};
use std::time::Duration;
use uuid::Uuid;

fn studio() -> Outlook {
    Outlook::Remote("studio".to_owned())
}

/// A Session of `studio`'s whose Turn works, attached in an Application
/// looking at it.
fn working_on_studio() -> (Application, SessionSnapshot) {
    let mut application = application_looking_at_studio();
    let mut snapshot = navigable_session_snapshot(SessionId::new(), std::path::Path::new("."), 1);
    let started_at = SessionTimestamp::now();
    snapshot.session.status = SessionStatus::Active;
    snapshot.session.working_since = Some(started_at);
    snapshot.turns.push(Turn {
        id: TurnId::new(),
        prompt_id: None,
        compaction_requested: None,
        agent: None,
        status: TurnStatus::Active,
        started_at: Some(started_at),
        settled_at: None,
        last_output_at: None,
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    });
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
        .expect("attach the working session");
    (application, snapshot)
}

/// The Prompt as its Session reports it waiting under `delivery`.
fn waiting(prompt: &InitialPrompt, delivery: PromptDelivery, order: u64) -> Prompt {
    Prompt {
        id: prompt.id,
        text: prompt.text.clone(),
        references: prompt.references.clone(),
        skill_invocations: prompt.skill_invocations.clone(),
        attachments: prompt.attachments.clone(),
        delivery,
        admission_order: PromptOrder(order),
        status: PromptStatus::Pending,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    }
}

/// Writes `text` and sends it as `command` says, and the Session reports it
/// waiting: answers the Session holding it.
fn send(
    application: &mut Application,
    session: &SessionSnapshot,
    text: &str,
    command: CommandId,
) -> SessionSnapshot {
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            text.to_owned(),
        )))
        .expect("write a prompt");
    let ApplicationTransition::AdmitPrompt { request, .. } = application
        .handle_event(ApplicationEvent::Command(command))
        .expect("send it")
    else {
        panic!("a prompt written in a working session asks for its admission");
    };
    let mut held = session.clone();
    held.revision = SessionRevision(session.revision.0 + 1);
    let prompt = waiting(
        &request.prompt,
        request.delivery,
        held.prompts.len() as u64 + 1,
    );
    held.prompts.push(prompt.clone());
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id: session.session.id,
                revision: held.revision,
                changes: vec![SessionChange::PromptAdded { prompt }],
            },
        )))
        .expect("the session reports it waiting");
    held
}

/// `session` as the next Server reads it: idle, its Turn failed, and every
/// Prompt still waiting withdrawn as cancelled with no reason named.
fn as_restored(session: &SessionSnapshot) -> SessionSnapshot {
    let mut restored = session.clone();
    restored.revision = SessionRevision(session.revision.0 + 1);
    restored.session.status = SessionStatus::Idle;
    restored.session.working_since = None;
    for turn in &mut restored.turns {
        if turn.status == TurnStatus::Active {
            turn.status = TurnStatus::Failed;
        }
    }
    for prompt in &mut restored.prompts {
        if prompt.status == PromptStatus::Pending {
            prompt.status = PromptStatus::Cancelled;
        }
    }
    restored
}

/// `studio` stops, and answers again as the Server that replaced it, which
/// the open Session is read afresh from as `restored`.
fn studio_restarts(application: &mut Application, restored: SessionSnapshot) {
    studio_stops_answering(application, 1, Duration::from_millis(1));
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::RemoteRecovered,
        })
        .expect("studio answers again");
    let transition = application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(restored)))
        .expect("read the session afresh");
    assert!(
        !matches!(transition, ApplicationTransition::AdmitPrompt { .. }),
        "nothing is sent again by itself"
    );
}

fn drawn(application: &Application, text: &str) -> usize {
    rendered_application_rows(application)
        .join("\n")
        .matches(text)
        .count()
}

/// What the composer holds, read by sending it.
fn composer_holds(application: &mut Application) -> Option<InitialPrompt> {
    match application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("send whatever the composer holds")
    {
        ApplicationTransition::AdmitPrompt { request, .. } => Some(request.prompt),
        ApplicationTransition::CreateSession(request) => Some(request.prompt),
        _ => None,
    }
}

#[test]
fn queued_prompts_a_stopped_server_withdrew_come_back_to_the_composer_that_wrote_them() {
    let (mut application, session) = working_on_studio();
    let held = send(
        &mut application,
        &session,
        "Run the tests next",
        CommandId::SubmitQueue,
    );
    let held = send(
        &mut application,
        &held,
        "Then write it up",
        CommandId::SubmitQueue,
    );
    let before = rendered_application_rows(&application).join("\n");
    assert!(before.contains("Pending"), "{before}");

    studio_restarts(&mut application, as_restored(&held));

    let after = rendered_application_rows(&application).join("\n");
    assert!(
        !after.contains("Pending"),
        "nothing waits on the session: {after}"
    );
    assert_eq!(
        drawn(&application, "Run the tests next"),
        1,
        "the earliest stands in the composer: {after}"
    );
    assert_eq!(
        drawn(&application, "Then write it up"),
        0,
        "the later one waits in history: {after}"
    );
    application
        .handle_event(ApplicationEvent::Command(CommandId::HistoryPrevious))
        .expect("move caret to the draft's start");
    application
        .handle_event(ApplicationEvent::Command(CommandId::HistoryPrevious))
        .expect("recall what the composer set aside");
    let recalled = composer_holds(&mut application).expect("history recalls a prompt");
    assert_eq!(recalled.text, "Then write it up");
}

#[test]
fn a_pending_prompt_the_new_servers_session_does_not_hold_comes_back_the_same_way() {
    let (mut application, session) = working_on_studio();
    let held = send(
        &mut application,
        &session,
        "Lost at the crash",
        CommandId::SubmitQueue,
    );
    assert_eq!(drawn(&application, "Lost at the crash"), 1);

    // Storage had not taken it when the Server went down.
    let mut restored = as_restored(&held);
    restored.prompts.clear();
    studio_restarts(&mut application, restored);

    let after = rendered_application_rows(&application).join("\n");
    assert!(!after.contains("Pending"), "{after}");
    let returned = composer_holds(&mut application).expect("the composer holds it");
    assert_eq!(returned.text, "Lost at the crash");
}

#[test]
fn a_queued_prompt_another_client_wrote_shows_as_the_server_reports_it() {
    let (mut application, mut session) = working_on_studio();
    session.revision = SessionRevision(session.revision.0 + 1);
    session.prompts.push(waiting(
        &InitialPrompt {
            id: PromptId::new(),
            text: "Written in another client".to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
        PromptDelivery::Queue,
        1,
    ));
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            session.clone(),
        )))
        .expect("the session reports another client's queued prompt");
    let before = rendered_application_rows(&application).join("\n");
    assert!(before.contains("Pending"), "{before}");
    assert_eq!(drawn(&application, "Written in another client"), 1);

    studio_restarts(&mut application, as_restored(&session));

    let after = rendered_application_rows(&application).join("\n");
    assert!(!after.contains("Pending"), "withdrawn, so no box: {after}");
    assert_eq!(
        drawn(&application, "Written in another client"),
        0,
        "and nothing comes back to this composer: {after}"
    );
    assert!(composer_holds(&mut application).is_none());
}

#[test]
fn a_replaced_server_keeps_the_session_open_and_its_reading_gives_back_the_prompts_waiting() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(Uuid::new_v4(), 1),
        )))
        .expect("connect to the first server");
    let (_, session, _) = enter_active_session(&mut application, workspace.path());
    let workspace_name = workspace
        .path()
        .file_name()
        .expect("the workspace is named")
        .to_string_lossy()
        .into_owned();
    let held = send(
        &mut application,
        &session,
        "Queued before the replacement",
        CommandId::SubmitQueue,
    );
    let held = send(
        &mut application,
        &held,
        "Steered before the replacement",
        CommandId::SubmitSteer,
    );

    let transition = crate::tui_rendering::support::own_server_replaced(&mut application);

    assert_ne!(transition, ApplicationTransition::SessionEnded);
    let replaced = rendered_application_rows(&application).join("\n");
    assert!(
        replaced.contains("Shaman's server restarted. Work in progress was stopped."),
        "{replaced}"
    );
    assert!(
        !replaced.contains("Session ended because the shared server was replaced"),
        "{replaced}"
    );
    assert!(
        replaced.contains("Pending"),
        "the session stays open, its prompts waiting until it is read: {replaced}"
    );

    // The Session's stream reads it afresh from the new Server, which
    // withdrew both as it settled the stop.
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            as_restored(&held),
        )))
        .expect("read the session afresh from the new server");

    let after = rendered_application_rows(&application).join("\n");
    assert!(
        !after.contains("Pending"),
        "nothing waits on the session: {after}"
    );
    assert!(
        after.contains(&workspace_name),
        "still the session: {after}"
    );
    assert_eq!(
        drawn(&application, "Queued before the replacement"),
        1,
        "the earliest stands in the session's composer: {after}"
    );
    assert_eq!(
        drawn(&application, "Steered before the replacement"),
        0,
        "the later one waits in history: {after}"
    );
    application
        .handle_event(ApplicationEvent::Command(CommandId::HistoryPrevious))
        .expect("move caret to the draft's start");
    application
        .handle_event(ApplicationEvent::Command(CommandId::HistoryPrevious))
        .expect("recall what the composer set aside");
    let recalled = composer_holds(&mut application).expect("history recalls a prompt");
    assert_eq!(recalled.text, "Steered before the replacement");
}
