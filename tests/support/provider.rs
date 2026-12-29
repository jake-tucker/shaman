use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use futures_util::{StreamExt, stream};
use serde_json::Value;
use shaman::pricing::{CacheRates, PromptRates, PromptRatesFuture};
use shaman::protocol::{
    AgentIdentity, AgentSelection, ContextBreakdown, ManualCompaction, ModelDescriptor, ModelId,
    ModelOptionSelection, ProviderId, ProviderKind, ProviderSource, ProviderUnavailability,
    SkillCatalog, SkillCatalogCapabilities, SkillCatalogStatus, SkillDescriptor, SkillId,
    SkillPromptDelivery,
};
use shaman::provider::{
    AttributedProviderEvent, CacheLifetime, ErrandAnswer, ErrandConsumption, ErrandFailed,
    ErrandFuture, ProviderCompactionInput, ProviderDecisionDelivery, ProviderErrand, ProviderError,
    ProviderEvent, ProviderEventAttribution, ProviderEventStream, ProviderFuture, ProviderInput,
    ProviderInterruption, ProviderModelDiscovery, ProviderPrompt, ProviderQuestionnaireDelivery,
    ProviderRuntime, ProviderSession, ProviderSessionConnection, ProviderSessionRequest,
    ProviderSteerInput, ProviderSubagentId, ProviderTurnInput, ProviderWatchId, Report,
    SubagentReport,
};
use tokio::sync::{mpsc, oneshot, watch};

/// What a controlled Provider says fixes each way it can be unavailable, as a
/// real Provider's own check names the fix for what it found.
fn controlled_fix(reason: ProviderUnavailability) -> &'static str {
    match reason {
        ProviderUnavailability::NotInstalled => "install the CLI",
        ProviderUnavailability::NotSignedIn => "sign in to the CLI",
        ProviderUnavailability::IncompatibleVersion => "update the CLI",
        ProviderUnavailability::Unknown => "see the CLI's own documentation",
    }
}

pub struct ControlledProvider {
    starts: mpsc::UnboundedReceiver<StartRequest>,
    errands: mpsc::UnboundedReceiver<ErrandRequest>,
    errand_starts: mpsc::UnboundedReceiver<StartRequest>,
}

#[derive(Clone)]
pub struct ControlledProviderRuntime {
    provider: ProviderId,
    /// The catalog this Provider serves. Shared so a test can withdraw a Model
    /// the way a Provider dropping one from its own catalog does, which is the
    /// only way an Errand Selection resolved against a live catalog can be seen
    /// to be resolved afresh.
    models: Arc<Mutex<Vec<ModelDescriptor>>>,
    /// The Agent Selection this Provider declares for its own Errands — cheap
    /// and fast rather than capable — or nothing while it declares none and
    /// runs Errands at its default Model.
    errand_selection: Arc<Mutex<Option<AgentSelection>>>,
    /// The condition Model discovery reports instead of the catalog, standing
    /// in for a Provider the user has yet to install or sign in to. Shared so a
    /// test can fix it the way a user would and refresh.
    unavailable: Arc<Mutex<Option<ProviderUnavailability>>>,
    /// How many times Shaman has asked this Provider for its Models. Every other
    /// assertion can only establish that a Provider is not selectable; this is
    /// what lets a test see that a Provider was never consulted at all.
    /// Session startup proves its own negative — a start request that never
    /// arrives on the double's channel is directly observable — so discovery is
    /// the one demand that needs counting.
    discoveries: Arc<AtomicUsize>,
    skill_discoveries: Arc<AtomicUsize>,
    skill_refreshes: Arc<AtomicUsize>,
    skill_catalog: Arc<Mutex<Option<SkillCatalog>>>,
    /// Catalogs offered for one directory alone, read before
    /// [`Self::skill_catalog`] for that directory.
    skill_catalogs_in: Arc<Mutex<HashMap<std::path::PathBuf, SkillCatalog>>>,
    skill_catalog_error: Arc<Mutex<Option<String>>>,
    skill_discovery_gate: Arc<Mutex<Option<oneshot::Receiver<()>>>>,
    model_discovery_gate: Arc<Mutex<Option<oneshot::Receiver<()>>>>,
    skill_catalog_invalidations: watch::Sender<u64>,
    /// Whether this Provider declares the per-Subagent stop capability. On by
    /// default, so the neutral suite exercises the capable path; a test proves
    /// the refusal by withdrawing it.
    subagent_stop_offered: Arc<AtomicBool>,
    /// Whether this Provider takes a steer into a Turn already working. On by
    /// default, as every Native Provider does; a test withdraws it to stand
    /// in for an ACP Provider, which takes none.
    steer_offered: Arc<AtomicBool>,
    /// Whether one of this Provider's Sessions may Move. On by default, as
    /// every Native Provider's may; a test withdraws it to stand in for an ACP
    /// Provider, which fixes a session's directory as it opens.
    move_offered: Arc<AtomicBool>,
    /// How far this Provider declares it compacts a Session's context on
    /// request. It takes instructions by default, so the neutral suite
    /// exercises the most capable path, as it does the Subagent stop; a test
    /// proves each refusal by declaring less.
    manual_compaction: Arc<Mutex<ManualCompaction>>,
    /// How long this Provider declares it keeps a Session's Prompt Cache
    /// while idle. None by default, as a Provider that declares nothing has;
    /// a test declares one, at a millisecond scale where it counts down.
    cache_lifetime: Arc<Mutex<CacheLifetime>>,
    /// Whether this Provider declares it launches a process for each Session,
    /// which Shaman stops once the Session has waited idle. Off by default, as
    /// for a Provider whose one process every Session shares; a test
    /// declares it, before any Session starts, to see that process stopped.
    process_per_session: Arc<AtomicBool>,
    /// Whether this Provider knows no prices until its Models have been
    /// listed in this process, as Claude and Copilot know none until their
    /// CLI has listed them, and whether they have been.
    priced_once_listed: Arc<AtomicBool>,
    listed: Arc<AtomicBool>,
    /// Whether this Provider declares it says what fills a Session's context.
    /// On by default, like the Subagent stop; a test proves the refusal by
    /// withdrawing it.
    context_breakdown_offered: Arc<AtomicBool>,
    /// The rates this Provider prices each Model at today, as a pricing
    /// source would state them; none until a test prices one.
    cache_rates: Arc<Mutex<HashMap<ModelId, CacheRates>>>,
    /// The Models this Provider routes each call of to one of its choosing,
    /// as Copilot routes `auto`: those a Selection may name a Routing Tier on.
    routing_models: Arc<Mutex<Vec<ModelId>>>,
    /// What this Provider prices a prompt on each Model at by its size, where
    /// a test states more than its flat cache rates.
    prompt_rates: Arc<Mutex<HashMap<ModelId, PromptRates>>>,
    /// What this Provider prices a prompt on a Model at under a Model Option,
    /// where a test states that the option moves the price, as a context
    /// tier does: the first stated for an option the prompt is sent under
    /// wins over the Model's own.
    option_prompt_rates: Arc<Mutex<Vec<(ModelId, ModelOptionSelection, PromptRates)>>>,
    /// Each Model this Provider was asked the prompt prices of, in order.
    prompt_rate_lookups: Arc<Mutex<Vec<ModelId>>>,
    starts: mpsc::UnboundedSender<StartRequest>,
    errands: mpsc::UnboundedSender<ErrandRequest>,
    /// Where a session-shaped Errand's startup goes. It is kept apart from
    /// `starts` so a test can tell the Provider-side session an Errand opens
    /// from the one the user's own first Turn opens, which arrive at the same
    /// moment and in no fixed order.
    errand_starts: mpsc::UnboundedSender<StartRequest>,
    /// Whether this double fulfils an Errand the way a harness with no one-shot
    /// mode does: by starting a Provider-side session, delivering the one
    /// Prompt, draining for the reply, and discarding the session (ADR 0011).
    session_shaped_errands: Arc<Mutex<bool>>,
    /// Whether this double holds the Errand naming a new Managed Worktree for
    /// the test to answer, as it holds every other Errand. Making a Worktree
    /// waits on that Errand, so a double that held it by default would stall
    /// every test that makes one and never looks at its name: left alone, it
    /// declines the Errand at once, and the Worktree is named as it is
    /// wherever no name is derived.
    worktree_names_held: Arc<AtomicBool>,
    /// Where this Provider says it comes from, as an ACP Provider, where a
    /// test says it is one; a Native Provider otherwise.
    acp_source: Arc<Mutex<Option<ProviderSource>>>,
    /// The name it goes by as an ACP Provider, where a test gives it one.
    acp_name: Arc<std::sync::OnceLock<String>>,
}

