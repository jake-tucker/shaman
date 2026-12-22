//! Everything that bounds a Peer, held to at once (ADR-0105 to ADR-0108): a
//! laptop paired with a workstation, itself paired with an attic, is followed
//! from the Invite it redeems, through its Grant being narrowed and given back
//! as it works, to its Pairing ending from either side. Each control has tests
//! of its own, which say all it does; this one says they hold together, on the
//! same Servers, Sessions and connections, one after another.
//!
//! The laptop is the Peer of [`PairedServers`] and the workstation its Serving
//! Server. Beside what the laptop's own Server asks, the test speaks with the
//! laptop's key over a connection of its own, saying what no Shaman would.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use futures_util::FutureExt as _;
use http_body_util::BodyExt as _;
use rustls::{
    HandshakeKind,
    client::{ClientSessionMemoryCache, ClientSessionStore, Resumption},
    pki_types::ServerName,
};
use shaman::{
    managed_client::{
        ManagedClient, ManagedEvent, SessionCatalogSubscription, SessionEvent, SessionSubscription,
        SubagentTreeEvent, SubagentTreeSubscription,
    },
    protocol::{
        ApprovalPosture, ClaudePermissionMode, Outlook, Peer, PeerCapability, PeerGrant,
        PeerGrantPreset, PeersRemoved, PostureCeiling, RemoteHealth, RemoteRemoval, RemoteStatus,
        ServingStanding, SessionError, SessionErrorCode, SettingMutation, TurnStatus,
        UpdatePeerRequest,
    },
};
use tokio_rustls::TlsConnector;

use super::{
    failures::until_gone,
    posture::{claude_posture, pin, remote_posture_becomes},
    *,
};
use crate::support::serving_connection::{Multiplexed, paired_tls_config, proxied, stated};

use ClaudePermissionMode::{AcceptEdits, BypassPermissions, Default as AsksFirst, DontAsk};
use PeerCapability::{AgentsRemote, FilesystemRead, SessionsOperate, SessionsRead};

/// What the workstation calls the attic.
const ATTIC: &str = "attic";

/// What the laptop's Session on the workstation is written while the laptop
/// may not read it.
const UNREAD: &str = "Fixed while nobody was let look.";

/// Longer than anything here waits before it tries again, several times over,
/// so whatever is asked again and again is asked within it.
const SEVERAL_RETRIES: Duration = Duration::from_millis(400);

/// What the laptop is let do at first: its Sessions and its Agents run there,
/// doing routine work alone, and it reads none of the workstation's files.
fn routine_work() -> PeerGrant {
    PeerGrant::new(
        [SessionsRead, SessionsOperate, AgentsRemote],
        PostureCeiling::Routine,
    )
}

/// [`super::timings`], a Sidekick's Reports read as often, and each Peer's last
/// being seen stored as it moves, beside whatever else is stored of it.
fn timings() -> ServerTimings {
    ServerTimings {
        peer_last_seen_flush_interval: Duration::from_millis(5),
        ..super::timings()
    }
    // Long enough that a Remote is never taken for one not answering under a
    // loaded test run; nothing here waits it out.
    .with_remote_reach_timeout(Duration::from_secs(10))
    .with_remote_report_reads(Duration::from_millis(10), Duration::from_millis(100))
}

/// Whoever holds one Server's key, dialling the workstation itself and keeping
/// every session ticket it is given from one connection to the next, to resume
/// by.
struct KeyHolder {
    workstation: SocketAddr,
    tls: TlsConnector,
    tickets: Arc<ClientSessionMemoryCache>,
}

impl KeyHolder {
    fn of(holding: &HostedServer, workstation: &HostedServer) -> Self {
        let tickets = Arc::new(ClientSessionMemoryCache::new(32));
        let mut tls = paired_tls_config(&holding.identity(), &workstation.identity());
        Arc::make_mut(&mut tls).resumption = Resumption::store(tickets.clone());
        Self {
            workstation: workstation
                .server()
                .serving_address()
                .expect("the workstation Serves"),
            tls: TlsConnector::from(tls),
            tickets,
        }
    }

