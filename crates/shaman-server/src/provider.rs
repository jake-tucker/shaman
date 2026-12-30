//! Provider-neutral runtime and per-Session execution interfaces.

use std::{
    error::Error,
    fmt,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, OnceLock},
};

use futures_util::Stream;
use serde_json::Value;
use tokio::sync::watch;

use crate::pricing::{
    CacheRateLookup, CacheRates, CacheRatesFuture, EstimatedCost, PricingSource, PromptRatesFuture,
};
use crate::protocol::{
    AgentIdentity, AgentSelection, ApprovalPosture, Cost, CostBasis, CostCoverage,
    EffectiveSettings, FileChange, ManualCompaction, ModelDescriptor, ModelId, ModelOptionKind,
    ModelOptionRole, ModelOptionSelection, ModelShare, ProviderCapabilities, ProviderId,
    ProviderKind, ProviderSource, ProviderUnavailability, ReferenceBinding, SkillCatalog,
    SkillCatalogCapabilities, SkillCatalogStatus, SkillId, SkillInvocation, SkillPromptDelivery,
    TextSpan, Usage,
};

mod acp;
pub(crate) mod acp_registry;
mod actual_model;
mod claude;
mod codex;
mod command_presentation;
mod copilot;
pub(crate) mod detection;
pub(crate) mod harness;
mod orchestration;
mod reasoning;
mod registry;
mod report;
mod tool_call_presentation;
mod unified_hunks;
pub use tool_call_presentation::ToolCallInput;
mod version;

pub use crate::broker::{BrokerEndpoint, BrokerHandoff, BrokerToken};
pub use crate::file_diffs::{ReportedDiffBody, ReportedFileDiff};
pub use crate::pictures::ToolCallPictures;
pub use acp::{AcpProvider, AcpRuntime};
/// The platform the ACP Registry keys this machine's builds by, for a test serving one.
#[cfg(test)]
pub(crate) use acp_registry::Platform as AcpRegistryPlatform;
pub use acp_registry::{
    AcpInstalls, AcpRegistryAccess, InstallRefusal, RegistryUnreachable, ToolchainLookup,
    UnpackFailure, Updated,
};
pub use claude::{ClaudeCacheLifetimes, ClaudeRuntime};
pub use codex::CodexRuntime;
pub use copilot::CopilotRuntime;
pub(crate) use orchestration::{
    BrokeredSendRefusal, BrokeredSpawnRefusal, BrokeredStop, BrokeredSubagentRequest,
    ContextBreakdownError, DeliveryMode, DeliveryOutcome, HostedCacheDeclarations,
    MOVE_CONTINUATION_GRACE, MoveSettlement, PROVIDER_IDLE_SHUTDOWN, PROVIDER_STOP_TIMEOUT,
    ProviderOrchestrator, ProviderUpdateGate, SCHEDULED_COMPACTION_LEAD,
    SCHEDULED_COMPACTION_MARGIN, SCHEDULED_COMPACTION_WAKE_AHEAD, ScheduledCompactionTimings,
    SessionInterruption, skill_delivery_failure_message,
};
pub(crate) use registry::same_runtime;
pub use registry::{AcpRuntimeFactory, HostedProviders, ProviderRegistry, RuntimeLease};
pub(crate) use report::SubagentProgress;
pub(crate) use report::quoted;
pub(crate) use report::quoted::{Quoted, within as quoted_within};
pub use report::{
    FinalMessage, IssueAccount, IssueContext, IssueReading, LeftRunning, MoveNote,
    PullRequestContext, PullRequestDescription, PullRequestWatchReport, PullRequestWatchUpdate,
    Report, SettledMessage, SidekickIntervention, SidekickOriginLoss, SidekickOriginLost,
    SidekickReport, SidekickReportOccasion, SidekickReportSubject, SidekickTurnOutcome,
    SubagentInactivityNotice, SubagentQuestionnaire, SubagentReport, SubagentReportOutcome,
    SubagentStretch, SubagentWorkEnded, WorkEnding, WorkflowUpdate,
};

/// What one successful Provider catalog discovery found. Models are the
/// selectable inventory every Provider supplies; `warning` is a non-blocking
/// compatibility condition the Provider wants surfaced alongside that
/// inventory without making it unavailable.
#[derive(Clone, Debug)]
pub struct ProviderModelDiscovery {
    pub models: Vec<ModelDescriptor>,
    pub warning: Option<String>,
    /// The Models stand in for none the Provider named: a catalog that offers
    /// real ones already keeps them rather than be replaced by these, and
    /// these are never remembered, so a Provider that names none only for a
    /// moment does not cost the user the Models it named before.
    pub stand_in: bool,
    /// Where set, the Provider learns its Models' options lazily, one Model at
    /// a time, and knows every option of these Models alone: every other Model
    /// keeps the options it was taught before, beside those taught here. Where
    /// unset, the discovery says everything of every Model.
    pub fully_known: Option<Vec<ModelId>>,
}

impl ProviderModelDiscovery {
    pub fn new(models: Vec<ModelDescriptor>) -> Self {
        Self {
            models,
            warning: None,
            stand_in: false,
            fully_known: None,
        }
    }

    pub fn with_warning(mut self, warning: impl Into<String>) -> Self {
        self.warning = Some(warning.into());
        self
    }

    /// Marks the Models stand-ins for none the Provider named.
    pub fn standing_in(mut self) -> Self {
        self.stand_in = true;
        self
    }

    /// Marks the discovery one that knows every option of `models` alone.
    pub fn knowing_fully(mut self, models: Vec<ModelId>) -> Self {
        self.fully_known = Some(models);
        self
    }
}

/// One built-in Provider as the Server names it: its identity and name.
pub(crate) struct BuiltInProvider {
    pub id: ProviderId,
    pub display_name: String,
}

/// How long a Provider keeps a Session's Prompt Cache while the Session sits
/// idle, which tells Shaman when the cache lapses and the Session goes cold. It
/// defaults to none, so a Provider added later is never warned about a lapse
/// it does not have; every built-in Provider declares its own.
///
/// Which to declare follows from what the Provider says of its cache:
///
/// - It says nothing, and its cache does not lapse on idle: [`Self::None`].
/// - It reports when the cache lapses: [`Self::Reported`], stating each
///   moment as [`ProviderEvent::PromptCacheLapseReported`].
/// - It says, for each Model Call, what that call wrote to the cache:
///   [`Self::Inferred`], stating each call as
///   [`ProviderEvent::PromptCacheRefreshed`].
/// - It says nothing, but its cache lapses a known time after use:
///   [`Self::Assumed`].
///
/// A mismatch fails silently. A Provider declaring `Inferred` that states no
/// `PromptCacheRefreshed` never has a moment, so its Sessions are never cold;
/// one declaring `Assumed` has every `PromptCacheRefreshed` it states
/// ignored, counting from its output instead; and one declaring `None` has
/// every moment it reports ignored.
///
/// What else to declare. A lifetime makes the lapse countdown and the cold
/// line possible, and makes a scheduled Compaction possible, but neither
/// works on it alone, and what is missing fails as silently:
///
/// - A Provider declaring a lifetime but no
///   [`ProviderRuntime::manual_compaction`] is never compacted on schedule:
///   it cannot be asked.
/// - One whose [`ProviderRuntime::prompt_rates`] answers none has no Lapse
///   Penalty, so its scheduled Compaction is always skipped and its cold
///   line names no figure.
/// - One with a Model that routes each call elsewhere says so in
///   [`ProviderRuntime::routes_calls`], or a call on it naming no Model is
///   taken to have run on it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CacheLifetime {
    /// The cache does not lapse on idle, so its Sessions are never cold.
    #[default]
    None,
    /// The Provider reports the moment the cache lapses, as
    /// [`ProviderEvent::PromptCacheLapseReported`] with the output of the
    /// Model Call that wrote it, and Shaman takes that moment as given.
    Reported,
    /// Shaman assumes the cache lapses this long after the last Provider output
    /// of the Session's latest Turn. It is for a Provider whose cache lapses
    /// on idle but which says nothing of it, neither moment nor Model Call;
    /// no built-in Provider declares it today. A moment the Provider reports all
    /// the same still outranks the assumption.
    Assumed(std::time::Duration),
    /// The Provider states, as [`ProviderEvent::PromptCacheRefreshed`], each
    /// Model Call the conversation makes and what it wrote to the cache, and
    /// Shaman infers the lapse from them: the cache lapses the lifetime the
    /// latest call wrote for after that call, or, where it wrote nothing,
    /// the lifetime of the write last observed for the Session, or
    /// `unobserved` where no moment stands to have observed one. Only those
    /// calls move the moment: output with no call behind it — a Turn
    /// failing before any call, a local command's reply — leaves it standing.
    /// A moment the Provider reports all the same still outranks the
    /// inference.
    Inferred { unobserved: std::time::Duration },
}

/// What one Model Call wrote to a Prompt Cache: how long the Provider keeps
/// it, which says when it lapses, and which write price the call paid, which
/// says what writing it afresh costs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CacheWritten {
    pub lifetime: std::time::Duration,
    /// [`crate::protocol::CacheWritePrice::Default`] unless the Provider says
    /// the write paid another price.
    pub price: crate::protocol::CacheWritePrice,
}

/// The Provider runtimes a production server hosts, in the fixed built-in
/// order a fresh Landing defaults from. This is the one place Shaman names a
/// concrete Provider. `data_dir` is where durable Provider-neutral caches —
/// the models.dev rate table a Codex Cost and any cache saving are estimated
/// from — live between runs.
pub fn built_in_runtimes(data_dir: &Path) -> Vec<Arc<dyn ProviderRuntime>> {
    built_in_runtimes_priced_by(Arc::new(PricingSource::new(data_dir)))
}

/// The same set, estimating from `pricing`, a rate table shared with whatever else a Server
/// estimates from: the ACP Providers it comes to host.
pub fn built_in_runtimes_priced_by(pricing: Arc<PricingSource>) -> Vec<Arc<dyn ProviderRuntime>> {
    runtimes(Some(pricing))
}

/// The same set, with the rate table left out for callers that only ask the
/// runtimes what they are called. Nothing built this way runs a Turn, so
/// nothing built this way needs somewhere to cache prices.
fn runtimes(pricing: Option<Arc<PricingSource>>) -> Vec<Arc<dyn ProviderRuntime>> {
    let (codex, claude) = (
        CodexRuntime::from_environment(),
        ClaudeRuntime::from_environment(),
    );
    let (codex, claude) = match pricing {
        Some(pricing) => (
            codex.with_pricing_source(pricing.clone()),
            claude.with_pricing_source(pricing),
        ),
        None => (codex, claude),
    };
    vec![
        Arc::new(codex),
        Arc::new(CopilotRuntime::from_environment()),
        // Appended last so the Landing default order the earlier Providers set is unchanged.
        Arc::new(claude),
    ]
}

/// The rates of every Provider a Server hosts, each Model's asked of the
/// runtime of the Provider that ran it.
#[derive(Clone)]
pub(crate) struct HostedCacheRates(ProviderRegistry);

impl HostedCacheRates {
    pub(crate) fn new(registry: ProviderRegistry) -> Self {
        Self(registry)
    }
}

impl CacheRateLookup for HostedCacheRates {
    fn cache_rates<'a>(
        &'a self,
        provider: &'a ProviderId,
        model: &'a ModelId,
    ) -> CacheRatesFuture<'a> {
        match self.0.runtime(provider) {
            Some(runtime) => {
                // A saving is estimated at the standard tier, which no
                // option narrows.
                Box::pin(async move {
                    runtime
                        .prompt_rates(model, &[])
                        .await
                        .map(|rates| rates.standard())
                })
            }
            None => Box::pin(async { None::<CacheRates> }),
        }
    }
}

/// What of a shell's environment a Provider depends on, read off the runtimes so
/// a Login start (`login_start`) can neither miss a Provider nor restate one's
/// variables.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ProviderEnvironment {
    /// Variables a Server started with no shell behind it is to be given: those
    /// that name a place, and that decide whether the Provider is found and what
    /// it finds itself signed in to. None may hold a secret.
    pub carried: &'static [&'static str],
    /// What the names begin with of variables its harness reads that a Server
    /// started so is not given, since they may hold a secret, named to its user
    /// so that their absence is no mystery.
    pub uncarried_prefixes: &'static [&'static str],
}

/// What each built-in Provider declares of [`ProviderEnvironment`].
pub(crate) fn built_in_environments() -> Vec<ProviderEnvironment> {
    runtimes(None)
        .iter()
        .map(|runtime| runtime.environment())
        .collect()
}

/// The built-in Providers, in that same fixed order. Read off the runtimes
/// themselves, so the Server can neither miss one it hosts nor call one a name
/// no runtime answers to. Built once, because neither the set nor a name
/// changes while Shaman runs. A Client names a Provider from its Origin's
/// catalog instead (`shaman_client_model::providers`).
pub(crate) fn built_in_providers() -> &'static [BuiltInProvider] {
    static PROVIDERS: OnceLock<Vec<BuiltInProvider>> = OnceLock::new();
    PROVIDERS.get_or_init(|| {
        runtimes(None)
            .iter()
            .map(|runtime| BuiltInProvider {
                id: runtime.provider_id(),
                display_name: runtime.display_name().to_owned(),
            })
            .collect()
    })
}

/// What a Provider no catalog in hand names is called: the name its runtime
/// declares, where Shaman knows the Provider, and its identifier otherwise.
pub fn provider_name(provider: &ProviderId) -> String {
    built_in_providers()
        .iter()
        .find(|candidate| &candidate.id == provider)
        .map_or_else(
            || provider.to_string(),
            |candidate| candidate.display_name.clone(),
        )
}

/// A Provider-authored message is user-visible once it surfaces as a Provider failure, so it is
/// capped.
const MAX_REMOTE_ERROR_CHARS: usize = 1_024;