pub struct StartRequest {
    request: ProviderSessionRequest,
    response: oneshot::Sender<Result<ProviderSessionConnection, ProviderError>>,
}

/// One Errand this Provider was asked to run, held until the test answers it.
/// Holding one without answering is how a test drives an Errand that times out,
/// because nothing else about a request that is never answered is observable.
pub struct ErrandRequest {
    errand: ProviderErrand,
    response: oneshot::Sender<Result<ErrandAnswer, ErrandFailed>>,
}

/// Holding a gated delivery exposes arbitration while Provider acknowledgement waits.
pub struct QuestionnaireDelivery {
    pub id: shaman::protocol::QuestionnaireId,
    pub submission: shaman::protocol::QuestionnaireSubmission,
    response: Option<oneshot::Sender<Result<(), ProviderError>>>,
}

/// Holding one exposes Decision arbitration while Provider acknowledgement waits.
pub struct DecisionDelivery {
    pub id: shaman::protocol::ApprovalId,
    pub decision: shaman::protocol::Decision,
    response: Option<oneshot::Sender<Result<(), ProviderError>>>,
}

impl DecisionDelivery {
    pub fn reject(self) {
        self.response
            .expect("delivery must be gated")
            .send(Err(ProviderError::decision_rejected(
                "controlled definite rejection",
            )))
            .ok();
    }

    pub fn fail(self) {
        self.response
            .expect("delivery must be gated")
            .send(Err(ProviderError::new("controlled uncertain failure")))
            .ok();
    }

    pub fn succeed(self) {
        if let Some(response) = self.response {
            let _ = response.send(Ok(()));
        }
    }
}

impl QuestionnaireDelivery {
    pub fn reject(self) {
        self.response
            .expect("delivery must be gated")
            .send(Err(ProviderError::questionnaire_rejected(
                "controlled definite rejection",
            )))
            .ok();
    }

    pub fn succeed(self) {
        if let Some(response) = self.response {
            let _ = response.send(Ok(()));
        }
    }
}

pub struct ControlledProviderSession {
    decisions: mpsc::UnboundedReceiver<DecisionDelivery>,
    gate_decisions: Arc<AtomicBool>,
    questionnaires: mpsc::UnboundedReceiver<QuestionnaireDelivery>,
    gate_questionnaires: Arc<AtomicBool>,
    turns: mpsc::UnboundedReceiver<TurnStart>,
    compactions: mpsc::UnboundedReceiver<CompactionRequest>,
    context_breakdowns: mpsc::UnboundedReceiver<ContextBreakdownRequest>,
    steers: mpsc::UnboundedReceiver<TurnSteer>,
    interruptions: mpsc::UnboundedReceiver<TurnInterrupt>,
    subagents_stops: mpsc::UnboundedReceiver<SubagentsStop>,
    subagent_stops: mpsc::UnboundedReceiver<SubagentStop>,
    watches_stops: mpsc::UnboundedReceiver<WatchesStop>,
    subagent_deliveries: mpsc::UnboundedReceiver<SubagentDelivery>,
    posture_updates: mpsc::UnboundedReceiver<PostureUpdate>,
    gate_posture_updates: Arc<AtomicBool>,
    shutdowns: mpsc::UnboundedReceiver<()>,
    shutdown_hold: Arc<tokio::sync::RwLock<()>>,
    events: mpsc::UnboundedSender<ControlledProviderEvent>,
}

pub struct PostureUpdate {
    pub posture: shaman::protocol::ApprovalPosture,
    pub has_active_work: bool,
    response: Option<
        oneshot::Sender<Result<shaman::provider::ProviderPostureApplication, ProviderError>>,
    >,
}

impl PostureUpdate {
    pub fn next_turn(self) {
        self.response
            .expect("posture updates must be gated")
            .send(Ok(shaman::provider::ProviderPostureApplication::NextTurn))
            .ok();
    }

    /// The Provider does not take it.
    pub fn fail(self, message: impl Into<String>) {
        self.response
            .expect("posture updates must be gated")
            .send(Err(ProviderError::new(message)))
            .ok();
    }
}

type ControlledProviderEvent = (
    Result<AttributedProviderEvent, ProviderError>,
    Option<oneshot::Sender<()>>,
);

pub struct PromptOperation {
    input: ProviderTurnInput,
    response: oneshot::Sender<Result<(), ProviderError>>,
}

pub type TurnStart = PromptOperation;

pub struct TurnSteer {
    input: ProviderSteerInput,
    response: oneshot::Sender<Result<(), ProviderError>>,
}

pub struct TurnInterrupt {
    response: oneshot::Sender<Result<ProviderInterruption, ProviderError>>,
}

/// One request that the Provider compact the Session's context now, held
/// until the test answers whether the Provider took it.
pub struct CompactionRequest {
    input: ProviderCompactionInput,
    response: oneshot::Sender<Result<AgentSelection, ProviderError>>,
}

/// One request that the Provider say what fills the Session's context, held
/// until the test answers it.
pub struct ContextBreakdownRequest {
    response: oneshot::Sender<Result<ContextBreakdown, ProviderError>>,
}

impl ContextBreakdownRequest {
    pub fn answer(self, breakdown: ContextBreakdown) {
        let _ = self.response.send(Ok(breakdown));
    }

    pub fn fail(self, message: &str) {
        let _ = self.response.send(Err(ProviderError::new(message)));
    }
}

/// One stop-every-Subagent request — the interrupt that arrives with no Turn
/// active — held until the test answers it.
pub struct SubagentsStop {
    response: oneshot::Sender<Result<(), ProviderError>>,
}

/// One Watch stop request — the interrupt of a Session that is only
/// Monitoring — remembering the Watches it named, held until the test answers
/// it.
pub struct WatchesStop {
    watches: Vec<ProviderWatchId>,
    response: oneshot::Sender<Result<(), ProviderError>>,
}

/// One per-Subagent stop request, remembering the identity it named, held
/// until the test answers it.
pub struct SubagentStop {
    subagent_id: ProviderSubagentId,
    response: oneshot::Sender<Result<(), ProviderError>>,
}

/// Input Shaman delivered to one native Subagent by the identity the double
/// minted for it — a Subagent Report to a native Subagent that delegated
/// through the Broker — held until the test answers it.
pub struct SubagentDelivery {
    subagent_id: ProviderSubagentId,
    input: ProviderInput,
    response: oneshot::Sender<Result<(), ProviderError>>,
}

struct ControlledSessionHandle {
    decisions: mpsc::UnboundedSender<DecisionDelivery>,
    gate_decisions: Arc<AtomicBool>,
    questionnaires: mpsc::UnboundedSender<QuestionnaireDelivery>,
    gate_questionnaires: Arc<AtomicBool>,
    turns: mpsc::UnboundedSender<TurnStart>,
    compactions: mpsc::UnboundedSender<CompactionRequest>,
    context_breakdowns: mpsc::UnboundedSender<ContextBreakdownRequest>,
    steers: mpsc::UnboundedSender<TurnSteer>,
    interruptions: mpsc::UnboundedSender<TurnInterrupt>,
    subagents_stops: mpsc::UnboundedSender<SubagentsStop>,
    subagent_stops: mpsc::UnboundedSender<SubagentStop>,
    watches_stops: mpsc::UnboundedSender<WatchesStop>,
    subagent_deliveries: mpsc::UnboundedSender<SubagentDelivery>,
    posture_updates: mpsc::UnboundedSender<PostureUpdate>,
    gate_posture_updates: Arc<AtomicBool>,
    shutdowns: mpsc::UnboundedSender<()>,
    shutdown_hold: Arc<tokio::sync::RwLock<()>>,
}

impl ControlledProvider {
    pub fn new() -> (Arc<ControlledProviderRuntime>, Self) {
        Self::with_provider(ProviderId::new("controlled"), Vec::new())
    }