    fn name() -> ServerName<'static> {
        ServerName::try_from("localhost").unwrap()
    }

    /// A connection of its own, made by a whole handshake however many were
    /// made before it.
    async fn dials(&self) -> std::io::Result<Multiplexed> {
        let stream = tokio::net::TcpStream::connect(self.workstation)
            .await
            .expect("the workstation listens");
        let tls = timeout(PROGRESS_DEADLINE, self.tls.connect(Self::name(), stream))
            .await
            .expect("the handshake ends")?;
        assert_eq!(
            tls.get_ref().1.handshake_kind(),
            Some(HandshakeKind::Full),
            "no connection resumes another"
        );
        Multiplexed::over(tls).await
    }

    /// What its health is answered over a connection of its own, or that the
    /// connection was refused before anything was: a TLS 1.3 client has done
    /// its part of the handshake by the time its key is judged, so it hears of
    /// that as it first reads.
    async fn asks_its_health(&self) -> std::io::Result<StatusCode> {
        let answered = self.dials().await?.health().await;
        // A Server gives its tickets as the handshake ends, ahead of any answer.
        assert!(
            self.tickets.take_tls13_ticket(&Self::name()).is_none(),
            "the workstation gives no ticket to resume by"
        );
        answered
    }
}

/// The laptop's Grant as the workstation tells it over a Pairing's connection,
/// for as long as that stands.
struct Telling {
    stream: hyper::body::Incoming,
    /// The Capabilities and ceiling last told.
    told: Option<(Value, Value)>,
}

impl Telling {
    async fn over(connection: &mut Multiplexed) -> Self {
        let offered = stated(Method::GET, "/v1/pairing/updates");
        Self {
            stream: connection.open(offered).await,
            told: None,
        }
    }

    /// Waits for `grant` to be told. A line may move something else, such as
    /// whether the laptop has said it shares its network, and tells the Grant
    /// told before again.
    async fn says(&mut self, grant: &PeerGrant) {
        let expected = (json!(grant.capabilities()), json!(grant.posture_ceiling()));
        loop {
            let told = self.next().await;
            let again = self.told.as_ref() == Some(&told);
            self.told = Some(told.clone());
            if told == expected {
                return;
            }
            assert!(again, "told {told:?}, not {expected:?}");
        }
    }

    /// The Grant the next line tells.
    async fn next(&mut self) -> (Value, Value) {
        let mut line = Vec::new();
        while !line.ends_with(b"\n") {
            let frame = timeout(PROGRESS_DEADLINE, self.stream.frame())
                .await
                .expect("the laptop is told in time")
                .expect("the telling goes on")
                .expect("over the connection as it stands");
            line.extend_from_slice(&frame.into_data().expect("a line it is told"));
        }
        let said: Value = serde_json::from_slice(&line).unwrap();
        (
            said["capabilities"].clone(),
            said["posture_ceiling"].clone(),
        )
    }
}

/// `stream` ends, as one that has no more to say does.
async fn ends(mut stream: hyper::body::Incoming) {
    timeout(PROGRESS_DEADLINE, async {
        while let Some(frame) = stream.frame().await {
            frame.expect("over the connection as it stands");
        }
    })
    .await
    .expect("what the laptop may not read is ended");
}

/// `answer` refused as `code`, as the laptop reads it.
async fn refused_as(answer: reqwest::Response, code: SessionErrorCode) -> SessionError {
    assert_eq!(answer.status(), StatusCode::FORBIDDEN);
    let refusal: SessionError = answer.json().await.expect("a refusal says why");
    assert_eq!(refusal.code, code, "{refusal:?}");
    refusal
}

/// The three Servers, the laptop paired with the workstation to do
/// [`routine_work`] and the workstation with the attic.
struct Chain {
    attic: HostedServer,
    paired: PairedServers,
    laptops_key: KeyHolder,
    /// A connection of the laptop's key, open from its Pairing to its end.
    connection: Multiplexed,
    telling: Telling,
}

