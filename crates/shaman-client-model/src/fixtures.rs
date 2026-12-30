//! What the model's own tests stand a Session in, with no Server: a Session
//! as its Server would first answer with it, rooted per platform.

use std::path::Path;

use shaman_protocol::{Session, SessionRevision, SessionSnapshot, Workspace};

/// Where the Sessions the tests make work, an absolute path on every
/// platform.
pub(crate) fn root() -> &'static Path {
    Path::new(if cfg!(windows) { r"C:\work" } else { "/work" })
}

/// A Session with nothing in it yet, at its first revision.
pub(crate) fn snapshot() -> SessionSnapshot {
    SessionSnapshot {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        title: String::new(),
        title_pending: false,
        icon: None,
        session: Session::for_tests(Workspace::directory(root().to_path_buf())),
        revision: SessionRevision::INITIAL,
        prompts: Vec::new(),
        turns: Vec::new(),
        messages: Vec::new(),
        activities: Vec::new(),
        transcript: Vec::new(),
        subagent_usage: None,
        total_cost: None,
        own_cost: None,
        subagent_interventions: Vec::new(),
        pending_approvals: Vec::new(),
        submitting_approvals: Vec::new(),
        pending_approvals_revision: SessionRevision(0),
        watches: Vec::new(),
        attachments: Vec::new(),
        waiting_on_subagents: None,
        running_subagents: 0,
        current_model: None,
        queued_delegations: 0,
    }
}

/// The health a Server answers with, as the instance it names; a fresh
/// instance is a Server that replaced whatever answered before it.
pub(crate) fn health(instance: shaman_protocol::SessionId) -> shaman_protocol::Health {
    shaman_protocol::Health::new(
        shaman_protocol::ServerIdentity {
            instance_id: instance.as_uuid(),
            pid: 1,
            protocol_version: shaman_protocol::PROTOCOL_VERSION,
            build_identity: "test".to_owned(),
        },
        shaman_protocol::LifecycleState::Ready,
    )
}

/// A recovery at its `attempt`, waiting a millisecond.
pub(crate) fn recovering(attempt: u32) -> crate::events::RecoveryStatus {
    crate::events::RecoveryStatus {
        attempt,
        retry_in: std::time::Duration::from_millis(1),
        unreachable: None,
    }
}

/// The one moment the tests stand at, read once and handed on as a value, so
/// no test reads the clock as it goes.
pub(crate) fn start() -> std::time::Instant {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *START.get_or_init(std::time::Instant::now)
}

/// The moment a Client hands in, at the tests' one moment.
pub(crate) fn moment() -> std::time::Instant {
    start()
}

/// A Landing standing in the fixtures' root, intending no Worktree.
pub(crate) fn landing() -> crate::submission::LandingPlace {
    crate::submission::LandingPlace {
        execution_directory: Some(root().to_path_buf()),
        execution_status: shaman_protocol::ExecutionDirectoryStatus::Available,
        new_worktree: None,
        held: None,
    }
}

/// A model standing in the fixtures' Workspace, which has heard nothing yet.
pub(crate) fn model() -> crate::client::ClientModel {
    crate::client::ClientModel::new(shaman_protocol::Workspace::directory(root().to_path_buf()))
}

/// Hands `event` to the model's entrance.
pub(crate) fn apply(
    model: &mut crate::client::ClientModel,
    event: crate::entrance::ClientEvent,
) -> crate::entrance::Applied {
    model.apply(event).expect("the event lands")
}

/// Hands what the reader did to the model's entrance.
pub(crate) fn act(
    model: &mut crate::client::ClientModel,
    act: crate::entrance::ReaderAct,
) -> crate::entrance::Applied {
    apply(model, crate::entrance::ClientEvent::Reader(act))
}

/// The reader writes `text` at the end of the draft in view.
pub(crate) fn write(model: &mut crate::client::ClientModel, text: &str) {
    let key = model.draft_in_view();
    let draft = model.drafts_mut().draft_mut(key);
    let end = draft.text().len();
    draft.replace(end..end, text).expect("the end is a span");
}