    /// A controlled runtime hosted under a chosen Provider identity, serving
    /// the given Model catalog. Lets one server host several distinguishable
    /// doubles side by side.
    pub fn with_provider(
        provider: ProviderId,
        models: Vec<ModelDescriptor>,
    ) -> (Arc<ControlledProviderRuntime>, Self) {
        let (starts_tx, starts_rx) = mpsc::unbounded_channel();
        let (errands_tx, errands_rx) = mpsc::unbounded_channel();
        let (errand_starts_tx, errand_starts_rx) = mpsc::unbounded_channel();
        let (skill_catalog_invalidations, _) = watch::channel(0);
        (
            Arc::new(ControlledProviderRuntime {
                provider,
                models: Arc::new(Mutex::new(models)),
                errand_selection: Arc::new(Mutex::new(None)),
                unavailable: Arc::new(Mutex::new(None)),
                discoveries: Arc::new(AtomicUsize::new(0)),
                skill_discoveries: Arc::new(AtomicUsize::new(0)),
                skill_refreshes: Arc::new(AtomicUsize::new(0)),
                skill_catalog: Arc::new(Mutex::new(None)),
                skill_catalogs_in: Arc::new(Mutex::new(HashMap::new())),
                skill_catalog_error: Arc::new(Mutex::new(None)),
                skill_discovery_gate: Arc::new(Mutex::new(None)),
                model_discovery_gate: Arc::new(Mutex::new(None)),
                skill_catalog_invalidations,
                subagent_stop_offered: Arc::new(AtomicBool::new(true)),
                steer_offered: Arc::new(AtomicBool::new(true)),
                move_offered: Arc::new(AtomicBool::new(true)),
                manual_compaction: Arc::new(Mutex::new(ManualCompaction::WithInstructions)),
                cache_lifetime: Arc::default(),
                process_per_session: Arc::new(AtomicBool::new(false)),
                priced_once_listed: Arc::new(AtomicBool::new(false)),
                listed: Arc::new(AtomicBool::new(false)),
                context_breakdown_offered: Arc::new(AtomicBool::new(true)),
                cache_rates: Arc::default(),
                prompt_rates: Arc::default(),
                option_prompt_rates: Arc::default(),
                prompt_rate_lookups: Arc::default(),
                routing_models: Arc::default(),
                starts: starts_tx,
                errands: errands_tx,
                errand_starts: errand_starts_tx,
                session_shaped_errands: Arc::new(Mutex::new(false)),
                worktree_names_held: Arc::new(AtomicBool::new(false)),
                acp_source: Arc::default(),
                acp_name: Arc::default(),
            }),
            Self {
                starts: starts_rx,
                errands: errands_rx,
                errand_starts: errand_starts_rx,
            },
        )
    }

    pub async fn next_start(&mut self) -> StartRequest {
        self.starts
            .recv()
            .await
            .expect("Provider runtime remains connected")
    }

    /// The Session startup already asked for, without waiting for one. A test
    /// that must show a Provider was *never* asked to begin a Session reads the
    /// absence here rather than waiting out a timeout.
    pub fn try_next_start(&mut self) -> Option<StartRequest> {
        self.starts.try_recv().ok()
    }

    pub async fn next_errand(&mut self) -> ErrandRequest {
        self.errands
            .recv()
            .await
            .expect("Provider runtime remains connected")
    }

    /// The Errand already asked for, without waiting for one. A test that must
    /// show a Provider was *never* asked to run an Errand reads the absence
    /// here rather than waiting out the Errand's timeout.
    pub fn try_next_errand(&mut self) -> Option<ErrandRequest> {
        self.errands.try_recv().ok()
    }

    /// The Provider-side session a session-shaped Errand opened, for a double
    /// put in that mode by
    /// [`ControlledProviderRuntime::run_errands_through_a_session`].
    pub async fn next_errand_start(&mut self) -> StartRequest {
        self.errand_starts
            .recv()
            .await
            .expect("Provider runtime remains connected")
    }
}

impl ControlledProviderRuntime {
    /// Makes this an ACP Provider from `source`, which says whether it is on
    /// where nothing pins it, going by `name`, as a Provider registry hosting
    /// it launches it.
    pub fn declare_acp(&self, source: ProviderSource, name: &str) {
        *self.acp_source.lock().unwrap() = Some(source);
        let _ = self.acp_name.set(name.to_owned());
    }

    /// Stands in for a Provider — an ACP Provider — that takes no steer into
    /// a Turn already working.
    pub fn withdraw_steer(&self) {
        self.steer_offered.store(false, Ordering::SeqCst);
    }

    /// Stands in for a Provider — an ACP Provider — none of whose Sessions
    /// may Move.
    pub fn withdraw_move(&self) {
        self.move_offered.store(false, Ordering::SeqCst);
    }

    /// Withdraws the per-Subagent stop capability, standing in for a Provider
    /// — Copilot today — that offers none.
    pub fn withdraw_subagent_stop(&self) {
        self.subagent_stop_offered.store(false, Ordering::SeqCst);
    }

    /// Stands in for a Provider — Codex — that measures its Context Fill
    /// without saying what fills it.
    pub fn withdraw_context_breakdown(&self) {
        self.context_breakdown_offered
            .store(false, Ordering::SeqCst);
    }

    /// Prices `model` at `rates` from here on, standing in for a Provider
    /// whose pricing source states them.
    pub fn price_cache(&self, model: ModelId, rates: CacheRates) {
        self.cache_rates
            .lock()
            .expect("controlled Provider cache rates lock is not poisoned")
            .insert(model, rates);
    }

    /// Has this Provider route each call on `model` from here on, or run it
    /// as itself again where `routes` is false.
    pub fn declare_routing(&self, model: ModelId, routes: bool) {
        let mut routing = self
            .routing_models
            .lock()
            .expect("controlled Provider routing lock is not poisoned");
        routing.retain(|routed| *routed != model);
        if routes {
            routing.push(model);
        }
    }

    /// Prices a prompt on `model` at `rates` from here on, standing in for a
    /// Provider whose prices step up for a long context or list a cache kept
    /// an hour apart.
    pub fn price_prompts(&self, model: ModelId, rates: PromptRates) {
        self.prompt_rates
            .lock()
            .expect("controlled Provider prompt rates lock is not poisoned")
            .insert(model, rates);
    }

    /// Prices a prompt on `model` sent under `option` at `rates` from here
    /// on, standing in for a Provider — Copilot's context tier — whose price
    /// a Model Option moves.
    pub fn price_prompts_under(
        &self,
        model: ModelId,
        option: ModelOptionSelection,
        rates: PromptRates,
    ) {
        self.option_prompt_rates
            .lock()
            .expect("controlled Provider option prompt rates lock is not poisoned")
            .push((model, option, rates));
    }

    /// How many times this Provider has been asked the prompt prices of
    /// `model`.
    pub fn prompt_rate_lookups(&self, model: &ModelId) -> usize {
        self.prompt_rate_lookups
            .lock()
            .expect("controlled Provider prompt rate lookups lock is not poisoned")
            .iter()
            .filter(|asked| *asked == model)
            .count()
    }

    /// Declares how far this Provider compacts on request from here on,
    /// standing in for a Provider — Codex takes no instructions — that offers
    /// less than the default.
    pub fn declare_manual_compaction(&self, level: ManualCompaction) {
        *self
            .manual_compaction
            .lock()
            .expect("controlled Provider manual Compaction lock is not poisoned") = level;
    }

    /// Declares how long this Provider keeps a Session's Prompt Cache while
    /// idle from here on. A reported lifetime's moments are emitted as
    /// [`ProviderEvent::PromptCacheLapseReported`] with a Turn's output.
    pub fn declare_cache_lifetime(&self, lifetime: CacheLifetime) {
        *self
            .cache_lifetime
            .lock()
            .expect("controlled Provider Cache Lifetime lock is not poisoned") = lifetime;
    }

    /// Declares this Provider launches a process for each Session from here
    /// on, standing in for Claude or Codex, whose idle process Shaman stops. An
    /// actor reads it as it starts.
    pub fn declare_process_per_session(&self) {
        self.process_per_session.store(true, Ordering::SeqCst);
    }

    /// Has this Provider state no prices from here on until its Models have
    /// been listed, standing in for Claude and Copilot, which know none until
    /// their CLI has listed them in the running process.
    pub fn price_only_once_listed(&self) {
        self.priced_once_listed.store(true, Ordering::SeqCst);
    }

    pub fn offer_skills(&self, catalog: SkillCatalog) {
        *self
            .skill_catalog
            .lock()
            .expect("controlled Provider Skill Catalog lock is not poisoned") = Some(catalog);
    }

    /// Offers `catalog` as the Skill Catalog of its own Execution Directory
    /// alone, so a test can tell one directory's Skills from another's.
    pub fn offer_skills_in(&self, catalog: SkillCatalog) {
        self.skill_catalogs_in
            .lock()
            .expect("controlled Provider Skill Catalog lock is not poisoned")
            .insert(catalog.execution_directory.path.clone(), catalog);
    }

    pub fn fail_skill_discovery(&self, message: impl Into<String>) {
        *self
            .skill_catalog_error
            .lock()
            .expect("controlled Provider Skill error lock is not poisoned") = Some(message.into());
    }

    pub fn clear_skill_discovery_failure(&self) {
        *self
            .skill_catalog_error
            .lock()
            .expect("controlled Provider Skill error lock is not poisoned") = None;
    }

    pub fn invalidate_skill_catalog(&self) {
        self.skill_catalog_invalidations.send_modify(|generation| {
            *generation = generation.saturating_add(1);
        });
    }