impl Chain {
    async fn start() -> Self {
        let mut attic = HostedServer::start("whole-chain-attic", timings()).await;
        let mut serving = HostedServer::start("whole-chain-workstation", timings()).await;
        let peer = HostedServer::start("whole-chain-laptop", timings()).await;
        attic.serve().await;
        serving.serve().await;
        serving.pair_with(&attic, ATTIC).await;

        let invite = serving.invite_granting(routine_work()).await;
        let remote = peer.redeem(invite, REMOTE).await;
        assert_eq!(
            remote.grant(),
            Some(routine_work()),
            "the laptop is told what it may do as it enrolls"
        );
        let mut peers = serving.peers().await;
        assert_eq!(peers.len(), 1, "{peers:?}");
        let Peer {
            fingerprint, grant, ..
        } = peers.remove(0);
        assert_eq!(grant.grant(), Some(routine_work()));

        let laptops_key = KeyHolder::of(&peer, &serving);
        let mut connection = laptops_key.dials().await.expect("the laptop is let in");
        let mut telling = Telling::over(&mut connection).await;
        telling.says(&routine_work()).await;
        Self {
            attic,
            paired: PairedServers {
                serving,
                peer,
                peer_fingerprint: fingerprint,
            },
            laptops_key,
            connection,
            telling,
        }
    }

    /// The workstation reaches the attic, and the laptop does not through it.
    async fn the_laptop_reaches_no_further_than_the_workstation(&mut self) {
        reaches_the_attic(&self.paired.serving).await;
        let attics = format!("/v1/remotes/{ATTIC}/v1/sessions");
        let through_its_server = self
            .paired
            .peer
            .ask_remote(REMOTE, Method::GET, &attics, None)
            .await;
        assert_eq!(through_its_server.status(), StatusCode::FORBIDDEN);
        for path in [
            attics,
            format!("/v1%2fremotes%2f{ATTIC}%2fv1%2fsessions"),
            format!("/v1/%72emotes/{ATTIC}/v1/sessions"),
            format!("/v1/sessions/%2e%2e/remotes/{ATTIC}/v1/sessions"),
        ] {
            let (status, said) = self
                .connection
                .ask(proxied(Method::GET, &path))
                .await
                .unwrap();
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
            assert!(said.is_empty(), "{path} is no Capability's to allow");
        }
    }

    /// Has the laptop hold `grant`, and waits until it has been told, over the
    /// connection it was told everything before.
    async fn grant(&mut self, grant: &PeerGrant) {
        let edit = UpdatePeerRequest {
            grant: grant.clone().into(),
            ..UpdatePeerRequest::default()
        };
        self.paired
            .serving
            .ask(
                Method::PATCH,
                &format!("/v1/pairing/peers/{}", self.paired.peer_fingerprint),
                Some(&json!(edit)),
            )
            .await
            .error_for_status()
            .expect("the Grant is edited");
        self.telling.says(grant).await;
        asked_until(
            "the laptop's own Server is told what it may do",
            async || the_remote(&self.paired).await,
            |remote| remote.grant().as_ref() == Some(grant),
        )
        .await;
    }
}

/// What the laptop has at work on the workstation, and what follows it there.
struct AtWork {
    /// A Session the laptop's user began there, and its Provider.
    session: SessionId,
    provider: ControlledProviderSession,
    /// The Agent that spawned a Subagent there, and the Subagent.
    delegating: Delegating,
    subagent: SessionId,
    subagents_provider: ControlledProviderSession,
    /// A Sidekick owed a Report of the Session.
    sidekick: Delegating,
    reading: Reading,
}

/// A Client of the laptop's reading the workstation through the laptop's own
/// Server, by each of the streams one reads.
struct Reading {
    _client: ManagedClient,
    catalog: SessionCatalogSubscription,
    session: SessionSubscription,
    tree: SubagentTreeSubscription,
}