/// Collapses a Provider-authored message onto a single bounded line fit for a Provider failure.
pub(crate) fn concise_remote_message(message: &str, fallback: &str) -> String {
    let single_line = message.split_whitespace().collect::<Vec<_>>().join(" ");
    let message = if single_line.is_empty() {
        fallback
    } else {
        &single_line
    };
    let mut chars = message.chars();
    let mut concise = chars
        .by_ref()
        .take(MAX_REMOTE_ERROR_CHARS)
        .collect::<String>();
    if chars.next().is_some() {
        concise.push('\u{2026}');
    }
    concise
}

/// Resolves a Provider's harness executable: the `variable` override first, then `name` for the
/// PATH to answer. Every Provider follows this convention, and Shaman installs or updates none of
/// them — the user owns their own CLI. On Windows the launch itself finds `name` as a shell would,
/// `.cmd` shims included and app execution aliases passed over (see
/// `harness::windows_command`).
pub(crate) fn resolve_executable(variable: &str, name: &str) -> std::ffi::OsString {
    std::env::var_os(variable)
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| std::ffi::OsString::from(name))
}

/// Resolves a Provider's harness executable for direct invocation (such as
/// probing `--version`), matching how the Server launches it: honors `variable`
/// over `name`, and on Windows resolves `.cmd`/`.bat`/`.exe` shims via
/// `PATH`/`PATHEXT` while passing over app execution aliases.
pub fn resolve_provider_executable(
    variable: &str,
    name: &str,
    args: &[&str],
) -> std::ffi::OsString {
    let executable = resolve_executable(variable, name);
    let owned_args: Vec<std::ffi::OsString> = args.iter().map(std::ffi::OsString::from).collect();
    harness::resolve_for_current_env(&executable, &owned_args)
}

/// The reading version of an identifier a Provider names in wire case, such as `long_context`.
pub(crate) fn humanized_wire_id(value: &str) -> String {
    let spaced = value.replace(['_', '-'], " ");
    let mut characters = spaced.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

/// How a resume's row describes it when the Provider's resume carries a message and no summary
/// of it (ADR 0031): the first non-empty line of the Delegation, or nothing when it has none.
pub(crate) fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

pub type ProviderFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, ProviderError>> + Send + 'a>>;
pub type ProviderEventStream =
    Pin<Box<dyn Stream<Item = Result<AttributedProviderEvent, ProviderError>> + Send>>;

/// A Decision the Provider has definitively received, together with any work
/// that must wait until Shaman has durably recorded that delivery. Owning the
/// follow-up future also owns its cleanup: cancellation drops it rather than
/// stranding a Provider-side stream barrier.
pub struct ProviderDecisionDelivery {
    after_settled: ProviderFuture<'static, ()>,
}

impl ProviderDecisionDelivery {
    pub fn complete() -> Self {
        Self::with_follow_up(Box::pin(async { Ok(()) }))
    }

    pub fn with_follow_up(after_settled: ProviderFuture<'static, ()>) -> Self {
        Self { after_settled }
    }

    pub(crate) async fn finish(self) -> Result<(), ProviderError> {
        self.after_settled.await
    }
}

/// A Questionnaire's submission the Provider has definitively received, with
/// whatever holds back the Turn's end until Shaman has durably recorded that
/// delivery. Dropping it lets the Turn end, so cancellation strands nothing.
pub struct ProviderQuestionnaireDelivery {
    _until_recorded: Option<Box<dyn Send>>,
}

impl ProviderQuestionnaireDelivery {
    /// A delivery with nothing waiting on its record.
    pub fn complete() -> Self {
        Self {
            _until_recorded: None,
        }
    }

    /// A delivery that keeps `held` until it is recorded.
    pub fn holding(held: impl Send + 'static) -> Self {
        Self {
            _until_recorded: Some(Box::new(held)),
        }
    }
}

impl std::fmt::Debug for ProviderQuestionnaireDelivery {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderQuestionnaireDelivery")
            .finish_non_exhaustive()
    }
}

/// One Provider event together with the attribution naming the Session it
/// lands in. A Provider knows nothing of Shaman Sessions, so the attribution
/// speaks in the Provider's own terms — the conversation itself, or a Subagent
/// it delegated to — and orchestration resolves it to a Session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttributedProviderEvent {
    pub attribution: ProviderEventAttribution,
    pub event: ProviderEvent,
}

impl From<ProviderEvent> for AttributedProviderEvent {
    fn from(event: ProviderEvent) -> Self {
        Self {
            attribution: ProviderEventAttribution::OwningSession,
            event,
        }
    }
}

/// Names the Session a Provider event lands in.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum ProviderEventAttribution {
    /// The Session that owns the Provider connection — the conversation the
    /// Provider was started for, and the attribution every event defaults to.
    OwningSession,
    /// A Subagent the conversation's agent delegated work to, named by the
    /// Provider's own identity for the delegation. Orchestration resolves the
    /// identity to that Subagent's own Session; an identity it holds no
    /// Session for lands nowhere.
    Subagent(ProviderSubagentId),
}

/// The Provider's own opaque identity for one Subagent it runs — Claude's
/// task id, Codex's child thread id, Copilot's agent id. It names the agent
/// rather than any one stretch of its work, so a resume of a settled Subagent
/// names it again. Like [`ProviderActivityId`], it is the Provider's to
/// choose: orchestration only ever compares it, and only the Provider that
/// minted it reads it back, as a stop request hands it the identity to
/// resolve.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ProviderSubagentId(String);

impl ProviderSubagentId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The Provider's own opaque identity for one Watch it runs — Claude's task
/// id for a background shell or a Monitor. It is unique within the Provider
/// connection that minted it, and orchestration only ever compares it: a
/// Watch's settle names the Watch its start did.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ProviderWatchId(String);

impl ProviderWatchId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderError {
    message: String,
    session_lost: bool,
    kind: ProviderErrorKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ProviderErrorKind {
    Failure,
    SelectionRejected,
    QuestionnaireRejected,
    DecisionRejected,
    /// The Provider knows the native request was already resolved elsewhere.
    DecisionWithdrawn,
    /// The Provider itself cannot be used yet, for a reason the user fixes
    /// outside Shaman, and what the Provider says fixes it. Carried on the error
    /// so whatever asked the runtime to work — Model discovery above all — can
    /// report the condition rather than a bare failure.
    Unavailable {
        reason: ProviderUnavailability,
        fix: String,
    },
}

impl ProviderError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            session_lost: false,
            kind: ProviderErrorKind::Failure,
        }
    }

    /// Delivery definitely did not occur and the native request remains live.
    /// Only this failure permits an explicit Questionnaire retry.
    pub fn questionnaire_rejected(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            session_lost: false,
            kind: ProviderErrorKind::QuestionnaireRejected,
        }
    }

    pub(crate) fn is_questionnaire_rejected(&self) -> bool {
        self.kind == ProviderErrorKind::QuestionnaireRejected
    }

    /// Delivery definitely did not occur and the native Approval remains live.
    /// Only this failure permits an explicit Decision retry.
    pub fn decision_rejected(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            session_lost: false,
            kind: ProviderErrorKind::DecisionRejected,
        }
    }

    pub(crate) fn is_decision_rejected(&self) -> bool {
        self.kind == ProviderErrorKind::DecisionRejected
    }

    pub fn decision_withdrawn(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            session_lost: false,
            kind: ProviderErrorKind::DecisionWithdrawn,
        }
    }

    pub(crate) fn is_decision_withdrawn(&self) -> bool {
        self.kind == ProviderErrorKind::DecisionWithdrawn
    }

    pub fn selection_rejected(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            session_lost: false,
            kind: ProviderErrorKind::SelectionRejected,
        }
    }

    /// The Provider cannot be used until the user fixes `reason` outside Shaman,
    /// which they do as `fix` says: the Provider's own check names it, since
    /// only that check knows which CLI and which account it looked for.
    pub fn unavailable(
        reason: ProviderUnavailability,
        message: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            message: message.into(),
            session_lost: false,
            kind: ProviderErrorKind::Unavailable {
                reason,
                fix: fix.into(),
            },
        }
    }

    pub(crate) fn mark_session_lost(mut self) -> Self {
        self.session_lost = true;
        self
    }

    pub(crate) fn is_session_lost(&self) -> bool {
        self.session_lost
    }

    pub(crate) fn is_selection_rejected(&self) -> bool {
        self.kind == ProviderErrorKind::SelectionRejected
    }

    /// The typed reason the Provider is unusable, when the failure carries one.
    pub(crate) fn unavailability(&self) -> Option<ProviderUnavailability> {
        self.unavailability_with_fix().map(|(reason, _)| reason)
    }

    /// The typed reason the Provider is unusable and what the Provider said
    /// fixes it, when the failure carries one.
    pub(crate) fn unavailability_with_fix(&self) -> Option<(ProviderUnavailability, &str)> {
        match &self.kind {
            ProviderErrorKind::Unavailable { reason, fix } => Some((*reason, fix)),
            ProviderErrorKind::Failure
            | ProviderErrorKind::SelectionRejected
            | ProviderErrorKind::QuestionnaireRejected
            | ProviderErrorKind::DecisionRejected
            | ProviderErrorKind::DecisionWithdrawn => None,
        }
    }

    /// Reclassifies the failure as the Provider being unusable for `reason`,
    /// which the user clears as `fix` says.
    pub(crate) fn mark_unavailable(
        mut self,
        reason: ProviderUnavailability,
        fix: impl Into<String>,
    ) -> Self {
        self.kind = ProviderErrorKind::Unavailable {
            reason,
            fix: fix.into(),
        };
        self
    }

    /// Restates the failure in `message`, keeping how it is classified. Lets a
    /// Provider wrap a failure in the operation that met it without having to
    /// know — and re-apply — every facet the original carried.
    pub(crate) fn reworded(mut self, message: impl Into<String>) -> Self {
        self.message = message.into();
        self
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl Error for ProviderError {}

/// What a runtime needs to start one Provider-side session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderSessionRequest {
    /// The Shaman Session this start is for, under which a runtime keeps what
    /// outlasts one Provider process — what the user allowed for the rest of
    /// the Session, say — until [`ProviderRuntime::forget_session`]. `None`
    /// for a session an Errand opens through the session-shaped fallback
    /// (ADR 0011), which belongs to no Shaman Session. Never sent to a
    /// Provider.
    pub session_id: Option<crate::protocol::SessionId>,
    pub execution_directory: PathBuf,
    pub resume_state: Option<ProviderResumeState>,
    pub approval_posture: Option<ApprovalPosture>,
    /// The Broker endpoint and the bearer token naming the Session this start
    /// is for, which the harness offers its Agent as an MCP server beside its
    /// own Tools. The token is minted for this start alone and retired when
    /// the connection it opens closes. `None` while the `broker.enabled`
    /// Setting is off, and always for a session an Errand opens, since
    /// Errands carry no Tools.
    pub broker: Option<BrokerHandoff>,
}

/// One Errand: a single Provider call Shaman makes for its own purposes rather
/// than the user's. It carries one Prompt, the shape the answer should take,
/// and the Agent Selection to run under — and no Tools, no Session, and nothing
/// the Provider is expected to remember afterwards. So it carries no Broker
/// handoff either: a runtime running an Errand through a session of its own
/// starts that session with `broker: None`.
///
/// The schema is a request rather than a guarantee: a runtime falling back to a
/// Provider-side session has no way to be handed one, so whatever asks for an
/// Errand validates the reply itself (ADR 0011).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderErrand {
    pub prompt: String,
    pub schema: Value,
    pub selection: AgentSelection,
    /// The directory the Errand runs in, so the Execution Directory's agent
    /// instructions can inform the answer and no harness refuses to run
    /// outside a repository.
    pub execution_directory: PathBuf,
}

impl ProviderErrand {
    /// The Prompt to deliver where the Provider cannot be handed the schema:
    /// what was asked, and the shape it must be answered in, written into it.
    /// That makes the shape advice rather than a constraint, which is why the
    /// caller validates what comes back regardless; this only gives a Model
    /// that means to comply something to comply with.
    pub(crate) fn prompt_with_schema(&self) -> String {
        format!(
            "{}\n\nAnswer with one JSON object and nothing else — no prose around it, no code \
             fence, and no field the schema does not name. The object must match this JSON \
             Schema:\n{}",
            self.prompt, self.schema
        )
    }
}

/// The scope a Skill the Workspace defines is labelled with in a Skill Catalog,
/// whichever Provider found it there.
pub(crate) const WORKSPACE_SKILL_SCOPE: &str = "Workspace";
/// The scope a Skill of the user's own is labelled with in a Skill Catalog,
/// whichever Provider found it.
pub(crate) const USER_SKILL_SCOPE: &str = "User";

/// The JSON object an Errand's `reply` carries, or nothing when it carries
/// none.
///
/// A reply that is JSON alone is read as it stands. One that wrapped its
/// object in a code fence or a sentence is read from the span between its
/// outermost braces, because a Model that answered the question and then
/// explained itself has still answered the question — and because a Prompt is
/// the only place a Provider that cannot be handed a schema could be told the
/// shape at all.
pub(crate) fn errand_reply_json(reply: &str) -> Option<Value> {
    let reply = reply.trim();
    if let Ok(value) = serde_json::from_str(reply) {
        return Some(value);
    }
    let opening = reply.find('{')?;
    let closing = reply.rfind('}')?;
    serde_json::from_str(reply.get(opening..=closing)?).ok()
}

/// What running an Errand consumed, as far as its Provider can tell: its
/// Usage, and its Cost where it knows one. A Provider that cannot tell states
/// neither, which is never the same as having consumed nothing.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ErrandConsumption {
    pub usage: Option<Usage>,
    pub cost: Option<ErrandCost>,
}

/// What a Provider answers an Errand with: the reply it gave, and what giving
/// it consumed.
#[derive(Clone, Debug, PartialEq)]
pub struct ErrandAnswer {
    /// The JSON the Provider replied, unvalidated against the Errand's schema.
    pub reply: Value,
    pub consumption: ErrandConsumption,
}