    pub fn skill_discoveries(&self) -> usize {
        self.skill_discoveries.load(Ordering::SeqCst)
    }

    pub fn skill_refreshes(&self) -> usize {
        self.skill_refreshes.load(Ordering::SeqCst)
    }

    pub fn block_next_skill_discovery(&self) -> oneshot::Sender<()> {
        let (release, blocked) = oneshot::channel();
        let replaced = self
            .skill_discovery_gate
            .lock()
            .expect("controlled Provider Skill gate lock is not poisoned")
            .replace(blocked);
        assert!(
            replaced.is_none(),
            "only one Skill discovery may be blocked"
        );
        release
    }

    /// Holds the next Model discovery open until the returned sender is used
    /// or dropped, so a test can see what Shaman serves while a Provider has not
    /// yet answered.
    pub fn block_next_model_discovery(&self) -> oneshot::Sender<()> {
        let (release, blocked) = oneshot::channel();
        let replaced = self
            .model_discovery_gate
            .lock()
            .expect("controlled Provider Model gate lock is not poisoned")
            .replace(blocked);
        assert!(
            replaced.is_none(),
            "only one Model discovery may be blocked"
        );
        release
    }

    /// Makes Model discovery report `reason`, or — with `None` — serve the
    /// catalog again, as a user fixing the condition outside Shaman would.
    pub fn set_unavailable(&self, reason: Option<ProviderUnavailability>) {
        *self
            .unavailable
            .lock()
            .expect("controlled Provider availability lock is not poisoned") = reason;
    }

    /// How many times Shaman has asked this Provider for its Models.
    pub fn model_discoveries(&self) -> usize {
        self.discoveries.load(Ordering::SeqCst)
    }

    /// Declares the Agent Selection this Provider runs its Errands under, as a
    /// real runtime declares the Model it knows to be cheap and the least
    /// effort it publishes.
    pub fn declare_errand_selection(&self, selection: AgentSelection) {
        *self
            .errand_selection
            .lock()
            .expect("controlled Provider Errand Selection lock is not poisoned") = Some(selection);
    }

    /// Drops `model` from the catalog this Provider serves, the way a Provider
    /// withdrawing a Model from its own catalog does. The next discovery is
    /// what makes the withdrawal visible to Shaman.
    pub fn withdraw_model(&self, model: &ModelId) {
        self.models
            .lock()
            .expect("controlled Provider catalog lock is not poisoned")
            .retain(|candidate| &candidate.id != model);
    }

    /// Makes this double stand in for a Provider whose harness has no one-shot
    /// mode: an Errand is fulfilled by starting a Provider-side session,
    /// delivering the one Prompt, draining for the reply, and discarding the
    /// session. Which path ran is the runtime's own business, so nothing Shaman
    /// asks of it changes.
    pub fn run_errands_through_a_session(&self) {
        *self
            .session_shaped_errands
            .lock()
            .expect("controlled Provider Errand mode lock is not poisoned") = true;
    }

    /// Holds each Errand naming a new Managed Worktree for the test to
    /// answer, where this double otherwise declines it at once.
    pub fn hold_worktree_name_errands(&self) {
        self.worktree_names_held.store(true, Ordering::SeqCst);
    }
}

/// Whether `errand` asks for a new Managed Worktree's name: the one Errand
/// that asks for a branch and nothing else.
fn names_a_worktree(errand: &ProviderErrand) -> bool {
    errand.schema["properties"]
        .as_object()
        .is_some_and(|asked| asked.len() == 1 && asked.contains_key("branch"))
}

impl ErrandRequest {
    /// The whole Errand as the Provider was asked it.
    pub fn errand(&self) -> &ProviderErrand {
        &self.errand
    }

    pub fn prompt(&self) -> &str {
        &self.errand.prompt
    }

    pub fn schema(&self) -> &Value {
        &self.errand.schema
    }

    pub fn selection(&self) -> &AgentSelection {
        &self.errand.selection
    }

    pub fn execution_directory(&self) -> &std::path::Path {
        &self.errand.execution_directory
    }

    pub fn succeed(self, reply: Value) {
        self.succeed_consuming(reply, ErrandConsumption::default());
    }

    /// Answers with `reply`, saying giving it consumed `consumption`.
    pub fn succeed_consuming(self, reply: Value, consumption: ErrandConsumption) {
        self.response
            .send(Ok(ErrandAnswer { reply, consumption }))
            .unwrap_or_else(|_| panic!("Provider Errand response remains connected"));
    }

    /// Waits until whoever asked for the Errand has given up on it.
    pub async fn abandoned(&mut self) {
        self.response.closed().await;
    }

    pub fn fail(self, message: impl Into<String>) {
        self.fail_consuming(message, ErrandConsumption::default());
    }

    /// Fails with `message`, saying the attempt still consumed `consumption`,
    /// as a call that reached the Model before failing may have.
    pub fn fail_consuming(self, message: impl Into<String>, consumption: ErrandConsumption) {
        self.response
            .send(Err(ErrandFailed::measured(
                ProviderError::new(message),
                consumption,
            )))
            .unwrap_or_else(|_| panic!("Provider Errand response remains connected"));
    }
}

impl StartRequest {
    pub fn execution_directory(&self) -> &std::path::Path {
        &self.request.execution_directory
    }

    pub fn resume_state(&self) -> Option<&shaman::provider::ProviderResumeState> {
        self.request.resume_state.as_ref()
    }

    pub fn approval_posture(&self) -> Option<&shaman::protocol::ApprovalPosture> {
        self.request.approval_posture.as_ref()
    }

    /// The Broker endpoint and bearer token this start was handed beside its
    /// posture, or nothing while the Broker is off.
    pub fn broker(&self) -> Option<&shaman::provider::BrokerHandoff> {
        self.request.broker.as_ref()
    }

    pub fn succeed(self, identity: AgentIdentity) -> ControlledProviderSession {
        self.succeed_with_resume(identity, None)
    }

    pub fn succeed_with_resume(
        self,
        identity: AgentIdentity,
        resume: Option<shaman::provider::ProviderResumeState>,
    ) -> ControlledProviderSession {
        let (decisions_tx, decisions_rx) = mpsc::unbounded_channel();
        let gate_decisions = Arc::new(AtomicBool::new(false));
        let (questionnaires_tx, questionnaires_rx) = mpsc::unbounded_channel();
        let gate_questionnaires = Arc::new(AtomicBool::new(false));
        let (turns_tx, turns_rx) = mpsc::unbounded_channel();
        let (compactions_tx, compactions_rx) = mpsc::unbounded_channel();
        let (context_breakdowns_tx, context_breakdowns_rx) = mpsc::unbounded_channel();
        let (steers_tx, steers_rx) = mpsc::unbounded_channel();
        let (interruptions_tx, interruptions_rx) = mpsc::unbounded_channel();
        let (subagents_stops_tx, subagents_stops_rx) = mpsc::unbounded_channel();
        let (subagent_stops_tx, subagent_stops_rx) = mpsc::unbounded_channel();
        let (watches_stops_tx, watches_stops_rx) = mpsc::unbounded_channel();
        let (subagent_deliveries_tx, subagent_deliveries_rx) = mpsc::unbounded_channel();
        let (posture_updates_tx, posture_updates_rx) = mpsc::unbounded_channel();
        let gate_posture_updates = Arc::new(AtomicBool::new(false));
        let (shutdowns_tx, shutdowns_rx) = mpsc::unbounded_channel();
        let shutdown_hold = Arc::new(tokio::sync::RwLock::new(()));
        let (events_tx, events_rx) = mpsc::unbounded_channel::<ControlledProviderEvent>();
        let events: ProviderEventStream = Box::pin(stream::unfold(events_rx, |mut events| async {
            events.recv().await.map(|(event, observed)| {
                if let Some(observed) = observed {
                    let _ = observed.send(());
                }
                (event, events)
            })
        }));
        self.response
            .send(Ok(ProviderSessionConnection::new(
                identity,
                resume,
                Arc::new(ControlledSessionHandle {
                    decisions: decisions_tx,
                    gate_decisions: gate_decisions.clone(),
                    questionnaires: questionnaires_tx,
                    gate_questionnaires: gate_questionnaires.clone(),
                    turns: turns_tx,
                    compactions: compactions_tx,
                    context_breakdowns: context_breakdowns_tx,
                    steers: steers_tx,
                    interruptions: interruptions_tx,
                    subagents_stops: subagents_stops_tx,
                    subagent_stops: subagent_stops_tx,
                    watches_stops: watches_stops_tx,
                    subagent_deliveries: subagent_deliveries_tx,
                    posture_updates: posture_updates_tx,
                    gate_posture_updates: gate_posture_updates.clone(),
                    shutdowns: shutdowns_tx,
                    shutdown_hold: shutdown_hold.clone(),
                }),
                events,
            )))
            .unwrap_or_else(|_| panic!("Provider startup response remains connected"));
        ControlledProviderSession {
            decisions: decisions_rx,
            gate_decisions,
            questionnaires: questionnaires_rx,
            gate_questionnaires,
            turns: turns_rx,
            compactions: compactions_rx,
            context_breakdowns: context_breakdowns_rx,
            steers: steers_rx,
            interruptions: interruptions_rx,
            subagents_stops: subagents_stops_rx,
            subagent_stops: subagent_stops_rx,
            watches_stops: watches_stops_rx,
            subagent_deliveries: subagent_deliveries_rx,
            posture_updates: posture_updates_rx,
            gate_posture_updates,
            shutdowns: shutdowns_rx,
            shutdown_hold,
            events: events_tx,
        }
    }