/// The reader submits the draft in view from the fixtures' Landing.
pub(crate) fn submit(
    model: &mut crate::client::ClientModel,
    delivery: shaman_protocol::PromptDelivery,
) -> crate::entrance::Applied {
    act(
        model,
        crate::entrance::ReaderAct::Submit {
            delivery,
            landing: landing(),
        },
    )
}

/// Lands `session` on the open Session as its stream would.
pub(crate) fn land(
    model: &mut crate::client::ClientModel,
    session: &SessionSnapshot,
) -> crate::entrance::Applied {
    apply(
        model,
        crate::entrance::ClientEvent::Session {
            event: crate::events::SessionEvent::snapshot(session.clone()),
            moment: moment(),
        },
    )
}

/// A model whose main view has `session` open and hydrated.
pub(crate) fn open_on(session: &SessionSnapshot) -> crate::client::ClientModel {
    let mut model = model();
    open_at(&mut model, shaman_protocol::Origin::Local, session);
    model
}

/// Opens `session` of `origin` in the main view and hydrates it, wherever the
/// Landing stands.
pub(crate) fn open_at(
    model: &mut crate::client::ClientModel,
    origin: shaman_protocol::Origin,
    session: &SessionSnapshot,
) -> crate::entrance::Applied {
    act(
        model,
        crate::entrance::ReaderAct::OpenSession(
            shaman_protocol::SessionReference::new(origin, session.session.id),
            moment(),
        ),
    );
    apply(
        model,
        crate::entrance::ClientEvent::SessionAttached {
            snapshot: Box::new(session.clone()),
            moment: moment(),
        },
    )
}

/// `session` a revision on, holding `prompt` delivered as `delivery` and
/// standing at `status`.
pub(crate) fn holding(
    session: &SessionSnapshot,
    prompt: &shaman_protocol::InitialPrompt,
    delivery: shaman_protocol::PromptDelivery,
    status: shaman_protocol::PromptStatus,
) -> SessionSnapshot {
    let mut next = session.clone();
    next.revision = SessionRevision(session.revision.0 + 1);
    next.prompts.push(shaman_protocol::Prompt {
        id: prompt.id,
        text: prompt.text.clone(),
        references: prompt.references.clone(),
        skill_invocations: prompt.skill_invocations.clone(),
        attachments: prompt.attachments.clone(),
        delivery,
        admission_order: shaman_protocol::PromptOrder(next.prompts.len() as u64 + 1),
        status,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    });
    next
}

/// `session` a revision on, with its Prompt `index` standing at `status`.
pub(crate) fn settling(
    session: &SessionSnapshot,
    index: usize,
    status: shaman_protocol::PromptStatus,
) -> SessionSnapshot {
    let mut next = session.clone();
    next.revision = SessionRevision(session.revision.0 + 1);
    next.prompts[index].status = status;
    next
}

/// A Turn at `status`, begun for `prompt` where one is named.
pub(crate) fn turn(
    prompt: Option<shaman_protocol::PromptId>,
    status: shaman_protocol::TurnStatus,
) -> shaman_protocol::Turn {
    shaman_protocol::Turn {
        id: shaman_protocol::TurnId::new(),
        prompt_id: prompt,
        compaction_requested: None,
        agent: None,
        status,
        started_at: Some(shaman_protocol::SessionTimestamp(1_000)),
        settled_at: None,
        last_output_at: None,
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    }
}

/// The reader asks the Semantic Command `id` of the open Session, naming
/// `subject`, with `context` supplied beside it.
pub(crate) fn command(
    model: &mut crate::client::ClientModel,
    id: crate::commands::SemanticCommandId,
    subject: crate::entrance::CommandSubject,
    context: crate::entrance::CommandContext,
) -> crate::entrance::Applied {
    act(
        model,
        crate::entrance::ReaderAct::Command(crate::entrance::SemanticSessionCommand {
            id,
            subject,
            context,
        }),
    )
}

/// The reader opens the Landing anew.
pub(crate) fn open_landing(model: &mut crate::client::ClientModel) -> crate::entrance::Applied {
    command(
        model,
        crate::commands::SemanticCommandId::SessionNew,
        crate::entrance::CommandSubject::View,
        crate::entrance::CommandContext::default(),
    )
}

