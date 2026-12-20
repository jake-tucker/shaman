//! References travel with the user's words. Only delivery links them (ADR-0127).

use serde_json::json;
use shaman::protocol::{
    ComposerReference, LinkPullRequestRequest, PullRequestLinkSource, ReferenceBinding,
    SessionPullRequestLink, SessionTimestamp, WatchPullRequestRequest,
};

use super::*;

async fn with_references() -> FakeGithub {
    let fake = github().await;
    fake.on_graphql_request(|request| {
        is(request, "ComposerReference").then(|| {
            let node = match request.variables["number"].as_u64().unwrap() {
                9 => json!({
                    "__typename": "PullRequest", "number": 9, "prState": "MERGED",
                    "title": "Repair gears"
                }),
                10 => json!({
                    "__typename": "PullRequest", "number": 10, "prState": "OPEN",
                    "title": "Try another repair"
                }),
                number => json!({
                    "__typename": "Issue", "number": number, "state": "OPEN",
                    "title": "Gears grind"
                }),
            };
            FakeResponse::graphql_data(json!({"repository": {"issueOrPullRequest": node}}))
        })
    });
    fake
}

fn reference(start: usize, number: u64, pull_request: bool, suffix: &str) -> ReferenceBinding {
    let kind = if pull_request { "pull" } else { "issues" };
    ReferenceBinding {
        span: (start..start + format!("#{number}").len()).into(),
        target: ComposerReference {
            title: Some("Unverified client title".into()),
            ..ComposerReference::of_page(&format!(
                "https://github.com/acme/widgets/{kind}/{number}{suffix}"
            ))
            .unwrap()
        },
    }
}

#[tokio::test]
async fn unreadable_references_keep_their_destinations_and_warn_once() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on_graphql_request(|_| {
        Some(FakeResponse::graphql_data(json!({
            "repository": null
        })))
    });
    let mut initial = prompt("Compare #7 with #8");
    initial.references = vec![
        reference(8, 7, false, "#issuecomment-111"),
        reference(16, 8, true, "/files#diff-123"),
    ];
    let begun = Begun::starting(fake, "references-unread", initial, Vec::new(), Vec::new()).await;
    let input = &begun.first_turn.0;
    assert!(input.starts_with("Compare #7 with #8"), "{input}");
    assert!(
        input.contains("https://github.com/acme/widgets/issues/7#issuecomment-111"),
        "{input}"
    );
    assert!(
        input.contains("https://github.com/acme/widgets/pull/8/files#diff-123"),
        "{input}"
    );
    assert!(!input.contains("Unverified client title"), "{input}");
    let snapshot = begun.read().await;
    assert!(snapshot.linked_issues.is_empty() && snapshot.linked_pull_requests.is_empty());
    assert_eq!(snapshot.messages[0].references.len(), 2);
    assert_eq!(
        snapshot
            .activities
            .iter()
            .filter(|activity| {
                matches!(activity, Activity::Status {text, ..} if text.contains("could not link"))
            })
            .count(),
        1
    );
    begun.settle().await;
    begun.shutdown().await;
}

#[tokio::test]
async fn missing_metadata_never_warns_about_an_existing_link() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on_graphql_request(|_| Some(FakeResponse::graphql_data(json!({"repository": null}))));
    let mut initial = prompt("Read #9");
    let binding = reference(5, 9, true, "");
    let existing = SessionPullRequestLink {
        pull_request: binding.target.pull_request_ref().unwrap().clone(),
        source: PullRequestLinkSource::Manual,
        linked_at: SessionTimestamp(1),
        url: None,
        snapshot: None,
        watch: None,
    };
    initial.references = vec![binding];
    let begun = Begun::starting(fake, "references-held", initial, Vec::new(), vec![existing]).await;
    begun.settle().await;
    let snapshot = begun.read().await;
    assert_eq!(
        snapshot.linked_pull_requests,
        begun.created.linked_pull_requests
    );
    assert!(!snapshot.activities.iter().any(|activity| matches!(activity, Activity::Status {text, ..} if text.contains("could not link"))));
    begun.shutdown().await;
}