    pub fn fail(self, message: impl Into<String>) {
        self.response
            .send(Err(ProviderError::new(message)))
            .unwrap_or_else(|_| panic!("Provider startup response remains connected"));
    }

    /// Fails the startup the way a Provider whose CLI the user has yet to
    /// install or sign in to does: with the condition typed on the failure,
    /// and what fixes it beside.
    pub fn fail_unavailable(self, reason: ProviderUnavailability, message: impl Into<String>) {
        self.response
            .send(Err(ProviderError::unavailable(
                reason,
                message,
                controlled_fix(reason),
            )))
            .unwrap_or_else(|_| panic!("Provider startup response remains connected"));
    }
}

impl ControlledProviderSession {
    pub fn gate_posture_updates(&self) {
        self.gate_posture_updates.store(true, Ordering::SeqCst);
    }

    pub async fn next_posture_update(&mut self) -> PostureUpdate {
        self.posture_updates
            .recv()
            .await
            .expect("Provider remains connected")
    }

    pub fn drain_posture_updates(&mut self) {
        while self.posture_updates.try_recv().is_ok() {}
    }

    pub async fn next_decision(
        &mut self,
    ) -> (shaman::protocol::ApprovalId, shaman::protocol::Decision) {
        let delivery = self.next_decision_delivery().await;
        let result = (delivery.id, delivery.decision);
        delivery.succeed();
        result
    }

    pub fn gate_decision_deliveries(&self) {
        self.gate_decisions.store(true, Ordering::SeqCst);
    }

    pub async fn next_decision_delivery(&mut self) -> DecisionDelivery {
        self.decisions
            .recv()
            .await
            .expect("Provider remains connected")
    }

    /// The Decision already delivered, without waiting for one. A test that
    /// must show a Provider was *never* handed a Decision reads the absence
    /// here rather than waiting out a timeout.
    pub fn try_next_decision(&mut self) -> Option<DecisionDelivery> {
        self.decisions.try_recv().ok()
    }

    pub async fn next_questionnaire_submission(
        &mut self,
    ) -> (
        shaman::protocol::QuestionnaireId,
        shaman::protocol::QuestionnaireSubmission,
    ) {
        let delivery = self.next_questionnaire_delivery().await;
        let result = (delivery.id, delivery.submission.clone());
        delivery.succeed();
        result
    }

    pub fn gate_questionnaire_deliveries(&self) {
        self.gate_questionnaires.store(true, Ordering::SeqCst);
    }

    pub fn ungate_questionnaire_deliveries(&self) {
        self.gate_questionnaires.store(false, Ordering::SeqCst);
    }

    pub async fn next_questionnaire_delivery(&mut self) -> QuestionnaireDelivery {
        self.questionnaires
            .recv()
            .await
            .expect("Provider remains connected")
    }

    /// The Answer already delivered, without waiting for one. A test that
    /// must show a Provider was *never* handed an Answer reads the absence
    /// here rather than waiting out a timeout.
    pub fn try_next_questionnaire_delivery(&mut self) -> Option<QuestionnaireDelivery> {
        self.questionnaires.try_recv().ok()
    }

    pub async fn next_turn(&mut self) -> TurnStart {
        self.turns
            .recv()
            .await
            .expect("Provider Session remains connected")
    }

    /// The Turn already started on this Provider Session, without waiting for
    /// one. A test that must show a Provider was *never* asked to run a Turn
    /// reads the absence here rather than waiting out a timeout.
    pub fn try_next_turn(&mut self) -> Option<TurnStart> {
        self.turns.try_recv().ok()
    }

    pub async fn next_compaction(&mut self) -> CompactionRequest {
        self.compactions
            .recv()
            .await
            .expect("test Provider Session remains connected")
    }

    pub async fn next_context_breakdown(&mut self) -> ContextBreakdownRequest {
        self.context_breakdowns
            .recv()
            .await
            .expect("test Provider Session remains connected")
    }

    pub fn try_next_compaction(&mut self) -> Option<CompactionRequest> {
        self.compactions.try_recv().ok()
    }

    pub async fn next_steer(&mut self) -> TurnSteer {
        self.steers
            .recv()
            .await
            .expect("Provider Session remains connected")
    }

    /// The steer already delivered, without waiting for one. A test that must
    /// show a Provider was *never* steered reads the absence here rather than
    /// waiting out a timeout.
    pub fn try_next_steer(&mut self) -> Option<TurnSteer> {
        self.steers.try_recv().ok()
    }

    pub async fn next_interrupt(&mut self) -> TurnInterrupt {
        self.interruptions
            .recv()
            .await
            .expect("Provider Session remains connected")
    }

    /// The interrupt already asked for, without waiting for one. A test that
    /// must show a Provider was *never* asked to interrupt its Turn reads the
    /// absence here rather than waiting out a timeout.
    pub fn try_next_interrupt(&mut self) -> Option<TurnInterrupt> {
        self.interruptions.try_recv().ok()
    }

    pub async fn next_subagents_stop(&mut self) -> SubagentsStop {
        self.subagents_stops
            .recv()
            .await
            .expect("Provider Session remains connected")
    }

    pub async fn next_subagent_stop(&mut self) -> SubagentStop {
        self.subagent_stops
            .recv()
            .await
            .expect("Provider Session remains connected")
    }

    /// The per-Subagent stop already asked for, without waiting for one. A
    /// test that must show a Provider was *never* asked to stop a Subagent
    /// reads the absence here rather than waiting out a timeout.
    pub fn try_next_subagent_stop(&mut self) -> Option<SubagentStop> {
        self.subagent_stops.try_recv().ok()
    }

    pub async fn next_watches_stop(&mut self) -> WatchesStop {
        self.watches_stops
            .recv()
            .await
            .expect("Provider Session remains connected")
    }

    /// The Watch stop already asked for, without waiting for one. A test that
    /// must show a Provider was *never* asked to stop a Watch reads the
    /// absence here rather than waiting out a timeout.
    pub fn try_next_watches_stop(&mut self) -> Option<WatchesStop> {
        self.watches_stops.try_recv().ok()
    }

    /// Waits for Shaman to shut this Provider Session down, as it does when it
    /// closes the Provider actor that held it — the Session's deletion, say.
    pub async fn next_shutdown(&mut self) {
        self.shutdowns
            .recv()
            .await
            .expect("Shaman shuts the Provider Session down rather than dropping it");
    }

    /// Keeps this Provider Session's shutdown from finishing until the answer
    /// is dropped, as a Provider process slow to exit keeps it. Shaman is told
    /// of the shutdown it asks for all the same ([`Self::next_shutdown`]).
    pub fn hold_shutdown(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.shutdown_hold
            .clone()
            .try_write_owned()
            .expect("nothing else holds or awaits this Provider Session's shutdown")
    }

    /// Whether Shaman has already shut this Provider Session down, without
    /// waiting. A test that must show a Provider Session was *never* shut down
    /// reads the absence here rather than waiting out a timeout.
    pub fn was_shut_down(&mut self) -> bool {
        self.shutdowns.try_recv().is_ok()
    }

    /// The next input Shaman delivers to one of this Provider's native
    /// Subagents by identity.
    pub async fn next_subagent_delivery(&mut self) -> SubagentDelivery {
        self.subagent_deliveries
            .recv()
            .await
            .expect("Provider Session remains connected")
    }

    pub fn emit(&self, event: ProviderEvent) {
        self.events
            .send((Ok(event.into()), None))
            .expect("Provider event stream remains connected");
    }

    /// Emits one event carrying an explicit attribution, the way a Provider
    /// names the Session an event lands in when it is not the owning one.
    pub async fn emit_attributed_and_wait_until_observed(
        &self,
        attribution: ProviderEventAttribution,
        event: ProviderEvent,
    ) {
        let (observed, wait) = oneshot::channel();
        self.events
            .send((
                Ok(AttributedProviderEvent { attribution, event }),
                Some(observed),
            ))
            .expect("Provider event stream remains connected");
        wait.await
            .expect("Provider actor observes the controlled event");
    }