impl Reading {
    async fn of(laptop: &HostedServer, session: SessionId) -> Self {
        let client = laptop.client().await;
        let outlook = client.outlook(Outlook::Remote(REMOTE.to_owned()));
        let mut reading = Self {
            catalog: outlook.subscribe_catalog(),
            session: outlook
                .attach_session(session)
                .await
                .expect("the laptop may read it"),
            tree: outlook.subscribe_subagent_tree(session),
            _client: client,
        };
        reading.reads_everything_afresh().await;
        reading
    }

    /// What its catalog says next of the Sessions or of how it reads them.
    async fn catalog_says(&mut self) -> ManagedEvent {
        timeout(PROGRESS_DEADLINE, async {
            loop {
                match self.catalog.next().await.expect("the catalog is read on") {
                    ManagedEvent::ModelCatalog(_) | ManagedEvent::WorkspaceListing(_) => {}
                    event => return event,
                }
            }
        })
        .await
        .expect("the catalog says something in time")
    }

    /// Each stream's next word is the whole of what it reads, none having said
    /// it was recovering from anything; answers the Session.
    async fn reads_everything_afresh(&mut self) -> Box<SessionSnapshot> {
        let caught_up = self.catalog_says().await;
        assert!(
            matches!(caught_up, ManagedEvent::SessionCatalogReconciled(_)),
            "{caught_up:?}"
        );
        let tree = timeout(PROGRESS_DEADLINE, self.tree.next())
            .await
            .expect("the tree is read in time");
        assert!(
            matches!(tree, Some(SubagentTreeEvent::Snapshot(_))),
            "{tree:?}"
        );
        match timeout(PROGRESS_DEADLINE, self.session.next()).await {
            Ok(Some(Ok(SessionEvent::Snapshot(snapshot)))) => snapshot,
            said => panic!("the Session is read in time, and whole: {said:?}"),
        }
    }

    /// Hears that the workstation lets its Sessions be read no longer: once,
    /// and nothing of not reaching it but that the stream ended.
    async fn hears_it_may_not_read(&mut self) {
        let refusal = loop {
            match self.catalog_says().await {
                ManagedEvent::RemoteForbidden(refusal) => break refusal,
                ManagedEvent::RemoteRecovered
                | ManagedEvent::RemoteFailed { .. }
                | ManagedEvent::RemoteRemoved => panic!("the workstation answers"),
                // What moved before, and the stream ending, which is a drop
                // until the workstation says why.
                _ => {}
            }
        };
        assert_eq!(refusal.code, SessionErrorCode::PeerCapabilityRequired);
        assert_eq!(refusal.required, Some(SessionsRead));
    }

    /// Takes up what the streams said before they were parked, none of which
    /// ended or says anything written since.
    fn said_nothing_since(&mut self) {
        while let Some(said) = self.session.try_next() {
            let said = said
                .expect("the Session's stream waits")
                .expect("and did not fail");
            assert!(!format!("{said:?}").contains(UNREAD), "{said:?}");
        }
        while let Some(said) = self.tree.next().now_or_never() {
            assert!(
                matches!(said, Some(SubagentTreeEvent::Changed(_))),
                "{said:?}"
            );
        }
        let said = self.catalog.next().now_or_never();
        assert!(said.is_none(), "it is told once: {said:?}");
    }
}