/// Lands `changes` on the open Session `session` as its stream would send
/// them, at the revision after `session`'s.
pub(crate) fn update(
    model: &mut crate::client::ClientModel,
    session: &SessionSnapshot,
    changes: Vec<shaman_protocol::SessionChange>,
) -> crate::entrance::Applied {
    apply(
        model,
        crate::entrance::ClientEvent::Session {
            event: crate::events::SessionEvent::Updated(shaman_protocol::SessionUpdate {
                session_id: session.session.id,
                revision: SessionRevision(session.revision.0 + 1),
                changes,
            }),
            moment: moment(),
        },
    )
}

/// A Session at rest that working Subagents keep going.
pub(crate) fn kept_going_by_a_subagent() -> SessionSnapshot {
    let mut session = snapshot();
    let settled = turn(None, shaman_protocol::TurnStatus::Completed);
    session
        .activities
        .push(shaman_protocol::Activity::Subagent {
            id: shaman_protocol::ActivityId::new(),
            turn_id: settled.id,
            status: shaman_protocol::ActivityStatus::Active,
            name: "explorer".to_owned(),
            description: "Look around".to_owned(),
            model: None,
            session_id: shaman_protocol::SessionId::new(),
            brokered: false,
            duration_ms: None,
            delegated_at: None,
            origin: None,
            origin_fingerprint: None,
            workspace_path: None,
        });
    session.turns = vec![settled];
    session
}

/// The Remote the tests pair with.
pub(crate) fn studio() -> shaman_protocol::Origin {
    shaman_protocol::Origin::Remote("studio".to_owned())
}

/// Hands `event` of `origin`'s catalog stream to the model's entrance.
pub(crate) fn catalog(
    model: &mut crate::client::ClientModel,
    origin: &shaman_protocol::Origin,
    event: crate::events::ManagedEvent,
) -> crate::entrance::Applied {
    apply(
        model,
        crate::entrance::ClientEvent::Catalog {
            origin: origin.clone(),
            event: Box::new(event),
            moment: moment(),
        },
    )
}