/// Why a Provider gave an Errand no answer, and what the attempt consumed
/// where the Provider can still tell: a call that failed after reaching the
/// Model may have spent tokens all the same. Any [`ProviderError`] converts
/// into one that consumed nothing known. The consumption is boxed so a
/// failure stays small on the path where most carry none.
#[derive(Clone, Debug, PartialEq)]
pub struct ErrandFailed {
    pub error: ProviderError,
    pub consumption: Box<ErrandConsumption>,
}

impl ErrandFailed {
    /// A failure after which the Provider could still say what the attempt
    /// consumed.
    pub fn measured(error: ProviderError, consumption: ErrandConsumption) -> Self {
        Self {
            error,
            consumption: Box::new(consumption),
        }
    }
}

impl From<ProviderError> for ErrandFailed {
    fn from(error: ProviderError) -> Self {
        Self::measured(error, ErrandConsumption::default())
    }
}

impl std::fmt::Display for ErrandFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(formatter)
    }
}

/// An Errand's run: its answer, or why there is none.
pub type ErrandFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ErrandAnswer, ErrandFailed>> + Send + 'a>>;

/// An Errand's Cost and who computed it, fixed when the Errand ended. Like
/// [`MeteredCost`], it pairs the figure with its Basis by construction, so a
/// rate-table estimate can never be recorded as a Provider's own figure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ErrandCost {
    cost: Cost,
    basis: CostBasis,
}

impl ErrandCost {
    /// A dollar figure the Provider stated itself.
    pub const fn reported(cost: Cost) -> Self {
        Self {
            cost,
            basis: CostBasis::Reported,
        }
    }

    /// A Cost exactly as it was recorded, Basis and all, for storage reading
    /// back what an Errand's record already fixed.
    pub(crate) const fn as_recorded(cost: Cost, basis: CostBasis) -> Self {
        Self { cost, basis }
    }

    pub const fn cost(self) -> Cost {
        self.cost
    }

    pub const fn basis(self) -> CostBasis {
        self.basis
    }
}

