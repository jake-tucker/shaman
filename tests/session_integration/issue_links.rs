//! A Session's Issue Links (ADR-0110): recorded with the Session it is
//! begun from an issue as, and linked or unlinked after; carried on its
//! summary and snapshot and heard on its stream and the catalog's; standing
//! however the Session Moves and across restarts; held by top-level Sessions
//! alone; and told to the Agent at the head of its first Turn, never as the
//! user's words and never again.

use std::path::{Path, PathBuf};

use crate::session_integration::{
    provider_support::{ControlledProvider, ControlledProviderRuntime, ControlledProviderSession},
    server_support::{next_catalog_change_matching, open_catalog_stream},
    support::{hosted_model, hosted_selection, receive_managed_client_initial_state},
};
use crate::support::PROGRESS_DEADLINE;
use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig, SessionEvent},
    protocol::{
        AdmitPromptRequest, AgentId, AgentIdentity, CreateSessionRequest, ExecutionDirectory,
        InitialPrompt, IssueLinkRequest, IssueLinkSource, IssueLinkedSessionsRequest, IssueRef,
        IssueTrackerKind, LinkSessionIssueRequest, MessageRole, MoveDestination,
        MoveSessionRequest, PromptDelivery, PromptId, ProviderId, SessionCatalogChange,
        SessionChange, SessionError, SessionErrorCode, SessionId, SessionIssueLink,
        SessionSnapshot, UnlinkSessionIssueRequest,
    },
    provider::{ProviderEvent, Report},
    server::{RunningServer, ServerConfig, ServerTimings},
};
use tokio::time::timeout;

const PROVIDER: &str = "controlled";
const MODEL: &str = "controlled-default";

fn identity() -> AgentIdentity {
    AgentIdentity {
        agent: AgentId::new("controlled-agent"),
        selection: hosted_selection(PROVIDER, MODEL),
    }
}

