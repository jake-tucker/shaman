//! A Session's Issue Links (ADR-0110): recorded with the Session it is
//! begun from an issue as, and linked or unlinked after; carried on its
//! summary and snapshot and heard on its stream and the catalog's; standing
//! however the Session Moves and across restarts; held by top-level Sessions
//! alone; and told to the Agent at the head of its first Turn, never as the
//! user's words and never again.

use std::path::{Path, PathBuf};

use crate::issues_integration::fixture::{detail_answer, is, issue_node, missing_gh, quick};
use crate::session_integration::{
    provider_support::{ControlledProvider, ControlledProviderRuntime, ControlledProviderSession},
    repositories::git,
    server_support::{next_catalog_change_matching, open_catalog_stream},
    support::{hosted_model, hosted_selection, receive_managed_client_initial_state},
    workspace_discovery::{name_roots, spelled},
};
use crate::support::{
    PROGRESS_DEADLINE,
    fake_github::{FakeGithub, Flavor},
};
use shaman::{
    forge::ForgeAccess,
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
    timings: ServerTimings,
) -> RunningServer {
    crate::support::enabled_server::spawn_with_provider_and_timings(
        ServerConfig::new(state_dir, channel)
            .expect("configure server")
            .with_home_dir(home),
        runtime.clone(),
        timings,
    )
    .await
    .expect("spawn server")
}

/// A Server's timings, reaching its Forge Hosts by `access`.
fn on_forge(access: ForgeAccess) -> ServerTimings {
    ServerTimings::default().with_forge(access)
}

/// No GitHub at all: no credential of whoever runs the tests is ever read,
/// and nothing is asked of the real one.
fn no_github() -> ForgeAccess {
    ForgeAccess::default()
        .for_loopback_fixtures()
        .with_environment::<String, String>([])
        .with_gh_program(missing_gh())
        .with_timings(quick())
}

/// `fake` standing in for `github.com`, a token speaking for the user there.
fn github_at(fake: &FakeGithub) -> ForgeAccess {
    no_github()
        .with_origin("api.github.com", fake.origin())
        .with_environment([("GH_TOKEN", "ghp_token")])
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
    /// The Prompt its first Turn reached the Provider with, and the Reports
    /// at that Turn's head.
    first_turn: (String, Vec<Report>),
}

impl Begun {
    async fn with(channel: &'static str, text: &str, issues: Vec<IssueLinkRequest>) -> Self {
        Self::reading(channel, text, issues, on_forge(no_github())).await
    }