impl Chain {
    /// Sets everything of the laptop's to work that its Grant lets work, and
    /// holds each thing to it.
    async fn the_laptops_work_is_held_to_its_grant(&mut self) -> AtWork {
        let paired = &mut self.paired;
        // Left to itself, the workstation's own work asks nobody anything.
        paired
            .serving
            .mutate_setting(SettingMutation::ProviderClaudePermissionMode {
                value: Some(BypassPermissions),
            })
            .await;

        let files = paired
            .peer
            .ask_remote(REMOTE, Method::GET, "/v1/workspaces/directory", None)
            .await;
        let refused = refused_as(files, SessionErrorCode::PeerCapabilityRequired).await;
        assert_eq!(refused.required_capability, Some(FilesystemRead));

        let mut beginning = json!({
            "agent_selection": claude("haiku"),
            "execution_directory": { "path": paired.serving.workspace() },
            "prompt": {
                "id": PromptId::new(),
                "text": "Look around.",
                "skill_invocations": [],
                "attachments": [],
            },
            "approval_posture": claude_posture(DontAsk),
        });
        let begin = async |paired: &PairedServers, beginning: &Value| {
            paired
                .peer
                .ask_remote(REMOTE, Method::POST, "/v1/sessions", Some(beginning))
                .await
        };
        let refused = begin(paired, &beginning).await;
        let refused = refused_as(refused, SessionErrorCode::PeerPostureCeilingExceeded).await;
        assert_eq!(refused.posture_ceiling, Some(PostureCeiling::Routine));

        // Said nothing of, the posture is the ceiling's rather than the
        // workstation's own, and stays so.
        beginning
            .as_object_mut()
            .unwrap()
            .remove("approval_posture");
        let begun = begin(paired, &beginning).await;
        assert_eq!(begun.status(), StatusCode::CREATED);
        let begun: SessionSnapshot = begun.json().await.expect("decode the Session");
        let session = begun.session.id;
        let held = begun.session.approval_posture.expect("it holds a posture");
        assert_eq!(
            (held.value, held.pinned),
            (claude_posture(AcceptEdits), true)
        );
        let (mut provider, _) = run_spawned(&mut paired.serving.provider).await;
        let raised = paired
            .peer
            .ask_remote(
                REMOTE,
                Method::POST,
                &format!("/v1/sessions/{session}/approval-posture"),
                Some(&json!({ "posture": claude_posture(BypassPermissions) })),
            )
            .await;
        refused_as(raised, SessionErrorCode::PeerPostureCeilingExceeded).await;

        // An Agent of the laptop's that asks nobody anything spawns a Subagent
        // there, which is held lower than it.
        let mut delegating = delegating(&mut paired.peer).await;
        pin(
            &paired.peer,
            delegating.caller,
            claude_posture(BypassPermissions),
        )
        .await;
        let (subagent, subagents_provider) = working_remote(paired, &mut delegating).await;
        assert_eq!(
            clamped_posture(&paired.serving, subagent).await,
            claude_posture(AcceptEdits)
        );

        // A Sidekick of the laptop's sets the Session to work again, and is
        // owed a Report of it.
        complete(&provider).await;
        read_until(&paired.serving, session, "its first Turn ends", |read| {
            read.turns[0].status == TurnStatus::Completed
        })
        .await;
        let mut sidekick = sidekick(&mut paired.peer).await;
        let outlines = paired.serving.server().outlines_served();
        let sent = sidekick
            .client
            .call_tool(
                "send_prompt",
                json!({ "session_id": session, "origin": REMOTE, "prompt": "Fix the tests." }),
            )
            .await;
        assert_ne!(sent["isError"], json!(true), "{sent}");
        timeout(PROGRESS_DEADLINE, provider.next_turn())
            .await
            .expect("the Sidekick's Prompt reaches the Session")
            .succeed();
        asked_until(
            "the laptop's Server follows what its Sidekick is owed",
            async || paired.serving.server().outlines_served(),
            |served| *served > outlines,
        )
        .await;

        AtWork {
            session,
            provider,
            delegating,
            subagent,
            subagents_provider,
            sidekick,
            reading: Reading::of(&paired.peer, session).await,
        }
    }