impl From<EstimatedCost> for ErrandCost {
    fn from(estimated: EstimatedCost) -> Self {
        Self {
            cost: estimated.cost(),
            basis: estimated.basis(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderResumeState(Value);

impl ProviderResumeState {
    pub fn new(payload: Value) -> Self {
        Self(payload)
    }

    pub fn payload(&self) -> &Value {
        &self.0
    }

    pub fn into_payload(self) -> Value {
        self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderPrompt {
    pub text: String,
    pub skill_invocations: Vec<ProviderSkillInvocation>,
    /// The Attachments the Prompt carries, in the order their labels stand in
    /// `text`, which keeps every label literal.
    pub attachments: Vec<ProviderAttachment>,
}

impl ProviderPrompt {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        }
    }

    pub(crate) fn from_user_prompt(
        mut text: String,
        references: &[ReferenceBinding],
        skill_invocations: Vec<SkillInvocation>,
        attachments: Vec<ProviderAttachment>,
    ) -> Self {
        append_references(&mut text, references);
        let mut ordered = Vec::<ProviderSkillInvocation>::new();
        for invocation in skill_invocations {
            if let Some(existing) = ordered
                .iter_mut()
                .find(|existing| existing.skill_id == invocation.skill_id)
            {
                existing.spans.push(invocation.span);
            } else {
                ordered.push(ProviderSkillInvocation {
                    skill_id: invocation.skill_id,
                    spans: vec![invocation.span],
                });
            }
        }
        Self {
            text,
            skill_invocations: ordered,
            attachments,
        }
    }

    pub(crate) fn without_skill_markers(
        self,
        provider_name: &str,
    ) -> Result<String, ProviderError> {
        let mut spans = self
            .skill_invocations
            .into_iter()
            .flat_map(|invocation| invocation.spans)
            .collect::<Vec<_>>();
        spans.sort_by_key(|span| std::cmp::Reverse((span.start, span.end)));

        let mut text = self.text;
        let mut next_start = text.len();
        for span in spans {
            let start = span.start as usize;
            let end = span.end as usize;
            if start >= end
                || end > next_start
                || !text.is_char_boundary(start)
                || !text.is_char_boundary(end)
            {
                return Err(ProviderError::new(format!(
                    "{provider_name} Skill Invocation contains an invalid marker range"
                )));
            }
            text.replace_range(start..end, "");
            next_start = start;
        }
        Ok(text)
    }
}

/// Keep every byte of the original request in place, including the markers
/// adapters use to invoke skills. Name the exact occurrence the user chose
/// even when the same number appears elsewhere in the prompt (ADR-0127).
fn append_references(text: &mut String, references: &[ReferenceBinding]) {
    if references.is_empty() {
        return;
    }
    const TAG: &str = "github-title";
    text.push_str(
        "\n\nNote from Shaman. The GitHub references below identify the user's choices \
         by UTF-8 byte range in the original request, end exclusive.",
    );
    if references
        .iter()
        .any(|binding| binding.target.title.is_some())
    {
        text.push(' ');
        text.push_str(&quoted::news_by_others(TAG, "on GitHub"));
    }
    for ReferenceBinding { span, target } in references {
        let kind = target.kind();
        let page = target.page();
        text.push_str(&format!(
            "\n\n{kind} {} (bytes {}..{})\n{page}",
            target.label(),
            span.start,
            span.end
        ));
        if target.url != page {
            text.push('\n');
            text.push_str(&crate::forge::hygiene::masked(&target.url));
        }
        if let Some(title) = &target.title {
            text.push('\n');
            text.push_str(&Quoted::new(TAG, title).to_string());
        }
    }
}

/// An Attachment as a Provider is handed it: the bytes, read from storage as
/// the Prompt carrying it is delivered, the type they were sniffed as, and the
/// label standing for it in the Prompt's text. Each adapter encodes the bytes
/// as its harness takes them.
#[derive(Clone, Eq, PartialEq)]
pub struct ProviderAttachment {
    pub label: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

impl fmt::Debug for ProviderAttachment {
    /// Names the bytes by their length alone, so input written to the Log
    /// never carries an image.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderAttachment")
            .field("label", &self.label)
            .field("mime_type", &self.mime_type)
            .field("byte_length", &self.bytes.len())
            .finish()
    }
}

/// One distinct Provider-neutral Skill Invocation, in first-appearance order,
/// with the span of every `$skill-name` that selected it retained for
/// Provider-specific lowering.
/// Native paths and command names remain inside the Provider adapter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderSkillInvocation {
    pub skill_id: SkillId,
    pub spans: Vec<TextSpan>,
}

/// What Shaman hands a Provider as its Agent's own input, to begin a Turn or to
/// steer one: the Reports it delivers — Subagent Reports, and a Sidekick's
/// Sidekick Reports — standing at the head, then the Prompt — or, in a
/// brokered Subagent's Session, the Delegation — beside them. Input with
/// Reports and no Prompt is how a Report alone wakes an idle Agent into a
/// Continuation (ADR 0035). Shaman never hands a Provider input holding
/// neither.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderInput {
    pub reports: Vec<Report>,
    pub prompt: Option<ProviderPrompt>,
}

impl ProviderInput {
    /// A Prompt, or a Delegation, with no Report beside it.
    pub fn from_prompt(prompt: ProviderPrompt) -> Self {
        Self {
            reports: Vec::new(),
            prompt: Some(prompt),
        }
    }

    /// Reports alone.
    pub fn from_reports(reports: Vec<Report>) -> Self {
        Self {
            reports,
            prompt: None,
        }
    }

    /// This input with `reports` standing at its head, ahead of any it
    /// already carried.
    pub fn headed_by(mut self, mut reports: Vec<Report>) -> Self {
        reports.append(&mut self.reports);
        self.reports = reports;
        self
    }

    /// Lowers this input to what its harness sends, in the one order every
    /// harness keeps: the Reports' text at the head, then the Prompt — or
    /// Delegation. `headed_prompt` is handed the Prompt and the Reports' text
    /// to stand ahead of it, and places that text ahead of the Prompt's own
    /// words as its transport allows (see [`headed_text`]); input with
    /// Reports and no Prompt is `reports_alone`'s to lower from their text.
    /// `provider` names the harness in the failure for input holding
    /// neither, which Shaman never hands a Provider.
    pub(crate) async fn lower<T>(
        self,
        provider: &str,
        reports_alone: impl FnOnce(String) -> T,
        headed_prompt: impl AsyncFnOnce(ProviderPrompt, Option<String>) -> Result<T, ProviderError>,
    ) -> Result<T, ProviderError> {
        let head = self.report_text();
        match self.prompt {
            Some(prompt) => headed_prompt(prompt, head).await,
            None => head.map(reports_alone).ok_or_else(|| {
                ProviderError::new(format!("{provider} was handed no input for its Turn"))
            }),
        }
    }

    /// The Reports as the Agent reads them — each in the one text Shaman
    /// renders it as, a blank line apart — or `None` for input carrying none.
    pub fn report_text(&self) -> Option<String> {
        (!self.reports.is_empty()).then(|| {
            self.reports
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n\n")
        })
    }
}

/// `text` with `head` standing ahead of it, a blank line apart: how the
/// Reports a Turn's input opens with head the text its Prompt lowers to.
pub(crate) fn headed_text(head: Option<String>, text: String) -> String {
    match head {
        Some(head) if text.is_empty() => head,
        Some(head) => format!("{head}\n\n{text}"),
        None => text,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderTurnInput {
    /// Correlates optional asynchronous Context Fill requests with this Turn.
    pub turn_id: crate::protocol::TurnId,
    pub input: ProviderInput,
    pub selection: AgentSelection,
    pub approval_posture: Option<ApprovalPosture>,
}

/// What asking a Provider to compact the Session's context now takes: the
/// Turn the request began (ADR 0041), the Agent Selection and Approval Posture
/// that Turn runs under, as a Prompt's would, and the user's instructions on
/// what the summary should keep, carried only to a Provider that declares it
/// takes them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderCompactionInput {
    pub turn_id: crate::protocol::TurnId,
    pub selection: AgentSelection,
    pub approval_posture: Option<ApprovalPosture>,
    pub instructions: Option<String>,
}

/// How a Provider answered an interrupt of the running Turn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderInterruption {
    /// It stopped the work, or will: whatever the Turn reports from here is
    /// that stop (ADR 0039).
    Stopped,
    /// The work had already ended, so it stopped nothing. The Turn ends as it
    /// ended, and a failure it reports is its own — as Copilot answers an
    /// abort that finds no manual compaction left running.
    AlreadyEnded,
}

/// A live Provider connection's answer to an Approval Posture change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderPostureApplication {
    Applied,
    NextTurn,
}

/// Input delivered into a Turn still working, without beginning another: a
/// steer Prompt, or a Report reaching an Agent mid-Turn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderSteerInput {
    pub input: ProviderInput,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ProviderActivityId(String);

impl ProviderActivityId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

/// The Provider's own name for an Agent Message. Only a Provider whose later
/// events speak of a Message it has already sent names one, and only
/// orchestration resolves it, to the Message that was open when it was named.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ProviderMessageId(String);

impl ProviderMessageId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderCommandStatus {
    Completed,
    Failed,
    /// The command was still running when its Turn was interrupted.
    Interrupted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderFileChangeStatus {
    Completed,
    Failed,
    /// The change was still being made when its Turn was interrupted.
    Interrupted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderToolCallStatus {
    Completed,
    /// The Tool reported an error, whose text is the Tool Call's output.
    Failed,
    /// The Tool was still running when its Turn was interrupted.
    Interrupted,
}

/// How a Provider reported one of its Subagents settling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderSubagentStatus {
    Completed,
    Failed,
    /// The Subagent was stopped rather than finishing or failing — by a stop
    /// Shaman asked for, or by one the Provider ran on its own account.
    Interrupted,
}

/// How a Provider reported one of its Watches settling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderWatchOutcome {
    Completed,
    Failed,
    /// The Watch was stopped rather than finishing or failing — by a stop
    /// Shaman asked for, or by one the Provider or its Agent ran on its own.
    Stopped,
    /// The Watch died with the Provider process that ran it, which will never
    /// report it settling: the process was stopped, or replaced by one that
    /// never heard of it. Its settling wakes nothing.
    Lost,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProviderEvent {
    /// An ordered, Session-local measurement. Streamed reports may bind to the
    /// currently routed Turn; asynchronous requests must retain their Turn ID.
    ContextFill {
        report: ContextFillReport,
    },
    /// An ordered, Session-local Context Breakdown measured for the owning
    /// Session, kept in storage so a Session whose Provider is not running can
    /// still answer from what it last measured.
    ContextBreakdown {
        report: ContextBreakdownReport,
    },
    /// The Provider began a new native Turn without a Prompt. Unlike late
    /// output alone, this Turn has its own interrupt and terminal boundary.
    ContinuationStarted {
        selection: AgentSelection,
    },
    QuestionnaireRequested {
        questionnaire: crate::protocol::Questionnaire,
    },
    QuestionnaireWithdrawn {
        id: crate::protocol::QuestionnaireId,
    },
    ApprovalRequested {
        approval: crate::protocol::Approval,
        /// Native identity of the gated Tool row, when one exists. Session
        /// orchestration resolves it to the public Activity identity.
        tool_activity_id: Option<ProviderActivityId>,
    },
    ApprovalWithdrawn {
        id: crate::protocol::ApprovalId,
    },
    AgentSelectionChanged {
        selection: AgentSelection,
    },
    /// The Provider will not run what the Turn asked for and runs `selection`
    /// instead, for the reason `why` tells a reader, in place of the plain
    /// account of the difference [`Self::AgentSelectionChanged`] leaves.
    AgentSelectionCorrected {
        selection: AgentSelection,
        why: String,
    },
    AgentMessageStarted,
    AgentMessageDelta {
        content: String,
    },
    /// The concrete Model the Provider identified for an Agent Message. A
    /// named Message can be updated after its stream completed.
    AgentMessageModelKnown {
        message: Option<ProviderMessageId>,
        model: crate::protocol::ModelAttribution,
    },
    /// Retracts a named Message's attribution when later call evidence contradicts it.
    AgentMessageModelCleared {
        message: ProviderMessageId,
    },
    AgentMessageCompleted,
    /// One model call the Provider reported beneath a routed selection.
    ModelCallRecorded {
        model: crate::protocol::ModelAttribution,
    },
    /// Evidence of the Model working in the Turn. It stands through the pauses
    /// between calls, and is cleared once evidence contradicts it or the work
    /// stops.
    CurrentModelChanged {
        model: Option<crate::protocol::ModelAttribution>,
    },
    /// Names the Agent Message just started, for a later event of the same
    /// Turn to speak of it.
    AgentMessageIdentified {
        message: ProviderMessageId,
    },
    /// A Route passed the Message `message` names over for another Model's
    /// work, which makes it a Superseded Message. One no longer known, or
    /// never named in this Turn, is owed nothing.
    AgentMessageSuperseded {
        message: ProviderMessageId,
    },
    /// The Provider switched the Turn, for reasons of its own, from the Model
    /// it was running to `to` — a Reroute, recorded where the event falls in
    /// its Turn. `from` is the Model it left, where the Provider named it, and
    /// `reason` says why for a reader, where it gave a reason. It never
    /// changes the Agent Selection, so a routed Selection choosing a Model
    /// for each call reports none.
    Rerouted {
        from: Option<crate::protocol::ModelId>,
        to: crate::protocol::ModelId,
        reason: Option<String>,
    },
    /// A Route's decision, recorded where the event falls in its Turn.
    RouteDecided {
        decision: crate::protocol::RouteDecision,
    },
    CommandStarted {
        activity_id: ProviderActivityId,
        command: String,
        cwd: Option<PathBuf>,
        /// The file the command reads, where the Provider's own reading of it
        /// says it reads one.
        read: Option<crate::protocol::FileRead>,
    },
    CommandOutputDelta {
        activity_id: ProviderActivityId,
        content: String,
    },
    CommandCompleted {
        activity_id: ProviderActivityId,
        status: ProviderCommandStatus,
        exit_status: Option<i32>,
    },
    FileChangeStarted {
        activity_id: ProviderActivityId,
        changes: Vec<FileChange>,
    },
    /// The paths of a File Change in progress, as the Provider streams them
    /// while the change is still being written. What it streams of their
    /// content is no diff, and is dropped.
    FileChangeUpdated {
        activity_id: ProviderActivityId,
        changes: Vec<FileChange>,
    },
    /// What the Provider reported of a File Change before writing it: the
    /// diff it proposes, which an Approval of the change is drawn from, kept
    /// in place of any proposed before (ADR-0085).
    FileChangeProposed {
        activity_id: ProviderActivityId,
        diffs: Vec<ReportedFileDiff>,
    },
    /// The File Change settled, with what the Provider reported of it then,
    /// where it reported anything. Only a change that was made keeps that
    /// report, in place of the one proposed; one declined, failed or stopped
    /// keeps what it proposed (ADR-0085).
    FileChangeCompleted {
        activity_id: ProviderActivityId,
        status: ProviderFileChangeStatus,
        diffs: Option<Vec<ReportedFileDiff>>,
    },
    /// The Agent began using a Tool that no more specific Activity records.
    /// A Provider opens the row as early as it learns of the use — before an
    /// Approval that gates it can arrive — so the input, rendered for display
    /// by the Provider, may be unknown yet and follow in
    /// [`Self::ToolCallInputKnown`].
    ///
    /// The input is a [`ToolCallInput`], which only the Tool's arguments and
    /// the Tool they were given to make, so what the Broker withholds of a
    /// call of its own Tools is withheld on every Provider.
    ToolCallStarted {
        activity_id: ProviderActivityId,
        /// The Tool's name as the Provider spells it.
        name: String,
        /// The MCP server hosting the Tool, where it has one.
        server: Option<String>,
        input: Option<ToolCallInput>,
        /// The file the Tool reads, where the Provider knows the Tool for one
        /// that reads a file and its arguments name it.
        read: Option<crate::protocol::FileRead>,
    },
    /// A started Tool Call's input, once known, with the file it reads where
    /// that input names one.
    ToolCallInputKnown {
        activity_id: ProviderActivityId,
        input: ToolCallInput,
        read: Option<crate::protocol::FileRead>,
    },
    ToolCallOutputDelta {
        activity_id: ProviderActivityId,
        content: String,
    },
    /// The output a Tool Call has sent so far is all of it the Provider will
    /// send: it cut the rest away, as Codex does an MCP result past about
    /// 1 MiB.
    ToolCallOutputTruncated {
        activity_id: ProviderActivityId,
    },
    ToolCallCompleted {
        activity_id: ProviderActivityId,
        status: ProviderToolCallStatus,
        /// How many parts of the result that were not text — images, audio,
        /// resources — the Provider left out of the output it sent, every
        /// picture part among them (ADR-0088).
        omitted_parts: u32,
        /// Each picture part the result returned, in its order, as the
        /// Provider handed it over. Orchestration keeps them before it
        /// publishes the completion.
        pictures: ToolCallPictures,
    },
    /// The Provider began a block of Reasoning. Its content follows as deltas,
    /// and its title arrives separately because a Provider that leads with one
    /// only reveals it once enough of the block has streamed.
    ReasoningStarted {
        activity_id: ProviderActivityId,
    },
    ReasoningTitleChanged {
        activity_id: ProviderActivityId,
        title: String,
    },
    ReasoningDelta {
        activity_id: ProviderActivityId,
        content: String,
    },
    ReasoningCompleted {
        activity_id: ProviderActivityId,
    },
    /// The Turn's Agent delegated work to a Subagent. The event lands in the
    /// spawner's Session — the owning Session, or a Subagent's own for a
    /// nested spawn — and orchestration answers it by opening the Subagent's
    /// child Session and the row that stands for it.
    SubagentStarted {
        subagent_id: ProviderSubagentId,
        name: String,
        description: String,
        /// The spawn's Delegation: the text the spawner's Agent handed the
        /// Subagent, where the Provider reports it. It opens the child
        /// Session's first Turn as a Message from the spawner's Agent.
        delegation: Option<String>,
    },
    /// The Turn's Agent resumed a settled Subagent: the same agent, named by
    /// the identity its spawn carried, continuing the same conversation. Like
    /// a spawn, the event lands in the delegating Session — the owning
    /// Session, or a Subagent's own when a sibling sends the resume — and
    /// orchestration answers it by beginning the next Turn in the Subagent's
    /// existing Session and adding the row that stands for this stretch of
    /// its work. One the owning Session delegates after its Turn settled
    /// begins a Continuation there to hold that row, whatever else is owed,
    /// which the Provider settles at its own boundary like any other. One a
    /// Subagent delegated but that reaches its Subagent only once the
    /// delegating one has settled begins a Continuation of the delegating
    /// Subagent's Session instead, which holds the row and settles at once
    /// (ADR 0033). The
    /// identity finds that Session even when an earlier process spawned the
    /// Subagent, because it is stored with the Session. `description` is what
    /// the resume asked for; the Subagent's Title stays what its spawn said,
    /// and its rows keep its spawn's name. `name` is used only when Shaman holds
    /// no Session for the identity at all, and so records the resume as a new
    /// Subagent rather than losing it.
    SubagentResumed {
        subagent_id: ProviderSubagentId,
        name: String,
        description: String,
        /// The resume's Delegation: the text the delegating Agent sent the
        /// Subagent, where the Provider reports it. It opens the Turn the
        /// resume begins as a Message from the delegating Agent.
        delegation: Option<String>,
    },
    /// A Delegation the Provider delivered into a Subagent's working Turn:
    /// a steer (ADR 0032), reported at the point the Subagent received it.
    /// Like a spawn or a resume, the event is attributed to the delegating
    /// Agent — the owning Session's, or a sibling Subagent's — and names the
    /// Subagent it reached, but it begins no Turn and adds nothing to the
    /// delegating Transcript: orchestration adds the Delegation, as a Message
    /// from the delegating Agent, to the Turn the Subagent is working in. It
    /// is no output of any Turn of the delegating Session's, so it never
    /// begins a Continuation there. A steer naming a Subagent that is not
    /// working — stopped, or settled — was never delivered, and stands
    /// nowhere.
    SubagentSteered {
        subagent_id: ProviderSubagentId,
        delegation: String,
    },
    /// The Delegation that began a Subagent's working stretch, reported only
    /// after the `SubagentStarted` or `SubagentResumed` that began the
    /// stretch, that event having carried none — as when a Provider announces
    /// a spawn by the agent it started and hands the Subagent its task as the
    /// Subagent's own first input. Like a steer, the event is attributed to
    /// the delegating Agent — the owning Session's, or a sibling Subagent's —
    /// names the Subagent it reached, and begins no Turn; but it is no steer,
    /// because the Subagent received it before anything else of the stretch:
    /// orchestration adds it, as a Message from the delegating Agent, at the
    /// head of the Turn the stretch works in, where a Delegation reported with
    /// the spawn or resume would have opened it, and gives the stretch's row
    /// the description it lacked — the Delegation's first line. The one way
    /// it stands apart from a Delegation reported with a resume is behind any
    /// Watch Outcome that resume released into the Turn: the Outcome that
    /// woke the Subagent heads the Turn it next works in, whatever began it,
    /// and is recorded as the resume begins that Turn, before this event can
    /// arrive. It is no output of any Turn of the delegating Session's, so it
    /// never begins a Continuation there. One naming a Subagent Shaman stopped
    /// trails it as a late echo, and stands nowhere; one naming a Subagent
    /// with no working stretch otherwise is an invalid event, which fails the
    /// Turn it would have landed in by its attribution, as any invalid event
    /// does.
    SubagentDelegated {
        subagent_id: ProviderSubagentId,
        delegation: String,
    },
    /// A settled Subagent's own Watch woke it, or input Shaman handed it itself
    /// — a Subagent Report (ADR 0035) — began a turn of its: the same agent
    /// works on in the same conversation, though no Agent delegated anything
    /// to it. So it is no resume (ADR 0031) and gains no row in any
    /// Transcript: its work lands in a Continuation of the Subagent's own
    /// Session, headed by any Watch Outcome that woke it, and its Session
    /// Works again — and with it every Session above it. A Subagent already
    /// woken, or still working, has nothing more to wake. The Provider's next `SubagentCompleted` for it settles
    /// that Continuation as it settles any stretch. Like the rest of a
    /// Subagent's lifecycle it names the Subagent by `subagent_id` whatever its
    /// attribution, and it is no output of any Turn of the delegating
    /// Session's: nothing there caused it.
    SubagentWoken {
        subagent_id: ProviderSubagentId,
    },
    /// The Provider revised what a working Subagent is doing.
    SubagentUpdated {
        subagent_id: ProviderSubagentId,
        description: String,
    },
    /// Provider evidence of the Model presently running one Subagent.
    SubagentModelChanged {
        subagent_id: ProviderSubagentId,
        model: crate::protocol::ModelId,
    },
    /// The Provider reported a Subagent's current stretch of work settling.
    /// This settles the stretch's row and the child Session's Turn it worked
    /// in together. Later output is discarded until a resume begins another
    /// stretch; ordered Context Fill measurements may still refresh the child
    /// Session.
    SubagentCompleted {
        subagent_id: ProviderSubagentId,
        status: ProviderSubagentStatus,
    },
    /// The Agent left work running that may wake it into a Continuation — a
    /// Watch: a background shell or a monitor, whose settling or report the
    /// Provider delivers to the Agent. It lands in the Session whose Agent
    /// started it, named by the attribution. A Watch is never output of any
    /// Turn: the Command that started it already stands in the Transcript, so
    /// the event only keeps the Session Monitoring once nothing is Working.
    WatchStarted {
        watch_id: ProviderWatchId,
        /// What the Watch is doing, in the words the Provider gives it.
        description: String,
    },
    /// A Watch settled, however it ended. `woke_agent` says whether its
    /// settling is delivered to the Agent, which then works on in a
    /// Continuation the Provider begins; a Watch stopped by an interrupt or
    /// lost with its process wakes nothing. Like its start it is no output of
    /// any Turn.
    WatchSettled {
        watch_id: ProviderWatchId,
        outcome: ProviderWatchOutcome,
        /// The Provider's own account of how the Watch settled, where it gave
        /// one. It is display text, never parsed.
        summary: Option<String>,
        woke_agent: bool,
    },
    /// The Provider began compacting the context of the conversation the
    /// event is attributed to: replacing what its Agent remembers with a
    /// summary. It records a Compaction, Active while the Provider
    /// summarises, in the Turn it fell in — the owning Session's, a working
    /// Subagent's, or a Continuation it begins when no Turn is active there.
    /// A Provider may restate that it is still compacting; while a Compaction
    /// is Active, that is the same occasion rather than another. A Provider
    /// whose compaction runs in a native turn it began on its own reports
    /// [`Self::ContinuationStarted`] first, so an interrupt — or the next
    /// Prompt's delivery — stops that turn rather than only the Continuation
    /// Shaman holds it in.
    CompactionStarted,
    /// The Provider's Compaction completed, with the Context Fill before and
    /// after in tokens where it reported them. A side it leaves out is read
    /// from the Session's own Context Fill readings instead, so a Provider
    /// that measures neither need only keep reporting [`Self::ContextFill`].
    /// One reported with no start before it records a Compaction settled from
    /// the moment it stands. `summary` is what the Agent was left with, where
    /// the Provider gave it, as the Provider's summarising call wrote it —
    /// unwrapped of whatever the Provider put around it for the Agent, and
    /// uncapped, since orchestration stores it under Shaman's cap.
    CompactionCompleted {
        before_tokens: Option<u64>,
        after_tokens: Option<u64>,
        summary: Option<String>,
    },
    /// The Provider's Compaction failed, with its account of why where it gave
    /// one. Only the Compaction fails: the Turn it fell in Settles as the
    /// Provider says. Like a completion, one with no start records a
    /// Compaction settled from the moment it stands.
    CompactionFailed {
        error: Option<String>,
    },
    /// The moment the Prompt Cache of the conversation the event is
    /// attributed to lapses, as a Provider declaring
    /// [`CacheLifetime::Reported`] states it with a request that wrote or
    /// refreshed the cache. Only the owning Session's moment is kept, and it
    /// is no output of any Turn on its own: it begins no Continuation.
    PromptCacheLapseReported {
        lapses_at: crate::protocol::SessionTimestamp,
        /// The Model whose call wrote the cache, where the Provider named it.
        model: Option<ModelId>,
        /// How long the Provider keeps the cache that call wrote, where it
        /// said.
        lifetime: Option<std::time::Duration>,
        /// Which write price that call paid, which the penalty for writing it
        /// afresh is forecast at: [`crate::protocol::CacheWritePrice::Default`]
        /// unless the Provider says it paid another.
        write_price: crate::protocol::CacheWritePrice,
        /// The largest prompt, in tokens, that call could send, where the
        /// Provider said: a Provider pricing by tier priced the call by it.
        prompt_limit_tokens: Option<u64>,
    },
    /// A Model Call of the conversation the event is attributed to used its
    /// Prompt Cache, which keeps the cache from lapsing, as a Provider
    /// declaring [`CacheLifetime::Inferred`] states each one. Shaman takes the
    /// moment it arrives, on the Server's clock, as the moment of the call. Only the owning Session's are kept, and one is no output of
    /// any Turn on its own: it begins no Continuation.
    PromptCacheRefreshed {
        /// What the request wrote to the cache — at the shortest lifetime,
        /// where it wrote at several — and none where it wrote nothing, read
        /// from the cache alone, so the write last observed holds.
        written: Option<CacheWritten>,
        /// The Model that ran the request, where it is not the one the Turn
        /// selected: the Provider fell back to another, or the selection
        /// routes its calls.
        model: Option<ModelId>,
    },
    /// The Provider revised what it needs to carry the owning Session's
    /// conversation across a restart, replacing the Resume State its startup
    /// reported. Only the Provider reads the payload back, at the next start;
    /// orchestration stores it for the owning Session whatever the event's
    /// attribution, and it is no output of any Turn.
    ResumeStateChanged {
        resume_state: ProviderResumeState,
    },
    /// The Provider's latest complete reading of the active Turn. Each absent
    /// field remains absent through the protocol, and the Cost beside them is
    /// frozen by the Session store on the Basis the event names.
    ///
    /// `model_shares` splits the same reading by Actual Model, where the
    /// Provider has evidence of which Model did which part: each Share's
    /// Usage is part of `usage`, and its Cost is on `cost`'s terms — its
    /// Basis, its Coverage, and, for a running total, its reporting
    /// lifetime. So where `cost` is a running total, each Share's Cost is
    /// that Model's running total in the same lifetime, never the Turn's
    /// increment of it: Cost Coverage takes the increments. A Share states
    /// no Cost where `cost` is absent. What the Shares leave uncovered is
    /// the unattributed remainder, which stays with the Agent Selection. A
    /// Provider with no such evidence states none, and its whole Turn stays
    /// with the Selection. Like the reading, the Shares replace the last
    /// ones whole. See [`ModelShare`].
    Usage {
        usage: Usage,
        cost: Option<MeteredCost>,
        model_shares: Vec<ModelShare>,
    },
    /// A status message the Provider gave the Turn for a reader to see, such
    /// as an ACP Provider's informational `notice` update, recorded as a
    /// Status row where the event falls in its Turn. It is no output owed a
    /// Continuation on its own: one arriving with no Turn active is dropped,
    /// so a stray status message never opens a Turn to hold it.
    StatusMessage {
        text: String,
    },
    /// A failure the Provider reported within the Turn that does not end it,
    /// such as an ACP Provider's `notice` update of `error` severity,
    /// recorded as an Error row
    /// where the event falls in its Turn; the Turn Settles only as its own
    /// terminal event says. Like [`Self::StatusMessage`], one arriving with
    /// no Turn active is dropped.
    ErrorMessage {
        text: String,
    },
    TurnCompleted,
    TurnInterrupted,
    AgentSelectionRejected {
        message: String,
    },
    TurnFailed {
        message: String,
    },
}

/// Reports replace the measurement, including when occupancy decreases.
/// Allocate sequence numbers when observations/requests begin, not when an
/// asynchronous response completes. Numbers must increase within each Turn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContextFillReport {
    /// `None` binds a synchronous, ordered stream event to its routed Turn.
    /// Delayed requests must use the ID from `ProviderTurnInput` instead.
    pub turn_id: Option<crate::protocol::TurnId>,
    pub sequence: u64,
    pub fill: crate::protocol::ContextFill,
}

/// Ordered Context Breakdown measurement reported by a Provider after a Turn
/// or Compaction, gated by Turn ID and sequence like [`ContextFillReport`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextBreakdownReport {
    pub turn_id: Option<crate::protocol::TurnId>,
    pub sequence: u64,
    pub breakdown: crate::protocol::ContextBreakdown,
}