fn prompt(text: &str) -> InitialPrompt {
    InitialPrompt {
        id: PromptId::new(),
        text: text.to_owned(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    }
}

/// Issue `key` of `acme/widgets` on `github.com`, spelled as a Client might.
fn issue(key: &str) -> IssueRef {
    IssueRef {
        tracker: IssueTrackerKind::GitHub,
        host: "GitHub.com".to_owned(),
        site: String::new(),
        scope: "Acme/Widgets".to_owned(),
        key: key.to_owned(),
        connection_id: None,
    }
}

/// What a Client that read issue `key` already knows of it.
fn known(key: &str, title: &str) -> IssueLinkRequest {
    IssueLinkRequest {
        issue: issue(key),
        display_key: Some(format!("#{key}")),
        title: Some(title.to_owned()),
        url: Some(format!("https://github.com/acme/widgets/issues/{key}")),
    }
}

/// The links a Session holds, by display key and source.
fn keys(links: &[SessionIssueLink]) -> Vec<(String, IssueLinkSource)> {
    links
        .iter()
        .map(|link| (link.display_key.clone(), link.source))
        .collect()
}

fn canonical(path: &Path) -> PathBuf {
    shaman::paths::canonical(path).expect("canonicalize a directory the test made")
}

fn refusal(error: &anyhow::Error) -> &SessionError {
    error
        .downcast_ref::<SessionError>()
        .unwrap_or_else(|| panic!("a Session refusal: {error:#}"))
}

async fn connected_client(state_dir: &Path, channel: &str) -> ManagedClient {
    let mut client =
        ManagedClient::connect(ManagedClientConfig::new(state_dir, channel).expect("configure"))
            .await
            .expect("connect client");
    receive_managed_client_initial_state(&mut client).await;
    client
}

async fn spawn(
    state_dir: &Path,
    home: &Path,
    channel: &str,
    runtime: &std::sync::Arc<ControlledProviderRuntime>,
) -> RunningServer {
    crate::support::enabled_server::spawn_with_provider_and_timings(
        ServerConfig::new(state_dir, channel)
            .expect("configure server")
            .with_home_dir(home),
        runtime.clone(),
        ServerTimings::default(),
    )
    .await
    .expect("spawn server")
}

/// A Server with one Session begun from issues, its first Turn under way at
/// its Provider.
struct Begun {
    state_dir: tempfile::TempDir,
    home: tempfile::TempDir,
    channel: &'static str,
    runtime: std::sync::Arc<ControlledProviderRuntime>,
    server: RunningServer,
    client: ManagedClient,
    provider: ControlledProvider,
    provider_session: ControlledProviderSession,
    session_id: SessionId,
    created: SessionSnapshot,
    first_turn: crate::support::provider::TurnStart,
}

impl Begun {
    async fn with(channel: &'static str, text: &str, issues: Vec<IssueLinkRequest>) -> Self {
        let state_dir = tempfile::tempdir().expect("create isolated state directory");
        let home = tempfile::tempdir().expect("create the Server's home");
        let origin = home.path().join("origin");
        std::fs::create_dir_all(&origin).expect("create the origin");
        let origin = canonical(&origin);
        let (runtime, mut provider) = ControlledProvider::with_provider(
            ProviderId::new(PROVIDER),
            vec![hosted_model(PROVIDER, MODEL)],
        );
        let server = spawn(state_dir.path(), home.path(), channel, &runtime).await;
        let client = connected_client(state_dir.path(), channel).await;
        let created = client
            .create_session(CreateSessionRequest {
                linked_issues: issues,
                session_id: None,
                preparation_id: None,
                agent_selection: Some(hosted_selection(PROVIDER, MODEL)),
                execution_directory: ExecutionDirectory { path: origin },
                prompt: prompt(text),
                approval_posture: None,
            })
            .await
            .expect("create Session");
        let start = timeout(PROGRESS_DEADLINE, provider.next_start())
            .await
            .expect("the Session reaches its Provider");
        let mut provider_session = start.succeed(identity());
        let first_turn = timeout(PROGRESS_DEADLINE, provider_session.next_turn())
            .await
            .expect("the first Turn reaches its Provider");
        Self {
            session_id: created.session.id,
            state_dir,
            home,
            channel,
            runtime,
            server,
            client,
            provider,
            provider_session,
            created,
            first_turn,
        }
    }

    async fn settle(&self) {
        self.provider_session
            .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
            .await;
        self.session_where("the Turn settles", |snapshot| {
            snapshot.session.working_since.is_none()
        })
        .await;
    }

    async fn read(&self) -> SessionSnapshot {
        self.client
            .read_session(self.session_id)
            .await
            .expect("read the Session")
    }

    async fn session_where(
        &self,
        what: &str,
        predicate: impl Fn(&SessionSnapshot) -> bool,
    ) -> SessionSnapshot {
        timeout(PROGRESS_DEADLINE, async {
            loop {
                let snapshot = self.read().await;
                if predicate(&snapshot) {
                    return snapshot;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what}"))
    }

    /// The links the listing of Sessions gives the Session.
    async fn listed_links(&self) -> Vec<SessionIssueLink> {
        self.client
            .list_sessions(None)
            .await
            .expect("list the Sessions")
            .into_iter()
            .find_map(|item| match item {
                shaman::protocol::SessionListItem::Readable(summary)
                    if summary.session.id == self.session_id =>
                {
                    Some(summary.linked_issues)
                }
                _ => None,
            })
            .expect("the Session is listed")
    }

    async fn restarted(self) -> Self {
        let Self {
            state_dir,
            home,
            channel,
            runtime,
            server,
            client,
            provider,
            provider_session,
            session_id,
            created,
            first_turn,
        } = self;
        drop(client);
        server.shutdown().await.expect("shut down server");
        let server = spawn(state_dir.path(), home.path(), channel, &runtime).await;
        let client = connected_client(state_dir.path(), channel).await;
        Self {
            state_dir,
            home,
            channel,
            runtime,
            server,
            client,
            provider,
            provider_session,
            session_id,
            created,
            first_turn,
        }
    }

    async fn shutdown(self) {
        drop(self.client);
        self.server.shutdown().await.expect("shut down server");
    }
}

#[tokio::test]
async fn a_session_begun_from_an_issue_keeps_its_link_through_moves_and_restarts() {
    let begun = Begun::with(
        "issue-links-moves",
        "Fix the wobble",
        // The same issue twice, spelled two ways, is linked once.
        vec![known("12", "Widgets wobble"), {
            let mut again = known("12", "Widgets wobble");
            again.issue.host = "github.com".to_owned();
            again
        }],
    )
    .await;
    let expected = vec![("#12".to_owned(), IssueLinkSource::Created)];
    assert_eq!(keys(&begun.created.linked_issues), expected);
    let link = &begun.created.linked_issues[0];
    assert_eq!(link.issue.host, "github.com", "stored lower-cased");
    assert_eq!(link.issue.scope, "acme/widgets");
    assert_eq!(link.title, "Widgets wobble");
    assert_eq!(keys(&begun.listed_links().await), expected);
    begun.settle().await;

    // A Move into another directory, and into a new one beside it: the link
    // names no Workspace, so it goes where the Session goes.
    for destination in ["elsewhere", "further/still"] {
        let directory = begun.home.path().join(destination);
        std::fs::create_dir_all(&directory).expect("create a destination");
        begun
            .client
            .move_session(
                begun.session_id,
                &MoveSessionRequest {
                    destination: MoveDestination::Directory {
                        path: canonical(&directory),
                    },
                },
            )
            .await
            .expect("the idle Session moves");
        assert_eq!(keys(&begun.read().await.linked_issues), expected);
        assert_eq!(keys(&begun.listed_links().await), expected);
    }

    let begun = begun.restarted().await;
    assert_eq!(keys(&begun.listed_links().await), expected);
    assert_eq!(keys(&begun.read().await.linked_issues), expected);
    begun.shutdown().await;
}

#[tokio::test]
async fn links_are_changed_on_the_session_and_heard_by_every_client() {
    let begun = Begun::with("issue-links-changes", "Look into the widgets", Vec::new()).await;
    begun.settle().await;
    assert!(begun.created.linked_issues.is_empty());
    let commands = begun.client.session_commands();
    let mut catalog = open_catalog_stream(begun.server.descriptor()).await;
    let mut stream = begun
        .client
        .subscribe_session(begun.session_id)
        .await
        .expect("follow the Session");
    assert!(matches!(
        timeout(PROGRESS_DEADLINE, stream.next()).await,
        Ok(Some(Ok(SessionEvent::Snapshot(_))))
    ));

    let linked = commands
        .link_session_issue(
            begun.session_id,
            &LinkSessionIssueRequest {
                link: known("7", "Gears grind"),
                source: IssueLinkSource::Manual,
            },
        )
        .await
        .expect("link an issue");
    assert_eq!(
        keys(&linked.links),
        [("#7".to_owned(), IssueLinkSource::Manual)]
    );
    let heard = timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Ok(SessionEvent::Updated(update)) =
                stream.next().await.expect("the stream stays open")
                && let Some(SessionChange::LinkedIssuesChanged { linked_issues }) = update
                    .changes
                    .into_iter()
                    .find(|change| matches!(change, SessionChange::LinkedIssuesChanged { .. }))
            {
                return linked_issues;
            }
        }
    })
    .await
    .expect("the Session's stream says its links changed");
    assert_eq!(heard, linked.links);
    let listed = next_catalog_change_matching(&mut catalog, |change| {
        matches!(change, SessionCatalogChange::LinkedIssuesChanged { .. })
    })
    .await;
    assert!(
        matches!(&listed, SessionCatalogChange::LinkedIssuesChanged { session_id, linked_issues }
            if *session_id == begun.session_id && *linked_issues == linked.links),
        "{listed:?}"
    );

    // Linking it again, as an Agent would, changes nothing: it stays as the
    // user linked it.
    let again = commands
        .link_session_issue(
            begun.session_id,
            &LinkSessionIssueRequest {
                link: known("7", "Gears grind"),
                source: IssueLinkSource::Agent,
            },
        )
        .await
        .expect("link it again");
    assert_eq!(again.links, linked.links);
    let both = commands
        .link_session_issue(
            begun.session_id,
            &LinkSessionIssueRequest {
                link: known("8", "Springs sag"),
                source: IssueLinkSource::Agent,
            },
        )
        .await
        .expect("link another");
    assert_eq!(
        keys(&both.links),
        [
            ("#7".to_owned(), IssueLinkSource::Manual),
            ("#8".to_owned(), IssueLinkSource::Agent)
        ]
    );

    let linking = commands
        .issue_linked_sessions(&IssueLinkedSessionsRequest {
            issues: vec![issue("8"), issue("9")],
        })
        .await
        .expect("read which Sessions link the issues");
    assert_eq!(linking.entries.len(), 2);
    assert_eq!(
        linking.entries[0]
            .sessions
            .iter()
            .map(|session| (session.session_id, session.source))
            .collect::<Vec<_>>(),
        [(begun.session_id, IssueLinkSource::Agent)]
    );
    assert!(linking.entries[1].sessions.is_empty());

    let unlinked = commands
        .unlink_session_issue(
            begun.session_id,
            &UnlinkSessionIssueRequest { issue: issue("7") },
        )
        .await
        .expect("unlink an issue");
    assert_eq!(
        keys(&unlinked.links),
        [("#8".to_owned(), IssueLinkSource::Agent)]
    );
    assert_eq!(keys(&begun.listed_links().await), keys(&unlinked.links));

    // What was linked and unlinked stands across a restart.
    let begun = begun.restarted().await;
    assert_eq!(keys(&begun.listed_links().await), keys(&unlinked.links));
    begun.shutdown().await;
}

#[tokio::test]
async fn a_deleted_session_takes_its_links_with_it() {
    let begun = Begun::with(
        "issue-links-deletion",
        "Fix the wobble",
        vec![known("12", "Widgets wobble")],
    )
    .await;
    begun.settle().await;
    let commands = begun.client.session_commands();
    begun
        .client
        .delete_session(begun.session_id)
        .await
        .expect("delete the Session");
    let begun = begun.restarted().await;
    let linking = begun
        .client
        .session_commands()
        .issue_linked_sessions(&IssueLinkedSessionsRequest {
            issues: vec![issue("12")],
        })
        .await
        .expect("read which Sessions link the issue");
    assert!(linking.entries[0].sessions.is_empty(), "{linking:?}");
    drop(commands);
    begun.shutdown().await;
}

#[tokio::test]
async fn a_sidekicks_own_session_holds_no_links() {
    let begun = Begun::with("issue-links-sidekick", "Begin", Vec::new()).await;
    begun.settle().await;
    let sidekick = begun
        .client
        .sidekick_workspace()
        .await
        .expect("the Sidekick Workspace");
    let sidekick_directory = sidekick
        .execution_directory
        .expect("the Sidekick Workspace is a directory");
    let refused = begun
        .client
        .create_session(CreateSessionRequest {
            linked_issues: vec![known("12", "Widgets wobble")],
            session_id: None,
            preparation_id: None,
            agent_selection: Some(hosted_selection(PROVIDER, MODEL)),
            execution_directory: sidekick_directory.clone(),
            prompt: prompt("Keep watch"),
            approval_posture: None,
        })
        .await
        .expect_err("a Sidekick is not begun from an issue");
    assert_eq!(refusal(&refused).code, SessionErrorCode::InvalidWorkspace);

    let mut provider = begun.provider;
    let sidekick = begun
        .client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(hosted_selection(PROVIDER, MODEL)),
            execution_directory: sidekick_directory,
            prompt: prompt("Keep watch"),
            approval_posture: None,
        })
        .await
        .expect("begin a Sidekick");
    let _start = timeout(PROGRESS_DEADLINE, provider.next_start()).await;
    let refused = begun
        .client
        .session_commands()
        .link_session_issue(
            sidekick.session.id,
            &LinkSessionIssueRequest {
                link: known("12", "Widgets wobble"),
                source: IssueLinkSource::Manual,
            },
        )
        .await
        .expect_err("a Sidekick's own Session holds no links");
    assert_eq!(refusal(&refused).code, SessionErrorCode::IssueLinkRefused);
    let unknown = begun
        .client
        .session_commands()
        .link_session_issue(
            SessionId::new(),
            &LinkSessionIssueRequest {
                link: known("12", "Widgets wobble"),
                source: IssueLinkSource::Manual,
            },
        )
        .await
        .expect_err("no such Session");
    assert_eq!(refusal(&unknown).code, SessionErrorCode::SessionNotFound);
    drop(begun.client);
    begun.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn the_first_turn_is_told_of_the_issues_ahead_of_the_users_words_and_no_later_turn_is() {
    let text = "Make the widgets stop wobbling";
    let mut begun = Begun::with(
        "issue-links-preamble",
        text,
        vec![known("12", "Widgets wobble")],
    )
    .await;
    // The Prompt reaches the Agent as the user wrote it, and the issue at
    // its head, as Shaman's own words.
    assert_eq!(begun.first_turn.prompt(), text);
    let context = match begun.first_turn.reports() {
        [Report::IssueContext(context)] => context.text.clone(),
        other => panic!("the first Turn is told of the issue alone: {other:?}"),
    };
    assert!(context.contains("Issue #12: Widgets wobble"), "{context}");
    assert!(
        context.contains("https://github.com/acme/widgets/issues/12"),
        "{context}"
    );
    assert!(!context.contains(text), "{context}");
    begun.settle().await;

    // The Transcript shows the user's words alone.
    let snapshot = begun.read().await;
    let user_messages = snapshot
        .messages
        .iter()
        .filter(|message| message.role == MessageRole::User)
        .map(|message| message.content.clone())
        .collect::<Vec<_>>();
    assert_eq!(user_messages.len(), 1, "{user_messages:?}");
    assert!(
        !format!("{:?}", user_messages[0]).contains("Widgets wobble"),
        "{user_messages:?}"
    );

    // A second Turn carries nothing of it.
    begun
        .client
        .admit_prompt(
            begun.session_id,
            AdmitPromptRequest {
                prompt: prompt("And the gears too"),
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .expect("admit a second Prompt");
    let second = timeout(PROGRESS_DEADLINE, begun.provider_session.next_turn())
        .await
        .expect("the second Turn reaches its Provider");
    assert_eq!(second.prompt(), "And the gears too");
    assert!(
        !second
            .reports()
            .iter()
            .any(|report| matches!(report, Report::IssueContext(_))),
        "{:?}",
        second.reports()
    );
    begun.settle().await;
    begun.shutdown().await;
}
