//! Delegations an Agent sends a brokered Subagent after its spawn, through
//! the Broker's `send_to_subagent`. What one does is decided by how it is
//! delivered (ADR 0032), so the Subagent's own actor — the one place that
//! knows what its Provider is doing — delivers it: into a Turn a Delegation
//! began and its Provider still works, as a steer; and otherwise as the
//! opening of a resume, a new Turn in the Subagent's own Session with a row of
//! its own in the sending Agent's Transcript (ADR 0031). A Continuation still
//! open is no Delegation's to steer: like a Prompt, the Delegation settles it
//! first — interrupting whatever Provider work it owns — and begins the
//! resume once it has.
//!
//! A Delegation that cannot be delivered yet is held, not refused: behind a
//! Continuation being settled, or behind a Turn whose Provider would not take
//! it as a steer — most likely because that Turn ended as it arrived, which
//! Shaman hears of only afterwards. Sent while the Subagent worked, it begins a
//! Turn when that work has finished before it arrives (CONTEXT.md:
//! Delegation), so a held Delegation is delivered into the next Turn that can
//! take it — the first begins a resume once the Subagent is idle, and those
//! behind it steer that resume's Turn — for as long as the call sending it
//! waits. A stop reaching the Subagent meanwhile withdraws it.
//!
//! A Subagent whose Provider takes no steer at all, as an ACP Provider's does
//! not, is the exception: a Delegation reaching its Turn under way is refused
//! at once rather than held for as long as that Turn works, and the sending
//! Agent queues it instead, or resumes the Subagent once it has settled (ADR
//! 0035). An idle one is resumed as any other.
//!
//! A Delegation sent to be queued (`delivery: "queue"`) never steers: reaching
//! a Subagent at work, on any Provider, it is queued behind that work and the
//! call answered at once, adding no row; each queued Delegation begins a
//! resume of its own — its Turn and its row — as the work ahead of it settles,
//! first in first out (see `crate::sessions` for what drops one unbegun). An
//! idle Subagent is resumed by it as by any other.

use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::oneshot;

use super::{
    ActiveProviderTurn, ConnectedProviderSession, DelegatedTurnStart, ProviderCommand,
    ProviderConnector, ProviderOrchestrator, ProviderShutdown, SubagentRoutes,
    begin_delegated_turn, delegated_prompt, delegation_text, release_watch_outcomes,
};
use crate::ansi::{NormalizedText, normalize_provider_text};
use crate::protocol::{ProviderId, SessionId, TurnId};
use crate::provider::{ProviderInput, ProviderPrompt, ProviderSession, ProviderSteerInput};
use crate::sessions::DelegationSupervision;
use crate::sessions::{
    BrokeredReadError, BrokeredResumeError, BrokeredSpawnCap, DeliveredDelegation, QueuedResume,
    SessionStore,
};

/// How a Delegation sent to a brokered Subagent after its spawn was delivered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DeliveryOutcome {
    /// It began a new Turn in the Subagent's Session: a resume, standing as
    /// a row of its own in the sending Agent's Transcript.
    Resumed,
    /// It reached the Turn the Subagent was working in, adding no row.
    Steered,
    /// It waits queued behind the work the Subagent is doing, to begin a
    /// resume of its own once that has settled; no row stands for it yet.
    Queued,
}

/// How the Agent sending a Delegation to a brokered Subagent at work asked
/// for it to reach the Subagent. An idle Subagent is resumed either way.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum DeliveryMode {
    /// Into the work it is doing, as a steer, where its Provider takes one.
    #[default]
    Steer,
    /// Behind the work it is doing, as a resume of its own once that work
    /// has settled.
    Queue,
}

/// Why a Delegation sent to a brokered Subagent was not delivered, for the
/// Broker to tell the Agent that sent it. A Delegation never delivered stands
/// nowhere.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum BrokeredSendRefusal {
    /// The Subagent is none the sending Agent may reach through the Broker.
    Unreachable(BrokeredReadError),
    /// A resume would set more brokered Subagents working than the Broker's
    /// Settings allow. Nothing of it was begun, and nothing waits for room.
    Capped(BrokeredSpawnCap),
    /// The message says nothing for the Subagent to do.
    EmptyMessage,
    /// Any other reason, already in words the sending Agent reads.
    Refused(String),
}