    /// Begins it on a Server running by `timings`, whose Forge Hosts the
    /// issues are read from.
    async fn reading(
        channel: &'static str,
        text: &str,
        issues: Vec<IssueLinkRequest>,
        timings: ServerTimings,
    ) -> Self {
        let state_dir = tempfile::tempdir().expect("create isolated state directory");
        let home = tempfile::tempdir().expect("create the Server's home");
        let origin = home.path().join("origin");
        std::fs::create_dir_all(&origin).expect("create the origin");
        let origin = canonical(&origin);
        let (runtime, mut provider) = ControlledProvider::with_provider(
            ProviderId::new(PROVIDER),
            vec![hosted_model(PROVIDER, MODEL)],
        );
        let server = spawn(state_dir.path(), home.path(), channel, &runtime, timings).await;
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
        let carried = (
            first_turn.prompt().to_owned(),
            first_turn.reports().to_vec(),
        );
        first_turn.succeed();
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
            first_turn: carried,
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
        let server = spawn(
            state_dir.path(),
            home.path(),
            channel,
            &runtime,
            on_forge(no_github()),
        )
        .await;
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
    assert_eq!(refusal(&refused).code, SessionErrorCode::IssueLinkRefused);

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

/// What `begun`'s first Turn was told of its issues, and nothing else.
fn told(begun: &Begun) -> String {
    match begun.first_turn.1.as_slice() {
        [Report::IssueContext(context)] => context.text.clone(),
        other => panic!("the first Turn is told of its issues alone: {other:?}"),
    }
}

#[tokio::test]
async fn the_first_turn_is_told_what_the_tracker_says_its_body_cut_at_eight_kibibytes() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let body = "wobble ".repeat(3000);
    let whole = body.len();
    fake.on_graphql_request(move |request| {
        is(request, "IssueDetail").then(|| {
            let mut node = issue_node("acme/widgets", 12, "OPEN", None);
            node["title"] = "Widgets wobble".into();
            node["body"] = body.clone().into();
            node["labels"]["nodes"] = serde_json::json!([{ "name": "bug" }]);
            node["assignees"]["nodes"] = serde_json::json!([{ "id": "U_1", "login": "octocat" }]);
            detail_answer(node, "WRITE")
        })
    });
    // Only the issue is named: the rest is read from the tracker.
    let begun = Begun::reading(
        "issue-links-read",
        "Fix it",
        vec![IssueLinkRequest {
            issue: issue("12"),
            display_key: None,
            title: None,
            url: None,
        }],
        on_forge(github_at(&fake)),
    )
    .await;
    let link = &begun.created.linked_issues[0];
    assert_eq!(
        (link.display_key.as_str(), link.title.as_str()),
        ("#12", "Widgets wobble")
    );
    assert_eq!(link.url, "https://github.com/acme/widgets/issues/12");
    assert_eq!(begun.first_turn.0, "Fix it");
    let context = told(&begun);
    for said in [
        "State: Open",
        "Labels: bug",
        "Assignees: octocat",
        "read_issue",
    ] {
        assert!(context.contains(said), "{said}: {context}");
    }
    assert!(whole > 8192);
    let carried = context.matches("wobble ").count() * "wobble ".len();
    assert!((8180..=8192).contains(&carried), "{carried}");
    assert!(
        context.contains("cut short"),
        "the Agent is told it was cut"
    );
    begun.settle().await;
    begun.shutdown().await;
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
    assert_eq!(begun.first_turn.0, text);
    let context = told(&begun);
    assert!(context.contains("Issue #12: Widgets wobble"), "{context}");
    assert!(
        context.contains("https://github.com/acme/widgets/issues/12"),
        "{context}"
    );
    assert!(!context.contains(text), "{context}");
    begun.settle().await;

    // The Transcript shows the user's words alone.
    let snapshot = begun.read().await;
    assert_eq!(snapshot.prompts[0].text, text);
    let user_messages = snapshot
        .messages
        .iter()
        .filter(|message| message.role == MessageRole::User)
        .map(|message| message.content.clone())
        .collect::<Vec<_>>();
    assert_eq!(user_messages, [text]);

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
    let second_reports = second.reports().to_vec();
    second.succeed();
    assert!(
        !second_reports
            .iter()
            .any(|report| matches!(report, Report::IssueContext(_))),
        "{:?}",
        second_reports
    );
    begun.settle().await;
    begun.shutdown().await;
}

#[tokio::test]
async fn a_workspace_no_session_has_worked_in_has_its_issues_all_the_same() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on_graphql_field(
        "repository",
        |_, _| serde_json::json!({ "hasIssuesEnabled": true }),
    );
    let home = tempfile::tempdir().expect("create the Server's home");
    let root = home.path().join("root");
    let repository = root.join("widgets");
    std::fs::create_dir_all(&repository).expect("create a Repository's directory");
    git(&repository, &["init", "--quiet"]);
    git(
        &repository,
        &["remote", "add", "origin", "git@github.com:acme/widgets.git"],
    );
    let root = canonical(&root);
    name_roots(&home.path().join("config"), &[spelled(&root)]);
    let channel = "issue-links-discovered";
    let (runtime, _provider) = ControlledProvider::with_provider(
        ProviderId::new(PROVIDER),
        vec![hosted_model(PROVIDER, MODEL)],
    );
    let server = crate::support::enabled_server::spawn_with_provider_and_timings(
        ServerConfig::new(home.path().join("state"), channel)
            .expect("configure server")
            .with_config_dir(home.path().join("config"))
            .with_home_dir(home.path()),
        runtime,
        on_forge(github_at(&fake)),
    )
    .await
    .expect("spawn server");
    let client = connected_client(&home.path().join("state"), channel).await;
    // Discovered beneath its Root, behind a listing of the Workspaces.
    let workspace = timeout(PROGRESS_DEADLINE, async {
        loop {
            let listing = client.list_workspaces().await.expect("list Workspaces");
            if let Some(workspace) = listing
                .workspaces
                .into_iter()
                .find(|workspace| workspace.path.ends_with("widgets"))
            {
                return workspace;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the Repository is discovered");
    let scopes = client
        .session_commands()
        .issue_scopes()
        .await
        .expect("read the Issue Scopes");
    assert_eq!(scopes.scopes.len(), 1, "{scopes:?}");
    assert_eq!(scopes.scopes[0].scope.scope, "acme/widgets");
    assert_eq!(scopes.scopes[0].workspace_id, workspace.id);
    assert!(scopes.scopes[0].writable);
    drop(client);
    server.shutdown().await.expect("shut down server");
}