#[tokio::test]
async fn delivery_links_each_item_once_and_keeps_each_destination_across_restart() {
    let text = "Compare #7 and #7 with #9 and #9";
    let mut initial = prompt(text);
    initial.references = vec![
        reference(15, 7, false, ""),
        reference(23, 9, true, "#pullrequestreview-101"),
        reference(30, 9, true, "/files#diff-123"),
    ];
    let begun = Begun::starting(
        with_references().await,
        "references-delivery",
        initial,
        vec![known("12", "Widgets wobble")],
        Vec::new(),
    )
    .await;
    let input = &begun.first_turn.0;
    assert!(input.starts_with(text), "{input}");
    assert!(
        input.contains("Issue acme/widgets#7 (bytes 15..17)"),
        "{input}"
    );
    assert!(
        input.contains("https://github.com/acme/widgets/issues/7"),
        "{input}"
    );
    assert!(input.contains("Pull request acme/widgets#9"), "{input}");
    assert!(
        input.contains("https://github.com/acme/widgets/pull/9#pullrequestreview-101"),
        "{input}"
    );
    assert!(
        input.contains("https://github.com/acme/widgets/pull/9/files#diff-123"),
        "{input}"
    );
    assert!(input.contains("\nGears grind\n</github-title-"), "{input}");
    assert!(input.contains("\nRepair gears\n</github-title-"), "{input}");
    assert!(
        !input.contains("merged") && !input.contains("Unverified client title"),
        "{input}"
    );
    assert!(
        told(&begun).contains("Widgets wobble"),
        "the issue the session began from has its own first-turn context"
    );
    begun.settle().await;
    let before = begun.read().await;
    assert_eq!(before.messages[0].content, text);
    assert_eq!(before.messages[0].references.len(), 3);
    assert_eq!(before.messages[0].references, before.prompts[0].references);
    assert_eq!(before.linked_issues.len(), 2);
    assert_eq!(before.linked_issues[0].source, IssueLinkSource::Created);
    assert_eq!(before.linked_issues[1].source, IssueLinkSource::Referenced);
    assert_eq!(before.linked_issues[1].title, "Gears grind");
    assert_eq!(before.linked_pull_requests.len(), 1);
    let link = &before.linked_pull_requests[0];
    assert_eq!(link.source, PullRequestLinkSource::Referenced);
    assert_eq!(
        link.url.as_deref(),
        Some("https://github.com/acme/widgets/pull/9")
    );
    assert!(link.watch.is_none());
    let begun = begun.restarted().await;
    let after = begun.read().await;
    assert_eq!(after.messages[0].references, before.messages[0].references);
    assert_eq!(begun.listed_links().await, before.linked_issues);
    assert_eq!(
        after.linked_pull_requests[0].source,
        PullRequestLinkSource::Referenced
    );
    begun.shutdown().await;
}

#[tokio::test]
async fn explicit_links_promote_references_without_changing_their_original_link_time() {
    let mut initial = prompt("Check #7 with #10");
    initial.references = vec![reference(6, 7, false, ""), reference(14, 10, true, "")];
    let begun = Begun::starting(
        with_references().await,
        "references-manual",
        initial,
        Vec::new(),
        Vec::new(),
    )
    .await;
    begun.settle().await;
    let before = begun.read().await;
    let commands = begun.client.session_commands();
    let issues = commands
        .link_session_issue(
            begun.session_id,
            &LinkSessionIssueRequest {
                link: known("7", "Gears grind"),
                source: IssueLinkSource::Manual,
            },
        )
        .await
        .unwrap()
        .links;
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].source, IssueLinkSource::Manual);
    assert_eq!(issues[0].linked_at, before.linked_issues[0].linked_at);
    // A watch may start even if GitHub cannot return the checks right now.
    begun.fake.on_graphql(FakeResponse::graphql_rate_limited());
    let watched = commands
        .watch_pull_request(
            begun.session_id,
            &WatchPullRequestRequest {
                pull_request: before.linked_pull_requests[0].pull_request.clone(),
                until: None,
            },
        )
        .await
        .unwrap()
        .linked_pull_requests;
    assert_eq!(watched[0].source, PullRequestLinkSource::Referenced);
    let watch = watched[0].watch.unwrap();
    let pulls = commands
        .link_pull_request(
            begun.session_id,
            &LinkPullRequestRequest {
                pull_request: before.linked_pull_requests[0].pull_request.clone(),
                url: None,
                source: PullRequestLinkSource::Manual,
            },
        )
        .await
        .unwrap()
        .linked_pull_requests;
    assert_eq!(pulls.len(), 1);
    assert_eq!(pulls[0].source, PullRequestLinkSource::Manual);
    assert_eq!(pulls[0].linked_at, before.linked_pull_requests[0].linked_at);
    assert_eq!(pulls[0].watch.unwrap().started_at, watch.started_at);
    begun.shutdown().await;
}