/// A Delegation on its way to a brokered Subagent's actor: the Session whose
/// Agent sent it, what it asks, normalized and capped as a spawn's is, and
/// that Agent's few words on it, where it gave any, for the row a resume adds.
pub(super) struct SentDelegation {
    caller: SessionId,
    text: NormalizedText,
    summary: Option<String>,
    mode: DeliveryMode,
    /// A local inactivity override or the peer's act ID, echoed when
    /// a queued delegation begins so the peer can apply its override.
    context: Option<DelegationSupervision>,
    /// When it was sent, among every Delegation this Server is sent: what
    /// orders it against those queued in the store, first sent first begun.
    arrived: u64,
}

/// The order Delegations are sent in, across every brokered Subagent.
static SENT: AtomicU64 = AtomicU64::new(0);

/// A Delegation on its way to a brokered Subagent's actor, or held there
/// until it can be delivered, with the call waiting on how it was.
pub(super) struct PendingDelegation {
    delegation: SentDelegation,
    response: oneshot::Sender<Result<DeliveryOutcome, BrokeredSendRefusal>>,
    /// The Turn whose Provider would not take this Delegation as a steer,
    /// which it waits out: it is delivered only once that Turn has settled.
    waits_out: Option<TurnId>,
}

impl PendingDelegation {
    pub(super) fn answer(self, delivery: Result<DeliveryOutcome, BrokeredSendRefusal>) {
        let _ = self.response.send(delivery);
    }

    /// Whether the call sending it has gone — its harness gave up on it, or
    /// its client went — so there is no one to deliver it for.
    pub(super) fn is_abandoned(&self) -> bool {
        self.response.is_closed()
    }

    /// Whether it may be delivered now that `turn` is the actor's active
    /// Turn: not into one being stopped, and not into the one it waits out.
    pub(super) fn may_reach(&self, turn: &ActiveProviderTurn) -> bool {
        !turn.interruption_acknowledged && self.waits_out != Some(turn.turn_id)
    }

    /// Whether its Agent asked for it to queue behind work under way rather
    /// than steer it.
    pub(super) fn queues(&self) -> bool {
        self.delegation.mode == DeliveryMode::Queue
    }

    /// When it was sent, among every Delegation (see [`SentDelegation`]).
    pub(super) fn arrived(&self) -> u64 {
        self.delegation.arrived
    }
}

/// What a Delegation still waiting when Shaman stops is refused with.
const STOPPING: &str = "Shaman is stopping, so the message was not delivered to the Subagent.";

impl ProviderOrchestrator {
    /// Delivers `message` to the brokered Subagent `subagent` for the Agent
    /// of `caller` — with `summary`, that Agent's few words on it for the row
    /// a resume adds, where it gave any — and answers how it was delivered
    /// once it has been: a
    /// steer once the Subagent's Provider has taken it into the Turn it works
    /// in, and a resume once the resume's Turn and row stand — whatever then
    /// becomes of the Turn, its Provider failing to start included, settles
    /// the Turn and its row rather than the answer, as for a spawn.
    ///
    /// A Subagent whose actor is gone — one this process restored after a
    /// restart, above all — has nothing working to steer, so its actor is
    /// started again to resume it; its Provider starts on the Subagent's own
    /// Resume State when the resume's Turn begins.
    ///
    /// A steer its Provider does not take — its Turn most likely ended as the
    /// Delegation arrived — is held until that Turn settles, and answered as
    /// the resume it then begins.
    ///
    /// Sent with `delivery` [`DeliveryMode::Queue`], a Delegation
    /// reaching the Subagent at work is queued behind that work instead, and
    /// answered as queued at once (see [`queue_behind`]).
    ///
    /// Refused, in words the sending Agent reads, for a Subagent that is no
    /// brokered Subagent beneath `caller`, an empty message, a resume on a
    /// Provider the user has turned off or past the concurrency cap, and a
    /// Delegation a stop of the Subagent overtook.
    ///
    /// A Peer sending a remote brokered Subagent here more work names it
    /// `act`, which the Subagent's stream tells back once a Delegation it
    /// queued begins its Turn.
    pub(crate) async fn send_to_brokered_subagent(
        &self,
        caller: SessionId,
        subagent: SessionId,
        message: &str,
        summary: Option<&str>,
        mode: DeliveryMode,
        context: Option<DelegationSupervision>,
    ) -> Result<DeliveryOutcome, BrokeredSendRefusal> {
        self.sessions
            .reach_brokered_subagent(caller, subagent)
            .map_err(BrokeredSendRefusal::Unreachable)?;
        let text = delegation_text(message).ok_or(BrokeredSendRefusal::EmptyMessage)?;
        let summary = summary
            .map(normalize_provider_text)
            .filter(|summary| !summary.trim().is_empty());
        let commands = match self.actor_commands(subagent) {
            Some(commands) => commands,
            None => {
                let runtime = self
                    .resolve_runtime(subagent)
                    .map_err(BrokeredSendRefusal::Refused)?;
                if !self.is_enabled(&runtime.provider_id()) {
                    return Err(BrokeredSendRefusal::Refused(turned_off(
                        &runtime.provider_id(),
                    )));
                }
                if !self.sessions.holds(subagent) {
                    return Err(BrokeredSendRefusal::Refused(
                        "The Subagent's Session no longer exists on this Shaman server.".to_owned(),
                    ));
                }
                self.get_or_spawn_actor_commands(subagent, runtime)
                    .map_err(|error| {
                        BrokeredSendRefusal::Refused(format!(
                            "Shaman could not reach the Subagent's Provider: {error}."
                        ))
                    })?
            }
        };
        let (response, delivered) = oneshot::channel();
        commands
            .send(ProviderCommand::DeliverDelegation(PendingDelegation {
                delegation: SentDelegation {
                    caller,
                    text,
                    summary,
                    mode,
                    context,
                    arrived: SENT.fetch_add(1, Ordering::Relaxed),
                },
                response,
                waits_out: None,
            }))
            .map_err(|_| BrokeredSendRefusal::Refused(STOPPING.to_owned()))?;
        delivered
            .await
            .unwrap_or_else(|_| Err(BrokeredSendRefusal::Refused(STOPPING.to_owned())))
    }
}