    /// Lowers the ceiling, and then takes the laptop's Agents and its sight of
    /// the workstation's Sessions away, all of it at work: each holds at once,
    /// and nothing of the laptop's takes the workstation for out of reach, or
    /// asks it again for what it was refused.
    async fn a_grant_narrowed_holds_at_once_on_all_of_it(&mut self, work: &mut AtWork) {
        let opened = self
            .connection
            .open(proxied(Method::GET, "/v1/session-events"))
            .await;

        self.grant(&PeerGrant::new(
            [SessionsRead, SessionsOperate, AgentsRemote],
            PostureCeiling::Ask,
        ))
        .await;
        remote_posture_becomes(
            &self.paired,
            work.subagent,
            &claude_posture(AsksFirst),
            "the Subagent at work is held to the lower ceiling",
        )
        .await;
        assert_eq!(
            clamped_posture(&self.paired.serving, work.subagent).await,
            claude_posture(AsksFirst)
        );
        let told = timeout(
            PROGRESS_DEADLINE,
            work.subagents_provider.next_posture_update(),
        )
        .await
        .expect("its Provider is told as it works");
        assert_eq!(told.posture, claude_posture(AsksFirst));
        assert!(
            work.subagents_provider.try_next_interrupt().is_none(),
            "having taken it, it works on"
        );
        // The Session is the workstation's, and left as it was: past the
        // ceiling now, it does nothing more for the laptop.
        let session = read_session(&self.paired.serving, work.session)
            .await
            .session;
        assert_eq!(
            session.approval_posture.map(|held| held.value),
            Some(claude_posture(AcceptEdits))
        );
        let prompted = self
            .paired
            .peer
            .ask_remote(
                REMOTE,
                Method::POST,
                &format!("/v1/sessions/{}/prompts", work.session),
                Some(&json!({
                    "prompt": {
                        "id": PromptId::new(),
                        "text": "And the docs.",
                        "skill_invocations": [],
                        "attachments": [],
                    },
                    "delivery": "steer",
                })),
            )
            .await;
        let refused = refused_as(prompted, SessionErrorCode::PeerPostureCeilingExceeded).await;
        assert_eq!(refused.posture_ceiling, Some(PostureCeiling::Ask));

        let narrowed = PeerGrant::new([SessionsOperate], PostureCeiling::Ask);
        self.grant(&narrowed).await;
        ends(opened).await;
        assert_eq!(
            self.connection.health().await.unwrap(),
            StatusCode::OK,
            "over the very connection it was open on"
        );
        work.reading.hears_it_may_not_read().await;

        until_gone(
            &self.paired.serving,
            work.subagent,
            "the Subagent no Agent may act through any longer is deleted",
        )
        .await;
        let report =
            the_subagent_report(&steered_reports(&mut work.delegating.caller_provider).await);
        assert!(report.contains("failed"), "{report}");
        let spawned = self
            .paired
            .peer
            .ask_remote(
                REMOTE,
                Method::POST,
                "/v1/brokered-subagents",
                Some(&json!({})),
            )
            .await;
        let refused = refused_as(spawned, SessionErrorCode::PeerCapabilityRequired).await;
        assert_eq!(refused.required_capability, Some(AgentsRemote));

        // The Session goes on meanwhile, and nothing of the laptop's knows.
        write_agent_message(&work.provider, UNREAD).await;
        complete(&work.provider).await;
        read_until(
            &self.paired.serving,
            work.session,
            "the Turn the Sidekick began ends",
            |read| read.turns[1].status == TurnStatus::Completed,
        )
        .await;
        let route = self.paired.serving.route_mut();
        route.wait_until_answers_stop(SEVERAL_RETRIES).await;
        route.wait_for_connections_at_least(1).await;
        work.reading.said_nothing_since();
        assert!(
            work.sidekick.caller_provider.try_next_steer().is_none(),
            "the Sidekick is told neither of the Turn nor of any silence"
        );
        let remote = the_remote(&self.paired).await;
        assert_eq!(remote.status, RemoteStatus::Available);
        assert_eq!(remote.grant(), Some(narrowed));
        assert!(
            self.paired.serving.peers().await[0].connected,
            "and the workstation has the laptop connected as ever"
        );
    }