#[tokio::test]
async fn a_steer_links_only_when_taken_and_unlinking_leaves_its_message_intact() {
    let mut begun = Begun::reading(
        with_references().await,
        "references-steer",
        "Start",
        Vec::new(),
    )
    .await;
    let ask = |delivery| {
        let mut prompt = prompt("Fix #7");
        prompt.references = vec![reference(4, 7, false, "#issuecomment-222")];
        AdmitPromptRequest { prompt, delivery }
    };
    let queued = begun
        .client
        .admit_prompt(begun.session_id, ask(PromptDelivery::Queue))
        .await
        .unwrap();
    assert!(begun.listed_links().await.is_empty());
    let withdrawn = begun
        .client
        .cancel_prompt(begun.session_id, queued.id)
        .await
        .unwrap();
    assert_eq!(withdrawn.references, queued.references);

    begun
        .client
        .admit_prompt(begun.session_id, ask(PromptDelivery::Steer))
        .await
        .unwrap();
    let steer = timeout(PROGRESS_DEADLINE, begun.provider_session.next_steer())
        .await
        .unwrap();
    assert!(
        steer
            .prompt()
            .contains("https://github.com/acme/widgets/issues/7#issuecomment-222")
    );
    assert!(steer.prompt().contains("Gears grind"));
    assert!(begun.read().await.linked_issues.is_empty());
    steer.succeed();
    let delivered = begun
        .session_where("the accepted steer lands", |snapshot| {
            snapshot.messages.len() == 2
        })
        .await;
    assert_eq!(delivered.linked_issues.len(), 1);
    assert_eq!(delivered.messages[1].references, queued.references);
    begun.settle().await;

    begun
        .client
        .session_commands()
        .unlink_session_issue(
            begun.session_id,
            &UnlinkSessionIssueRequest { issue: issue("7") },
        )
        .await
        .unwrap();
    let unlinked = begun.read().await;
    assert!(unlinked.linked_issues.is_empty());
    assert_eq!(unlinked.messages[1].references, queued.references);

    begun
        .client
        .admit_prompt(begun.session_id, ask(PromptDelivery::Queue))
        .await
        .unwrap();
    let next = timeout(PROGRESS_DEADLINE, begun.provider_session.next_turn())
        .await
        .unwrap();
    assert!(next.prompt().contains("Gears grind"));
    next.succeed();
    begun.settle().await;
    let linked = begun.listed_links().await;
    assert_eq!(linked.len(), 1);
    assert!(linked[0].linked_at > delivered.linked_issues[0].linked_at);
    begun.shutdown().await;
}

#[tokio::test]
async fn a_full_pull_request_list_still_allows_issue_links_and_delivers_both_references() {
    let mut initial = prompt("Check #7 with #9");
    initial.references = vec![reference(6, 7, false, ""), reference(14, 9, true, "")];
    let links = (100..200)
        .map(|number| SessionPullRequestLink {
            pull_request: reference(0, number, true, "")
                .target
                .pull_request_ref()
                .cloned()
                .unwrap(),
            url: None,
            source: PullRequestLinkSource::Manual,
            linked_at: SessionTimestamp(0),
            snapshot: None,
            watch: None,
        })
        .collect();
    let begun = Begun::starting(
        with_references().await,
        "references-full",
        initial,
        Vec::new(),
        links,
    )
    .await;
    begun.settle().await;
    let after = begun.read().await;
    assert_eq!(
        after.linked_pull_requests,
        begun.created.linked_pull_requests
    );
    assert_eq!(after.linked_pull_requests.len(), 100);
    assert_eq!(after.linked_issues.len(), 1);
    assert!(begun.first_turn.0.contains("Repair gears"));
    assert!(begun.first_turn.0.contains("Gears grind"));
    assert_eq!(after.messages[0].references.len(), 2);
    assert!(after.activities.iter().any(|activity| {
        matches!(activity, Activity::Status { text, .. } if text.contains("limit of 100"))
    }));
    begun.shutdown().await;
}