/// Why a resume on `provider` is refused while the user has it turned off:
/// Enablement governs what Shaman begins next, and a resume begins a Turn.
fn turned_off(provider: &ProviderId) -> String {
    format!(
        "Provider `{provider}` is turned off in Shaman's Settings, so the Subagent cannot be \
         resumed; ask the user to turn `provider.{provider}.enabled` back on."
    )
}

/// Why the resume `pending` would begin in the brokered Subagent's Session the
/// actor behind `connector` owns would be refused now, asked before what the
/// Subagent is doing is stopped for it, so a resume bound to be refused stops
/// nothing.
pub(super) fn resume_refusal(
    connector: &ProviderConnector<'_>,
    pending: &PendingDelegation,
) -> Option<BrokeredSendRefusal> {
    if !connector
        .runtime
        .is_enabled(&connector.settings.borrow().settings)
    {
        return Some(BrokeredSendRefusal::Refused(turned_off(
            connector.provider_id,
        )));
    }
    connector
        .sessions
        .brokered_resume_refusal(pending.delegation.caller, connector.session_id)
        .map(refused_resume)
}

/// What the sending Agent is told of a resume the store refused.
fn refused_resume(error: BrokeredResumeError) -> BrokeredSendRefusal {
    match error {
        BrokeredResumeError::Unreachable(error) => BrokeredSendRefusal::Unreachable(error),
        BrokeredResumeError::Capped(cap) => BrokeredSendRefusal::Capped(cap),
        BrokeredResumeError::Storage(message) => BrokeredSendRefusal::Refused(format!(
            "Shaman could not resume the Subagent: {message}."
        )),
    }
}

/// Opens the resume `pending` begins in the brokered Subagent's Session the
/// actor behind `connector` owns — its Turn, opened by the Delegation, and its
/// row in the sending Agent's Transcript — and answers the sending Agent's
/// call, with the Turn and the input its Provider is to begin it with; or
/// refuses the call, with nothing begun.
pub(super) fn open_resume(
    connector: &ProviderConnector<'_>,
    pending: PendingDelegation,
) -> Option<(TurnId, ProviderPrompt)> {
    if !connector
        .runtime
        .is_enabled(&connector.settings.borrow().settings)
    {
        pending.answer(Err(BrokeredSendRefusal::Refused(turned_off(
            connector.provider_id,
        ))));
        return None;
    }
    let PendingDelegation {
        delegation,
        response,
        ..
    } = pending;
    let delivered = delegation.text.content.clone();
    let resumed = connector.updates.apply(|| {
        connector.sessions.resume_brokered_subagent(
            delegation.caller,
            connector.session_id,
            delegation.text,
            delegation.summary,
        )
    });
    let (answer, begun) = match resumed {
        None => (Err(BrokeredSendRefusal::Refused(STOPPING.to_owned())), None),
        Some(Ok(resumed)) => (
            Ok(DeliveryOutcome::Resumed),
            Some((
                resumed.turn_id,
                delegated_prompt(&resumed.delegator, &delivered),
            )),
        ),
        Some(Err(error)) => (Err(refused_resume(error)), None),
    };
    if begun.is_some() {
        connector.sessions.configure_interval(
            delegation.caller,
            connector.session_id,
            delegation.context.and_then(DelegationSupervision::interval),
        );
    }
    let _ = response.send(answer);
    begun
}

