//! A git action asked for over a Pairing: run by the Server whose Worktree it
//! is in, and followed and cancelled from afar as its own Client would.

use std::time::Duration;

use futures_util::StreamExt as _;
use reqwest::{Method, StatusCode};
use serde_json::json;
use shaman::{
    protocol::{
        GIT_ACTION_EVENT, GIT_STACKED_ACTIONS_PATH, GitActionErrorKind, GitActionEvent,
        GitActionEventKind, SessionError, StackedGitActionStarted, git_stacked_action_cancel_path,
        git_stacked_action_events_path,
    },
    server::ServerTimings,
};

use super::fixture::{Following, UserClone};
use crate::support::{
    named_events,
    paired_servers::{PairedServers, REMOTE},
};

#[tokio::test]
async fn a_peer_begins_follows_and_cancels_an_action_on_the_serving_server() {
    let clone = UserClone::new();
    clone.configure_locally();
    let servers = PairedServers::start(
        "git-actions",
        ServerTimings {
            sse_keepalive_interval: Duration::from_millis(50),
            ..ServerTimings::default()
        },
    )
    .await;
    clone.write("README.md", "improved\n");
    clone
        .hooks
        .steps("pre-commit", &["out waiting", "wait release"]);
    let request =
        json!({ "directory": clone.main, "action": "commit", "commit_message": "Improve" });
    let begin = async || {
        servers
            .peer
            .ask_remote(
                REMOTE,
                Method::POST,
                GIT_STACKED_ACTIONS_PATH,
                Some(&request),
            )
            .await
    };
    let begun = begin().await;
    assert_eq!(begun.status(), StatusCode::OK);
    let action = begun
        .json::<StackedGitActionStarted>()
        .await
        .unwrap()
        .action_id;

    let refused = begin().await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    let refused: SessionError = refused.json().await.unwrap();
    assert_eq!(
        refused.git_action.expect("it says why").kind,
        GitActionErrorKind::ActionAlreadyRunning
    );

    let events = servers
        .peer
        .ask_remote(
            REMOTE,
            Method::GET,
            &git_stacked_action_events_path(action),
            None,
        )
        .await;
    assert_eq!(events.status(), StatusCode::OK);
    let events = eventsource_stream::Eventsource::eventsource(events.bytes_stream())
        .map(|event| event.expect("read the event stream"));
    let events = named_events::<_, GitActionEvent>(Box::pin(events), GIT_ACTION_EVENT);
    let mut following = Following::of(events);
    following
        .until(|event| matches!(event, GitActionEventKind::HookOutput { .. }))
        .await;
    let cancelled = servers
        .peer
        .ask_remote(
            REMOTE,
            Method::POST,
            &git_stacked_action_cancel_path(action),
            None,
        )
        .await;
    assert_eq!(cancelled.status(), StatusCode::NO_CONTENT);
    let ran = following.through().await;
    assert_eq!(ran.error().kind, GitActionErrorKind::Cancelled);
    servers.shutdown().await;
}