/// A Cost one Provider event carries, together with the Basis that says how
/// far to trust it. Pairing the two makes a Cost impossible to record without
/// stating who computed it, so a rate-table estimate can never be stored as a
/// Provider's own figure.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct MeteredCost {
    cost: Cost,
    basis: CostBasis,
    coverage: CostCoverage,
    is_partial: bool,
}

impl MeteredCost {
    /// A dollar figure the Provider stated itself.
    pub const fn reported(cost: Cost) -> Self {
        Self {
            cost,
            basis: CostBasis::Reported,
            coverage: CostCoverage::Turn,
            is_partial: false,
        }
    }

    pub fn reported_subtree(cost: Cost, reporting_lifetime: impl Into<String>) -> Self {
        Self {
            cost,
            basis: CostBasis::Reported,
            coverage: CostCoverage::SessionSubtree {
                reporting_lifetime: reporting_lifetime.into(),
            },
            is_partial: false,
        }
    }

    pub fn partial(mut self) -> Self {
        self.is_partial = true;
        self
    }

    pub const fn cost(&self) -> Cost {
        self.cost
    }

    pub const fn basis(&self) -> CostBasis {
        self.basis
    }

    pub fn coverage(&self) -> &CostCoverage {
        &self.coverage
    }

    pub const fn is_partial(&self) -> bool {
        self.is_partial
    }
}

impl From<EstimatedCost> for MeteredCost {
    fn from(estimated: EstimatedCost) -> Self {
        Self {
            cost: estimated.cost(),
            basis: estimated.basis(),
            coverage: CostCoverage::Turn,
            is_partial: false,
        }
    }
}

/// One Model's part of one Provider report, which a [`ReportedMetering`]
/// adds to that Model's Share.
#[derive(Debug, PartialEq)]
pub(super) struct ShareReport {
    pub(super) model: ModelId,
    pub(super) usage: Usage,
    pub(super) cost: Option<Cost>,
}

/// The cumulative Usage and Provider-reported Cost of the work one reading
/// covers: an active Turn, or an Errand. A field stays known only while every contributing Provider report states a
/// valid value; overflow and omission degrade that field to absence rather
/// than manufacturing a number.
pub(super) struct ReportedMetering {
    usage: Usage,
    reported_cost: Option<Cost>,
    cost_complete: bool,
    native_meter_overflowed: bool,
    /// The reading's Model Shares, each a reading of its own over the
    /// reports that named that Model, in the order each Model was first
    /// reported. A report naming no Model adds to the reading alone.
    shares: Vec<(ModelId, ReportedMetering)>,
}

impl ReportedMetering {
    pub(super) fn new(usage: Usage, reported_cost: Option<Cost>) -> Self {
        Self {
            usage,
            reported_cost,
            cost_complete: reported_cost.is_some(),
            native_meter_overflowed: false,
            shares: Vec::new(),
        }
    }

    /// Adds one report to the reading `slot` holds, starting it with that
    /// report where there is none yet, and to the Model Share of `model`
    /// beside it where the report names the Model whose call it measures,
    /// and answers the reading.
    pub(super) fn accumulate_on(
        slot: &mut Option<Self>,
        model: Option<ModelId>,
        usage: Usage,
        reported_cost: Option<Cost>,
    ) -> &Self {
        let share = model.map(|model| ShareReport {
            model,
            usage: usage.clone(),
            cost: reported_cost,
        });
        Self::accumulate_with(slot, usage, reported_cost, share, Self::add)
    }

    /// Adds one report of a running total to the reading `slot` holds,
    /// starting it with that report where there is none yet, as
    /// [`Self::add_usage_with_cumulative_cost`] adds one, and adds each
    /// Model's part of the report to its Model Share beside it: the part's
    /// Usage is the report's own work on that Model, and its Cost that
    /// Model's running total on the same terms as the reading's.
    pub(super) fn accumulate_running(
        slot: &mut Option<Self>,
        usage: Usage,
        running_cost: Option<Cost>,
        shares: impl IntoIterator<Item = ShareReport>,
    ) -> &Self {
        Self::accumulate_with(
            slot,
            usage,
            running_cost,
            shares,
            Self::add_usage_with_cumulative_cost,
        )
    }

    /// Adds one report to the reading `slot` holds by `add`, starting it
    /// with that report where there is none yet, and each of `shares` to
    /// the Model Share it names the same way, starting the Share where the
    /// reading holds none for its Model.
    fn accumulate_with(
        slot: &mut Option<Self>,
        usage: Usage,
        cost: Option<Cost>,
        shares: impl IntoIterator<Item = ShareReport>,
        add: fn(&mut Self, Usage, Option<Cost>),
    ) -> &Self {
        let metering = match slot {
            Some(metering) => {
                add(metering, usage, cost);
                metering
            }
            None => slot.insert(Self::new(usage, cost)),
        };
        for share in shares {
            match metering
                .shares
                .iter_mut()
                .find(|(held, _)| *held == share.model)
            {
                Some((_, held)) => add(held, share.usage, share.cost),
                None => metering
                    .shares
                    .push((share.model, Self::new(share.usage, share.cost))),
            }
        }
        metering
    }

    pub(super) fn add(&mut self, usage: Usage, reported_cost: Option<Cost>) {
        self.add_usage(usage);
        match reported_cost {
            Some(next) => {
                self.reported_cost = match self.reported_cost {
                    Some(current) => current.checked_add(next),
                    None => Some(next),
                };
                self.cost_complete &= self.reported_cost.is_some();
            }
            None => self.cost_complete = false,
        }
    }

    fn add_usage(&mut self, usage: Usage) {
        self.usage.fresh_input_tokens =
            add_reported_counts(self.usage.fresh_input_tokens, usage.fresh_input_tokens);
        self.usage.cache_read_tokens =
            add_reported_counts(self.usage.cache_read_tokens, usage.cache_read_tokens);
        self.usage.cache_write_tokens =
            add_reported_counts(self.usage.cache_write_tokens, usage.cache_write_tokens);
        self.usage.output_tokens =
            add_reported_counts(self.usage.output_tokens, usage.output_tokens);
        self.usage.reasoning_tokens =
            add_reported_counts(self.usage.reasoning_tokens, usage.reasoning_tokens);
        if !self.native_meter_overflowed {
            self.usage.native_meter = match (self.usage.native_meter, usage.native_meter) {
                (Some(current), Some(next)) => match current.checked_add(next) {
                    Some(total) => Some(total),
                    None => {
                        self.native_meter_overflowed = true;
                        None
                    }
                },
                (Some(current), None) => Some(current),
                (None, Some(next)) => Some(next),
                (None, None) => None,
            };
        }
    }

    pub(super) fn add_usage_with_cumulative_cost(
        &mut self,
        usage: Usage,
        reported_cost: Option<Cost>,
    ) {
        self.add_usage(usage);
        match reported_cost {
            Some(cost)
                if self
                    .reported_cost
                    .is_none_or(|current| cost.nano_usd() >= current.nano_usd()) =>
            {
                self.reported_cost = Some(cost);
                self.cost_complete = true;
            }
            Some(_) | None => self.cost_complete = false,
        }
    }

    pub(super) fn event(&self) -> ProviderEvent {
        ProviderEvent::Usage {
            usage: self.usage.clone(),
            cost: self.reported_cost.map(|cost| {
                let metered = MeteredCost::reported(cost);
                if self.cost_complete {
                    metered
                } else {
                    metered.partial()
                }
            }),
            model_shares: self.model_shares(self.reported_cost.is_some()),
        }
    }

    /// The reading's Model Shares. A Share's Cost is on the reading's
    /// terms, so a reading that states no Cost of its own — `priced` false
    /// — leaves none for its Shares.
    fn model_shares(&self, priced: bool) -> Vec<ModelShare> {
        self.shares
            .iter()
            .map(|(model, share)| {
                let cost = share.reported_cost.filter(|_| priced);
                ModelShare {
                    model: model.clone(),
                    usage: share.usage.clone(),
                    cost,
                    cost_is_partial: cost.is_some() && !share.cost_complete,
                }
            })
            .collect()
    }

    /// The reading as an Errand's consumption. An Errand's Cost is fixed
    /// whole or not at all, so one that some contributing report left
    /// unpriced is absent rather than understated.
    pub(super) fn into_errand_consumption(self) -> ErrandConsumption {
        let cost = self.complete_cost().map(ErrandCost::reported);
        ErrandConsumption {
            usage: Some(self.usage),
            cost,
        }
    }