    pub async fn emit_and_wait_until_observed(&self, event: ProviderEvent) {
        self.emit_attributed_and_wait_until_observed(
            ProviderEventAttribution::OwningSession,
            event,
        )
        .await;
    }
}

impl PromptOperation {
    /// The text of the Prompt — or Delegation — this Turn began with. A Turn
    /// Subagent Reports alone began has none, which a test asking for one is
    /// wrong about.
    pub fn prompt(&self) -> &str {
        &self.begun_with().text
    }

    pub fn skill_invocations(&self) -> &[shaman::provider::ProviderSkillInvocation] {
        &self.begun_with().skill_invocations
    }

    /// The Attachments the Prompt this Turn began with carried, bytes and
    /// all, in the order their labels stand in its text.
    pub fn attachments(&self) -> &[shaman::provider::ProviderAttachment] {
        &self.begun_with().attachments
    }

    /// Whether a Prompt or Delegation stands in this Turn's input, beside any
    /// Reports at its head.
    pub fn has_prompt(&self) -> bool {
        self.input.input.prompt.is_some()
    }

    /// The Reports at the head of this Turn's input, in the order Shaman
    /// delivered them — the whole input of a Continuation a Report woke.
    pub fn reports(&self) -> &[Report] {
        &self.input.input.reports
    }

    fn begun_with(&self) -> &ProviderPrompt {
        self.input
            .input
            .prompt
            .as_ref()
            .unwrap_or_else(|| panic!("the Turn began with Reports alone: {:?}", self.input))
    }

    pub fn selection(&self) -> &shaman::protocol::AgentSelection {
        &self.input.selection
    }

    pub fn approval_posture(&self) -> Option<&shaman::protocol::ApprovalPosture> {
        self.input.approval_posture.as_ref()
    }

    pub fn succeed(self) {
        self.response
            .send(Ok(()))
            .unwrap_or_else(|_| panic!("Provider Prompt operation response remains connected"));
    }

    pub fn fail(self, message: impl Into<String>) {
        self.response
            .send(Err(ProviderError::new(message)))
            .unwrap_or_else(|_| panic!("Provider Prompt operation response remains connected"));
    }

    pub fn reject_selection(self, message: impl Into<String>) {
        self.response
            .send(Err(ProviderError::selection_rejected(message)))
            .unwrap_or_else(|_| panic!("Provider Prompt operation response remains connected"));
    }
}

impl CompactionRequest {
    pub fn input(&self) -> &ProviderCompactionInput {
        &self.input
    }

    /// The Provider takes the request, compacting under the Selection it was
    /// asked to.
    pub fn succeed(self) {
        let selection = self.input.selection.clone();
        self.succeed_under(selection);
    }

    /// The Provider takes the request, compacting under `selection` — the one
    /// it has in force — whatever it was asked to.
    pub fn succeed_under(self, selection: AgentSelection) {
        self.response
            .send(Ok(selection))
            .unwrap_or_else(|_| panic!("Provider Compaction response remains connected"));
    }

    pub fn fail(self, message: impl Into<String>) {
        self.response
            .send(Err(ProviderError::new(message)))
            .unwrap_or_else(|_| panic!("Provider Compaction response remains connected"));
    }
}

impl TurnSteer {
    /// The text of the Prompt this steer delivered. A steer that delivered a
    /// Subagent Report carries none.
    pub fn prompt(&self) -> &str {
        &self.steered_with().text
    }

    pub fn skill_invocations(&self) -> &[shaman::provider::ProviderSkillInvocation] {
        &self.steered_with().skill_invocations
    }

    /// The Attachments the steer Prompt carried, bytes and all, in the order
    /// their labels stand in its text.
    pub fn attachments(&self) -> &[shaman::provider::ProviderAttachment] {
        &self.steered_with().attachments
    }

    /// The Reports this steer delivered into the working Turn.
    pub fn reports(&self) -> &[Report] {
        &self.input.input.reports
    }

    fn steered_with(&self) -> &ProviderPrompt {
        self.input
            .input
            .prompt
            .as_ref()
            .unwrap_or_else(|| panic!("the steer delivered Reports alone: {:?}", self.input))
    }

    pub fn succeed(self) {
        self.response
            .send(Ok(()))
            .unwrap_or_else(|_| panic!("Provider steer operation response remains connected"));
    }

    pub fn fail(self, message: impl Into<String>) {
        self.response
            .send(Err(ProviderError::new(message)))
            .unwrap_or_else(|_| panic!("Provider steer operation response remains connected"));
    }
}

impl TurnInterrupt {
    /// The Provider stopped the work the interrupt was for.
    pub fn succeed(self) {
        self.response
            .send(Ok(ProviderInterruption::Stopped))
            .unwrap_or_else(|_| panic!("Provider interruption response remains connected"));
    }

    /// The Provider found the work the interrupt was for already ended, and
    /// stopped nothing: it ends as it ended.
    pub fn already_ended(self) {
        self.response
            .send(Ok(ProviderInterruption::AlreadyEnded))
            .unwrap_or_else(|_| panic!("Provider interruption response remains connected"));
    }

    /// The Provider could not be asked to stop the work at all.
    pub fn fail(self, message: impl Into<String>) {
        self.response
            .send(Err(ProviderError::new(message)))
            .unwrap_or_else(|_| panic!("Provider interruption response remains connected"));
    }
}

impl SubagentsStop {
    pub fn succeed(self) {
        self.response
            .send(Ok(()))
            .unwrap_or_else(|_| panic!("Provider Subagent stop response remains connected"));
    }
}

impl WatchesStop {
    /// The Provider identities of the Watches the stop named, as the test
    /// minted them, in the order they were named.
    pub fn watches(&self) -> Vec<&str> {
        self.watches.iter().map(ProviderWatchId::as_str).collect()
    }

    pub fn succeed(self) {
        self.response
            .send(Ok(()))
            .unwrap_or_else(|_| panic!("Provider Watch stop response remains connected"));
    }

    pub fn fail(self, message: impl Into<String>) {
        self.response
            .send(Err(ProviderError::new(message)))
            .unwrap_or_else(|_| panic!("Provider Watch stop response remains connected"));
    }
}

impl SubagentDelivery {
    /// The Provider identity the delivery named, as the test minted it.
    pub fn subagent(&self) -> &str {
        self.subagent_id.as_str()
    }

    /// The Subagent Reports delivered, in the order Shaman delivered them.
    pub fn reports(&self) -> &[Report] {
        &self.input.reports
    }

    pub fn succeed(self) {
        self.response
            .send(Ok(()))
            .unwrap_or_else(|_| panic!("Provider Subagent delivery response remains connected"));
    }

    pub fn fail(self, message: impl Into<String>) {
        self.response
            .send(Err(ProviderError::new(message)))
            .unwrap_or_else(|_| panic!("Provider Subagent delivery response remains connected"));
    }
}

impl SubagentStop {
    /// The Provider identity the stop named, as the test minted it.
    pub fn subagent(&self) -> &str {
        self.subagent_id.as_str()
    }

    pub fn succeed(self) {
        self.response
            .send(Ok(()))
            .unwrap_or_else(|_| panic!("Provider Subagent stop response remains connected"));
    }

    pub fn fail(self, message: impl Into<String>) {
        self.response
            .send(Err(ProviderError::new(message)))
            .unwrap_or_else(|_| panic!("Provider Subagent stop response remains connected"));
    }
}

impl ProviderRuntime for ControlledProviderRuntime {
    fn provider_id(&self) -> ProviderId {
        self.provider.clone()
    }

    // The wire identifier doubles as the display name so tests keep asserting
    // one vocabulary per double.
    fn display_name(&self) -> &str {
        self.acp_name
            .get()
            .map_or(self.provider.as_str(), String::as_str)
    }

    fn kind(&self) -> ProviderKind {
        if self.acp_source.lock().unwrap().is_some() {
            ProviderKind::Acp
        } else {
            ProviderKind::Native
        }
    }

    fn source(&self) -> ProviderSource {
        self.acp_source
            .lock()
            .unwrap()
            .unwrap_or(ProviderSource::Native)
    }

    fn supports_subagent_stop(&self) -> bool {
        self.subagent_stop_offered.load(Ordering::SeqCst)
    }

    fn supports_steer(&self) -> bool {
        self.steer_offered.load(Ordering::SeqCst)
    }

    fn supports_move(&self) -> bool {
        self.move_offered.load(Ordering::SeqCst)
    }

    fn manual_compaction(&self) -> ManualCompaction {
        *self
            .manual_compaction
            .lock()
            .expect("controlled Provider manual Compaction lock is not poisoned")
    }

