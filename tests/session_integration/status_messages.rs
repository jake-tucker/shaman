//! A status or error message a Provider gives in its own words — an ACP Provider's `notice`
//! update — at the provider-neutral seam: within a Turn it is a Status or Error row of that Turn,
//! and the Turn settles only as its own terminal event says; with no Turn active it is dropped,
//! and opens no Continuation to hold it, even where late output would.

use crate::session_integration::support::{read_session_until, working_turn};
use shaman::{
    protocol::{Activity, SessionSnapshot, TurnStatus},
    provider::{ProviderEvent, ProviderSubagentId},
};

/// The texts of the Status and Error rows `snapshot` holds, in the order they stand.
fn messages_given(snapshot: &SessionSnapshot) -> Vec<(&'static str, String)> {
    snapshot
        .activities
        .iter()
        .filter_map(|activity| match activity {
            Activity::Status { text, .. } => Some(("status", text.clone())),
            Activity::Error { text, .. } => Some(("error", text.clone())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_status_or_error_message_within_a_turn_is_a_row_of_it_and_ends_nothing() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let fixture = working_turn(state_dir.path(), "message-in-turn-test").await;

    for event in [
        ProviderEvent::StatusMessage {
            text: "Rate limited: retrying shortly".to_owned(),
        },
        ProviderEvent::ErrorMessage {
            text: "The search tool is unavailable".to_owned(),
        },
    ] {
        fixture
            .provider_session
            .emit_and_wait_until_observed(event)
            .await;
    }
    let working = read_session_until(
        &fixture.client,
        fixture.server.descriptor(),
        fixture.session_id,
        "both messages stand in the Turn",
        |snapshot| messages_given(snapshot).len() == 2,
    )
    .await;
    assert_eq!(
        messages_given(&working),
        [
            ("status", "Rate limited: retrying shortly".to_owned()),
            ("error", "The search tool is unavailable".to_owned()),
        ]
    );
    let turn_id = working.turns[0].id;
    assert!(
        working
            .activities
            .iter()
            .filter(|activity| matches!(activity, Activity::Status { .. } | Activity::Error { .. }))
            .all(|activity| activity.turn_id() == Some(turn_id)),
        "each message is a row of the Turn it fell in"
    );
    assert_eq!(
        working.turns[0].status,
        TurnStatus::Active,
        "an error message is no terminal event"
    );

    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let settled = read_session_until(
        &fixture.client,
        fixture.server.descriptor(),
        fixture.session_id,
        "the Turn settles at its own boundary",
        |snapshot| snapshot.turns[0].status != TurnStatus::Active,
    )
    .await;
    assert_eq!(settled.turns[0].status, TurnStatus::Completed);

    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}

/// A Subagent working past its Turn's settle makes late output owed a Continuation; a status or
/// error message arriving then is still dropped, and the late output after it begins the Continuation alone.
#[tokio::test]
async fn a_status_or_error_message_with_no_turn_active_is_dropped_and_opens_no_continuation() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let fixture = working_turn(state_dir.path(), "message-idle-test").await;
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::SubagentStarted {
            subagent_id: ProviderSubagentId::new("task-1"),
            name: "Explore".to_owned(),
            description: "Map the provider seams".to_owned(),
            delegation: None,
        })
        .await;
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    read_session_until(
        &fixture.client,
        fixture.server.descriptor(),
        fixture.session_id,
        "the Turn settles while its Subagent works on",
        |snapshot| snapshot.turns[0].status != TurnStatus::Active,
    )
    .await;

    for event in [
        ProviderEvent::StatusMessage {
            text: "Stray status".to_owned(),
        },
        ProviderEvent::ErrorMessage {
            text: "Stray error".to_owned(),
        },
        // Read in order behind the messages, so once it lands they have been judged.
        ProviderEvent::AgentMessageStarted,
        ProviderEvent::AgentMessageDelta {
            content: "Late findings.".to_owned(),
        },
        ProviderEvent::AgentMessageCompleted,
    ] {
        fixture
            .provider_session
            .emit_and_wait_until_observed(event)
            .await;
    }
    let parent = read_session_until(
        &fixture.client,
        fixture.server.descriptor(),
        fixture.session_id,
        "the late output lands in a Continuation",
        |snapshot| snapshot.messages.len() == 2,
    )
    .await;

    assert_eq!(
        messages_given(&parent),
        [],
        "no message given with no Turn active stands anywhere"
    );
    assert_eq!(parent.turns.len(), 2, "only the late output began a Turn");
    assert_eq!(
        parent.messages[1].turn_id, parent.turns[1].id,
        "the Continuation is the late output's"
    );

    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}