    pub(super) fn subtree_event(&self, reporting_lifetime: &str) -> ProviderEvent {
        let cost = self
            .complete_cost()
            .map(|cost| MeteredCost::reported_subtree(cost, reporting_lifetime));
        ProviderEvent::Usage {
            usage: self.usage.clone(),
            model_shares: self.model_shares(cost.is_some()),
            cost,
        }
    }

    /// The Cost every contributing report priced, or nothing where any left
    /// it unpriced.
    fn complete_cost(&self) -> Option<Cost> {
        self.cost_complete.then_some(self.reported_cost).flatten()
    }
}

/// A token count a Provider stated, or absence where it did not or where the
/// figure it stated cannot be one. Every Provider meters in signed counts, and
/// a negative one is a Provider bug: reading it as absent degrades the record
/// rather than corrupting it.
pub(super) fn reported_count(count: Option<i64>) -> Option<u64> {
    count.and_then(|count| u64::try_from(count).ok())
}

/// A stated total with the counts nested inside it taken back out, so the five
/// parts a [`Usage`] stores never overlap and no consumer downstream ever has
/// to subtract. A subset larger than its total is as unreadable as a negative
/// count, and degrades the part to absence the same way.
pub(super) fn exclusive_count(
    total: Option<i64>,
    subsets: impl IntoIterator<Item = Option<i64>>,
) -> Option<u64> {
    let total = reported_count(total)?;
    subsets.into_iter().try_fold(total, |remaining, subset| {
        let subset = match subset {
            Some(count) => u64::try_from(count).ok()?,
            None => 0,
        };
        remaining.checked_sub(subset)
    })
}

fn add_reported_counts(current: Option<u64>, next: Option<u64>) -> Option<u64> {
    current
        .zip(next)
        .and_then(|(current, next)| current.checked_add(next))
}

/// A Provider Shaman hosts.
///
/// Its declarations — [`Self::cache_lifetime`], [`Self::manual_compaction`],
/// [`Self::takes_routing_tier`] and [`Self::routes_calls`] — are read with the
/// Session store's lock held, as are the first poll of [`Self::prompt_rates`]
/// and [`Self::provider_id`]: they answer from what the runtime holds in
/// memory, as `crate::sessions::SessionStore` says of whatever runs under
/// that lock.
pub trait ProviderRuntime: Send + Sync + 'static {
    fn provider_id(&self) -> ProviderId;

    /// The Provider's name as the user reads it — "Codex", never `codex`.
    /// Declared here so the runtime is the single source of the name every
    /// surface prints, and required rather than defaulted so a new Provider
    /// cannot ship without one.
    fn display_name(&self) -> &str;

    fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery>;

    /// Offers the effective user-invocable Skill Catalog for exactly one
    /// Execution Directory. Discovery and native identifiers remain inside the Provider;
    /// the generic boundary returns only opaque identities and safe metadata.
    /// Providers may inherit the unavailable catalog while their adapter has no
    /// Skill implementation, which keeps ordinary Prompt behavior independent
    /// of Skill discovery.
    fn skill_catalog(&self, execution_directory: &Path) -> ProviderFuture<'_, SkillCatalog> {
        let catalog = SkillCatalog {
            provider: self.provider_id(),
            execution_directory: crate::protocol::ExecutionDirectory {
                path: execution_directory.to_owned(),
            },
            skills: Vec::new(),
            capabilities: SkillCatalogCapabilities {
                max_distinct_invocations: None,
                supported_deliveries: Vec::new(),
            },
            status: SkillCatalogStatus::Unavailable {
                message: "Skill discovery is not implemented for this Provider".to_owned(),
            },
        };
        Box::pin(async move { Ok(catalog) })
    }

    /// Forces the Provider to refresh its native Skill authority. Providers
    /// without a native cache inherit ordinary discovery; adapters such as
    /// Codex override this to request their native force-refresh operation.
    fn refresh_skill_catalog(
        &self,
        execution_directory: &Path,
    ) -> ProviderFuture<'_, SkillCatalog> {
        self.skill_catalog(execution_directory)
    }

    /// Adds Provider-specific recovery guidance when a Skill delivery mode is unavailable.
    /// Capability enforcement stays generic; only the adapter knows whether another delivery is
    /// a meaningful alternative for its native invocation mechanism.
    fn skill_delivery_rejection_guidance(
        &self,
        _delivery: SkillPromptDelivery,
    ) -> Option<&'static str> {
        None
    }

    /// Reports Provider-native Skill changes as invalidations. The generation
    /// value is deliberately opaque: the server refreshes every cached
    /// Execution Directory for this Provider instead of interpreting native details.
    fn subscribe_skill_catalog_invalidations(&self) -> Option<watch::Receiver<u64>> {
        None
    }

    /// Lets go of whatever this runtime keeps for the Shaman Session
    /// `session_id` across its Provider processes: the Session is gone.
    /// Runtimes that keep nothing so need not implement it.
    fn forget_session(&self, session_id: crate::protocol::SessionId) {
        let _ = session_id;
    }

    /// Hears what this Provider learns of its Models while its Sessions run,
    /// outside any discovery: the Model Catalog takes each in as it would a
    /// discovery's answer, and remembers it. Runtimes that learn nothing so
    /// need not implement it.
    fn subscribe_learned_models(
        &self,
    ) -> Option<tokio::sync::broadcast::Receiver<ProviderModelDiscovery>> {
        None
    }

    fn start_session(
        &self,
        request: ProviderSessionRequest,
    ) -> ProviderFuture<'_, ProviderSessionConnection>;

    /// Runs one Errand: delivers its Prompt, asks for its shape, and answers
    /// with the JSON the Provider replied, beside the Usage and Cost giving it
    /// consumed where the Provider can tell — and, failing, with what the
    /// attempt consumed where it can tell that (ADR 0057). How that happens is the runtime's
    /// own business — a native one-shot mode where the harness offers one, and
    /// otherwise a Provider-side session it starts and discards (ADR 0011) —
    /// and the caller never learns which path ran.
    ///
    /// This knows nothing about Titles. It is a general "run this once, answer
    /// in this shape" capability, so a later compaction or summarization Errand
    /// reuses it unchanged. It is not defaulted, so a new Provider has to decide
    /// how it runs Errands rather than silently running none.
    fn run_errand(&self, errand: ProviderErrand) -> ErrandFuture<'_>;

    /// What this Provider prices a prompt's input on `model` at today, by
    /// how large the prompt is and how long its cache is kept: the one
    /// declaration of its prices, from which a Session's Lapse Penalty is
    /// forecast and Insights estimates what caching saved, at the standard
    /// tier. Absent where it knows no rate table that prices the Model's
    /// fresh input, cache reads, and cache writes alike. Never launches
    /// anything only to answer, so a Provider whose rates live in a harness
    /// not running now answers none.
    ///
    /// The Session store may poll the future once with its own lock held, to
    /// land a Lapse Penalty with the revision that wants it, and drop it if it
    /// is not ready. So before the future first waits it must not block, nor
    /// do synchronous I/O — read a file, start a fetch — nor call into the
    /// store; what it holds in memory it may answer from at once.
    ///
    /// `options` are the Model Options the prompt is sent under. Where one
    /// moves the price, as a context tier does, the rates are narrowed to
    /// what it chooses; where none does, every tier is answered. They may name
    /// options `model` does not offer — a routing Selection's options are
    /// passed with the Model that wrote the cache — and an implementation
    /// ignores those.
    fn prompt_rates<'a>(
        &'a self,
        model: &'a ModelId,
        options: &'a [ModelOptionSelection],
    ) -> PromptRatesFuture<'a> {
        let _ = (model, options);
        Box::pin(async { None })
    }

    /// The Errand Selection this Provider declares: the Model its own Errands
    /// run at, chosen for cheapness and speed rather than capability, and the
    /// Model Options to run it under. Nothing, for a Provider that knows
    /// nothing cheaper than the Model it already defaults to — whoever asks for
    /// an Errand then falls back to that default.
    ///
    /// It is a whole Agent Selection rather than a Model identifier because
    /// nothing in the Model Option types conveys magnitude: reasoning efforts
    /// are relayed in the Provider's own publication order under the Provider's
    /// own wire identifiers, so "the least effort" is not derivable and has to
    /// be declared by the runtime that understands its own vocabulary. Matching
    /// effort identifiers by convention instead would break silently the day a
    /// Provider ships an effort named something new.
    ///
    /// This is a declaration and not a resolution: the Model it names may have
    /// been withdrawn since, and whoever asks for an Errand resolves it against
    /// the live catalog every time. It is deliberately separate from
    /// [`ModelDescriptor::is_default`] — the Model a user should converse with
    /// and the Model that should write six words are different questions. It is
    /// not defaulted, so a new Provider has to answer the second one.
    fn errand_selection(&self) -> Option<AgentSelection>;

    /// Whether this Provider can stop one working Subagent on its own,
    /// leaving the rest of the Session running. Defaulted to `false` so a
    /// Provider without the capability offers nothing, and every surface that
    /// would offer the stop reads this one declaration.
    fn supports_subagent_stop(&self) -> bool {
        false
    }

    /// What of a shell's environment this Provider depends on. Defaulted so a
    /// test's stand-in need not say; every built-in Provider must, as
    /// `every_built_in_provider_declares_what_finds_it` holds.
    fn environment(&self) -> ProviderEnvironment {
        ProviderEnvironment::default()
    }

    /// How far this Provider compacts a Session's context on request.
    /// Defaulted to [`ManualCompaction::Unsupported`], matching the refusal
    /// [`ProviderSession::compact`] defaults to, so a Provider without the
    /// capability offers nothing: every surface explaining `/compact` reads
    /// this one declaration, and so does a scheduled Compaction, which asks
    /// it with [`Self::cache_lifetime`] whether the Provider can be asked at
    /// all.
    fn manual_compaction(&self) -> ManualCompaction {
        ManualCompaction::Unsupported
    }

    /// How long this Provider keeps a Session's Prompt Cache while it sits
    /// idle. Defaulted to [`CacheLifetime::None`], so a Provider added later
    /// is never warned about a lapse it does not have; every built-in
    /// Provider declares its own, none included. Every lapse moment is read
    /// off this one declaration.
    fn cache_lifetime(&self) -> CacheLifetime {
        CacheLifetime::None
    }

    /// Whether this Provider says, when asked, what occupies a Session's
    /// context. Defaulted to `false`, matching the refusal
    /// [`ProviderSession::context_breakdown`] defaults to.
    fn offers_context_breakdown(&self) -> bool {
        false
    }

    /// Which kind of Provider this is. Defaulted to
    /// [`ProviderKind::Native`], which every runtime but an ACP Provider's is.
    fn kind(&self) -> ProviderKind {
        ProviderKind::Native
    }

    /// Where this Provider comes from, which says whether it is on where
    /// nothing pins it. Defaulted to [`ProviderSource::Native`], which every
    /// runtime but an ACP Provider's is; an ACP Provider's says its own.
    fn source(&self) -> ProviderSource {
        ProviderSource::Native
    }

    /// Whether the user has left this Provider on under `settings`, its
    /// source's default where nothing pins it. Every site asking whether a
    /// hosted Provider is on asks here, so none can leave out its source.
    fn is_enabled(&self, settings: &EffectiveSettings) -> bool {
        settings.provider_enabled(&self.provider_id(), self.source())
    }

    /// Whether a Prompt may steer one of this Provider's Turns already
    /// running. Defaulted to `true`, which every Native Provider does.
    fn supports_steer(&self) -> bool {
        true
    }

    /// Whether one of this Provider's Sessions may Move to another Execution
    /// Directory. Defaulted to `true`, which every Native Provider does.
    fn supports_move(&self) -> bool {
        true
    }

    /// Whether this Provider reports its own native Subagents to Shaman, so
    /// they stand in the Session's Transcript and Subagents view. Defaulted to
    /// `true`, which every Native Provider does; a Provider whose native
    /// Subagents Shaman cannot observe overrides this to `false`, steering its
    /// Agent toward the Broker's `spawn_subagent` instead.
    fn reports_native_subagents(&self) -> bool {
        true
    }

    /// Whether a Prompt to this Provider may carry image Attachments.
    /// Defaulted to `true`, which every Native Provider takes.
    fn supports_image_attachments(&self) -> bool {
        true
    }

    /// What this Provider can do, as its catalog tells every Client: read
    /// off the declarations above, one place for each, so what a Client is
    /// told follows whatever the Server reads of the same declaration. Not
    /// for a runtime to override; it declares each part instead.
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_subagent_stop: self.supports_subagent_stop(),
            manual_compaction: self.manual_compaction(),
            offers_context_breakdown: self.offers_context_breakdown(),
            supports_steer: self.supports_steer(),
            supports_move: self.supports_move(),
            supports_image_attachments: self.supports_image_attachments(),
        }
    }

    /// Whether this Provider runs a process of its own for each Session,
    /// rather than one every Session shares. A Session whose Provider does
    /// has that process stopped once it has waited idle for the Server's
    /// `provider_idle_shutdown` with nothing owed on it, unless its
    /// connection declines through [`ProviderSession::can_stop_when_idle`],
    /// and its conversation resumes from its stored Resume State at its next
    /// Turn, so idle Sessions hold no processes, nor the pipes to them,
    /// however many there are. A process every Session shares costs nothing
    /// more for each idle Session, and its connections are not stopped for
    /// waiting idle. Defaulted to `false`.
    fn launches_a_process_per_session(&self) -> bool {
        false
    }

    /// Whether a Model Catalog newly made for this runtime — its Provider
    /// coming to be hosted, or relaunched — waits for a client to read the
    /// catalog before asking it for its Models, rather than asking at once.
    /// Asking an ACP Provider launches it, which neither a Server starting
    /// nor a change of what the Server hosts should do by itself: an ACP
    /// Provider is asked as a client reads the catalog, as the user turns it
    /// on, or as the user asks again (ADR-0091). Defaulted to `false`.
    fn discovers_when_read(&self) -> bool {
        false
    }

    /// Takes note that the Server is stopping, ahead of every Session saying goodbye, so a
    /// runtime that hurries what its Sessions say as they stop with the Server hurries them from
    /// the first goodbye on, not only from [`ProviderRuntime::shutdown`], which comes after them.
    /// Runtimes that hurry nothing need not implement it.
    fn server_stopping(&self) {}

    /// Stops in-progress Session startups and releases runtime-owned resources.
    ///
    /// A stop abandoned before it finishes — its future dropped, however soon
    /// after it was first polled — takes down every process the runtime was
    /// stopping, with everything each started, as it is dropped: a Server
    /// past waiting on its Providers is rid of them without waiting at all
    /// (`ProviderOrchestrator::take_down`).
    fn shutdown(&self) -> ProviderFuture<'_, ()>;

    /// Hands the runtime the effective Settings. A runtime honors the Server
    /// Settings under its own `provider.<id>` key and ignores the rest, and it
    /// reads them when it acts rather than when a Session began, so a Setting
    /// that changes mid-run governs the next Turn rather than only the next
    /// Session. Whatever puts Settings in force hands over a view this way
    /// ([`crate::server::operations::SettingsAdoption`]).
    /// Runtimes that honor no Setting need not implement it.
    fn apply_settings(&self, settings: &EffectiveSettings) {
        let _ = settings;
    }

    /// Whether a Selection on `model` may name a Routing Tier at all, whether or
    /// not the catalog offers one now: a Setting may have taken them away, or
    /// the Provider marked the choice disabled, and either is the Provider's to
    /// answer as a Turn claims it. Runtimes offering no Routing Tier need not
    /// implement it.
    fn takes_routing_tier(&self, model: &ModelId) -> bool {
        let _ = model;
        false
    }

    /// Whether `model` routes each Model Call to a Model of the Provider's
    /// choosing rather than running it itself, and so has no prices of its
    /// own: a call on it that names no Model is no evidence of what wrote
    /// the Prompt Cache, and its Lapse Penalty is forecast at the prices of
    /// the Model that did. Defaulted to [`Self::takes_routing_tier`], since
    /// a Model offering Routing Tiers routes; a Provider with a routing Model
    /// that offers no tier answers true for it here.
    fn routes_calls(&self, model: &ModelId) -> bool {
        self.takes_routing_tier(model)
    }

    /// A fingerprint of the part of `settings` this Provider's Model discovery
    /// answers differently under. The Model Catalog asks this Provider again
    /// when it changes. Runtimes whose catalog depends on no Setting need not
    /// implement it.
    fn catalog_settings_fingerprint(&self, settings: &EffectiveSettings) -> u64 {
        let _ = settings;
        0
    }

    /// `models`, discovered or remembered earlier, as `settings` still let this
    /// Provider offer them, so that a catalog never offers what a Setting has
    /// since taken away for as long as a discovery takes, or across a restart.
    /// What a Setting has since made available waits for that discovery, because
    /// only the Provider can say what it is.
    fn models_offered_under(
        &self,
        models: Vec<ModelDescriptor>,
        settings: &EffectiveSettings,
    ) -> Vec<ModelDescriptor> {
        let _ = settings;
        models
    }
}

