//! Issue and pull request references chosen in the composer.

use crossterm::event::KeyCode;
use shaman::tui::{Application, ApplicationEvent, ApplicationTransition, CommandId};

use super::support::{connected_application, key, rendered_application_rows, workspace_dir};

fn command(application: &mut Application, command: CommandId) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::Command(command))
        .expect("handle a command")
}

#[test]
fn backspace_removes_a_pasted_pull_request_as_one_unit() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    command(
        &mut application,
        CommandId::PasteText("See https://github.com/acme/app/pull/123#discussion_r42".into()),
    );
    let drawn = rendered_application_rows(&application).join("\n");
    assert!(
        drawn.contains("#123") && !drawn.contains("https://"),
        "{drawn}"
    );
    key(&mut application, KeyCode::Backspace);
    let ApplicationTransition::CreateSession(created) =
        command(&mut application, CommandId::SubmitSteer)
    else {
        panic!("submit the remaining text");
    };
    assert_eq!(created.prompt.text.trim_end(), "See");
}

#[test]
fn the_icon_is_drawn_but_copying_the_reference_yields_its_full_url() {
    use super::{image_paste::press, support::invoke};
    use crossterm::event::KeyModifiers;
    use shaman::tui::SemanticCommandId;
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let url = "https://github.com/acme/app/issues/123#issuecomment-8";
    command(&mut application, CommandId::PasteText(url.into()));
    command(&mut application, CommandId::InsertText(" with #123".into()));
    let drawn = rendered_application_rows(&application).join("\n");
    assert!(drawn.contains("◉acme/app#123 with #123"), "{drawn}");
    press(&mut application, KeyCode::Char('a'), KeyModifiers::CONTROL);
    assert_eq!(
        invoke(&mut application, SemanticCommandId::TextSelectionCopy),
        ApplicationTransition::CopyToClipboard(format!("{url} with #123").into())
    );
}

fn issue() -> shaman::protocol::ComposerReference {
    shaman::protocol::ComposerReference {
        host: "github.com".into(),
        repository: "acme/app".into(),
        number: 123,
        url: "https://github.com/acme/app/issues/123".into(),
        title: Some("Reopen the menu".into()),
        state: Some("closed".into()),
        pull_request: false,
    }
}

fn offer(application: &mut Application, text: &str, token: &str) {
    use shaman::protocol::ReferenceSearchResults;
    use shaman::tui::WorkAnswer;
    use shaman_client_model::pull_request_work::{WorkRequest, WorkResponse};
    command(application, CommandId::InsertText(text.into()));
    let ask = application.take_work_asks().into_iter().find(|ask| matches!(&ask.request, WorkRequest::References(request) if request.token == token)).expect("ask for this token");
    application
        .handle_event(ApplicationEvent::Work(WorkAnswer {
            id: ask.id,
            result: Ok(WorkResponse::References(ReferenceSearchResults {
                host: "github.com".into(),
                repository: "acme/app".into(),
                entries: vec![issue()],
            })),
        }))
        .unwrap();
    let drawn = rendered_application_rows(application).join("\n");
    for word in ["#123", "Reopen the menu", "closed"] {
        assert!(drawn.contains(word), "{drawn}");
    }
}

#[test]
fn enter_submits_plain_shorthand_until_the_user_navigates() {
    for navigate in [false, true] {
        let workspace = workspace_dir();
        let mut application = connected_application(workspace.path());
        offer(&mut application, "compare #123 with #123", "#123");
        if navigate {
            key(&mut application, KeyCode::Down);
            key(&mut application, KeyCode::Enter);
        }
        let ApplicationTransition::CreateSession(created) = key(&mut application, KeyCode::Enter)
        else {
            panic!("send shorthand or the chosen item");
        };
        assert_eq!(created.prompt.text.trim_end(), "compare #123 with #123");
        assert_eq!(created.prompt.references.len(), usize::from(navigate));
        if navigate {
            assert_eq!(created.prompt.references[0].span.range(), 18..22);
            assert_eq!(created.prompt.references[0].target, issue());
        }
    }
}