/// The Landing's intent to begin a Session in a new Worktree of the root.
pub(crate) fn intent() -> shaman_protocol::PrepareCheckoutRequest {
    shaman_protocol::PrepareCheckoutRequest {
        id: shaman_protocol::PreparationId::default(),
        source: shaman_protocol::ExecutionDirectory {
            path: root().to_path_buf(),
        },
        prompt: shaman_protocol::PreparationPrompt {
            linked_pull_requests: Vec::new(),
            linked_issues: Vec::new(),
            text: String::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
        provider: shaman_protocol::ProviderId::new("codex"),
        intended_session: None,
    }
}

/// The reader submits the Landing's draft from a Landing intending a new
/// Worktree.
pub(crate) fn submit_preparing(model: &mut crate::client::ClientModel) -> crate::entrance::Applied {
    act(
        model,
        crate::entrance::ReaderAct::Submit {
            delivery: shaman_protocol::PromptDelivery::Steer,
            landing: crate::submission::LandingPlace {
                new_worktree: Some(intent()),
                ..landing()
            },
        },
    )
}

/// The reading of a Worktree `id` names, of the kind `kind`, whose HEAD its
/// Server read as standing on `branch`.
pub(crate) fn on_branch(
    id: &str,
    kind: shaman_protocol::CheckoutKind,
    branch: &str,
) -> shaman_protocol::CheckoutSummary {
    shaman_protocol::CheckoutSummary {
        association: shaman_protocol::CheckoutAssociation {
            recovery_revision: None,
            reclaim: None,
            id: shaman_protocol::CheckoutId(id.to_owned()),
            repository: shaman_protocol::RepositoryId("repository".to_owned()),
            root: std::path::PathBuf::from(id),
            kind,
        },
        revision: Some(shaman_protocol::CheckoutRevision::Branch {
            name: branch.to_owned(),
            commit: Some("0123456789".to_owned()),
        }),
        availability: shaman_protocol::SourceControlAvailability::Available,
    }
}

/// Hands the model `event` of the Client's own Server's lifecycle stream.
pub(crate) fn own_lifecycle(
    model: &mut crate::client::ClientModel,
    event: crate::events::ManagedEvent,
) -> crate::entrance::Applied {
    apply(
        model,
        crate::entrance::ClientEvent::Lifecycle {
            event: Box::new(event),
            moment: moment(),
        },
    )
}

/// The Client's own Server stops answering, as the managed client tells it
/// whether it crashed or is being replaced: its stream is lost, and its
/// recovery begins.
pub(crate) fn lose_own_server(model: &mut crate::client::ClientModel) -> crate::entrance::Applied {
    own_lifecycle(
        model,
        crate::events::ManagedEvent::Recovering(recovering(1)),
    )
}

/// The Client's own Server answers as `instance`.
pub(crate) fn own_server_answers(
    model: &mut crate::client::ClientModel,
    instance: shaman_protocol::SessionId,
) -> crate::entrance::Applied {
    own_lifecycle(
        model,
        crate::events::ManagedEvent::Connected(health(instance)),
    )
}

/// The Client's own Server replaced as the managed client tells it: the one
/// it read from is lost, and an instance it has not heard answers. Answers
/// what that answer came to.
pub(crate) fn replace_own_server(
    model: &mut crate::client::ClientModel,
) -> crate::entrance::Applied {
    lose_own_server(model);
    own_server_answers(model, shaman_protocol::SessionId::new())
}

/// `session` conversing with one of `provider`'s Models.
pub(crate) fn on_provider(mut session: SessionSnapshot, provider: &str) -> SessionSnapshot {
    session.session.agent_selection = Some(shaman_protocol::AgentSelection {
        provider: shaman_protocol::ProviderId::new(provider),
        model: shaman_protocol::ModelId::new("model"),
        options: Vec::new(),
    });
    session
}

/// `provider`'s Model `id`, not its default and with no options.
pub(crate) fn model_of(provider: &str, id: &str) -> shaman_protocol::ModelDescriptor {
    shaman_protocol::ModelDescriptor {
        provider: shaman_protocol::ProviderId::new(provider),
        id: shaman_protocol::ModelId::new(id),
        display_name: id.to_owned(),
        description: String::new(),
        is_default: false,
        availability: shaman_protocol::ModelAvailability::Available,
        options: Vec::new(),
        details: shaman_protocol::ModelDetails::default(),
    }
}

/// `provider`'s entry in a catalog naming it `name`, of `kind`, declaring
/// `capabilities`, with the one Model [`on_provider`] names.
pub(crate) fn listed(
    provider: &str,
    name: &str,
    kind: Option<shaman_protocol::ProviderKind>,
    capabilities: Option<shaman_protocol::ProviderCapabilities>,
) -> shaman_protocol::ProviderModelCatalog {
    shaman_protocol::ProviderModelCatalog {
        provider: shaman_protocol::ProviderId::new(provider),
        display_name: name.to_owned(),
        models: vec![model_of(provider, "model")],
        status: shaman_protocol::ProviderCatalogStatus::Fresh,
        approval_posture: None,
        kind,
        capabilities,
    }
}

/// An ACP Provider's entry in a catalog naming it `name` and declaring
/// `capabilities`.
pub(crate) fn acp(
    provider: &str,
    name: &str,
    capabilities: shaman_protocol::ProviderCapabilities,
) -> shaman_protocol::ProviderModelCatalog {
    listed(
        provider,
        name,
        Some(shaman_protocol::ProviderKind::Acp),
        Some(capabilities),
    )
}

/// The model hears `origin`'s Server push a catalog listing `providers`.
pub(crate) fn hear_catalog(
    model: &mut crate::client::ClientModel,
    origin: &shaman_protocol::Origin,
    providers: Vec<shaman_protocol::ProviderModelCatalog>,
) {
    let event =
        crate::events::ManagedEvent::ModelCatalog(shaman_protocol::ModelCatalog { providers });
    if *origin == shaman_protocol::Origin::Local {
        own_lifecycle(model, event);
    } else {
        catalog(model, origin, event);
    }
}

/// The model hears that `origin`'s Server offers `selection`'s Model and no
/// other.
pub(crate) fn hear_offered(
    model: &mut crate::client::ClientModel,
    origin: &shaman_protocol::Origin,
    selection: &shaman_protocol::AgentSelection,
) {
    let provider = selection.provider.as_str();
    let entry = shaman_protocol::ProviderModelCatalog {
        models: vec![model_of(provider, selection.model.as_str())],
        ..listed(provider, provider, None, None)
    };
    hear_catalog(model, origin, vec![entry]);
}

/// The Landing's Server answers what it gives a Session naming no Agent, as the
/// model wants to know.
pub(crate) fn answer_new_session_agent(
    model: &mut crate::client::ClientModel,
    said: Option<shaman_protocol::NewSessionAgent>,
) {
    let request = model
        .new_session_agent_wanted()
        .expect("the model wants to know");
    apply(
        model,
        crate::entrance::ClientEvent::NewSessionAgentRead { request, said },
    );
}

/// What a Serving Server keeps of the Peer named `peer_name` that spawned a
/// peer-owned remote Subagent from its Session `parent`.
pub(crate) fn remote_parent(
    peer_name: &str,
    parent: shaman_protocol::SessionId,
) -> shaman_protocol::RemoteParent {
    shaman_protocol::RemoteParent {
        peer_fingerprint: format!("{peer_name}-fp"),
        peer_name: peer_name.to_owned(),
        parent_session_id: parent,
        root_session_id: parent,
        delegator_name: None,
        subagent_name: Some("researcher".to_owned()),
        ancestor_depth: 1,
        origin_max_depth: 4,
        origin_max_concurrent: 10,
        forge: Default::default(),
    }
}

/// A Remote named `name` whose key is `fingerprint`, standing as `status`.
pub(crate) fn remote(
    name: &str,
    fingerprint: &str,
    status: shaman_protocol::RemoteStatus,
) -> shaman_protocol::Remote {
    shaman_protocol::Remote {
        edit_revision: Default::default(),
        name: name.to_owned(),
        fingerprint: fingerprint.to_owned(),
        ways: Vec::new(),
        status,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    }
}

/// A Remote named `name` whose key is `fingerprint`, answering.
pub(crate) fn paired(name: &str, fingerprint: &str) -> shaman_protocol::Remote {
    remote(name, fingerprint, shaman_protocol::RemoteStatus::Available)
}

/// The Pairings of a Client whose own Server's key is `own`, holding each
/// answering Remote `remotes` names by name and key.
pub(crate) fn pairings(own: Option<&str>, remotes: &[(&str, &str)]) -> crate::pairings::Pairings {
    crate::pairings::Pairings::new(
        own.map(str::to_owned),
        &remotes
            .iter()
            .map(|(name, fingerprint)| paired(name, fingerprint))
            .collect::<Vec<_>>(),
    )
}

/// `entry` as a remote brokered Subagent living on the Remote the tree's
/// Server calls `origin`, whose key is `fingerprint`, spawned by a Session
/// there where `parent_origin` names it too.
pub(crate) fn remote_entry(
    mut entry: shaman_protocol::SubagentTreeEntry,
    origin: &str,
    fingerprint: &str,
    parent_origin: Option<&str>,
) -> shaman_protocol::SubagentTreeEntry {
    entry.origin = Some(origin.to_owned());
    entry.origin_fingerprint = Some(fingerprint.to_owned());
    entry.parent_origin = parent_origin.map(str::to_owned);
    entry.brokered = true;
    entry
}

/// A Prompt the Server admitted behind the Turn at work, in place `order`.
pub(crate) fn queued_prompt(text: &str, order: u64) -> shaman_protocol::Prompt {
    shaman_protocol::Prompt {
        id: shaman_protocol::PromptId::new(),
        text: text.to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: shaman_protocol::PromptDelivery::Queue,
        admission_order: shaman_protocol::PromptOrder(order),
        status: shaman_protocol::PromptStatus::Pending,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    }
}