pub(crate) fn validate_models(models: &[ModelDescriptor]) -> Result<(), ProviderError> {
    let mut model_ids = std::collections::HashSet::new();
    for model in models {
        if model.id.as_str().is_empty() || !model_ids.insert((&model.provider, &model.id)) {
            return Err(ProviderError::new(format!(
                "Model catalog contains an empty or duplicate Model ID `{}`",
                model.id
            )));
        }
        let mut roles = std::collections::HashSet::new();
        let mut option_ids = std::collections::HashSet::new();
        for option in &model.options {
            if option.id.as_str().is_empty() || !option_ids.insert(&option.id) {
                return Err(ProviderError::new(format!(
                    "Model `{}` contains an empty or duplicate option ID `{}`",
                    model.id, option.id
                )));
            }
            if option.role != ModelOptionRole::Other && !roles.insert(option.role) {
                return Err(ProviderError::new(format!(
                    "Model `{}` has duplicate {:?} options",
                    model.id, option.role
                )));
            }
            let is_tier = option.role == ModelOptionRole::RoutingTier;
            if is_tier != (option.id.as_str() == crate::protocol::ROUTING_TIER_OPTION_ID)
                || (is_tier && !matches!(option.kind, ModelOptionKind::Select { .. }))
            {
                return Err(ProviderError::new(format!(
                    "Model `{}` option `{}`: a Routing Tier is a choice under `{}`, and nothing \
                     else goes by that ID",
                    model.id,
                    option.id,
                    crate::protocol::ROUTING_TIER_OPTION_ID
                )));
            }
            if let ModelOptionKind::Select { choices, default } = &option.kind {
                let mut choice_ids = std::collections::HashSet::new();
                if choices
                    .iter()
                    .any(|choice| choice.id.as_str().is_empty() || !choice_ids.insert(&choice.id))
                {
                    return Err(ProviderError::new(format!(
                        "Model `{}` option `{}` contains an empty or duplicate choice ID",
                        model.id, option.id
                    )));
                }
                let Some(default_choice) = choices.iter().find(|choice| choice.id == *default)
                else {
                    return Err(ProviderError::new(format!(
                        "Model `{}` option `{}` has a default that is not one of its choices",
                        model.id, option.id
                    )));
                };
                if default_choice.availability != crate::protocol::ModelAvailability::Available {
                    return Err(ProviderError::new(format!(
                        "Model `{}` option `{}` has an unavailable default",
                        model.id, option.id
                    )));
                }
            }
        }
    }
    Ok(())
}

pub trait ProviderSession: Send + Sync + 'static {
    /// Applies a changed Approval Posture as far as this Provider permits.
    /// `has_active_work` includes routed Subagents that outlive the root Turn.
    fn update_approval_posture(
        &self,
        posture: ApprovalPosture,
        has_active_work: bool,
    ) -> ProviderFuture<'_, ProviderPostureApplication>;

    /// Delivers a user's Decision to a live Provider Approval. Providers that
    /// do not expose Approvals refuse by default.
    fn submit_decision(
        &self,
        id: crate::protocol::ApprovalId,
        decision: crate::protocol::Decision,
    ) -> ProviderFuture<'_, ProviderDecisionDelivery> {
        let _ = (id, decision);
        Box::pin(async { Err(ProviderError::new("Approval is unavailable")) })
    }

    fn submit_questionnaire(
        &self,
        id: crate::protocol::QuestionnaireId,
        submission: crate::protocol::QuestionnaireSubmission,
    ) -> ProviderFuture<'_, ProviderQuestionnaireDelivery> {
        let _ = (id, submission);
        Box::pin(async { Err(ProviderError::new("Questionnaire is unavailable")) })
    }

    fn start_turn(&self, input: ProviderTurnInput) -> ProviderFuture<'_, ()>;

    fn steer_turn(&self, input: ProviderSteerInput) -> ProviderFuture<'_, ()>;

    /// Whether this connection may be stopped once the Session has waited
    /// idle (ADR 0058), for its next Turn to resume the conversation from the
    /// stored Resume State. Only a Session whose runtime
    /// [`ProviderRuntime::launches_a_process_per_session`] waits out the idle
    /// wait, but whatever stops a connection for idleness asks this first,
    /// including a Move ceasing to wait on a Continuation. Defaulted to
    /// `true`, so such a Session stops as its runtime's declaration says. One
    /// whose Provider could not carry the conversation into a fresh process
    /// answers `false`, and its process runs until its tree is evicted or the
    /// Server stops: an ACP Provider advertising no way to load or resume a
    /// session would otherwise lose it.
    fn can_stop_when_idle(&self) -> bool {
        true
    }

    /// Asks the Provider to compact the Session's context now, beginning the
    /// native work the Turn a Compaction request opened stands for (ADR
    /// 0041). Answering `Ok` means the Provider took the request, and names
    /// the Agent Selection it compacts under: the one asked for where the
    /// Provider applies it, and otherwise the one it has in force, which the
    /// Turn is then recorded and priced under. How the
    /// Compaction goes arrives on the event stream like any other, as
    /// [`ProviderEvent::CompactionStarted`] and its completion or failure,
    /// and the Turn's terminal event follows. Shaman asks only while the
    /// Session is idle, which it judges itself rather than leaving to the
    /// Provider. Defaulted to a refusal to match the runtime's
    /// [`ProviderRuntime::manual_compaction`] default; a runtime that declares
    /// the capability overrides this with its native request.
    fn compact(&self, input: ProviderCompactionInput) -> ProviderFuture<'_, AgentSelection> {
        let _ = input;
        Box::pin(async {
            Err(ProviderError::new(
                "This Provider offers no Compaction on request",
            ))
        })
    }

    /// Asks the Provider what occupies this Session's own context now, idle
    /// or mid-Turn. Defaulted to a refusal to match the runtime's
    /// [`ProviderRuntime::offers_context_breakdown`] default; a runtime that
    /// declares the capability overrides this with its native request.
    fn context_breakdown(&self) -> ProviderFuture<'_, crate::protocol::ContextBreakdown> {
        Box::pin(async {
            Err(ProviderError::new(
                "This Provider does not say what occupies its context",
            ))
        })
    }

    /// Interrupts the running Turn. A Provider stops the background work the
    /// Turn spawned — its Subagents included — before it stops the loop, the
    /// established ordering, because an interrupt alone leaves that work
    /// running. It answers whether it stopped the work, or found it already
    /// ended.
    fn interrupt_turn(&self) -> ProviderFuture<'_, ProviderInterruption>;

    /// Stops every Subagent still working under this connection, for the
    /// interrupt that arrives after the Turn settled and finds only Subagents
    /// running. Required rather than defaulted, so a new Provider has to
    /// decide what stopping its late-running delegations means.
    fn stop_subagents(&self) -> ProviderFuture<'_, ()>;

    /// Stops the one working Subagent the identity names, leaving everything
    /// else running. Defaulted to a refusal to match the runtime's
    /// [`ProviderRuntime::supports_subagent_stop`] default; a runtime that
    /// declares the capability overrides this with its native stop.
    fn stop_subagent(&self, subagent_id: ProviderSubagentId) -> ProviderFuture<'_, ()> {
        let _ = subagent_id;
        Box::pin(async {
            Err(ProviderError::new(
                "This Provider offers no per-Subagent stop",
            ))
        })
    }

    /// Delivers `input` to the one native Subagent the identity names, as
    /// that Subagent's own input, through the Provider's route to it: a
    /// Subagent Report to a native Subagent that delegated through the Broker
    /// (ADR 0035). A settled Subagent wakes into a Continuation of its own
    /// Session, which Shaman opens once the Provider takes the input, and whose
    /// events the Provider attributes to the Subagent until its next settle;
    /// a working one is steered. Defaulted to a refusal, so a Provider that
    /// lets Shaman address its Subagents has to say how.
    fn deliver_to_subagent(
        &self,
        subagent_id: ProviderSubagentId,
        input: ProviderInput,
    ) -> ProviderFuture<'_, ()> {
        let _ = (subagent_id, input);
        Box::pin(async {
            Err(ProviderError::new(
                "This Provider offers no route to deliver input to one of its Subagents",
            ))
        })
    }

    /// Stops the Watches named, for the interrupt of a Session that is only
    /// Monitoring (ADR 0030). The caller names the set — the Watches live in
    /// the interrupted Session's subtree — so stopping all of a connection's
    /// Watches and stopping one subtree's are the same request. It stops no
    /// Turn and no Subagent. A Watch the Provider no longer runs has nothing
    /// left to stop, which succeeds.
    ///
    /// Answering `Ok` means the Provider stopped them; each stopped Watch's
    /// settling still arrives on the event stream as a `WatchSettled` whose
    /// outcome is stopped and which wakes nothing, because that is where every
    /// Watch settles. Defaulted to a refusal, so a Provider that begins
    /// reporting Watches has to say what stopping one means.
    fn stop_watches(&self, watches: Vec<ProviderWatchId>) -> ProviderFuture<'_, ()> {
        let _ = watches;
        Box::pin(async { Err(ProviderError::new("This Provider offers no Watch stop")) })
    }

    /// Stops accepting Provider work and releases the Session's resources within a bounded time.
    fn shutdown(&self) -> ProviderFuture<'_, ()>;
}

pub struct ProviderSessionConnection {
    identity: AgentIdentity,
    resume_state: Option<ProviderResumeState>,
    session: Arc<dyn ProviderSession>,
    events: ProviderEventStream,
}

impl ProviderSessionConnection {
    pub fn new(
        identity: AgentIdentity,
        resume_state: Option<ProviderResumeState>,
        session: Arc<dyn ProviderSession>,
        events: ProviderEventStream,
    ) -> Self {
        Self {
            identity,
            resume_state,
            session,
            events,
        }
    }

    /// Takes the connection apart. Public because a runtime fulfilling an
    /// Errand through the session-shaped fallback (ADR 0011) starts a
    /// Provider-side session of its own, drives it, and discards it — which
    /// means taking apart a connection it never hands to a caller.
    pub fn into_parts(
        self,
    ) -> (
        AgentIdentity,
        Option<ProviderResumeState>,
        Arc<dyn ProviderSession>,
        ProviderEventStream,
    ) {
        (self.identity, self.resume_state, self.session, self.events)
    }
}

