//! What a Sidekick is told of a Questionnaire asked in the tree of a remote
//! brokered Subagent it delegated to — and that no other delegating Agent
//! is told of one, nor any Agent of an Approval.

use shaman::protocol::{
    Approval, ApprovalId, ApprovalSubject, Question, Questionnaire, QuestionnaireId,
};

use super::*;

fn questionnaire() -> Questionnaire {
    Questionnaire {
        id: QuestionnaireId::new(),
        questions: vec![Question {
            id: "scope".into(),
            title: None,
            text: "Which seams should the survey cover?".into(),
            choices: Vec::new(),
            multiple: false,
            freeform: true,
            combine_freeform: false,
            secret: false,
            required: true,
        }],
    }
}

fn approval() -> Approval {
    Approval {
        id: ApprovalId::new(),
        subject: ApprovalSubject::Command {
            command: "cargo nextest run".into(),
            cwd: None,
            actions: Vec::new(),
        },
        reason: None,
    }
}

#[tokio::test]
async fn a_sidekick_is_told_of_a_questionnaire_asked_in_its_remote_subagent_naming_the_remote() {
    let mut paired = PairedServers::start("remote-delegation-questionnaire", timings()).await;
    let mut delegating = sidekick(&mut paired.peer).await;
    let (session_id, provider) = working_remote(&mut paired, &mut delegating).await;

    provider
        .emit_and_wait_until_observed(ProviderEvent::ApprovalRequested {
            approval: approval(),
            tool_activity_id: None,
        })
        .await;
    let asked = questionnaire();
    provider
        .emit_and_wait_until_observed(ProviderEvent::QuestionnaireRequested {
            questionnaire: asked.clone(),
        })
        .await;

    let reports = steered_reports(&mut delegating.caller_provider).await;
    let [Report::SubagentQuestionnaire(report)] = reports.as_slice() else {
        panic!("one report of the Questionnaire, none of the Approval: {reports:?}");
    };
    assert_eq!(report.subagent, session_id);
    assert_eq!(report.asking, session_id);
    assert_eq!(report.questionnaire_id, asked.id);
    assert_eq!(report.origin.as_deref(), Some(REMOTE));
    let told = report.to_string();
    assert!(told.contains("on the remote \"studio\""), "{told}");
    assert!(told.contains("\"origin\": \"studio\""), "{told}");
    paired.shutdown().await;
}

#[tokio::test]
async fn an_ordinary_agent_is_told_nothing_of_a_questionnaire_asked_in_its_remote_subagent() {
    let mut paired = PairedServers::start("remote-delegation-no-questionnaire", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (_session_id, provider) = working_remote(&mut paired, &mut delegating).await;

    provider
        .emit_and_wait_until_observed(ProviderEvent::QuestionnaireRequested {
            questionnaire: questionnaire(),
        })
        .await;

    assert!(
        timeout(
            std::time::Duration::from_millis(300),
            delegating.caller_provider.next_steer()
        )
        .await
        .is_err(),
        "an ordinary delegating Agent is told of no Intervention"
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn a_questionnaire_answered_on_the_remote_before_it_answers_again_is_told_no_sidekick() {
    let mut paired =
        PairedServers::start("remote-delegation-questionnaire-settled", timings()).await;
    let mut delegating = sidekick(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;

    paired.serving.route_mut().set_online(false).await;
    let asked = questionnaire();
    provider
        .emit_and_wait_until_observed(ProviderEvent::QuestionnaireRequested {
            questionnaire: asked.clone(),
        })
        .await;
    let declined = paired
        .serving
        .ask(
            Method::POST,
            &format!("/v1/sessions/{session_id}/questionnaires/{}", asked.id),
            Some(&json!({ "kind": "decline" })),
        )
        .await;
    assert!(
        declined.status().is_success(),
        "{:?}",
        declined.text().await
    );
    timeout(PROGRESS_DEADLINE, provider.next_questionnaire_submission())
        .await
        .expect("the decline reaches the Subagent's Provider");
    paired.serving.route_mut().set_online(true).await;

    // Once the Remote answers again its tree is read afresh, and nothing
    // waits there now.
    read_until(
        &paired.peer,
        delegating.caller,
        "the remote Subagent is heard again",
        |snapshot| snapshot.session.working_since.is_some(),
    )
    .await;
    assert!(
        timeout(
            std::time::Duration::from_millis(400),
            delegating.caller_provider.next_steer()
        )
        .await
        .is_err(),
        "a Questionnaire settled before it was heard of is told no one"
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn a_sidekick_answering_in_its_own_remote_subagent_hears_of_it_by_subagent_reports_alone() {
    let mut paired = PairedServers::start(
        "remote-delegation-own-answer",
        ServerTimings {
            remote_report_read_interval: std::time::Duration::ZERO,
            remote_report_poll_interval: std::time::Duration::from_millis(50),
            remote_report_wake_grace: std::time::Duration::from_millis(50),
            ..timings()
        },
    )
    .await;
    let mut delegating = sidekick(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
    let asked = questionnaire();
    provider
        .emit_and_wait_until_observed(ProviderEvent::QuestionnaireRequested {
            questionnaire: asked.clone(),
        })
        .await;
    steered_reports(&mut delegating.caller_provider).await;

    let (answered, _) = tokio::join!(
        delegating.client.call_tool(
            "answer_questionnaire",
            json!({
                "session_id": session_id,
                "origin": REMOTE,
                "questionnaire_id": asked.id,
                "answers": [{ "text": "the storage layer" }],
            }),
        ),
        async {
            timeout(PROGRESS_DEADLINE, provider.next_questionnaire_submission())
                .await
                .expect("the Answer reaches the Subagent's Provider on the Remote")
        },
    );
    assert_ne!(answered["isError"], json!(true), "{answered}");
    complete(&provider).await;

    let reports = steered_reports(&mut delegating.caller_provider).await;
    assert!(
        matches!(reports.as_slice(), [Report::Subagent(_)]),
        "{reports:?}"
    );
    let later = timeout(
        std::time::Duration::from_millis(500),
        delegating.caller_provider.next_steer(),
    )
    .await;
    assert!(
        later.is_err(),
        "no Sidekick Report follows of its own remote Subagent: {:?}",
        later.ok().map(|steer| steer.reports().to_vec())
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn another_sidekick_here_is_refused_acts_on_a_sidekicks_remote_subagent() {
    let mut paired = PairedServers::start("remote-delegation-another-sidekick", timings()).await;
    let mut owner = sidekick(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut owner).await;
    let mut other = sidekick(&mut paired.peer).await;

    for (tool, arguments) in [
        (
            "interrupt_session",
            json!({ "session_id": session_id, "origin": REMOTE }),
        ),
        (
            "answer_questionnaire",
            json!({
                "session_id": session_id,
                "origin": REMOTE,
                "questionnaire_id": QuestionnaireId::new(),
                "answers": [{ "text": "the storage layer" }],
            }),
        ),
        (
            "settle_session",
            json!({ "session_id": session_id, "origin": REMOTE }),
        ),
    ] {
        let refused = other.client.refusal(tool, arguments).await;
        assert!(
            refused.contains("stands beneath another sidekick"),
            "{tool} is refused another Sidekick's remote Subagent: {refused}"
        );
    }
    assert!(
        timeout(
            std::time::Duration::from_millis(200),
            provider.next_interrupt()
        )
        .await
        .is_err(),
        "no refused act reaches the Subagent on the Remote"
    );
    paired.shutdown().await;
}