/// Begins the Turn a Delegation opened in the brokered Subagent's Session the
/// actor behind `connector` owns (see [`begin_delegated_turn`]), and makes it
/// the actor's active Turn once its Provider takes it. Breaks when Shaman is
/// stopping, as the actor does with it.
pub(super) async fn run_delegated_turn(
    connector: &ProviderConnector<'_>,
    provider: &mut Option<ConnectedProviderSession>,
    subagents: &mut SubagentRoutes,
    shutdown: &mut ProviderShutdown,
    active: &mut Option<ActiveProviderTurn>,
    turn_id: TurnId,
    input: ProviderPrompt,
) -> ControlFlow<()> {
    match begin_delegated_turn(connector, provider, subagents, shutdown, turn_id, input).await {
        DelegatedTurnStart::Began => {
            *active = Some(ActiveProviderTurn::new_delegated(turn_id));
            subagents.continuation_answered();
            // A Watch that woke the Agent heads the Turn it next works in,
            // whatever began it.
            release_watch_outcomes(
                connector.sessions,
                connector.updates,
                subagents,
                connector.session_id,
                turn_id,
            );
            ControlFlow::Continue(())
        }
        DelegatedTurnStart::Settled => ControlFlow::Continue(()),
        DelegatedTurnStart::Stopping => ControlFlow::Break(()),
    }
}

/// How steering a working Turn with a Delegation went.
pub(super) enum SteerOutcome {
    /// The sending Agent has its answer: steered, or refused.
    Answered,
    /// The Provider would not take the Delegation into the Turn — most likely
    /// because the Turn ended as it arrived — so it is to be held until that
    /// Turn has settled, and delivered then.
    Held(PendingDelegation),
    /// Shaman is stopping, and the actor stops with it.
    Stopping,
}

/// Steers `turn_id` — a Turn a Delegation began in the brokered Subagent's
/// Session `session_id`, which its Provider still works — with the Delegation
/// `pending` carries. Taken by the Provider, the Delegation stands in that
/// Turn as a Message from the Agent that sent it, after everything the
/// Subagent did before receiving it (ADR 0032), no row is added anywhere, and
/// the sending Agent is answered. Not taken, it was never delivered and stands
/// nowhere: it comes back to be held until the Turn settles, since a
/// Delegation that arrives once its Subagent's work has finished begins a Turn
/// of its own (CONTEXT.md: Delegation) — and so does one refused for any other
/// reason while the Turn works on.
pub(super) async fn steer_with_delegation(
    sessions: &SessionStore,
    updates: &super::ProviderUpdateGate,
    provider_session: &dyn ProviderSession,
    shutdown: &mut ProviderShutdown,
    session_id: SessionId,
    turn_id: TurnId,
    mut pending: PendingDelegation,
) -> SteerOutcome {
    let Some(delegator) = sessions.delegating_agent(pending.delegation.caller) else {
        pending.answer(Err(BrokeredSendRefusal::Unreachable(
            BrokeredReadError::CallerNotFound,
        )));
        return SteerOutcome::Answered;
    };
    let input = delegated_prompt(&delegator, &pending.delegation.text.content);
    let steered = tokio::select! {
        biased;
        _ = shutdown.wait() => {
            pending.answer(Err(BrokeredSendRefusal::Refused(STOPPING.to_owned())));
            return SteerOutcome::Stopping;
        }
        steered = provider_session.steer_turn(ProviderSteerInput {
            input: ProviderInput::from_prompt(input),
        }) => steered,
    };
    if let Err(error) = steered {
        tracing::debug!(
            %session_id,
            "a Delegation its Provider would not take as a steer waits for the Turn to settle: \
             {error}"
        );
        pending.waits_out = Some(turn_id);
        return SteerOutcome::Held(pending);
    }
    let PendingDelegation {
        delegation,
        response,
        ..
    } = pending;
    if let Some(Err(error)) = updates.apply(|| {
        sessions.deliver_delegation(
            session_id,
            turn_id,
            DeliveredDelegation {
                delegating_session: delegation.caller,
                text: delegation.text,
            },
        )
    }) {
        tracing::warn!(%session_id, "a steering Delegation could not be recorded: {error:#}");
    }
    if let Some(DelegationSupervision::Interval(seconds)) = delegation.context {
        sessions.adjust_interval(delegation.caller, session_id, seconds);
    }
    let _ = response.send(Ok(DeliveryOutcome::Steered));
    SteerOutcome::Answered
}