pub(crate) async fn wait_for_shutdown(signal: &mut watch::Receiver<bool>) {
    while !*signal.borrow() {
        if signal.changed().await.is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsString, sync::Mutex};

    /// A Provider that cannot be handed a schema may surround its answer with the
    /// things a Model surrounds answers with, and it is still an answer. What
    /// matters is that the object survives — whether it is judged the right
    /// shape is the caller's question, not this one.
    #[test]
    fn a_json_object_is_read_out_of_whatever_a_model_wrapped_it_in() {
        for wrapped in [
            r#"{"title":"Explain the seam","icon":"md-bug"}"#,
            "  {\"title\":\"Explain the seam\",\"icon\":\"md-bug\"}\n",
            "```json\n{\"title\":\"Explain the seam\",\"icon\":\"md-bug\"}\n```",
            "Sure! {\"title\":\"Explain the seam\",\"icon\":\"md-bug\"} — hope that helps.",
        ] {
            assert_eq!(
                super::errand_reply_json(wrapped),
                Some(serde_json::json!({ "title": "Explain the seam", "icon": "md-bug" })),
                "{wrapped} carries an answer"
            );
        }
    }

    /// A reply carrying no object at all is nothing the caller could validate,
    /// so it is reported as the failure it is rather than passed on as an
    /// answer of some other shape.
    #[test]
    fn a_reply_carrying_no_json_object_is_no_answer() {
        for unusable in [
            "I'd be happy to help with that!",
            "",
            "{\"title\": unquoted}",
        ] {
            assert_eq!(
                super::errand_reply_json(unusable),
                None,
                "{unusable} answers nothing"
            );
        }
    }

    #[tokio::test]
    async fn every_harness_lowers_its_input_reports_first_whatever_it_carries() {
        use super::{
            ProviderInput, ProviderPrompt, Report, SidekickIntervention, SidekickReport,
            SidekickReportSubject, SubagentReport, SubagentReportOutcome,
        };
        use crate::protocol::{Origin, SessionId, SessionReference};
        let report = Report::from(SubagentReport::new(
            SessionId::new(),
            "Researcher",
            SubagentReportOutcome::Completed,
            Some(1_000),
            Some("Done."),
            None,
        ));
        let sidekick = Report::from(SidekickReport::intervention_owed(
            SidekickReportSubject {
                session: SessionReference::new(Origin::Local, SessionId::new()),
                title: "Fix the flaky test".to_owned(),
                subagent: None,
            },
            SidekickIntervention::Questionnaire,
        ));
        let lower = async |input: ProviderInput| {
            input
                .lower(
                    "Fixture",
                    |reports| format!("alone: {reports}"),
                    async |prompt, head| Ok(format!("{head:?} then {}", prompt.text)),
                )
                .await
        };

        assert_eq!(
            lower(ProviderInput::from_reports(vec![report.clone()]))
                .await
                .expect("Reports alone lower"),
            format!("alone: {report}")
        );
        assert_eq!(
            lower(
                ProviderInput::from_prompt(ProviderPrompt::plain("Go."))
                    .headed_by(vec![report.clone()])
            )
            .await
            .expect("a Prompt headed by Reports lowers"),
            format!("{:?} then Go.", Some(report.to_string())),
            "the Prompt's lowering is handed the Reports to stand at its head"
        );
        assert_eq!(
            lower(ProviderInput::from_prompt(ProviderPrompt::plain("Go.")))
                .await
                .expect("a Prompt alone lowers"),
            "None then Go."
        );
        assert_eq!(
            lower(ProviderInput::from_reports(vec![
                report.clone(),
                sidekick.clone()
            ]))
            .await
            .expect("Reports of either kind lower together"),
            format!("alone: {report}\n\n{sidekick}"),
            "a Sidekick Report is carried as a Subagent Report is, each in its own words"
        );
        let neither = lower(ProviderInput::from_reports(Vec::new()))
            .await
            .expect_err("input holding neither is refused");
        assert!(neither.to_string().contains("Fixture was handed no input"));
    }

    use super::{
        AgentSelection, CacheLifetime, ErrandFuture, MAX_REMOTE_ERROR_CHARS, ProviderErrand,
        ProviderFuture, ProviderId, ProviderModelDiscovery, ProviderRuntime,
        ProviderSessionConnection, ProviderSessionRequest, built_in_providers,
        concise_remote_message, resolve_executable, runtimes,
    };
    use crate::protocol::{
        EffectiveSettings, ManualCompaction, ManualCompactionRefusal, settings::provider_enablement,
    };

    /// Every Provider's binary resolution shares this scope, so they share its lock.
    static ENVIRONMENT: Mutex<()> = Mutex::new(());

    /// A Provider that declared nothing would be found by no executable override
    /// on a Server started at login. It need not declare anything it does not
    /// read: one with no secrets has no prefixes to name.
    #[test]
    fn every_built_in_provider_declares_what_finds_it() {
        for runtime in runtimes(None) {
            let environment = runtime.environment();
            assert!(
                environment
                    .carried
                    .iter()
                    .any(|name| name.starts_with("SHAMAN_") && name.ends_with("_PATH")),
                "{} names no executable override: {environment:?}",
                runtime.display_name()
            );
        }
    }

    const FIXTURE_PATH_ENV: &str = "SHAMAN_FIXTURE_PROVIDER_PATH";

    #[test]
    fn a_remote_error_keeps_actionable_detail_past_the_old_cap() {
        let message = format!("{} invalid_json_schema", "x".repeat(500));

        assert!(
            concise_remote_message(&message, "provider failed").ends_with("invalid_json_schema"),
            "the Provider's actionable suffix survives its diagnostic preamble"
        );
    }

    #[test]
    fn an_overlong_remote_error_stays_bounded_and_marked() {
        let concise =
            concise_remote_message(&"x".repeat(MAX_REMOTE_ERROR_CHARS + 1), "provider failed");

        assert_eq!(concise.chars().count(), MAX_REMOTE_ERROR_CHARS + 1);
        assert!(concise.ends_with('\u{2026}'));
    }

    /// The other guard a Provider must clear before shipping: client surfaces
    /// print whatever name the runtime declares, so a Provider with a blank
    /// display name would surface to the user as nothing at all. The trait
    /// makes declaring one mandatory; this guards what is declared, and that
    /// the list clients read carries every Provider the server hosts.
    #[test]
    fn every_built_in_provider_has_a_display_name() {
        for runtime in runtimes(None) {
            let provider = runtime.provider_id();
            assert!(
                !runtime.display_name().trim().is_empty(),
                "Provider `{provider}` declares a blank display name"
            );
            assert!(
                built_in_providers()
                    .iter()
                    .any(|listed| listed.id == provider
                        && listed.display_name == runtime.display_name()),
                "Provider `{provider}` is missing from the list clients read"
            );
        }
    }

    /// A Client reads what a Native Provider can do off the floor
    /// `shaman-client-model` keeps where no catalog in hand names its
    /// capabilities; so the floor
    /// must say what each runtime declares, and call it what it is called.
    #[test]
    fn the_floor_clients_fall_back_on_is_what_each_runtime_declares() {
        use shaman_client_model::providers::{floor_capabilities, floor_display_name};
        for runtime in runtimes(None) {
            let provider = runtime.provider_id();
            assert_eq!(
                floor_capabilities(&provider),
                runtime.capabilities(),
                "Provider `{provider}`'s floor capabilities"
            );
            assert_eq!(
                floor_display_name(&provider),
                Some(runtime.display_name()),
                "Provider `{provider}`'s floor name"
            );
        }
    }

    /// Each built-in Provider is Native, and the capabilities its catalog tells every Client are
    /// read off the declarations the Server honors: Codex and Claude stop a Subagent alone,
    /// Copilot and Claude say what occupies a context, and every one steers, moves and takes
    /// images.
    #[test]
    fn each_built_in_runtime_tells_clients_its_kind_and_the_capabilities_it_declares() {
        use crate::protocol::{ProviderCapabilities, ProviderKind};
        let capable = |stop, manual_compaction, breakdown| ProviderCapabilities {
            supports_subagent_stop: stop,
            manual_compaction,
            offers_context_breakdown: breakdown,
            supports_steer: true,
            supports_move: true,
            supports_image_attachments: true,
        };
        let declared = runtimes(None)
            .iter()
            .map(|runtime| {
                (
                    runtime.provider_id().as_str().to_owned(),
                    runtime.kind(),
                    runtime.capabilities(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            declared,
            [
                (
                    "codex".to_owned(),
                    ProviderKind::Native,
                    capable(true, ManualCompaction::Supported, false)
                ),
                (
                    "copilot".to_owned(),
                    ProviderKind::Native,
                    capable(false, ManualCompaction::WithInstructions, true)
                ),
                (
                    "claude".to_owned(),
                    ProviderKind::Native,
                    capable(true, ManualCompaction::WithInstructions, true)
                ),
            ]
        );
    }

    /// Copilot reports when its Prompt Cache lapses; Codex's is taken not to
    /// lapse on idle; Claude's is inferred from its requests, five minutes
    /// assumed where none has written to the cache.
    #[test]
    fn each_built_in_runtime_declares_the_cache_lifetime_its_provider_has() {
        let declared = runtimes(None)
            .iter()
            .map(|runtime| {
                (
                    runtime.provider_id().as_str().to_owned(),
                    runtime.cache_lifetime(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            declared,
            [
                ("codex".to_owned(), CacheLifetime::None),
                ("copilot".to_owned(), CacheLifetime::Reported),
                (
                    "claude".to_owned(),
                    CacheLifetime::Inferred {
                        unobserved: std::time::Duration::from_secs(5 * 60)
                    }
                ),
            ]
        );
    }

    /// Each level refuses exactly what it cannot do, and the one question the
    /// client and the server both ask reads it the same way.
    #[test]
    fn each_manual_compaction_level_refuses_only_what_it_cannot_do() {
        let refusals = [
            ManualCompaction::Unsupported,
            ManualCompaction::Supported,
            ManualCompaction::WithInstructions,
            ManualCompaction::Unknown,
        ]
        .map(|level| (level, level.refusal(false), level.refusal(true)));
        assert_eq!(
            refusals,
            [
                (
                    ManualCompaction::Unsupported,
                    Some(ManualCompactionRefusal::Unsupported),
                    Some(ManualCompactionRefusal::Unsupported),
                ),
                (
                    ManualCompaction::Supported,
                    None,
                    Some(ManualCompactionRefusal::InstructionsUnsupported),
                ),
                (ManualCompaction::WithInstructions, None, None),
                (ManualCompaction::Unknown, None, None),
            ],
            "a Provider that cannot compact on request refuses either request, one that takes \
             no instructions refuses only a request carrying them, one that takes them refuses \
             neither, and a level from a newer Server refuses neither, leaving that Server to say"
        );
    }

    /// A Provider added later works without implementing Compaction on
    /// request: declaring nothing declares none.
    #[test]
    fn a_provider_that_declares_nothing_offers_no_manual_compaction() {
        struct Undeclared;

        impl ProviderRuntime for Undeclared {
            fn provider_id(&self) -> ProviderId {
                ProviderId::new("undeclared")
            }

            fn display_name(&self) -> &str {
                "Undeclared"
            }

            fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
                Box::pin(async { Ok(ProviderModelDiscovery::new(Vec::new())) })
            }

            fn start_session(
                &self,
                _request: ProviderSessionRequest,
            ) -> ProviderFuture<'_, ProviderSessionConnection> {
                unimplemented!("no Session is started")
            }

            fn run_errand(&self, _errand: ProviderErrand) -> ErrandFuture<'_> {
                unimplemented!("no Errand is run")
            }

            fn errand_selection(&self) -> Option<AgentSelection> {
                None
            }

            fn shutdown(&self) -> ProviderFuture<'_, ()> {
                Box::pin(async { Ok(()) })
            }
        }

        assert_eq!(
            Undeclared.manual_compaction(),
            ManualCompaction::Unsupported
        );
        assert_eq!(ManualCompaction::default(), ManualCompaction::Unsupported);
    }

    /// A Provider added to the built-in set without an `enabled` Setting would
    /// be one the user cannot turn off, and would read as enabled forever
    /// through the fallback [`EffectiveSettings::provider_enabled`] keeps for
    /// Providers the schema does not name — a failure that presents as nothing
    /// at all. Enablement is a hand-written table rather than a compile-time
    /// one, so this is the guard that walks a developer to the schema entry,
    /// the mutation, and the settings field. Its other half, that such an entry
    /// actually reaches the gate, lives beside the schema in `settings`.
    #[test]
    fn every_built_in_provider_has_an_enabled_setting() {
        for runtime in runtimes(None) {
            let provider = runtime.provider_id();
            assert!(
                provider_enablement(&provider).is_some(),
                "Provider `{provider}` has no provider.{provider}.enabled Setting, so nothing can turn it on or off"
            );
            assert!(
                !runtime.is_enabled(&EffectiveSettings::default()),
                "Provider `{provider}` must be disabled unless the user turns it on"
            );
        }
    }

    #[test]
    fn an_executable_resolves_from_the_override_and_otherwise_from_path() {
        let _environment = ENVIRONMENT
            .lock()
            .expect("Provider environment test lock is not poisoned");
        let original = std::env::var_os(FIXTURE_PATH_ENV);

        // SAFETY: this unit test serializes every mutation of this process variable and restores it
        // before releasing the lock. No production task is running in the unit-test process.
        unsafe {
            std::env::set_var(FIXTURE_PATH_ENV, "/fixture/custom-harness");
        }
        assert_eq!(
            resolve_executable(FIXTURE_PATH_ENV, "harness"),
            OsString::from("/fixture/custom-harness")
        );

        // SAFETY: covered by the serialized test scope described above.
        unsafe {
            std::env::set_var(FIXTURE_PATH_ENV, "");
        }
        assert_eq!(
            resolve_executable(FIXTURE_PATH_ENV, "harness"),
            OsString::from("harness"),
            "an empty override is no override"
        );

        // SAFETY: covered by the serialized test scope described above.
        unsafe {
            std::env::remove_var(FIXTURE_PATH_ENV);
        }
        assert_eq!(
            resolve_executable(FIXTURE_PATH_ENV, "harness"),
            OsString::from("harness")
        );

        // SAFETY: restore the exact environment observed before the serialized test scope.
        unsafe {
            match original {
                Some(original) => std::env::set_var(FIXTURE_PATH_ENV, original),
                None => std::env::remove_var(FIXTURE_PATH_ENV),
            }
        }
    }
}