    /// Gives the laptop back what it held: everything that waited goes on from
    /// where the workstation stands by then.
    async fn a_grant_given_back_is_taken_up_by_all_that_waited(&mut self, work: &mut AtWork) {
        self.grant(&routine_work()).await;

        let session = work.reading.reads_everything_afresh().await;
        assert_eq!(session.turns[1].status, TurnStatus::Completed);
        assert!(
            session.messages.iter().any(|said| said.content == UNREAD),
            "what was written meanwhile is read: {:?}",
            session.messages
        );
        let reports = steered_reports(&mut work.sidekick.caller_provider).await;
        assert_eq!(reports.len(), 1, "{reports:?}");
        let report = reports[0].to_string();
        assert!(
            report.contains(&work.session.to_string()) && report.contains(UNREAD),
            "the Sidekick is told of the Turn it began: {report}"
        );

        let (again, provider) = working_remote(&mut self.paired, &mut work.delegating).await;
        assert_ne!(again, work.subagent, "nothing deleted comes back");
        assert_eq!(
            clamped_posture(&self.paired.serving, again).await,
            claude_posture(AcceptEdits)
        );
        (work.subagent, work.subagents_provider) = (again, provider);
    }

    /// The laptop forgets the workstation, which knows its key no longer, and
    /// then, paired again, is removed by the workstation, which says so.
    async fn a_pairing_ended_from_either_side_lets_its_key_in_no_more(mut self, mut work: AtWork) {
        let serving = &self.paired.serving;
        let opened = self
            .connection
            .open(proxied(Method::GET, "/v1/session-events"))
            .await;
        assert_eq!(
            self.laptops_key.asks_its_health().await.unwrap(),
            StatusCode::OK
        );
        let withdrawn: RemoteRemoval = self
            .paired
            .peer
            .ask(
                Method::DELETE,
                &format!("/v1/pairing/remotes/{REMOTE}"),
                None,
            )
            .await
            .json()
            .await
            .expect("decode the removal");
        assert!(withdrawn.acknowledged, "the workstation heard it");
        assert!(serving.peers().await.is_empty());
        // What its key still holds open reads and is told nothing more.
        ends(opened).await;
        ends(self.telling.stream).await;
        assert_eq!(
            self.connection.health().await.unwrap(),
            StatusCode::UNAUTHORIZED
        );
        until_gone(serving, work.subagent, "its Subagents go with the Pairing").await;
        loop {
            match work.reading.catalog_says().await {
                ManagedEvent::RemoteRemoved => break,
                ManagedEvent::RemoteForbidden(refusal) => panic!("{refusal:?}"),
                _ => {}
            }
        }
        self.laptops_key
            .asks_its_health()
            .await
            .expect_err("a key that withdrew is a stranger's");

        let invite = serving
            .invite_granting(PeerGrantPreset::Operate.grant())
            .await;
        self.paired.peer.redeem(invite, REMOTE).await;
        let mut connection = self.laptops_key.dials().await.expect("it is let in again");
        assert_eq!(connection.health().await.unwrap(), StatusCode::OK);
        // Left standing, for the removal of every Peer to discard.
        serving.invite_granting(routine_work()).await;
        let removed: PeersRemoved = serving
            .ask(Method::DELETE, "/v1/pairing/peers", None)
            .await
            .json()
            .await
            .expect("decode what was removed");
        assert_eq!(
            removed,
            PeersRemoved {
                removed: 1,
                invite_discarded: true
            }
        );
        assert!(connection.ended().await);
        assert_eq!(
            self.laptops_key.asks_its_health().await.unwrap(),
            StatusCode::UNAUTHORIZED,
            "let in no further than to be told it was removed"
        );
        let found: RemoteHealth = self
            .paired
            .peer
            .ask(
                Method::POST,
                &format!("/v1/pairing/remotes/{REMOTE}/health"),
                None,
            )
            .await
            .json()
            .await
            .expect("decode the probe");
        assert_eq!(found.status, RemoteStatus::Revoked);

        // The workstation's own standing is nothing to do with the laptop's.
        let standing: ServingStanding = serving
            .ask(Method::GET, "/v1/pairing/serving", None)
            .await
            .json()
            .await
            .expect("decode how Serving stands");
        assert!(standing.enabled, "{standing:?}");
        reaches_the_attic(serving).await;
        assert_eq!(self.attic.peers().await.len(), 1);

        // And stopping, it stores no word of the laptop but that it was removed.
        let PairedServers { serving, peer, .. } = self.paired;
        let serving = serving
            .restart_with(|data| {
                let stored = std::fs::read(data.join("peers.json")).expect("read the Peers");
                assert_eq!(serde_json::from_slice::<Value>(&stored).unwrap(), json!([]));
            })
            .await;
        self.laptops_key.workstation = serving.server().serving_address().unwrap();
        assert_eq!(
            self.laptops_key.asks_its_health().await.unwrap(),
            StatusCode::UNAUTHORIZED
        );
        for server in [peer, serving, self.attic] {
            server.shutdown().await;
        }
    }
}