    fn offers_context_breakdown(&self) -> bool {
        self.context_breakdown_offered.load(Ordering::SeqCst)
    }

    fn takes_routing_tier(&self, model: &ModelId) -> bool {
        self.routing_models
            .lock()
            .expect("controlled Provider routing lock is not poisoned")
            .contains(model)
    }

    fn cache_lifetime(&self) -> CacheLifetime {
        *self
            .cache_lifetime
            .lock()
            .expect("controlled Provider Cache Lifetime lock is not poisoned")
    }

    fn launches_a_process_per_session(&self) -> bool {
        self.process_per_session.load(Ordering::SeqCst)
    }

    /// The prices a test stated for `model` under one of `options`, or else
    /// by prompt size, or else its flat cache rates at every size.
    fn prompt_rates<'a>(
        &'a self,
        model: &'a ModelId,
        options: &'a [ModelOptionSelection],
    ) -> PromptRatesFuture<'a> {
        if self.priced_once_listed.load(Ordering::SeqCst) && !self.listed.load(Ordering::SeqCst) {
            return Box::pin(async { None });
        }
        self.prompt_rate_lookups
            .lock()
            .expect("controlled Provider prompt rate lookups lock is not poisoned")
            .push(model.clone());
        let stated = self
            .option_prompt_rates
            .lock()
            .expect("controlled Provider option prompt rates lock is not poisoned")
            .iter()
            .find(|(priced, option, _)| priced == model && options.contains(option))
            .map(|(_, _, rates)| rates.clone())
            .or_else(|| {
                self.prompt_rates
                    .lock()
                    .expect("controlled Provider prompt rates lock is not poisoned")
                    .get(model)
                    .cloned()
            })
            .or_else(|| {
                self.cache_rates
                    .lock()
                    .expect("controlled Provider cache rates lock is not poisoned")
                    .get(model)
                    .copied()
                    .map(PromptRates::flat)
            });
        Box::pin(async move { stated })
    }

    fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
        self.discoveries.fetch_add(1, Ordering::SeqCst);
        let models = self
            .models
            .lock()
            .expect("controlled Provider catalog lock is not poisoned")
            .clone();
        let unavailable = *self
            .unavailable
            .lock()
            .expect("controlled Provider availability lock is not poisoned");
        let blocked = self
            .model_discovery_gate
            .lock()
            .expect("controlled Provider Model gate lock is not poisoned")
            .take();
        let provider = self.provider.clone();
        let listed = self.listed.clone();
        Box::pin(async move {
            if let Some(blocked) = blocked {
                let _ = blocked.await;
            }
            if unavailable.is_none() {
                listed.store(true, Ordering::SeqCst);
            }
            match unavailable {
                Some(reason) => Err(ProviderError::unavailable(
                    reason,
                    format!("the {provider} CLI is {}", reason.label()),
                    controlled_fix(reason),
                )),
                None => Ok(ProviderModelDiscovery::new(models)),
            }
        })
    }

    fn skill_catalog(&self, workspace: &std::path::Path) -> ProviderFuture<'_, SkillCatalog> {
        self.skill_discoveries.fetch_add(1, Ordering::SeqCst);
        let catalog = self
            .skill_catalogs_in
            .lock()
            .expect("controlled Provider Skill Catalog lock is not poisoned")
            .get(workspace)
            .cloned()
            .or_else(|| {
                self.skill_catalog
                    .lock()
                    .expect("controlled Provider Skill Catalog lock is not poisoned")
                    .clone()
            });
        let error = self
            .skill_catalog_error
            .lock()
            .expect("controlled Provider Skill error lock is not poisoned")
            .clone();
        let blocked = self
            .skill_discovery_gate
            .lock()
            .expect("controlled Provider Skill gate lock is not poisoned")
            .take();
        let provider = self.provider.clone();
        let workspace = workspace.to_owned();
        Box::pin(async move {
            if let Some(blocked) = blocked {
                let _ = blocked.await;
            }
            if let Some(error) = error {
                return Err(ProviderError::new(error));
            }
            Ok(catalog.unwrap_or_else(|| fixture_skill_catalog(provider, workspace)))
        })
    }

    fn refresh_skill_catalog(
        &self,
        workspace: &std::path::Path,
    ) -> ProviderFuture<'_, SkillCatalog> {
        self.skill_refreshes.fetch_add(1, Ordering::SeqCst);
        self.skill_catalog(workspace)
    }

    fn subscribe_skill_catalog_invalidations(&self) -> Option<watch::Receiver<u64>> {
        Some(self.skill_catalog_invalidations.subscribe())
    }

    fn start_session(
        &self,
        request: ProviderSessionRequest,
    ) -> ProviderFuture<'_, ProviderSessionConnection> {
        dispatch_start(self.starts.clone(), request)
    }

    fn errand_selection(&self) -> Option<AgentSelection> {
        self.errand_selection
            .lock()
            .expect("controlled Provider Errand Selection lock is not poisoned")
            .clone()
    }

    fn run_errand(&self, errand: ProviderErrand) -> ErrandFuture<'_> {
        if names_a_worktree(&errand) && !self.worktree_names_held.load(Ordering::SeqCst) {
            return Box::pin(async {
                Err(ProviderError::new("this test derives no Worktree name").into())
            });
        }
        if *self
            .session_shaped_errands
            .lock()
            .expect("controlled Provider Errand mode lock is not poisoned")
        {
            let starts = self.errand_starts.clone();
            return Box::pin(
                async move { Ok(run_errand_through_a_session(starts, errand).await?) },
            );
        }
        let errands = self.errands.clone();
        Box::pin(async move {
            let (response_tx, response_rx) = oneshot::channel();
            errands
                .send(ErrandRequest {
                    errand,
                    response: response_tx,
                })
                .map_err(|_| ProviderError::new("test Provider controller disconnected"))?;
            response_rx
                .await
                .map_err(|_| ProviderError::new("test Provider Errand was abandoned"))?
        })
    }

    fn shutdown(&self) -> ProviderFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

pub fn fixture_skill_catalog(provider: ProviderId, workspace: std::path::PathBuf) -> SkillCatalog {
    let skills = [
        ("safe-review-id", "review"),
        ("safe-explain-id", "explain"),
        ("safe-steer-review-id", "review"),
        ("safe-retry-id", "retry"),
        ("safe-review-after-interrupt-id", "review"),
        ("safe-smaller-interface-id", "smaller-interface"),
    ]
    .into_iter()
    .map(|(id, name)| SkillDescriptor {
        id: SkillId::new(id),
        name: name.to_owned(),
        description: format!("Test Skill {name}"),
        scope: Some("Workspace".to_owned()),
    })
    .collect();
    SkillCatalog {
        provider,
        execution_directory: shaman::protocol::ExecutionDirectory { path: workspace },
        skills,
        capabilities: SkillCatalogCapabilities {
            max_distinct_invocations: None,
            supported_deliveries: vec![
                SkillPromptDelivery::Initial,
                SkillPromptDelivery::Queue,
                SkillPromptDelivery::Steer,
            ],
        },
        status: SkillCatalogStatus::Fresh { warning: None },
    }
}

fn dispatch_start(
    starts: mpsc::UnboundedSender<StartRequest>,
    request: ProviderSessionRequest,
) -> ProviderFuture<'static, ProviderSessionConnection> {
    Box::pin(async move {
        let (response_tx, response_rx) = oneshot::channel();
        starts
            .send(StartRequest {
                request,
                response: response_tx,
            })
            .map_err(|_| ProviderError::new("test Provider controller disconnected"))?;
        response_rx
            .await
            .map_err(|_| ProviderError::new("test Provider startup was abandoned"))?
    })
}

/// The escape hatch ADR 0011 keeps for a harness with no one-shot mode: start a
/// Provider-side session, deliver the one Prompt, drain it for the reply, and
/// shut it down. No Shaman Session is involved on any of it — the request names
/// none, and nothing here reaches the Session store.
async fn run_errand_through_a_session(
    starts: mpsc::UnboundedSender<StartRequest>,
    errand: ProviderErrand,
) -> Result<ErrandAnswer, ProviderError> {
    let connection = dispatch_start(
        starts,
        ProviderSessionRequest {
            session_id: None,
            execution_directory: errand.execution_directory,
            resume_state: None,
            approval_posture: None,
            broker: None,
        },
    )
    .await?;
    let (_identity, _resume_state, session, mut events) = connection.into_parts();
    session
        .start_turn(ProviderTurnInput {
            turn_id: shaman::protocol::TurnId::new(),
            input: ProviderInput::from_prompt(ProviderPrompt::plain(errand.prompt)),
            selection: errand.selection,
            approval_posture: None,
        })
        .await?;
    let mut reply = String::new();
    while let Some(event) = events.next().await {
        match event?.event {
            ProviderEvent::AgentMessageDelta { content } => reply.push_str(&content),
            ProviderEvent::TurnCompleted => break,
            _ => {}
        }
    }
    session.shutdown().await?;
    serde_json::from_str(&reply)
        .map(|reply| ErrandAnswer {
            reply,
            consumption: ErrandConsumption::default(),
        })
        .map_err(|error| ProviderError::new(format!("Errand reply is not JSON: {error}")))
}