/// Refuses `pending` because the Turn it would steer is being stopped: the
/// stop reaches the Provider first, so the Delegation could only arrive at an
/// end the Subagent is not told of.
pub(super) fn refuse_while_stopping(pending: PendingDelegation) {
    pending.answer(Err(BrokeredSendRefusal::Refused(
        "The Subagent's work is being stopped, so the message was not delivered. Once \
         read_subagent says it has settled, call send_to_subagent again to resume it."
            .to_owned(),
    )));
}

/// Refuses `pending` because the Subagent is working and its Provider takes
/// nothing into a Turn under way: rather than hold the sending Agent's call
/// until that Turn settles, however long it works, the Agent is told to queue
/// it behind that work, or to wait for the Subagent's Report and resume it
/// then.
pub(super) fn refuse_while_working(pending: PendingDelegation) {
    pending.answer(Err(BrokeredSendRefusal::Refused(
        "The subagent is still working, and its provider cannot take a message into a turn \
         under way, so the message was not delivered. Call send_to_subagent again with \
         \"delivery\": \"queue\" to queue it behind the subagent's current work, which begins it \
         once that work settles; or wait for its subagent report, which reaches you once it \
         settles (wait_subagents waits for it, and stop_subagent stops it), and then call \
         send_to_subagent again to resume it."
            .to_owned(),
    )));
}

/// Queues `pending`, sent to be queued, behind the Turn the brokered
/// Subagent whose Session the actor behind `connector` owns is working in,
/// answering the sending Agent's call at once: the Delegation begins a resume
/// of its own once that Turn and everything queued ahead of it have settled
/// (see [`open_queued_resume`]), and stands as no row until then. Whether
/// that resume may begin — its Provider on, room under the concurrency cap —
/// is asked once its turn comes, since either may change meanwhile; only a
/// Subagent out of the sending Agent's reach is refused now.
pub(super) fn queue_behind(connector: &ProviderConnector<'_>, pending: PendingDelegation) {
    let PendingDelegation {
        delegation,
        response,
        ..
    } = pending;
    let queued = connector.updates.apply(|| {
        connector.sessions.queue_delegation(
            connector.session_id,
            delegation.caller,
            delegation.text,
            delegation.summary,
            delegation.arrived,
            delegation.context,
        )
    });
    let _ = response.send(match queued {
        None => Err(BrokeredSendRefusal::Refused(STOPPING.to_owned())),
        Some(Ok(())) => Ok(DeliveryOutcome::Queued),
        Some(Err(error)) => Err(BrokeredSendRefusal::Unreachable(error)),
    });
}

/// Opens the resume the first Delegation queued behind the brokered
/// Subagent's work begins, now that the work ahead of it has settled — its
/// Turn and its row, in the Agent's Transcript that queued it — with the Turn
/// and the input its Provider is to begin it with. Where it cannot begin —
/// its Provider turned off, or the store refusing it — every Delegation
/// queued is dropped unbegun, and each Agent that queued any is told so in a
/// failed Report of its own, the stretch ahead of them having been reported
/// already (see [`SessionStore::resume_queued_delegation`]). With Shaman
/// stopping, the queue is forgotten, as a restart forgets it, so nothing is
/// left to ask for again. `None` with nothing begun.
pub(super) fn open_queued_resume(
    connector: &ProviderConnector<'_>,
) -> Option<(TurnId, ProviderPrompt)> {
    let sessions = connector.sessions;
    let session_id = connector.session_id;
    let enabled = connector
        .runtime
        .is_enabled(&connector.settings.borrow().settings);
    let begun = connector.updates.apply(|| {
        if enabled {
            sessions.resume_queued_delegation(session_id)
        } else {
            sessions.drop_unbegun_delegations(session_id, &turned_off(connector.provider_id));
            None
        }
    });
    let Some(begun) = begun else {
        sessions.forget_queued_delegations(session_id);
        return None;
    };
    let QueuedResume {
        resumed,
        delegation,
    } = begun?;
    Some((
        resumed.turn_id,
        delegated_prompt(&resumed.delegator, &delegation),
    ))
}

/// Refuses `pending`, held until what its Subagent was doing had settled,
/// because the Subagent was stopped meanwhile: the stop ends what it was
/// doing, and a resume behind it would begin again what the stop ended.
pub(super) fn refuse_withdrawn(pending: PendingDelegation) {
    pending.answer(Err(BrokeredSendRefusal::Refused(
        "The Subagent was stopped before the message reached it, so it was not delivered. Call \
         send_to_subagent again to resume it once it has settled."
            .to_owned(),
    )));
}