/// That the workstation reaches its own Remote.
async fn reaches_the_attic(workstation: &HostedServer) {
    let reached = workstation
        .ask_remote(ATTIC, Method::GET, "/v1/sessions", None)
        .await;
    assert_eq!(reached.status(), StatusCode::OK);
}

/// The posture `session_id` holds on `server`, which is lower than its spawner
/// would have it.
async fn clamped_posture(server: &HostedServer, session_id: SessionId) -> ApprovalPosture {
    let held = read_session(server, session_id)
        .await
        .session
        .approval_posture
        .expect("it holds a posture");
    assert!(held.clamped, "{held:?}");
    held.value
}

#[tokio::test]
async fn what_bounds_a_peer_holds_together_from_the_invite_it_redeems_to_its_removal() {
    let mut chain = Chain::start().await;
    chain
        .the_laptop_reaches_no_further_than_the_workstation()
        .await;
    let mut work = chain.the_laptops_work_is_held_to_its_grant().await;
    chain
        .a_grant_narrowed_holds_at_once_on_all_of_it(&mut work)
        .await;
    chain
        .a_grant_given_back_is_taken_up_by_all_that_waited(&mut work)
        .await;
    chain
        .a_pairing_ended_from_either_side_lets_its_key_in_no_more(work)
        .await;
}

#[tokio::test]
async fn scanned_invite_grants_only_reviewed_access_until_the_phone_is_removed() {
    let mut serving = HostedServer::start("qr-serving", timings()).await;
    let peer = HostedServer::start("qr-phone", timings()).await;
    serving.serve().await;
    let invite = serving.invite_granting(routine_work()).await;
    // Redeem only what a scanner reads, then exercise the grant and removal below.
    let code = shaman::tui::InviteQrCode::of(&invite).unwrap();
    let cells =
        crate::support::qr_code::parse_compact_ansi_lines(&code.compact_ansi_lines()).unwrap();
    let scanned = crate::support::qr_code::read_back_compact(&cells).unwrap();
    assert_eq!(scanned, invite);
    let remote = peer.redeem(scanned, REMOTE).await;

    assert_eq!(remote.grant(), Some(routine_work()));
    let sessions = peer
        .ask_remote(REMOTE, Method::GET, "/v1/sessions", None)
        .await;
    assert_eq!(sessions.status(), StatusCode::OK);
    let files = peer
        .ask_remote(REMOTE, Method::GET, "/v1/workspaces/directory", None)
        .await;
    let denied = refused_as(files, SessionErrorCode::PeerCapabilityRequired).await;
    assert_eq!(denied.required_capability, Some(FilesystemRead));

    let key = KeyHolder::of(&peer, &serving);
    assert_eq!(key.asks_its_health().await.unwrap(), StatusCode::OK);
    let enrolled = serving.peers().await.remove(0);
    serving
        .client()
        .await
        .remove_peer(&enrolled.id)
        .await
        .unwrap();
    assert!(serving.peers().await.is_empty());
    assert_eq!(
        key.asks_its_health().await.unwrap(),
        StatusCode::UNAUTHORIZED
    );
    peer.shutdown().await;
    serving.shutdown().await;
}
