//! A Client with no Server of its own reading a Serving Server over a
//! Pairing: on one side a real Serving Server in process, and on the other
//! nothing but the redeemer, its records in a directory of their own, and
//! `shaman-client`'s readers and commands over the Pairing transport — as a
//! thin Client reads each of its Remotes. It is reached by a direct way and
//! through a Relay, and outlives the Serving Server restarting, its Peer
//! removed and its way cut as a reader would want.

use std::{path::Path, sync::Arc, time::Duration};

use shaman::protocol::{
    Activity, AdmitPromptRequest, AgentId, AgentIdentity, AgentSelection, Approval, ApprovalId,
    ApprovalSubject, CreateSessionRequest, Decision, ExecutionDirectory, InitialPrompt,
    ModelAvailability, ModelDescriptor, ModelId, Outlook, PROTOCOL_VERSION, PeerCapability,
    PeerRefusal, Prompt, PromptDelivery, PromptId, ProviderId, RedeemInviteRequest,
    RelayLoginOutcome, Remote, RemoteStatus, SessionChange, SessionCreated, SessionDeleted,
    SessionError, SessionErrorCode, SessionId, SessionSnapshot, UPLOAD_BODY_LIMIT,
    UpdatePeerRequest, Way,
};
use shaman::provider::ProviderEvent;
use shaman_client::{
    PairingTransport, SessionCatalogEvent, SessionCatalogSubscription, SessionCommandTimings,
    SessionCommands, SessionEvent, SessionSubscription, Transport as _,
};
use shaman_identity::IdentitySigner;
use shaman_pairing::{
    GivenIdentity, Identity, IdentityMaterial, Keepalive, PairingProtocol, Redeemer,
    RedeemerTimings,
    relay::{LoginStanding, RelayClient, RelayClientTimings, Unattached},
};
use tokio::time::timeout;

use super::{TestRelay, TestServer, relay_timings};
use crate::support::{
    PROGRESS_DEADLINE,
    observed_tcp_proxy::ObservedTcpProxy,
    provider::{ControlledProvider, ControlledProviderSession},
};

/// The name the Client knows the Serving Server by.
const REMOTE: &str = "workstation";

/// A reader's backoff where the test waits on it: short enough to be no
/// wait at all.
const QUICK: Duration = Duration::from_millis(5);

/// A reader's backoff where the test must show it is never waited out.
const HOUR: Duration = Duration::from_secs(3600);

/// How long the Client's redeemer gives each part of reaching the Serving
/// Server, at a test's pace: a dial made as the Serving Server restarts may
/// finish its TLS handshake and then hear nothing, and is let go within a
/// fraction of a second rather than the ten a phone would wait.
fn client_timings() -> RedeemerTimings {
    RedeemerTimings {
        invite_review_ttl: RedeemerTimings::default().invite_review_ttl,
        handshake_timeout: Duration::from_millis(300),
        direct_head_start: Duration::from_millis(25),
        direct_retry_interval: Duration::from_millis(100),
        keepalive: Keepalive {
            interval: Duration::from_millis(250),
            timeout: Duration::from_secs(1),
        },
        withdrawal_timeout: Duration::from_millis(500),
        told_relays_store_interval: Duration::from_millis(25),
        direct_address_policy: shaman_pairing::DirectAddressPolicy::ALLOWING_LOOPBACK,
    }
}

/// The Client side: nothing but a redeemer and the Relay entries it reaches
/// Relay ways through, both kept in one directory as a thin Client keeps
/// them, proving one identity key.
struct NoServer {
    directory: tempfile::TempDir,
    /// The identity key, as a test speaks to a Relay with it.
    key: IdentitySigner,
    redeemer: Redeemer,
    relays: RelayClient<Unattached>,
}

impl NoServer {
    fn new() -> Self {
        Self::speaking(PairingProtocol::CURRENT)
    }

    /// A Client speaking `protocol` across its Pairings.
    fn speaking(protocol: PairingProtocol) -> Self {
        Self::built(protocol, false)
    }

    /// A Client from before a Pairing was compressed, which never asks for
    /// its answers gzipped.
    fn asking_plain() -> Self {
        Self::built(PairingProtocol::CURRENT, true)
    }

    fn built(protocol: PairingProtocol, plain: bool) -> Self {
        let directory = tempfile::tempdir().expect("create the Client's directory");
        let key = crate::support::serving_connection::fresh_identity();
        let identity: Arc<dyn Identity> =
            Arc::new(GivenIdentity(IdentityMaterial::new(key.clone())));
        let relays = RelayClient::new(
            directory.path(),
            identity.clone(),
            RelayClientTimings {
                answer_timeout: Duration::from_secs(1),
            },
            Unattached,
        )
        .expect("open the Relay entries");
        let mut redeemer = Redeemer::new(directory.path(), protocol, identity, client_timings())
            .expect("open the Remotes' records");
        if plain {
            redeemer = redeemer.asking_plain();
        }
        redeemer.reach_relays_through(Arc::new(relays.joiner()));
        Self {
            directory,
            key,
            redeemer,
            relays,
        }
    }

    /// Adds `relay` and logs in there as the identity the Serving Server's
    /// user logs in as, so the two stand under one Account.
    async fn log_in(&self, relay: &TestRelay) {
        let address = relay.address();
        self.relays.add(&address, |_| ()).expect("add the Relay");
        let lead = self
            .relays
            .log_in(&address, false, |_| ())
            .await
            .expect("begin a login at the Relay");
        let LoginStanding::Begun(login) = lead.standing else {
            panic!("a login is begun where none stands");
        };
        let mut progress = self
            .relays
            .follow_login(&address)
            .expect("follow the login");
        relay.approve(
            &login.instructions.as_ref().unwrap().user_code,
            "583231",
            "octocat",
        );
        let done = timeout(
            PROGRESS_DEADLINE,
            progress.wait_for(|login| login.outcome.is_settled()),
        )
        .await
        .expect("the login ends in time")
        .expect("the login is followed to its end")
        .outcome
        .clone();
        assert!(
            matches!(done, RelayLoginOutcome::Done { .. }),
            "the login forms a Login: {done:?}"
        );
    }

