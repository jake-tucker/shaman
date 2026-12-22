//! Two-Server in-process tests for an Unreachable Remote (issue #854):
//! a working Turn is stilled with no interrupt guidance, a Subagent's
//! Intervention notice is held until the Remote answers, and opening an
//! unheld Session of an Unreachable Remote waits and opens automatically when
//! the Remote answers if the reader is still there.

use std::{
    collections::HashSet,
    path::Path,
    time::{Duration, Instant},
};

use shaman::{
    managed_client::ManagedClient,
    protocol::{
        AgentId, AgentIdentity, AgentSelection, Approval, ApprovalId, ApprovalSubject,
        CreateSessionRequest, ExecutionDirectory, InitialPrompt, ModelAvailability,
        ModelDescriptor, ModelId, Origin, PromptId, ProviderId, SessionId, SessionReference,
        Workspace,
    },
    provider::{ProviderEvent, ProviderEventAttribution, ProviderSubagentId},
};
use shaman_client_model::{
    attachments::ClipboardRead,
    client::{ClientModel, SubagentInterventionCounts},
    commands::SemanticCommandId,
    entrance::{ClientEvent, ReaderAct, SemanticSessionCommand},
    keys::InterruptStage,
    working::WorkingState,
};
use shaman_client_runtime::{
    Ask, Client, Event, OwnRequestContext, Reply, Runtime, RuntimeEvent, RuntimeRequest,
    RuntimeTimings, Wants, Whereabouts, owed, taking,
};
use tokio::time::timeout;

use super::*;

struct HeadlessClient;

impl Client for HeadlessClient {
    type Request = ();
    type Answer = ();
    type DrawnAt = ();
    type Drawable = ();

    fn carry_out(&mut self, (): Self::Request, _context: OwnRequestContext<'_, Self::Answer>) {}

    fn read_clipboard(&mut self, done: Box<dyn FnOnce(ClipboardRead) + Send>) {
        done(ClipboardRead::Empty);
    }

    fn open_link(&mut self, _target: &str) {}

    fn drawable((): &Self::DrawnAt, _bytes: Vec<u8>) -> anyhow::Result<Self::Drawable> {
        Ok(())
    }
}

struct DrivenClient {
    model: ClientModel,
    runtime: Runtime<HeadlessClient>,
    attach_failures: usize,
    reattach_asks: usize,
}

impl DrivenClient {
    async fn connect(config: ManagedClientConfig, workspace: &Path) -> Self {
        let managed = ManagedClient::connect(config)
            .await
            .expect("connect ManagedClient to connecting Server");
        let model = ClientModel::new(Workspace::directory(workspace.to_path_buf()));
        let whereabouts = Whereabouts {
            landing_origin: model.landing_origin().clone(),
            session: None,
            held_posture: None,
        };
        let timings = RuntimeTimings {
            reconnect_grace: Duration::from_millis(10),
            unreachable_after: Duration::from_millis(30),
            tick: Duration::from_millis(10),
            ..RuntimeTimings::default()
        };
        let runtime = Runtime::new(managed, HeadlessClient, whereabouts, timings);
        Self {
            model,
            runtime,
            attach_failures: 0,
            reattach_asks: 0,
        }
    }

    fn whereabouts(&self) -> Whereabouts {
        Whereabouts {
            landing_origin: self.model.landing_origin().clone(),
            session: self.model.open().reference().cloned(),
            held_posture: self.model.held_posture().cloned(),
        }
    }

    fn wants(&self) -> Wants {
        Wants {
            awaiting_reconnecting: self.model.connection().origins_awaiting_reconnecting(),
            awaiting_grace: self.model.connection().origins_awaiting_grace(),
            opening_loading: self.model.open().loading_deadline(),
            ..Wants::default()
        }
    }

    fn act(&mut self, act: ReaderAct, extra: Vec<Ask<HeadlessClient>>) {
        let applied = self
            .model
            .apply(ClientEvent::Reader(act))
            .expect("apply reader act");
        let mut asks = owed::owed(applied);
        asks.extend(extra);
        let reply = Reply::asking(self.whereabouts(), asks).wanting(self.wants());
        let _ = self.runtime.carry_out(reply);
    }

    fn turn_to_remote(&mut self, remote: &str) {
        let origin = Origin::Remote(remote.to_owned());
        let catalog_origins = HashSet::from([origin.clone()]);
        self.act(
            ReaderAct::MoveLanding(origin),
            vec![owed::moving_landing(catalog_origins)],
        );
    }