fn dispatch_prompt_operation(
    operations: mpsc::UnboundedSender<PromptOperation>,
    input: ProviderTurnInput,
    abandoned_message: &'static str,
) -> ProviderFuture<'static, ()> {
    Box::pin(async move {
        let (response_tx, response_rx) = oneshot::channel();
        operations
            .send(PromptOperation {
                input,
                response: response_tx,
            })
            .map_err(|_| ProviderError::new("test Provider Session disconnected"))?;
        response_rx
            .await
            .map_err(|_| ProviderError::new(abandoned_message))?
    })
}

fn dispatch_steer_operation(
    operations: mpsc::UnboundedSender<TurnSteer>,
    input: ProviderSteerInput,
) -> ProviderFuture<'static, ()> {
    Box::pin(async move {
        let (response_tx, response_rx) = oneshot::channel();
        operations
            .send(TurnSteer {
                input,
                response: response_tx,
            })
            .map_err(|_| ProviderError::new("test Provider Session disconnected"))?;
        response_rx
            .await
            .map_err(|_| ProviderError::new("test Provider steering was abandoned"))?
    })
}

impl ProviderSession for ControlledSessionHandle {
    fn update_approval_posture(
        &self,
        posture: shaman::protocol::ApprovalPosture,
        has_active_work: bool,
    ) -> ProviderFuture<'_, shaman::provider::ProviderPostureApplication> {
        Box::pin(async move {
            let (response, received) = oneshot::channel();
            let gated = self.gate_posture_updates.load(Ordering::SeqCst);
            self.posture_updates
                .send(PostureUpdate {
                    posture,
                    has_active_work,
                    response: gated.then_some(response),
                })
                .map_err(|_| ProviderError::new("test posture controller disconnected"))?;
            if gated {
                received
                    .await
                    .map_err(|_| ProviderError::new("test posture update abandoned"))?
            } else {
                Ok(shaman::provider::ProviderPostureApplication::Applied)
            }
        })
    }

    fn submit_decision(
        &self,
        id: shaman::protocol::ApprovalId,
        decision: shaman::protocol::Decision,
    ) -> ProviderFuture<'_, ProviderDecisionDelivery> {
        Box::pin(async move {
            let (response, delivered) = oneshot::channel();
            let gated = self.gate_decisions.load(Ordering::SeqCst);
            self.decisions
                .send(DecisionDelivery {
                    id,
                    decision,
                    response: gated.then_some(response),
                })
                .map_err(|_| ProviderError::new("test controller disconnected"))?;
            if gated {
                delivered
                    .await
                    .map_err(|_| ProviderError::new("test delivery abandoned"))??;
            }
            Ok(ProviderDecisionDelivery::complete())
        })
    }

    fn submit_questionnaire(
        &self,
        id: shaman::protocol::QuestionnaireId,
        submission: shaman::protocol::QuestionnaireSubmission,
    ) -> ProviderFuture<'_, ProviderQuestionnaireDelivery> {
        Box::pin(async move {
            let (response, delivered) = oneshot::channel();
            let gated = self.gate_questionnaires.load(Ordering::SeqCst);
            self.questionnaires
                .send(QuestionnaireDelivery {
                    id,
                    submission,
                    response: gated.then_some(response),
                })
                .map_err(|_| ProviderError::new("test controller disconnected"))?;
            if gated {
                delivered
                    .await
                    .map_err(|_| ProviderError::new("test delivery abandoned"))??;
            }
            Ok(ProviderQuestionnaireDelivery::complete())
        })
    }

    fn start_turn(&self, input: ProviderTurnInput) -> ProviderFuture<'_, ()> {
        dispatch_prompt_operation(
            self.turns.clone(),
            input,
            "test Provider Turn was abandoned",
        )
    }

    fn steer_turn(&self, input: ProviderSteerInput) -> ProviderFuture<'_, ()> {
        dispatch_steer_operation(self.steers.clone(), input)
    }

    fn compact(&self, input: ProviderCompactionInput) -> ProviderFuture<'_, AgentSelection> {
        let compactions = self.compactions.clone();
        Box::pin(async move {
            let (response_tx, response_rx) = oneshot::channel();
            compactions
                .send(CompactionRequest {
                    input,
                    response: response_tx,
                })
                .map_err(|_| ProviderError::new("test Provider Session disconnected"))?;
            response_rx
                .await
                .map_err(|_| ProviderError::new("test Provider Compaction was abandoned"))?
        })
    }

    fn context_breakdown(&self) -> ProviderFuture<'_, ContextBreakdown> {
        let context_breakdowns = self.context_breakdowns.clone();
        Box::pin(async move {
            let (response, received) = oneshot::channel();
            context_breakdowns
                .send(ContextBreakdownRequest { response })
                .map_err(|_| ProviderError::new("test Provider Session disconnected"))?;
            received
                .await
                .map_err(|_| ProviderError::new("test Provider Context Breakdown was abandoned"))?
        })
    }

    fn interrupt_turn(&self) -> ProviderFuture<'_, ProviderInterruption> {
        let interruptions = self.interruptions.clone();
        Box::pin(async move {
            let (response_tx, response_rx) = oneshot::channel();
            interruptions
                .send(TurnInterrupt {
                    response: response_tx,
                })
                .map_err(|_| ProviderError::new("test Provider Session disconnected"))?;
            response_rx
                .await
                .map_err(|_| ProviderError::new("test Provider interruption was abandoned"))?
        })
    }

    fn stop_subagents(&self) -> ProviderFuture<'_, ()> {
        let stops = self.subagents_stops.clone();
        Box::pin(async move {
            let (response_tx, response_rx) = oneshot::channel();
            stops
                .send(SubagentsStop {
                    response: response_tx,
                })
                .map_err(|_| ProviderError::new("test Provider Session disconnected"))?;
            response_rx
                .await
                .map_err(|_| ProviderError::new("test Provider Subagent stop was abandoned"))?
        })
    }

    fn stop_subagent(&self, subagent_id: ProviderSubagentId) -> ProviderFuture<'_, ()> {
        let stops = self.subagent_stops.clone();
        Box::pin(async move {
            let (response_tx, response_rx) = oneshot::channel();
            stops
                .send(SubagentStop {
                    subagent_id,
                    response: response_tx,
                })
                .map_err(|_| ProviderError::new("test Provider Session disconnected"))?;
            response_rx
                .await
                .map_err(|_| ProviderError::new("test Provider Subagent stop was abandoned"))?
        })
    }

    fn deliver_to_subagent(
        &self,
        subagent_id: ProviderSubagentId,
        input: ProviderInput,
    ) -> ProviderFuture<'_, ()> {
        let deliveries = self.subagent_deliveries.clone();
        Box::pin(async move {
            let (response_tx, response_rx) = oneshot::channel();
            deliveries
                .send(SubagentDelivery {
                    subagent_id,
                    input,
                    response: response_tx,
                })
                .map_err(|_| ProviderError::new("test Provider Session disconnected"))?;
            response_rx
                .await
                .map_err(|_| ProviderError::new("test Provider Subagent delivery was abandoned"))?
        })
    }

    fn stop_watches(&self, watches: Vec<ProviderWatchId>) -> ProviderFuture<'_, ()> {
        let stops = self.watches_stops.clone();
        Box::pin(async move {
            let (response_tx, response_rx) = oneshot::channel();
            stops
                .send(WatchesStop {
                    watches,
                    response: response_tx,
                })
                .map_err(|_| ProviderError::new("test Provider Session disconnected"))?;
            response_rx
                .await
                .map_err(|_| ProviderError::new("test Provider Watch stop was abandoned"))?
        })
    }

    fn shutdown(&self) -> ProviderFuture<'_, ()> {
        // A test that never looks has dropped the receiver; the shutdown
        // still succeeds.
        let _ = self.shutdowns.send(());
        let hold = self.shutdown_hold.clone();
        Box::pin(async move {
            let _released = hold.read().await;
            Ok(())
        })
    }
}

/// `report` as the Subagent Report it is, for a test that expects no other
/// kind of Report where it reads one.
pub fn as_subagent(report: &Report) -> &SubagentReport {
    match report {
        Report::Subagent(report) => report,
        other => panic!("a Subagent Report, not {other:?}"),
    }
}
