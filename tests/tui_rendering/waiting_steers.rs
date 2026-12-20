//! A steer its Provider has not taken when the Turn it was to steer settles
//! (ADR 0087), as the TUI draws it: one its Provider refused leaves the
//! Transcript's foot and leads the Pending box, saying it was refused, where
//! Ctrl+D takes it back and Enter asks nothing; one the Session withdraws
//! because its Turn failed or was interrupted first comes back to the
//! composer it was written in, the earliest into the draft and the rest into
//! the Prompt history, in silence.

use crate::tui_rendering::support::{
    enter_active_session, rendered_application_rows, workspace_dir,
};
use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use shaman::{
    managed_client::SessionEvent,
    protocol::{
        Prompt, PromptOrder, PromptStatus, PromptWithdrawal, SessionChange, SessionRevision,
        SessionSnapshot, SessionUpdate, TurnId, TurnStatus,
    },
    tui::{Application, ApplicationEvent, ApplicationTransition, CommandId},
};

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
    let prompt = Prompt {
        id: request.prompt.id,
        text: request.prompt.text,
        references: request.prompt.references,
        skill_invocations: request.prompt.skill_invocations,
        attachments: request.prompt.attachments,
        delivery: request.delivery,
        admission_order: PromptOrder(session.prompts.len() as u64 + 1),
        status: PromptStatus::Pending,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    };
    let mut held = landed(
        application,
        session,
        vec![SessionChange::PromptAdded {
            prompt: prompt.clone(),
        }],
    );
    held.prompts.push(prompt);
    held
}

/// Lands `changes` on `session` as its stream sends them, answering
/// `session` a revision on; the caller moves what it reads of them.
fn landed(
    application: &mut Application,
    session: &SessionSnapshot,
    changes: Vec<SessionChange>,
) -> SessionSnapshot {
    let mut next = session.clone();
    next.revision = SessionRevision(session.revision.0 + 1);
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id: session.session.id,
                revision: next.revision,
                changes,
            },
        )))
        .expect("the session reports the change");
    next
}

fn prompt_named<'a>(session: &'a SessionSnapshot, text: &str) -> &'a Prompt {
    session
        .prompts
        .iter()
        .find(|prompt| prompt.text == text)
        .expect("the session holds the prompt")
}

fn press(
    application: &mut Application,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> ApplicationTransition {
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, modifiers)))
        .expect("deliver a key press")
}

/// Opens the Pending box's keys, through the leader.
fn manage_pending(application: &mut Application) {
    press(application, KeyCode::Char('x'), KeyModifiers::CONTROL);
    press(application, KeyCode::Char('q'), KeyModifiers::NONE);
}

fn screen(application: &Application) -> String {
    rendered_application_rows(application).join("\n")
}

/// The working Session's Provider refuses `text`'s steer.
fn refuse(
    application: &mut Application,
    session: &SessionSnapshot,
    turn_id: TurnId,
    text: &str,
) -> SessionSnapshot {
    let prompt_id = prompt_named(session, text).id;
    let mut refused = landed(
        application,
        session,
        vec![SessionChange::PromptRefused { prompt_id, turn_id }],
    );
    refused
        .prompts
        .iter_mut()
        .find(|prompt| prompt.id == prompt_id)
        .expect("the session holds the refused prompt")
        .refused_in = Some(turn_id);
    refused
}

#[test]
fn a_refused_steer_leads_the_pending_box_where_ctrl_d_takes_it_back() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let (session_id, session, turn_id) = enter_active_session(&mut application, workspace.path());
    let held = send(
        &mut application,
        &session,
        "Queued behind it",
        CommandId::SubmitQueue,
    );
    let held = send(
        &mut application,
        &held,
        "Steer it now",
        CommandId::SubmitSteer,
    );
    let before = screen(&application);
    assert!(
        !before.contains("Refused"),
        "a steer just sent stands at the Transcript's foot: {before}"
    );

    let refused = refuse(&mut application, &held, turn_id, "Steer it now");

    let rows = rendered_application_rows(&application);
    let at = |text: &str| {
        rows.iter()
            .position(|row| row.contains(text))
            .unwrap_or_else(|| panic!("{text} is drawn: {}", rows.join("\n")))
    };
    assert!(
        rows[at("Refused · Steer it now")].contains("Refused · Steer it now"),
        "the refused steer says so"
    );
    assert!(
        at("Pending") < at("Refused · Steer it now")
            && at("Refused · Steer it now") < at("Queued behind it"),
        "it leads the Pending box, ahead of the queued prompt: {}",
        rows.join("\n")
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row.contains("Steer it now"))
            .count(),
        1,
        "and is no longer drawn at the Transcript's foot: {}",
        rows.join("\n")
    );

    manage_pending(&mut application);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "Enter promotes nothing: it steers already"
    );
    manage_pending(&mut application);
    let ApplicationTransition::CancelPrompt {
        session: cancelled_in,
        prompt_id,
    } = press(&mut application, KeyCode::Char('d'), KeyModifiers::CONTROL)
    else {
        panic!("Ctrl+D takes the refused steer back");
    };
    assert_eq!(cancelled_in.session_id, session_id);
    assert_eq!(prompt_id, prompt_named(&refused, "Steer it now").id);
}

#[test]
fn steers_withdrawn_because_their_turn_ended_first_come_back_to_the_composer_that_wrote_them() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let (_, session, turn_id) = enter_active_session(&mut application, workspace.path());
    let held = send(
        &mut application,
        &session,
        "First steer",
        CommandId::SubmitSteer,
    );
    let held = send(
        &mut application,
        &held,
        "Second steer",
        CommandId::SubmitSteer,
    );
    let withdrawn = |text: &str| SessionChange::PromptWithdrawn {
        prompt_id: prompt_named(&held, text).id,
        withdrawal: PromptWithdrawal::TurnEndedFirst { turn_id },
    };

    let transition = application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id: held.session.id,
                revision: SessionRevision(held.revision.0 + 1),
                changes: vec![
                    withdrawn("First steer"),
                    withdrawn("Second steer"),
                    SessionChange::TurnStatusChanged {
                        turn_id,
                        status: TurnStatus::Interrupted,
                        settled_at: None,
                    },
                ],
            },
        )))
        .expect("the session withdraws the steers with the interrupted turn");
    assert!(
        !matches!(transition, ApplicationTransition::AdmitPrompt { .. }),
        "nothing is sent again by itself"
    );

    let after = screen(&application);
    assert_eq!(
        after.matches("First steer").count(),
        1,
        "the earliest stands in the composer: {after}"
    );
    assert!(
        !after.contains("Second steer"),
        "the later one waits in history: {after}"
    );
    application
        .handle_event(ApplicationEvent::Command(CommandId::HistoryPrevious))
        .expect("move caret to the draft's start");
    application
        .handle_event(ApplicationEvent::Command(CommandId::HistoryPrevious))
        .expect("recall what the composer set aside");
    let ApplicationTransition::AdmitPrompt { request, .. } = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("send what the composer recalled")
    else {
        panic!("the history recalls a prompt to send");
    };
    assert_eq!(request.prompt.text, "Second steer");
}