#[test]
fn message_references_survive_without_session_links_and_keep_deep_destinations() {
    use super::{
        selection::{drag, mouse},
        support::{
            deliver_settings, enter_session, left_click_at, rendered_application_buffer,
            rendered_application_rows_at, text_position,
        },
    };
    use crossterm::event::MouseEventKind;
    use shaman::protocol::{EffectiveSettings, ReferenceBinding, TextSelectionCopy};
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let mut settings = EffectiveSettings::default();
    settings.text_selection.copy = TextSelectionCopy::Release;
    deliver_settings(&mut application, settings);
    let (_, mut snapshot) = enter_session(&mut application, workspace.path());
    let deep = "https://github.com/acme/app/issues/123#issuecomment-8";
    snapshot.revision = shaman::protocol::SessionRevision(2);
    snapshot.messages[0].content = "Compare #123 with #123".into();
    snapshot.messages[0].references = vec![
        ReferenceBinding {
            span: (8..12).into(),
            target: issue(),
        },
        ReferenceBinding {
            span: (18..22).into(),
            target: shaman::protocol::ComposerReference {
                url: deep.into(),
                ..issue()
            },
        },
    ];
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 120, 32);
    let (x, y) = text_position(&buffer, "Compare ◉#123 with ◉#123");
    let first = (x + 9, y);
    let second = (x + 20, y);
    assert!(application.wants_pointer_motion());
    mouse(&mut application, MouseEventKind::Moved, first);
    let drawn = rendered_application_rows_at(&application, 120, 32).join("\n");
    assert!(
        drawn.contains("Reopen the menu") && drawn.contains("closed"),
        "{drawn}"
    );
    assert_eq!(
        drag(&mut application, (x, y), (x + 23, y)),
        ApplicationTransition::CopyToClipboard(
            format!("Compare {} with {deep}", issue().url).into()
        )
    );
    assert_eq!(
        left_click_at(&mut application, second),
        ApplicationTransition::OpenHyperlink(deep.into())
    );
    left_click_at(&mut application, first);
    assert!(application.issues().is_open());
    assert_eq!(application.issues().selected().unwrap().issue.key, "123");
}

#[test]
fn tab_and_a_click_choose_a_result_while_escape_keeps_the_search_words() {
    use super::support::{left_click_at, rendered_application_buffer, text_position};
    for choice in [Some(KeyCode::Tab), None, Some(KeyCode::Esc)] {
        let workspace = workspace_dir();
        let mut application = connected_application(workspace.path());
        offer(&mut application, "see #menu", "#menu");
        if let Some(code) = choice {
            key(&mut application, code);
        } else {
            let buffer = rendered_application_buffer(&application, 120, 32);
            left_click_at(&mut application, text_position(&buffer, "Reopen the menu"));
        }
        let drawn = rendered_application_rows(&application).join("\n");
        assert!(!drawn.contains("Reopen the menu"), "{drawn}");
        let ApplicationTransition::CreateSession(created) = key(&mut application, KeyCode::Enter)
        else {
            panic!("submit the draft");
        };
        if choice == Some(KeyCode::Esc) {
            assert!(created.prompt.references.is_empty());
            assert_eq!(created.prompt.text, "see #menu");
        } else {
            assert_eq!(created.prompt.text.trim_end(), "see #123");
            assert_eq!(created.prompt.references[0].target, issue());
        }
    }
}