    fn open_session(&mut self, reference: SessionReference) {
        self.act(
            ReaderAct::OpenSession(reference.clone(), Instant::now()),
            vec![owed::opening(reference)],
        );
    }

    async fn step(&mut self) {
        let handed = self
            .runtime
            .next()
            .await
            .expect("runtime yields next event");
        let ticket = handed.ticket;
        let Event::Runtime(event) = handed.event else {
            let reply =
                Reply::answering(ticket, self.whereabouts(), Vec::new()).wanting(self.wants());
            let _ = self.runtime.carry_out(reply);
            return;
        };
        let mut asks = Vec::new();
        match event {
            RuntimeEvent::SessionStreamEnded => {
                asks.extend(owed::after_stream_ended(&self.whereabouts()));
            }
            RuntimeEvent::SessionAttachFailed { reference, failure } => {
                self.attach_failures += 1;
                if let Ok(model_event) = taking::model_event(
                    RuntimeEvent::SessionAttachFailed { reference, failure },
                    Instant::now(),
                ) {
                    let applied = self.model.apply(model_event).expect("apply attach failure");
                    asks.extend(owed::owed(applied));
                }
            }
            other => {
                let is_lifecycle = matches!(&other, RuntimeEvent::Lifecycle(_));
                if let Ok(model_event) = taking::model_event(other, Instant::now()) {
                    let applied = self.model.apply(model_event).expect("apply runtime event");
                    asks.extend(owed::owed(applied));
                    if is_lifecycle {
                        asks.extend(owed::after_lifecycle(&self.whereabouts()));
                    }
                }
            }
        }
        self.reattach_asks += asks
            .iter()
            .filter(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::Attach(_))))
            .count();
        let reply = Reply::answering(ticket, self.whereabouts(), asks).wanting(self.wants());
        let _ = self.runtime.carry_out(reply);
    }

    async fn until(&mut self, description: &str, mut predicate: impl FnMut(&Self) -> bool) {
        timeout(PROGRESS_DEADLINE, async {
            while !predicate(self) {
                self.step().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for: {description}"));
    }
}

fn controlled_codex() -> (
    std::sync::Arc<dyn shaman::provider::ProviderRuntime>,
    provider_support::ControlledProvider,
) {
    let (runtime, provider) = provider_support::ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![ModelDescriptor {
            provider: ProviderId::new("codex"),
            id: ModelId::new("gpt-test"),
            display_name: "Codex fixture".into(),
            description: String::new(),
            is_default: true,
            availability: ModelAvailability::Available,
            options: Vec::new(),
            details: Default::default(),
        }],
    );
    (runtime, provider)
}

async fn create_remote_session(
    serving_client: &ManagedClient,
    workspace: &Path,
    prompt: &str,
) -> SessionId {
    serving_client
        .for_origin(Origin::Local)
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: ExecutionDirectory {
                path: workspace.to_path_buf(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: prompt.to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session on Serving Server")
        .session
        .id
}

#[tokio::test]
async fn stilled_turn_and_held_subagent_intervention_recover_when_remote_answers() {
    let (runtime, mut provider) = controlled_codex();
    let mut pair =
        paired_servers_with_runtime("unreachable-stilled-and-held", false, Some(runtime)).await;
    let workspace = tempfile::tempdir().expect("create Serving Workspace");

    // Begin a live Turn on the Serving Server with a native Subagent holding a pending Approval.
    let session_id =
        create_remote_session(&pair.serving_client, workspace.path(), "Work on remote").await;
    let start = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("the Remote's Provider starts");
    let mut native = start.succeed(AgentIdentity {
        agent: AgentId::new("codex"),
        selection: AgentSelection {
            provider: ProviderId::new("codex"),
            model: ModelId::new("gpt-test"),
            options: Vec::new(),
        },
    });
    timeout(PROGRESS_DEADLINE, native.next_turn())
        .await
        .expect("the Turn reaches the Provider")
        .succeed();
    native
        .emit_and_wait_until_observed(ProviderEvent::SubagentStarted {
            subagent_id: ProviderSubagentId::new("task-1"),
            name: "Explore".to_owned(),
            description: "Inspect remote files".to_owned(),
            delegation: None,
        })
        .await;
    native
        .emit_attributed_and_wait_until_observed(
            ProviderEventAttribution::Subagent(ProviderSubagentId::new("task-1")),
            ProviderEvent::ApprovalRequested {
                approval: Approval {
                    id: ApprovalId::new(),
                    subject: ApprovalSubject::Command {
                        command: "ls".to_owned(),
                        cwd: None,
                        actions: Vec::new(),
                    },
                    reason: Some("Inspect workspace".to_owned()),
                },
                tool_activity_id: None,
            },
        )
        .await;

    // Attach a real Runtime + ClientModel on the connecting Server, its Landing on `workstation`.
    let workstation = Origin::Remote("workstation".to_owned());
    let reference = SessionReference::new(workstation.clone(), session_id);
    let mut client =
        DrivenClient::connect(pair.connecting_client_config.clone(), workspace.path()).await;
    client.turn_to_remote("workstation");
    client.open_session(reference.clone());
    client
        .until(
            "the open Remote Session hydrates with its live Turn and Subagent Approval",
            |c| {
                c.model.open().reference() == Some(&reference)
                    && c.model.working_indicator().is_some()
                    && c.model.subagent_intervention_counts().is_some()
            },
        )
        .await;

    let live = client
        .model
        .working_indicator()
        .expect("live Working Indicator");
    assert_eq!(live.state, WorkingState::Working);
    assert!(!live.is_stilled());
    assert!(live.since.is_some());
    assert_eq!(live.label(), "Working");
    assert_eq!(
        client.model.working_indicator_interrupt(),
        Some(InterruptStage::Ready)
    );
    assert!(!client.model.interventions_are_held());
    assert_eq!(
        client.model.subagent_intervention_counts(),
        Some(SubagentInterventionCounts {
            questionnaires: 0,
            approvals: 1,
        })
    );

    // Arm Esc before the wire drops so we verify the arming disarms on loss too.
    client.act(ReaderAct::RequestInterrupt(Instant::now()), Vec::new());
    assert!(client.model.interrupt_armed());

    // Cut the wire to the Remote: Turn is stilled with no interrupt guidance and Subagent notice is held.
    pair.wire.set_online(false).await;
    client
        .until("workstation becomes Unreachable", |c| {
            c.model.connection().is_unreachable(&workstation)
        })
        .await;

    let stilled = client
        .model
        .working_indicator()
        .expect("stilled Working Indicator");
    assert_eq!(stilled.state, WorkingState::Working);
    assert!(stilled.is_stilled());
    assert_eq!(stilled.since, None);
    assert_eq!(stilled.label(), "Working when workstation last answered");
    assert_eq!(client.model.working_indicator_interrupt(), None);
    assert!(!client.model.interrupt_armed());
    assert_eq!(client.model.interrupt_target(), None);
    client.act(ReaderAct::RequestInterrupt(Instant::now()), Vec::new());
    assert!(!client.model.interrupt_armed());
    assert!(client.model.interventions_are_held());
    assert_eq!(client.model.subagent_intervention_counts(), None);

    // Bring the Remote back online: Turn counts again and Subagent notice returns.
    pair.wire.set_online(true).await;
    client
        .until("workstation answers again", |c| {
            !c.model.connection().is_unreachable(&workstation)
        })
        .await;

    let recovered = client
        .model
        .working_indicator()
        .expect("recovered Working Indicator");
    assert!(!recovered.is_stilled());
    assert!(recovered.since.is_some());
    assert_eq!(recovered.label(), "Working");
    assert_eq!(
        client.model.working_indicator_interrupt(),
        Some(InterruptStage::Ready)
    );
    assert!(!client.model.interventions_are_held());
    assert_eq!(
        client.model.subagent_intervention_counts(),
        Some(SubagentInterventionCounts {
            questionnaires: 0,
            approvals: 1,
        })
    );

    drop(client);
    drop(native);
    pair.shutdown().await;
}

#[tokio::test]
async fn opening_an_unheld_session_of_an_unreachable_remote_waits_and_opens_when_it_answers() {
    let (runtime, mut provider) = controlled_codex();
    let mut pair =
        paired_servers_with_runtime("unreachable-waiting-open", false, Some(runtime)).await;
    let workspace = tempfile::tempdir().expect("create Serving Workspace");

    // Create two Sessions directly on the Serving Server that our Client never held.
    let stay_id = create_remote_session(
        &pair.serving_client,
        workspace.path(),
        "Stay until answered",
    )
    .await;
    let start_stay = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("start stay Session Provider");
    let mut native_stay = start_stay.succeed(AgentIdentity {
        agent: AgentId::new("codex"),
        selection: AgentSelection {
            provider: ProviderId::new("codex"),
            model: ModelId::new("gpt-test"),
            options: Vec::new(),
        },
    });
    timeout(PROGRESS_DEADLINE, native_stay.next_turn())
        .await
        .expect("stay Turn reaches Provider")
        .succeed();
    native_stay
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;

    let leave_id = create_remote_session(
        &pair.serving_client,
        workspace.path(),
        "Leave before answered",
    )
    .await;
    let start_leave = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("start leave Session Provider");
    let mut native_leave = start_leave.succeed(AgentIdentity {
        agent: AgentId::new("codex"),
        selection: AgentSelection {
            provider: ProviderId::new("codex"),
            model: ModelId::new("gpt-test"),
            options: Vec::new(),
        },
    });
    timeout(PROGRESS_DEADLINE, native_leave.next_turn())
        .await
        .expect("leave Turn reaches Provider")
        .succeed();
    native_leave
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;

    let workstation = Origin::Remote("workstation".to_owned());
    let stay_ref = SessionReference::new(workstation.clone(), stay_id);
    let leave_ref = SessionReference::new(workstation.clone(), leave_id);

    let mut client =
        DrivenClient::connect(pair.connecting_client_config.clone(), workspace.path()).await;
    client.turn_to_remote("workstation");
    // Wait until the Remote's catalog stream is live over the Pairing wire before cutting it.
    pair.wire.wait_for_connections(1).await;

    // Cut the wire to the Remote and wait until the Client sees it Unreachable.
    pair.wire.set_online(false).await;
    client
        .until("workstation becomes Unreachable", |c| {
            c.model.connection().is_unreachable(&workstation)
        })
        .await;

    // Open `stay_ref`, which the Client does not hold: its attach fails as unreachable and it waits.
    client.open_session(stay_ref.clone());
    client
        .until("initial attach fails against Unreachable Remote", |c| {
            c.attach_failures >= 1
        })
        .await;
    assert_eq!(client.model.open().route(), Some(&stay_ref));
    assert!(client.model.open().snapshot().is_none());
    assert_eq!(client.model.open().opening_error(), None);
    assert_eq!(
        client.model.open().waiting_for_remote(),
        Some("workstation")
    );
    assert_eq!(
        client.model.open().waiting_for_remote_message().as_deref(),
        Some("workstation is unreachable. This session opens when it answers.")
    );

    // Bring the Remote back online: because the reader is still on `stay_ref`, it opens by itself.
    let reattaches_before_stay = client.reattach_asks;
    pair.wire.set_online(true).await;
    client
        .until(
            "waiting Session opens automatically when workstation answers",
            |c| {
                c.model.open().reference() == Some(&stay_ref) && c.model.open().snapshot().is_some()
            },
        )
        .await;
    assert_eq!(
        client.reattach_asks,
        reattaches_before_stay + 1,
        "recovering while still on stay_ref emits exactly one Attach"
    );
    assert_eq!(client.model.open().waiting_for_remote(), None);
    assert_eq!(client.model.open().opening_error(), None);
    let snapshot = client
        .model
        .open()
        .snapshot()
        .expect("stay Session hydrated");
    assert!(
        snapshot
            .messages
            .iter()
            .any(|message| message.content.contains("Stay until answered")),
        "the opened Session holds the Remote's Transcript"
    );

    // Now test leaving before recovery: cut the wire again, open `leave_ref`, then leave for Landing.
    pair.wire.set_online(false).await;
    client
        .until("workstation becomes Unreachable a second time", |c| {
            c.model.connection().is_unreachable(&workstation)
        })
        .await;
    let failures_before = client.attach_failures;
    client.open_session(leave_ref.clone());
    client
        .until(
            "leave_ref initial attach fails against Unreachable Remote",
            |c| c.attach_failures > failures_before,
        )
        .await;
    assert_eq!(client.model.open().route(), Some(&leave_ref));
    assert_eq!(
        client.model.open().waiting_for_remote(),
        Some("workstation")
    );

    // Reader leaves for the Landing before workstation answers.
    client.act(
        ReaderAct::Command(SemanticSessionCommand::on_view(
            SemanticCommandId::SessionNew,
        )),
        Vec::new(),
    );
    assert_eq!(client.model.open().route(), None);
    assert_eq!(client.model.open().waiting_for_remote(), None);

    // Bring workstation back online: reader stays on the Landing and is not pulled into `leave_ref`.
    let reattaches_before_leave = client.reattach_asks;
    pair.wire.set_online(true).await;
    client
        .until("workstation answers again after reader left", |c| {
            !c.model.connection().is_unreachable(&workstation)
        })
        .await;
    assert_eq!(
        client.reattach_asks, reattaches_before_leave,
        "recovering after leaving leave_ref emits no Attach"
    );
    assert_eq!(client.model.open().route(), None);
    assert!(client.model.open().snapshot().is_none());

    drop(client);
    drop((native_stay, native_leave));
    pair.shutdown().await;
}