    /// Redeems `invite`, naming the Remote [`REMOTE`].
    async fn redeem(&self, invite: String) -> Remote {
        self.redeemer
            .redeem_invite(RedeemInviteRequest {
                invite: invite.into(),
                name: Some(REMOTE.to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .await
            .unwrap_or_else(|failure| panic!("the Invite is redeemed: {}", failure.message))
    }

    /// The Pairing transport to the Remote.
    fn transport(&self) -> Arc<PairingTransport> {
        Arc::new(PairingTransport::new(self.redeemer.clone(), REMOTE))
    }

    /// The fingerprint the Serving Server lists this Client's Peer record by.
    fn fingerprint(&self) -> String {
        self.key.fingerprint().to_hex()
    }

    async fn shutdown(self) {
        self.redeemer.shutdown().await;
        self.relays.shutdown();
        drop(self.directory);
    }
}

/// The commands and readers over `transport`, each reader waiting `backoff`
/// between one failed attempt and the next.
fn commands_over(transport: Arc<PairingTransport>, backoff: Duration) -> SessionCommands {
    SessionCommands::new(
        transport,
        SessionCommandTimings {
            initial_recovery_backoff: backoff,
            max_recovery_backoff: backoff,
            attachment_fetch_timeout: PROGRESS_DEADLINE,
            session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
        },
    )
}

/// A Session to be begun in `workspace`.
fn new_session(workspace: &Path, text: &str) -> CreateSessionRequest {
    CreateSessionRequest {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        session_id: None,
        preparation_id: None,
        agent_selection: None,
        execution_directory: ExecutionDirectory {
            path: workspace.to_owned(),
        },
        prompt: InitialPrompt {
            id: PromptId::new(),
            text: text.to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
        approval_posture: None,
    }
}

/// The catalog's next event, past what it pushes beside the catalog itself.
async fn next_catalog_event(catalog: &mut SessionCatalogSubscription) -> SessionCatalogEvent {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            match catalog.next().await {
                Some(
                    SessionCatalogEvent::ModelCatalog(_)
                    | SessionCatalogEvent::WorkspaceListing(_)
                    | SessionCatalogEvent::SkillCatalogUpdated(_),
                ) => {}
                Some(event) => return event,
                None => panic!("the catalog ended"),
            }
        }
    })
    .await
    .expect("the catalog says something in time")
}

/// Reads the catalog until `wanted` says of an event, answering it.
async fn catalog_until(
    catalog: &mut SessionCatalogSubscription,
    what: &str,
    wanted: impl Fn(&SessionCatalogEvent) -> bool,
) -> SessionCatalogEvent {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let event = next_catalog_event(catalog).await;
            if wanted(&event) {
                return event;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the catalog never said {what}"))
}

/// Reads the Session's stream until a change `wanted` says of arrives.
async fn change_until(
    stream: &mut SessionSubscription,
    what: &str,
    wanted: impl Fn(&SessionChange) -> bool,
) {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            match stream.next().await {
                Some(Ok(SessionEvent::Updated(update))) if update.changes.iter().any(&wanted) => {
                    return;
                }
                Some(Ok(_)) => {}
                Some(Err(error)) => panic!("the Session's stream failed: {error}"),
                None => panic!("the Session's stream ended"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the Session's stream never said {what}"));
}

/// Reads the Session's stream until it opens afresh with a snapshot.
async fn snapshot_until(stream: &mut SessionSubscription) -> SessionSnapshot {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            match stream.next().await {
                Some(Ok(SessionEvent::Snapshot(snapshot))) => return *snapshot,
                Some(Ok(SessionEvent::Updated(_) | SessionEvent::Refreshing)) => {}
                Some(Err(error)) => panic!("the Session's stream failed: {error}"),
                None => panic!("the Session's stream ended"),
            }
        }
    })
    .await
    .expect("the Session's stream opens with a snapshot in time")
}

/// What the Session's stream ends with, past what it read before.
async fn stream_ending(stream: &mut SessionSubscription) -> shaman_client::SessionStreamError {
    let failure = timeout(PROGRESS_DEADLINE, async {
        loop {
            match stream.next().await {
                Some(Ok(_)) => {}
                Some(Err(error)) => return error,
                None => panic!("the Session's stream ended without saying why"),
            }
        }
    })
    .await
    .expect("the Session's stream ends in time");
    assert!(
        timeout(PROGRESS_DEADLINE, stream.next())
            .await
            .expect("the stream ends in time")
            .is_none(),
        "the stream is not opened again"
    );
    failure
}

/// The code a command's refusal carries.
fn refusal_code(error: &anyhow::Error) -> SessionErrorCode {
    error
        .downcast_ref::<SessionError>()
        .unwrap_or_else(|| panic!("a typed Session error, not {error:#}"))
        .code
}

/// A Serving Server whose Sessions run on a Provider the test drives.
async fn driven_serving_server(channel: &str) -> (TestServer, ControlledProvider) {
    let (runtime, provider) = ControlledProvider::new();
    let server = TestServer::on_provider(channel, relay_timings(), runtime).await;
    server.serve().await;
    (server, provider)
}

/// Lists, reads live, prompts, answers an Approval and interrupts a Session
/// on the Remote, every request over `commands` alone, with `provider` the
/// Provider the Remote's Sessions run on.
async fn read_and_act(commands: &SessionCommands, provider: &mut ControlledProvider) {
    let workspace = tempfile::tempdir().expect("create a Workspace on the Serving Server");
    assert!(
        commands
            .list_sessions(None)
            .await
            .expect("list the Remote's Sessions")
            .is_empty()
    );

    let created = commands
        .create_session(new_session(workspace.path(), "Map the workspace"))
        .await
        .expect("begin a Session on the Remote");
    let session_id = created.session.id;
    let mut provider_session = begin_turn(provider).await;
    let listed = commands
        .list_sessions(None)
        .await
        .expect("list the Remote's Sessions");
    assert_eq!(
        listed.iter().map(|item| item.id()).collect::<Vec<_>>(),
        [session_id],
        "the Session begun is listed"
    );

    let mut stream = commands
        .attach_session(session_id)
        .await
        .expect("read the Session live");
    assert_eq!(snapshot_until(&mut stream).await.session.id, session_id);

    let admitted: Prompt = commands
        .admit_prompt(
            session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Then the tests".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .expect("send a Prompt");
    change_until(&mut stream, "the Prompt was added", |change| {
        matches!(change, SessionChange::PromptAdded { prompt } if prompt.id == admitted.id)
    })
    .await;

    let approval = Approval {
        id: ApprovalId::new(),
        subject: ApprovalSubject::Command {
            command: "cargo nextest run".into(),
            cwd: None,
            actions: Vec::new(),
        },
        reason: Some("Run the tests".into()),
    };
    provider_session.emit(ProviderEvent::ApprovalRequested {
        approval: approval.clone(),
        tool_activity_id: None,
    });
    change_until(&mut stream, "the Approval was asked", |change| {
        matches!(
            change,
            SessionChange::ActivityAdded {
                activity: Activity::Approval { approval: asked, .. },
            } if asked.id == approval.id
        )
    })
    .await;
    commands
        .submit_decision(session_id, approval.id, Decision::Accept)
        .await
        .expect("answer the Approval");
    assert_eq!(
        timeout(PROGRESS_DEADLINE, provider_session.next_decision())
            .await
            .expect("the Decision reaches the Provider"),
        (approval.id, Decision::Accept)
    );

    let (interrupted, ()) = tokio::join!(commands.interrupt_session(session_id), async {
        timeout(PROGRESS_DEADLINE, provider_session.next_interrupt())
            .await
            .expect("the interrupt reaches the Provider")
            .succeed();
    });
    interrupted.expect("the Turn is interrupted");
}

/// Has the Provider take up the Session begun last and its first Turn,
/// answering the Provider's side of it.
async fn begin_turn(provider: &mut ControlledProvider) -> ControlledProviderSession {
    let start = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("the Provider is asked to begin the Session");
    let mut provider_session = start.succeed(AgentIdentity {
        agent: AgentId::new("controlled-agent"),
        selection: AgentSelection {
            provider: ProviderId::new("controlled"),
            model: ModelId::new("controlled-model"),
            options: Vec::new(),
        },
    });
    timeout(PROGRESS_DEADLINE, provider_session.next_turn())
        .await
        .expect("the first Turn reaches the Provider")
        .succeed();
    provider_session
}

#[tokio::test]
async fn a_client_with_no_server_redeems_reads_and_acts_on_a_remote_by_a_direct_way() {
    let (workstation, mut provider) = driven_serving_server("thin-pairing-direct").await;
    let client = NoServer::new();
    let invite = workstation
        .invite(vec![Way::Direct(workstation.serving_address())])
        .await;

    let remote = client.redeem(invite).await;
    assert_eq!(remote.name, REMOTE);
    assert_eq!(
        workstation
            .client
            .list_peers()
            .await
            .expect("list the Serving Server's Peers")
            .len(),
        1,
        "the Client is paired as an ordinary Peer"
    );
    let commands = commands_over(client.transport(), QUICK);
    read_and_act(&commands, &mut provider).await;

    client.shutdown().await;
    workstation.shutdown().await;
}

#[tokio::test]
async fn a_client_with_no_server_redeems_reads_and_acts_on_a_remote_through_a_relay() {
    let relay = TestRelay::start().await;
    let (workstation, mut provider) = driven_serving_server("thin-pairing-relay").await;
    let client = NoServer::new();
    workstation.log_in(&relay, "583231", "octocat").await;
    client.log_in(&relay).await;
    workstation.serve_through(&relay, true).await;
    // Joined there once, as the Client, the Serving Server is known to wait
    // at the Relay.
    relay
        .voice()
        .joined(&client.key, workstation.identity().fingerprint())
        .await;
    let invite = workstation.invite(vec![Way::Relay(relay.address())]).await;

    let remote = client.redeem(invite).await;
    assert_eq!(remote.ways, [Way::Relay(relay.address())]);
    let commands = commands_over(client.transport(), QUICK);
    read_and_act(&commands, &mut provider).await;

    client.shutdown().await;
    workstation.shutdown().await;
}

/// A Session read live over a Pairing whose Client asks for its answers
/// gzipped, and over one whose Client does not: each reads the same
/// snapshot, and a Prompt sent lands on the live stream with nothing sent
/// after it, while the gzipped Pairing carries a fraction of the plain one's
/// bytes.
#[tokio::test]
async fn a_session_is_read_live_over_a_pairing_with_compression_on_and_off() {
    let (workstation, mut provider) = driven_serving_server("thin-pairing-gzip").await;
    let workspace = tempfile::tempdir().expect("create a Workspace on the Serving Server");
    let mut read_bytes = Vec::new();
    let mut session = None;
    let long = "Map the workspace, then every crate in it. ".repeat(1000);
    for client in [NoServer::new(), NoServer::asking_plain()] {
        let route = ObservedTcpProxy::start(workstation.serving_address()).await;
        client
            .redeem(workstation.invite(vec![Way::Direct(route.address)]).await)
            .await;
        let commands = commands_over(client.transport(), QUICK);
        let session_id = match session {
            Some(session_id) => session_id,
            None => {
                let created = commands
                    .create_session(new_session(workspace.path(), &long))
                    .await
                    .expect("begin a Session on the Remote");
                begin_turn(&mut provider).await;
                *session.insert(created.session.id)
            }
        };

        let before = route.answered_bytes();
        let mut stream = commands
            .attach_session(session_id)
            .await
            .expect("read the Session live");
        let snapshot = snapshot_until(&mut stream).await;
        read_bytes.push(route.answered_bytes() - before);
        assert_eq!(snapshot.session.id, session_id);
        assert!(
            serde_json::to_string(&snapshot)
                .expect("encode the snapshot")
                .contains(&long),
            "the snapshot holds the Prompt the Session began with"
        );

        let admitted: Prompt = commands
            .admit_prompt(
                session_id,
                AdmitPromptRequest {
                    prompt: InitialPrompt {
                        id: PromptId::new(),
                        text: "Then the tests".to_owned(),
                        references: Vec::new(),
                        skill_invocations: Vec::new(),
                        attachments: Vec::new(),
                    },
                    delivery: PromptDelivery::Queue,
                },
            )
            .await
            .expect("send a Prompt");
        change_until(&mut stream, "the Prompt was added", |change| {
            matches!(change, SessionChange::PromptAdded { prompt } if prompt.id == admitted.id)
        })
        .await;

        drop(stream);
        client.shutdown().await;
    }

    let [gzipped, plain] = read_bytes[..] else {
        panic!("one reading over each Pairing");
    };
    assert!(
        gzipped * 4 < plain,
        "the snapshot crossed gzipped in {gzipped} bytes, and plain in {plain}"
    );
    workstation.shutdown().await;
}

/// A Serving Server, and a Client with no Server paired with it by a direct
/// way the test can cut and point at the Serving Server again once it
/// restarts at another port.
struct PairedDirectly {
    workstation: TestServer,
    route: ObservedTcpProxy,
    client: NoServer,
    transport: Arc<PairingTransport>,
}

impl PairedDirectly {
    async fn start(channel: &str) -> Self {
        let workstation = TestServer::start(channel).await;
        workstation.serve().await;
        let route = ObservedTcpProxy::start(workstation.serving_address()).await;
        let client = NoServer::new();
        client
            .redeem(workstation.invite(vec![Way::Direct(route.address)]).await)
            .await;
        let transport = client.transport();
        Self {
            workstation,
            route,
            client,
            transport,
        }
    }

    /// A Session begun on the Serving Server, whose Provider fails its start
    /// and leaves it standing idle.
    async fn begin_session(&self, commands: &SessionCommands, workspace: &Path) -> SessionId {
        commands
            .create_session(new_session(workspace, "Map the workspace"))
            .await
            .expect("begin a Session on the Remote")
            .session
            .id
    }

    async fn shutdown(self) {
        self.client.shutdown().await;
        self.workstation.shutdown().await;
    }
}

/// A Client with no Server reads, before it begins a Session, the Agent the
/// Serving Server would begin it with where it names none, and a Session it
/// then begins naming none gets that Agent.
#[tokio::test]
async fn a_client_with_no_server_reads_the_agent_a_new_session_would_get() {
    let served = AgentSelection {
        provider: ProviderId::new("controlled"),
        model: ModelId::new("controlled-default"),
        options: Vec::new(),
    };
    let (runtime, mut provider) = ControlledProvider::with_provider(
        served.provider.clone(),
        vec![ModelDescriptor {
            provider: served.provider.clone(),
            id: served.model.clone(),
            display_name: "Controlled".to_owned(),
            description: String::new(),
            is_default: true,
            availability: ModelAvailability::Available,
            options: Vec::new(),
            details: Default::default(),
        }],
    );
    let workstation =
        TestServer::on_provider("thin-pairing-new-session-agent", relay_timings(), runtime).await;
    workstation.serve().await;
    let client = NoServer::new();
    client
        .redeem(
            workstation
                .invite(vec![Way::Direct(workstation.serving_address())])
                .await,
        )
        .await;
    let commands = commands_over(client.transport(), QUICK);
    commands
        .refresh_models()
        .await
        .expect("refresh the Remote's Model Catalog");

    let health = commands.health().await.expect("read the Remote's health");
    assert_eq!(health.landing_agent_selection, None, "nothing is stored");
    assert_eq!(
        health.new_session_agent(),
        shaman::protocol::NewSessionAgent::Agent(served.clone()),
        "the first Provider's default is what a Session begun with none gets"
    );

    let workspace = tempfile::tempdir().expect("create a Workspace on the Serving Server");
    let created = commands
        .create_session(new_session(workspace.path(), "Begin on the Agent said"))
        .await
        .expect("begin a Session on the Remote");
    assert_eq!(created.session.agent_selection, Some(served));
    begin_turn(&mut provider).await;

    client.shutdown().await;
    workstation.shutdown().await;
}

#[tokio::test]
async fn a_stream_over_a_pairing_resumes_by_snapshot_once_the_serving_server_restarts() {
    let mut paired = PairedDirectly::start("thin-pairing-restart").await;
    let workspace = tempfile::tempdir().expect("create a Workspace on the Serving Server");
    let commands = commands_over(paired.transport.clone(), QUICK);
    let session_id = paired.begin_session(&commands, workspace.path()).await;
    let mut stream = commands
        .attach_session(session_id)
        .await
        .expect("read the Session live");
    let before = snapshot_until(&mut stream).await;
    let mut catalog = commands.subscribe_catalog();
    assert!(matches!(
        next_catalog_event(&mut catalog).await,
        SessionCatalogEvent::SessionCatalogReconciled(_)
    ));

    paired.workstation.restart().await;
    paired.route.retarget(paired.workstation.serving_address());

    let after = snapshot_until(&mut stream).await;
    assert_eq!(after.session.id, session_id);
    assert!(
        after.revision >= before.revision,
        "the snapshot it resumes by is the Session as it stands now"
    );
    catalog_until(&mut catalog, "it recovered", |event| {
        matches!(event, SessionCatalogEvent::RemoteRecovered)
    })
    .await;
    assert_eq!(
        commands
            .list_sessions(None)
            .await
            .expect("list the restarted Remote's Sessions")
            .iter()
            .map(|item| item.id())
            .collect::<Vec<_>>(),
        [session_id]
    );

    drop((stream, catalog));
    paired.shutdown().await;
}

#[tokio::test]
async fn a_stream_over_a_pairing_ends_as_revoked_once_its_peer_is_removed() {
    let paired = PairedDirectly::start("thin-pairing-revoked").await;
    let workspace = tempfile::tempdir().expect("create a Workspace on the Serving Server");
    let commands = commands_over(paired.transport.clone(), QUICK);
    let session_id = paired.begin_session(&commands, workspace.path()).await;
    let mut stream = commands
        .attach_session(session_id)
        .await
        .expect("read the Session live");
    snapshot_until(&mut stream).await;
    let mut catalog = commands.subscribe_catalog();
    assert!(matches!(
        next_catalog_event(&mut catalog).await,
        SessionCatalogEvent::SessionCatalogReconciled(_)
    ));

    paired
        .workstation
        .client
        .remove_peer(&paired.client.fingerprint())
        .await
        .expect("remove the Client's Peer record");

    let ended = stream_ending(&mut stream).await;
    assert_eq!(
        ended.remote_status(),
        Some(RemoteStatus::Revoked),
        "{ended}"
    );
    assert!(!ended.is_recoverable());
    assert!(matches!(
        catalog_until(&mut catalog, "the Remote failed", |event| matches!(
            event,
            SessionCatalogEvent::RemoteFailed { .. }
        ))
        .await,
        SessionCatalogEvent::RemoteFailed {
            status: RemoteStatus::Revoked,
            ..
        }
    ));
    let refused = commands
        .list_sessions(None)
        .await
        .expect_err("the Pairing no longer stands");
    assert_eq!(
        refusal_code(&refused),
        SessionErrorCode::PairingAuthenticationFailed
    );

    paired.shutdown().await;
}

/// What a Client reads of a Remote that stops letting it read Sessions stays
/// as it stood, and goes on by a snapshot once the Remote lets it again: it is
/// neither ended nor tried meanwhile.
#[tokio::test]
async fn a_stream_over_a_pairing_stands_through_its_sessions_being_withheld() {
    let paired = PairedDirectly::start("thin-pairing-withheld").await;
    let workspace = tempfile::tempdir().expect("create a Workspace on the Serving Server");
    let commands = commands_over(paired.transport.clone(), QUICK);
    let session_id = paired.begin_session(&commands, workspace.path()).await;
    let mut stream = commands
        .attach_session(session_id)
        .await
        .expect("read the Session live");
    snapshot_until(&mut stream).await;
    let mut tree = commands.subscribe_subagent_tree(session_id);
    timeout(PROGRESS_DEADLINE, tree.next())
        .await
        .expect("the tree opens with its snapshot");
    let mut catalog = commands.subscribe_catalog();
    assert!(matches!(
        next_catalog_event(&mut catalog).await,
        SessionCatalogEvent::SessionCatalogReconciled(_)
    ));
    let hold = async |capabilities: &[PeerCapability]| {
        paired
            .workstation
            .client
            .update_peer(
                &paired.client.fingerprint(),
                &UpdatePeerRequest::holding(capabilities.iter().copied()),
            )
            .await
            .expect("edit what the Client may do");
    };

    hold(&[]).await;
    assert!(matches!(
        catalog_until(&mut catalog, "it may not read", |event| !matches!(
            event,
            SessionCatalogEvent::Recovering(_)
        ))
        .await,
        SessionCatalogEvent::RemoteForbidden(PeerRefusal {
            required: Some(PeerCapability::SessionsRead),
            ..
        })
    ));
    let refused = commands
        .attach_session(session_id)
        .await
        .err()
        .expect("no Session is read afresh");
    assert_eq!(
        refused
            .downcast_ref::<shaman_client::SessionStreamError>()
            .and_then(shaman_client::SessionStreamError::forbidden)
            .and_then(|refused| refused.required),
        Some(PeerCapability::SessionsRead)
    );
    for ended in [
        timeout(Duration::from_millis(200), stream.next())
            .await
            .is_ok(),
        timeout(Duration::from_millis(200), tree.next())
            .await
            .is_ok(),
    ] {
        assert!(!ended, "what was read of it stands");
    }

    hold(&[PeerCapability::SessionsRead]).await;
    assert_eq!(snapshot_until(&mut stream).await.session.id, session_id);
    assert!(matches!(
        timeout(PROGRESS_DEADLINE, tree.next())
            .await
            .expect("the tree is read on in time"),
        Some(shaman_client::SubagentTreeEvent::Snapshot(_))
    ));
    assert!(matches!(
        next_catalog_event(&mut catalog).await,
        SessionCatalogEvent::SessionCatalogReconciled(_)
    ));

    drop((stream, tree, catalog));
    paired.shutdown().await;
}

/// A Remote the Client forgets — removed, or about to be paired again under
/// its name — is never reached again by trying: a stream of it ends, as one
/// through a local Server's proxy does, rather than trying it forever.
#[tokio::test]
async fn a_stream_over_a_pairing_ends_once_its_remote_is_forgotten_here() {
    let paired = PairedDirectly::start("thin-pairing-forgotten").await;
    let workspace = tempfile::tempdir().expect("create a Workspace on the Serving Server");
    let commands = commands_over(paired.transport.clone(), QUICK);
    let session_id = paired.begin_session(&commands, workspace.path()).await;
    let mut stream = commands
        .attach_session(session_id)
        .await
        .expect("read the Session live");
    snapshot_until(&mut stream).await;

    paired
        .client
        .redeemer
        .delete_remote(REMOTE)
        .unwrap_or_else(|failure| panic!("forget the Remote: {}", failure.message));
    // What was open goes, as a phone's connections do on the way to the
    // background, so the stream must ask the Remote afresh.
    paired.route.cut_opened_after(0);

    let ended = stream_ending(&mut stream).await;
    assert!(!ended.is_recoverable(), "{ended}");
    assert_eq!(ended.remote_status(), None);
    assert_eq!(ended.deleted_session(), None, "the Session itself stands");
    let refused = commands
        .list_sessions(None)
        .await
        .expect_err("the Remote is no longer held");
    assert_eq!(refusal_code(&refused), SessionErrorCode::RemoteNotFound);

    paired.shutdown().await;
}

#[tokio::test]
async fn a_cut_way_reads_unreachable_until_it_answers_and_try_now_skips_the_backoff() {
    let mut paired = PairedDirectly::start("thin-pairing-cut").await;
    let workspace = tempfile::tempdir().expect("create a Workspace on the Serving Server");
    // Every reader waits an hour before trying again, so only being told to
    // try now brings one back within the test.
    let commands = commands_over(paired.transport.clone(), HOUR);
    let session_id = paired.begin_session(&commands, workspace.path()).await;
    let mut stream = commands
        .attach_session(session_id)
        .await
        .expect("read the Session live");
    snapshot_until(&mut stream).await;
    let mut catalog = commands.subscribe_catalog();
    assert!(matches!(
        next_catalog_event(&mut catalog).await,
        SessionCatalogEvent::SessionCatalogReconciled(_)
    ));

    paired.route.set_online(false).await;

    let SessionCatalogEvent::Recovering(recovering) = next_catalog_event(&mut catalog).await else {
        panic!("the catalog reads the Remote as out of reach");
    };
    assert!(
        recovering.retry_in >= HOUR / 2 && recovering.retry_in <= HOUR,
        "expected equal-jittered backoff in [{:?}, {:?}], got {:?}",
        HOUR / 2,
        HOUR,
        recovering.retry_in
    );
    let refused = commands
        .list_sessions(None)
        .await
        .expect_err("no way reaches the Remote");
    assert_eq!(
        refusal_code(&refused),
        SessionErrorCode::PairingConnectionFailed,
        "the failure to reach comes back in the wire's terms: {refused:#}"
    );

    paired.route.set_online(true).await;
    paired.transport.say_try_now();

    catalog_until(&mut catalog, "it recovered", |event| {
        matches!(event, SessionCatalogEvent::RemoteRecovered)
    })
    .await;
    assert_eq!(
        snapshot_until(&mut stream).await.session.id,
        session_id,
        "the Session's stream, told too, resumes by snapshot"
    );

    drop((stream, catalog));
    paired.shutdown().await;
}

/// What every reader does whatever carries its requests: the catalog's
/// first snapshot holds what stood before it opened and later Sessions are
/// announced, a Session's stream opens with its snapshot and, the Session
/// deleted, ends saying so, and an image past what the upload route reads is
/// refused for its size.
async fn reader_behaviours(commands: &SessionCommands, workspace: &Path) {
    let first = commands
        .create_session(new_session(workspace, "The first"))
        .await
        .expect("begin a Session")
        .session
        .id;
    let mut catalog = commands.subscribe_catalog();
    let SessionCatalogEvent::SessionCatalogReconciled(snapshot) =
        next_catalog_event(&mut catalog).await
    else {
        panic!("the catalog opens with its snapshot");
    };
    assert!(
        snapshot.session_ids.contains(&first),
        "the Session begun before the catalog opened is in its snapshot"
    );

    let second = commands
        .create_session(new_session(workspace, "The second"))
        .await
        .expect("begin another Session")
        .session
        .id;
    catalog_until(&mut catalog, "the second Session was created", |event| {
        *event == SessionCatalogEvent::SessionCreated(SessionCreated { session_id: second })
    })
    .await;

    let mut stream = commands
        .attach_session(second)
        .await
        .expect("read the second Session live");
    assert_eq!(snapshot_until(&mut stream).await.session.id, second);
    commands
        .delete_session(second)
        .await
        .expect("delete the second Session");
    catalog_until(&mut catalog, "the second Session was deleted", |event| {
        *event == SessionCatalogEvent::SessionDeleted(SessionDeleted { session_id: second })
    })
    .await;
    let ended = stream_ending(&mut stream).await;
    assert_eq!(ended.deleted_session(), Some(second), "{ended}");

    let refused = commands
        .upload_attachment(vec![0; UPLOAD_BODY_LIMIT + 1])
        .await
        .expect_err("no route reads a body that large");
    let refusal = refused
        .downcast_ref::<SessionError>()
        .unwrap_or_else(|| panic!("a typed Session error, not {refused:#}"));
    assert_eq!(refusal.code, SessionErrorCode::AttachmentTooLarge);
    assert_eq!(
        refusal.message, "An image may be at most 5 MiB",
        "an image past what the upload route reads is refused for its size"
    );
}

#[tokio::test]
async fn the_readers_behave_alike_over_loopback_and_over_a_pairing() {
    let paired = PairedDirectly::start("thin-pairing-alike").await;

    let over_loopback = tempfile::tempdir().expect("create a Workspace on the Serving Server");
    reader_behaviours(
        &paired
            .workstation
            .client
            .session_commands_for(Outlook::Local),
        over_loopback.path(),
    )
    .await;
    let over_pairing = tempfile::tempdir().expect("create a Workspace on the Serving Server");
    reader_behaviours(
        &commands_over(paired.transport.clone(), QUICK),
        over_pairing.path(),
    )
    .await;

    paired.shutdown().await;
}

/// A Client with no Server of its own and a Serving Server on releases too
/// far apart to speak are each told which side to update, and the Pairing
/// stands through it, so updating heals it (ADR-0078).
#[tokio::test]
async fn a_client_with_no_server_is_told_which_side_to_update_and_keeps_its_pairing() {
    let mut paired = PairedDirectly::start("thin-pairing-releases").await;
    let commands = commands_over(paired.transport.clone(), QUICK);
    let speaking = |protocol: PairingProtocol| {
        let mut timings = relay_timings();
        timings.pairing_protocol = protocol;
        timings
    };

    // The Serving Server's floor has risen past this Client.
    paired.workstation.timings = speaking(super::NEWER);
    paired.workstation.restart().await;
    paired.route.retarget(paired.workstation.serving_address());
    let refused = commands
        .list_sessions(None)
        .await
        .expect_err("the Serving Server no longer speaks with this Client");
    assert_eq!(refusal_code(&refused), SessionErrorCode::PairingPeerBehind);
    let health = paired
        .client
        .redeemer
        .probe_remote(REMOTE)
        .await
        .unwrap_or_else(|failure| panic!("probe the Remote: {}", failure.message));
    assert_eq!(health.status, RemoteStatus::Ahead);
    let peers = paired.workstation.client.list_peers().await.unwrap();
    assert_eq!(peers.len(), 1, "the Pairing stands on the Serving side");
    assert_eq!(peers[0].fingerprint, paired.client.fingerprint());
    assert!(peers[0].behind, "the Client is listed as behind");

    // The Serving Server is below this Client's floor.
    paired.workstation.timings = speaking(super::OLDER);
    paired.workstation.restart().await;
    paired.route.retarget(paired.workstation.serving_address());
    let refused = commands
        .list_sessions(None)
        .await
        .expect_err("this Client no longer speaks with the Serving Server");
    assert_eq!(
        refusal_code(&refused),
        SessionErrorCode::PairingServerBehind
    );
    let health = paired
        .client
        .redeemer
        .probe_remote(REMOTE)
        .await
        .unwrap_or_else(|failure| panic!("probe the Remote: {}", failure.message));
    assert_eq!(health.status, RemoteStatus::Behind);
    assert_eq!(health.protocol_version, Some(super::OLDER.version));

    // Updated, it answers as ever, with no second ceremony.
    paired.workstation.timings = speaking(PairingProtocol::CURRENT);
    paired.workstation.restart().await;
    paired.route.retarget(paired.workstation.serving_address());
    commands
        .list_sessions(None)
        .await
        .expect("the Pairing works again");
    assert!(!paired.workstation.client.list_peers().await.unwrap()[0].behind);

    paired.shutdown().await;
}

/// A route the Serving Server does not have, as one older than what is
/// asked has not, is answered with a bare not-found, which reads as that
/// Server being too old for it.
#[tokio::test]
async fn what_a_serving_server_does_not_know_reads_as_it_being_too_old_for_this() {
    let paired = PairedDirectly::start("thin-pairing-unknown-route").await;

    let answered = paired
        .transport
        .send(
            http::Request::get("/v1/a-route-added-since-this-build")
                .body(bytes::Bytes::new())
                .expect("a request"),
        )
        .await
        .unwrap_or_else(|error| panic!("the Remote answers: {error}"));
    assert_eq!(answered.status(), http::StatusCode::NOT_FOUND);
    let refused = shaman_client::decode_api_error(answered, "Asking").await;
    assert_eq!(refusal_code(&refused), SessionErrorCode::ServerTooOld);
    assert_eq!(
        refused.to_string(),
        "That server is too old for this; update Shaman there"
    );

    paired.shutdown().await;
}

/// The ceremony is refused naming the side behind, whichever it is, and a
/// Client with no Server of its own pairs across releases each speaks with.
#[tokio::test]
async fn a_client_with_no_server_pairs_across_releases_and_is_refused_naming_the_side_behind() {
    let workstation = TestServer::start("thin-pairing-ceremony").await;
    workstation.serve().await;
    let invite = || async { workstation.invite(vec![workstation.way()]).await };

    for (client, code) in [
        (super::OLDER, SessionErrorCode::PairingPeerBehind),
        (super::NEWER, SessionErrorCode::PairingServerBehind),
    ] {
        let client = NoServer::speaking(client);
        let refused = client
            .redeemer
            .redeem_invite(RedeemInviteRequest {
                invite: invite().await.into(),
                name: Some(REMOTE.to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .await
            .expect_err("the ceremony is refused");
        assert_eq!(refused.code, code, "{}", refused.message);
        assert!(client.redeemer.list_remotes().is_empty());
        client.shutdown().await;
    }
    assert!(workstation.client.list_peers().await.unwrap().is_empty());

    let client = NoServer::speaking(super::NEWER_SPEAKING);
    client.redeem(invite().await).await;
    let health = client
        .redeemer
        .probe_remote(REMOTE)
        .await
        .unwrap_or_else(|failure| panic!("probe the Remote: {}", failure.message));
    assert_eq!(health.status, RemoteStatus::Available);
    assert_eq!(health.protocol_version, Some(PROTOCOL_VERSION));

    client.shutdown().await;
    workstation.shutdown().await;
}

/// Real HTTP/2 end-to-end test against a Serving Server verifying:
/// - Surviving path (`note_surviving_connection`) never forces resubscription.
/// - Ordinary `replace_connection` fences old publishers locally and reopens
///   catalog, session, and subagent-tree subscriptions immediately by
///   authoritative snapshot without waiting out a 1-hour backoff.
/// - Pausing the peer immediately applies the narrower grant (parking denied
///   streams while keeping the paused peer reachable), and restoring the grant
///   heals the parked streams automatically.
#[tokio::test]
async fn connection_replacement_restores_subscriptions_and_grant_narrowing_parks_and_heals_over_real_http2()
 {
    let paired = PairedDirectly::start("thin-pairing-conn-recovery").await;
    let workspace = tempfile::tempdir().expect("create workspace");
    let commands = commands_over(paired.transport.clone(), HOUR);

    let created = commands
        .create_session(new_session(workspace.path(), "hello recovery"))
        .await
        .expect("create session over real HTTP/2");
    let session_id = created.session.id;

    // Open all 3 shared subscriptions simultaneously over the real HTTP/2 connection.
    let mut catalog = commands.subscribe_catalog();
    catalog_until(&mut catalog, "initial catalog snapshot", |event| {
        matches!(event, SessionCatalogEvent::SessionCatalogReconciled(_))
    })
    .await;

    let mut session_stream = commands
        .attach_session(session_id)
        .await
        .expect("attach session stream");
    let initial_session = snapshot_until(&mut session_stream).await;
    assert_eq!(initial_session.session.id, session_id);

    let mut tree_stream = commands.subscribe_subagent_tree(session_id);
    let initial_tree = timeout(PROGRESS_DEADLINE, tree_stream.next())
        .await
        .expect("initial tree snapshot in time")
        .expect("tree event");
    assert!(matches!(
        initial_tree,
        shaman_client::SubagentTreeEvent::Snapshot(_)
    ));

    // Surviving validated path on the same connection MUST NOT bump epoch or
    // cause any subscription to reopen.
    let epochs = paired
        .client
        .redeemer
        .subscribe_connection_changes(REMOTE)
        .expect("epoch channel");
    assert_eq!(*epochs.borrow(), 0);
    assert_eq!(
        paired
            .client
            .redeemer
            .note_surviving_connection(REMOTE)
            .unwrap_or_else(|e| panic!("note_surviving_connection failed: {}", e.message)),
        shaman_pairing::ConnectionRecoveryOutcome::SameConnectionSurvived
    );
    assert!(
        paired
            .client
            .redeemer
            .note_surviving_connection("missing-remote")
            .is_err(),
        "unknown remote must not report SameConnectionSurvived"
    );
    assert_eq!(*epochs.borrow(), 0);
    assert!(
        timeout(Duration::from_millis(80), session_stream.next())
            .await
            .is_err(),
        "surviving path must leave healthy session stream untouched"
    );

    // Ordinary connection replacement over real HTTP/2: requires fresh PQ mTLS
    // proof + compatible /health, fences old publishers locally, and reopens
    // every attached subscription immediately without waiting out HOUR backoff!
    let outcome = paired
        .client
        .redeemer
        .replace_connection(REMOTE, None)
        .await
        .unwrap_or_else(|e| panic!("replace_connection failed: {}", e.message));
    assert!(matches!(
        outcome,
        shaman_pairing::ConnectionRecoveryOutcome::Replaced { epoch: 1, .. }
    ));

    let reopened_session = snapshot_until(&mut session_stream).await;
    assert_eq!(reopened_session.session.id, session_id);

    catalog_until(&mut catalog, "reopened catalog snapshot", |event| {
        matches!(event, SessionCatalogEvent::SessionCatalogReconciled(_))
    })
    .await;

    let reopened_tree = timeout(PROGRESS_DEADLINE, tree_stream.next())
        .await
        .expect("reopened tree snapshot in time")
        .expect("tree event");
    assert!(matches!(
        reopened_tree,
        shaman_client::SubagentTreeEvent::Snapshot(_)
    ));

    drop(tree_stream);
    drop(session_stream);
    drop(catalog);

    // Pause the peer (empty grant): paused peer MUST remain reachable
    // (`RemoteStatus::Available`) while denied streams park immediately!
    let quick_commands = commands_over(paired.transport.clone(), QUICK);
    let mut catalog = quick_commands.subscribe_catalog();
    catalog_until(&mut catalog, "catalog ready before pause", |event| {
        matches!(event, SessionCatalogEvent::SessionCatalogReconciled(_))
    })
    .await;
    let mut session_stream = quick_commands
        .attach_session(session_id)
        .await
        .expect("attach session stream before pause");
    let _ = snapshot_until(&mut session_stream).await;

    let peer_id = paired.workstation.client.list_peers().await.unwrap()[0]
        .id
        .clone();
    paired
        .workstation
        .client
        .update_peer(&peer_id, &UpdatePeerRequest::holding([]))
        .await
        .expect("pause peer");

    catalog_until(&mut catalog, "catalog parked on paused grant", |event| {
        matches!(event, SessionCatalogEvent::RemoteForbidden(_))
    })
    .await;

    let paused_probe = paired
        .client
        .redeemer
        .probe_remote(REMOTE)
        .await
        .unwrap_or_else(|e| panic!("probe paused peer: {}", e.message));
    assert_eq!(
        paused_probe.status,
        RemoteStatus::Available,
        "paused peer remains reachable"
    );

    // Restore grant: parked catalog & session streams heal automatically!
    paired
        .workstation
        .client
        .update_peer(
            &peer_id,
            &UpdatePeerRequest::holding([
                PeerCapability::SessionsRead,
                PeerCapability::SessionsOperate,
            ]),
        )
        .await
        .expect("restore peer grant");

    catalog_until(
        &mut catalog,
        "catalog healed after grant restore",
        |event| matches!(event, SessionCatalogEvent::SessionCatalogReconciled(_)),
    )
    .await;
    let healed_session = snapshot_until(&mut session_stream).await;
    assert_eq!(healed_session.session.id, session_id);

    drop(session_stream);
    drop(catalog);
    paired.shutdown().await;
}

/// Real HTTP/2 end-to-end test exercising real lost replies on the wire against
/// a real Serving Server:
/// 1. Session creation (`POST /v1/sessions`): Server commits the session while
///    the proxy drops the reply before it reaches the client -> client sees a
///    real `PairingOutcomeUnknown`, then automatic exact-request retry repeats
///    the identical `CreateSessionRequest` (`session_id` + `initial_prompt.id`)
///    and recovers with the exact same session and zero duplicate sessions.
/// 2. Prompt admission (`POST /v1/sessions/{id}/prompts`): Server commits the
///    prompt while the proxy drops the reply -> client gets
///    `PairingOutcomeUnknown` and NEVER repeats automatically (exactly 1 prompt
///    admitted).
#[tokio::test]
async fn exact_request_session_creation_repeats_without_duplicating_state_over_real_http2() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        sync::Notify,
    };

    let workstation = TestServer::start("thin-pairing-exact-create").await;
    workstation.serve().await;
    let target = workstation.serving_address();

    // Real TCP proxy that forwards client->server freely and can mute + drop
    // the active connection's server->client reply right after the real Serving
    // Server commits a mutation.
    let mute_replies = Arc::new(AtomicBool::new(false));
    let drop_active = Arc::new(Notify::new());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let proxy_task = {
        let mute_replies = Arc::clone(&mute_replies);
        let drop_active = Arc::clone(&drop_active);
        tokio::spawn(async move {
            while let Ok((client_stream, _)) = listener.accept().await {
                let Ok(server_stream) = TcpStream::connect(target).await else {
                    continue;
                };
                let mute_replies = Arc::clone(&mute_replies);
                let drop_active = Arc::clone(&drop_active);
                tokio::spawn(async move {
                    let (mut cr, mut cw) = client_stream.into_split();
                    let (mut sr, mut sw) = server_stream.into_split();
                    let c2s = async {
                        let _ = tokio::io::copy(&mut cr, &mut sw).await;
                    };
                    let s2c = async {
                        let mut buf = [0u8; 8192];
                        while let Ok(n) = sr.read(&mut buf).await {
                            if n == 0 {
                                break;
                            }
                            if mute_replies.load(Ordering::Acquire) {
                                // Drop reply bytes while muted!
                                continue;
                            }
                            if cw.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    };
                    tokio::select! {
                        _ = c2s => {}
                        _ = s2c => {}
                        _ = drop_active.notified() => {}
                    }
                });
            }
        })
    };

    let client = NoServer::new();
    let invite = workstation.invite(vec![Way::Direct(proxy_addr)]).await;
    client.redeem(invite).await;
    let transport = client.transport();
    let commands = commands_over(transport.clone(), QUICK);
    let workspace = tempfile::tempdir().expect("create workspace");

    // Hold the PairingHttpClient alive across requests (as an active thin
    // client's subscriptions do) and warm the standing PQ mTLS HTTP/2
    // connection so mutations ride it directly while replies are muted.
    let stored = client
        .redeemer
        .stored_remote(REMOTE)
        .unwrap_or_else(|e| panic!("{}", e.message));
    let _held_client = client
        .redeemer
        .staged_pairing_client(&stored)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
    let _ = commands
        .list_sessions(None)
        .await
        .expect("establish standing HTTP/2 connection");

    let session_id = SessionId::new();
    let prompt_id = PromptId::new();
    let exact_request = CreateSessionRequest {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        session_id: Some(session_id),
        preparation_id: None,
        agent_selection: None,
        execution_directory: ExecutionDirectory {
            path: workspace.path().to_owned(),
        },
        prompt: InitialPrompt {
            id: prompt_id,
            text: "exact request idempotency".to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
        approval_posture: None,
    };

    // 1. Mute replies on the wire; watcher drops the socket the instant the
    //    real Serving Server commits `session_id`, causing a real lost reply!
    mute_replies.store(true, Ordering::Release);
    let watcher = {
        let srv_client = workstation.client.session_commands();
        let mute_replies = Arc::clone(&mute_replies);
        let drop_active = Arc::clone(&drop_active);
        tokio::spawn(async move {
            timeout(PROGRESS_DEADLINE, async {
                loop {
                    if let Ok(list) = srv_client.list_sessions(None).await
                        && list.iter().any(|item| item.id() == session_id)
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("server committed session before reply was dropped");
            mute_replies.store(false, Ordering::Release);
            drop_active.notify_waiters();
        })
    };

    // Automatic exact-request retry loop (matching `acts::deliver_again`):
    // repeats ONLY on `PairingOutcomeUnknown` with the identical request.
    let mut attempts = 0usize;
    let mut saw_unknown = false;
    let recovered = loop {
        attempts += 1;
        match commands.create_session(exact_request.clone()).await {
            Ok(snapshot) => break snapshot,
            Err(err) if refusal_code(&err) == SessionErrorCode::PairingOutcomeUnknown => {
                saw_unknown = true;
                assert!(attempts < 4, "exact-request retry did not recover in time");
            }
            Err(err) => panic!("unexpected create_session failure: {err:#}"),
        }
    };
    watcher.await.expect("watcher finished");
    assert!(
        saw_unknown,
        "first attempt must observe a real lost-reply PairingOutcomeUnknown"
    );
    assert_eq!(attempts, 2, "recovered on the exact-request retry");
    assert_eq!(recovered.session.id, session_id);

    let listing = commands.list_sessions(None).await.expect("list sessions");
    assert_eq!(
        listing.len(),
        1,
        "exact-request automatic retry must never create duplicate sessions"
    );

    // 2. Real lost reply on `admit_prompt`: server commits the prompt while
    //    the proxy drops the reply -> client receives `PairingOutcomeUnknown`
    //    and MUST NOT auto-repeat!
    let extra_prompt_id = PromptId::new();
    mute_replies.store(true, Ordering::Release);
    let prompt_watcher = {
        let srv_client = workstation.client.session_commands();
        let mute_replies = Arc::clone(&mute_replies);
        let drop_active = Arc::clone(&drop_active);
        tokio::spawn(async move {
            timeout(PROGRESS_DEADLINE, async {
                loop {
                    if let Ok(snap) = srv_client.read_session(session_id).await
                        && snap.prompts.iter().any(|p| p.id == extra_prompt_id)
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("server committed prompt before reply was dropped");
            mute_replies.store(false, Ordering::Release);
            drop_active.notify_waiters();
        })
    };
    let prompt_err = commands
        .admit_prompt(
            session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: extra_prompt_id,
                    text: "lost prompt reply".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .expect_err("lost prompt reply must fail as uncertain without auto-retry");
    prompt_watcher.await.expect("prompt watcher finished");
    assert_eq!(
        refusal_code(&prompt_err),
        SessionErrorCode::PairingOutcomeUnknown
    );
    let snap = workstation
        .client
        .read_session(session_id)
        .await
        .expect("read session");
    assert_eq!(
        snap.prompts
            .iter()
            .filter(|p| p.id == extra_prompt_id)
            .count(),
        1,
        "prompt committed once and was never replayed"
    );

    proxy_task.abort();
    client.shutdown().await;
    workstation.shutdown().await;
}