#[test]
fn expanding_a_paste_preserves_the_links_and_leaves_code_literal() {
    use super::support::invoke;
    use shaman::tui::SemanticCommandId;
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let deep = "https://github.com/acme/app/pull/123/files#diff-1";
    let pasted = format!("- [Review]({deep})\n> {}\n`{}`", issue().url, issue().url);
    command(&mut application, CommandId::PasteText(pasted));
    let drawn = rendered_application_rows(&application).join("\n");
    assert!(drawn.contains("2 references"), "{drawn}");
    invoke(&mut application, SemanticCommandId::ComposerPasteExpand);
    let drawn = rendered_application_rows(&application).join("\n");
    assert!(
        drawn.contains("⇄acme/app#123") && drawn.contains("◉acme/app#123"),
        "{drawn}"
    );
    let ApplicationTransition::CreateSession(created) = key(&mut application, KeyCode::Enter)
    else {
        panic!("submit the expanded paste");
    };
    assert_eq!(created.prompt.references.len(), 2);
    assert_eq!(created.prompt.references[0].target.url, deep);
    assert_eq!(created.prompt.references[1].target.url, issue().url);
    assert!(created.prompt.text.contains(&format!("`{}`", issue().url)));
}

#[test]
fn recalling_a_collapsed_paste_restores_the_reference_for_editing() {
    use super::provisional_session::created_session_snapshot;
    use shaman::protocol::{SessionId, SessionTimestamp};
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let text = format!("Review {}\nnext\nlast", issue().url);
    command(&mut application, CommandId::PasteText(text));
    let ApplicationTransition::CreateSession(created) = key(&mut application, KeyCode::Enter)
    else {
        panic!("submit the folded paste");
    };
    assert_eq!(created.prompt.references[0].target.url, issue().url);
    let snapshot = created_session_snapshot(
        SessionId::new(),
        &created.prompt,
        workspace.path(),
        SessionTimestamp::now(),
    );
    application
        .handle_event(ApplicationEvent::SessionCreated(snapshot))
        .unwrap();
    key(&mut application, KeyCode::Up);
    key(&mut application, KeyCode::End);
    key(&mut application, KeyCode::Backspace);
    let ApplicationTransition::AdmitPrompt { request, .. } =
        command(&mut application, CommandId::SubmitSteer)
    else {
        panic!("submit the edited prompt");
    };
    assert!(request.prompt.references.is_empty());
    assert_eq!(request.prompt.text.trim_end(), "Review \nnext\nlast");
}

#[test]
fn pasted_shorthand_is_neither_bound_nor_searched() {
    use shaman_client_model::pull_request_work::WorkRequest;
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    command(&mut application, CommandId::PasteText("see #sample".into()));
    assert!(
        !application
            .take_work_asks()
            .iter()
            .any(|ask| matches!(ask.request, WorkRequest::References(_)))
    );
    let ApplicationTransition::CreateSession(created) = key(&mut application, KeyCode::Enter)
    else {
        panic!("send the pasted text");
    };
    assert!(created.prompt.references.is_empty());
    assert_eq!(created.prompt.text, "see #sample");
}

#[test]
fn adjacent_occurrences_of_the_same_target_copy_as_two_destinations() {
    use super::{
        selection::drag,
        support::{deliver_settings, enter_session, rendered_application_buffer, text_position},
    };
    use shaman::protocol::{
        EffectiveSettings, ReferenceBinding, SessionRevision, TextSelectionCopy,
    };
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let mut settings = EffectiveSettings::default();
    settings.text_selection.copy = TextSelectionCopy::Release;
    deliver_settings(&mut application, settings);
    let (_, mut snapshot) = enter_session(&mut application, workspace.path());
    snapshot.revision = SessionRevision(2);
    snapshot.messages[0].content = "See\t#123#123".into();
    snapshot.messages[0].references = [4..8, 8..12]
        .into_iter()
        .map(|span| ReferenceBinding {
            span: span.into(),
            target: issue(),
        })
        .collect();
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 120, 32);
    let (x, y) = text_position(&buffer, "◉#123◉#123");
    assert_eq!(
        drag(&mut application, (x, y), (x + 9, y)),
        ApplicationTransition::CopyToClipboard(issue().url.repeat(2).into())
    );
}
