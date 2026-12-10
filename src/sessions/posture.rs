//! Session Approval Posture overrides and live Server Setting reconciliation.

use crate::protocol::{
    ApprovalPosture, ApprovalPostureApplication, EffectiveSettings, ProviderId, ProviderKind,
    SessionApprovalPosture, SessionChange, SessionId, SpawnerForgeReach,
    UpdateApprovalPostureRequest,
};

mod ceilings;

use std::collections::{HashMap, HashSet};

use super::{SessionStore, SessionStoreState};
use crate::protocol::{PostureCeiling, PostureColumn, PostureLevel};
use crate::storage::StorageSink;
pub(super) use ceilings::{Asker, HeardByDeleted};
pub(crate) use ceilings::{
    PastCeiling, PeerBeginning, PeerCeilings, PeerSelection, SidekickLimit, UsersAlone,
};

/// Whether an Agent under `posture` runs whatever it likes as its user does,
/// asking no one and held in by nothing: the top of the one scale every
/// Provider's is read on.
pub(crate) fn runs_unrestricted(posture: &ApprovalPosture) -> bool {
    PostureLevel::of(posture) == PostureLevel::RunsUnrestricted
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ApprovalPostureMutationError {
    SessionNotFound,
    ProviderUnavailable,
    ProviderConflict,
    InheritedByParent,
    /// The posture it would take is past the asking Peer's ceiling.
    PastCeiling(PastCeiling),
    Storage,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ApprovalPostureUpdate {
    pub(crate) session_id: SessionId,
    pub(crate) value: ApprovalPosture,
    pub(crate) generation: u64,
}

pub(crate) struct ApprovalPostureMutation {
    pub(crate) posture: SessionApprovalPosture,
    pub(crate) update: Option<ApprovalPostureUpdate>,
    /// What each brokered Subagent beneath the Session is owed now its
    /// posture has been re-derived from the one just set: an update to
    /// deliver to that Subagent's own Provider actor.
    pub(crate) derived: Vec<ApprovalPostureUpdate>,
}

impl SessionStore {
    /// Has `session_id` take the posture `request` names, or the one its
    /// Provider's Setting gives it where it names none. `peer` is the
    /// fingerprint of the Peer asking, where one does, which may have it take
    /// none past its ceiling, whatever the Session holds now.
    pub(crate) fn apply_approval_posture_command(
        &self,
        session_id: SessionId,
        request: UpdateApprovalPostureRequest,
        settings: &EffectiveSettings,
        peer: Option<&str>,
    ) -> Result<ApprovalPostureMutation, ApprovalPostureMutationError> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let session = &state
            .sessions
            .get(&session_id)
            .ok_or(ApprovalPostureMutationError::SessionNotFound)?
            .snapshot
            .session;
        if session.is_subagent() {
            return Err(ApprovalPostureMutationError::InheritedByParent);
        }
        let selection = session
            .agent_selection
            .clone()
            .ok_or(ApprovalPostureMutationError::ProviderUnavailable)?;
        let (desired, pinned) = match request.posture {
            Some(posture) => {
                if !posture.governs(&selection.provider) {
                    return Err(ApprovalPostureMutationError::ProviderConflict);
                }
                (posture, true)
            }
            None => (
                state
                    .setting_posture(&selection.provider, settings)
                    .ok_or(ApprovalPostureMutationError::ProviderUnavailable)?,
                false,
            ),
        };
        state
            .refuse_posture_past_ceiling(&desired, peer)
            .map_err(ApprovalPostureMutationError::PastCeiling)?;
        let (application, begin_generation) =
            application_for_desired(session.approval_posture.as_ref(), desired.clone(), true);
        let value = SessionApprovalPosture {
            value: desired.clone(),
            pinned,
            application,
            clamped: false,
        };
        if state.sessions[&session_id]
            .snapshot
            .session
            .approval_posture
            .as_ref()
            != Some(&value)
        {
            state
                .commit(
                    &self.storage,
                    session_id,
                    vec![SessionChange::ApprovalPostureChanged {
                        approval_posture: Some(value.clone()),
                    }],
                )
                .map_err(|_| ApprovalPostureMutationError::Storage)?;
        }
        if !state.inherit_tree_postures(
            &self.storage,
            [session_id],
            settings,
            PostureDelivery::Owed,
        ) {
            return Err(ApprovalPostureMutationError::Storage);
        }
        let update = if application == ApprovalPostureApplication::Applying {
            let generation = if begin_generation {
                next_posture_generation(&mut state, session_id)
            } else {
                *state.posture_generations.entry(session_id).or_default()
            };
            Some(ApprovalPostureUpdate {
                session_id,
                value: desired,
                generation,
            })
        } else {
            None
        };
        let derived = state.brokered_updates_beneath(session_id);
        Ok(ApprovalPostureMutation {
            posture: value,
            update,
            derived,
        })
    }

    /// Refreshes every hydrated, unpinned Session against `settings` and
    /// returns every Provider actor owner whose native application remains
    /// outstanding. Returning the durable Applying set, rather than only
    /// values changed by this caller, means an ordinary reader cannot consume
    /// work owed by the Settings mutation that follows.
    ///
    /// This is the Settings adoption refresh: a Settings change is the one
    /// event that can leave a loaded posture behind. Deferred Sessions are
    /// passed over, since hydration is what brings each of them up to date.
    pub(crate) fn reconcile_approval_postures(
        &self,
        settings: &EffectiveSettings,
    ) -> Vec<ApprovalPostureUpdate> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let owners = state
            .sessions
            .iter()
            .filter(|(id, record)| record.owns_provider_actor() && !state.is_deferred(**id))
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for &owner in &owners {
            state.follow_settings(&self.storage, owner, settings, PostureDelivery::Owed);
        }
        state.inherit_tree_postures(&self.storage, owners, settings, PostureDelivery::Owed);
        pending_posture_updates(&mut state)
    }

    /// Refreshes the posture of the Provider actor `session_id`'s
    /// conversation runs on — its owner's unpinned posture, and the reading
    /// every Session of its tree takes from it — and returns the owner's
    /// outstanding native application, if any. This is what a change
    /// confined to one Session (its creation, its Agent Selection, its
    /// Provider starting) reconciles, without refreshing every other tree the
    /// store holds.
    ///
    /// Only the owner's update is returned, yet no brokered Subagent in the
    /// tree is left owed a value no reader delivers: what this reconciles
    /// never moves a spawner's posture once it has Subagents. A Session takes
    /// its first Agent Selection before it has spawned anything, its Provider
    /// is fixed once chosen, and its unpinned posture already reads the
    /// Settings, since they change only through
    /// [`Self::reconcile_approval_postures`].
    /// Every path that does move a spawner's posture hands on what its
    /// brokered Subagents are owed: a Settings change and a pin or reset
    /// ([`Self::apply_approval_posture_command`]) return their updates, and
    /// hydration records them applied, no Provider running for them yet.
    pub(crate) fn reconcile_tree_approval_posture(
        &self,
        session_id: SessionId,
        settings: &EffectiveSettings,
    ) -> Option<ApprovalPostureUpdate> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state.is_deferred(session_id) {
            return None;
        }
        let owner = state.actor_owner_of(session_id)?;
        state.follow_settings(&self.storage, owner, settings, PostureDelivery::Owed);
        state.inherit_tree_postures(&self.storage, [owner], settings, PostureDelivery::Owed);
        state.outstanding_posture_update(owner)
    }

    pub(crate) fn mark_approval_posture_application(
        &self,
        update: &ApprovalPostureUpdate,
        application: ApprovalPostureApplication,
    ) -> bool {
        let session_id = update.session_id;
        let settings = self.settings.borrow().settings.clone();
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        // What its Provider took is what it runs under, whether or not the
        // Session is to hold another by now.
        if application == ApprovalPostureApplication::Applied
            && state.sessions.contains_key(&session_id)
        {
            state
                .running_postures
                .insert(session_id, update.value.clone());
        }
        let Some(current) = state
            .sessions
            .get(&session_id)
            .and_then(|record| record.snapshot.session.approval_posture.clone())
        else {
            return false;
        };
        if current.value != update.value
            || state
                .posture_generations
                .get(&session_id)
                .copied()
                .unwrap_or_default()
                != update.generation
            || current.application == application
        {
            return false;
        }
        let next = SessionApprovalPosture {
            application,
            ..current
        };
        if let Err(error) = state.commit(
            &self.storage,
            session_id,
            vec![SessionChange::ApprovalPostureChanged {
                approval_posture: Some(next),
            }],
        ) {
            tracing::warn!(session = %session_id, "could not record Approval Posture application: {error:#}");
            return false;
        }
        state.inherit_tree_postures(
            &self.storage,
            [session_id],
            &settings,
            PostureDelivery::Owed,
        );
        true
    }

    pub(crate) fn current_approval_posture_update(
        &self,
        session_id: SessionId,
    ) -> Option<ApprovalPostureUpdate> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let value = state
            .sessions
            .get(&session_id)?
            .snapshot
            .session
            .approval_posture
            .as_ref()?
            .value
            .clone();
        let generation = *state.posture_generations.entry(session_id).or_default();
        Some(ApprovalPostureUpdate {
            session_id,
            value,
            generation,
        })
    }

    pub(crate) fn approval_posture_update_is_pending(
        &self,
        update: &ApprovalPostureUpdate,
    ) -> bool {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state
            .sessions
            .get(&update.session_id)
            .and_then(|record| record.snapshot.session.approval_posture.as_ref())
            .is_some_and(|posture| {
                posture.value == update.value
                    && posture.application == ApprovalPostureApplication::Applying
                    && state
                        .posture_generations
                        .get(&update.session_id)
                        .copied()
                        .unwrap_or_default()
                        == update.generation
            })
    }
}

impl SessionStore {
    /// Re-derives the Approval Posture of the remote brokered Subagent
    /// `session_id` a Peer owns here from `spawner`, the posture its spawner
    /// on that Peer holds now (ADR-0036, ADR-0095), and everything beneath
    /// it here from it in turn, answering what each Provider actor of that
    /// tree is owed of it to deliver. A Subagent's posture is never its own
    /// to set, so this is the one way it moves but for being brought down to
    /// its Peer's ceiling, which it is held to here as well (ADR-0107).
    /// `None` for any Session no Peer owns here, and where the reading could
    /// not be recorded.
    pub(crate) fn adopt_remote_parent_posture(
        &self,
        session_id: SessionId,
        spawner: Option<crate::protocol::InheritedApprovalPosture>,
        forge: SpawnerForgeReach,
    ) -> Option<Vec<ApprovalPostureUpdate>> {
        self.note_spawner_forge_reach(session_id, forge);
        let settings = self.settings.borrow().settings.clone();
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let ceiling = state.ceiling_of(&state.owning_peer(session_id)?);
        let session = &state.sessions.get(&session_id)?.snapshot.session;
        let provider = session.agent_selection.as_ref()?.provider.clone();
        let current = session.approval_posture.clone();
        let spawner = spawner.map(peer_spawners_posture);
        let own = state.setting_posture(&provider, &settings);
        if let Some(held) = derived_posture(spawner.as_ref(), &provider, own, Some(ceiling))
            && !state.hold_posture(
                &self.storage,
                session_id,
                held.reading(current.as_ref(), PostureDelivery::Owed),
            )
        {
            return None;
        }
        if !state.inherit_tree_postures(
            &self.storage,
            [session_id],
            &settings,
            PostureDelivery::Owed,
        ) {
            return None;
        }
        let mut updates = state
            .outstanding_posture_update(session_id)
            .into_iter()
            .collect::<Vec<_>>();
        updates.extend(state.brokered_updates_beneath(session_id));
        Some(updates)
    }
}

/// The posture a spawner on a Peer holds, as a Session's posture here reads
/// it: applied, since how far its own Server has delivered it is that
/// Server's affair (ADR-0095).
pub(super) fn peer_spawners_posture(
    posture: crate::protocol::InheritedApprovalPosture,
) -> SessionApprovalPosture {
    SessionApprovalPosture {
        value: posture.value,
        pinned: posture.pinned,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    }
}

/// What kind each Provider the Server hosts declares itself, as it hosts it
/// at the moment of asking: Providers are attached, edited and removed while
/// the Server runs, so nothing here is recorded once. Asked under the store's
/// lock, which [`SessionStore`] says what may run under.
pub(crate) trait ProviderKinds: Send + Sync {
    /// The kind `provider` is hosted as, where it is hosted.
    fn kind(&self, provider: &ProviderId) -> Option<ProviderKind>;
}

/// The Approval Posture a brokered Subagent on `provider` acts under from its
/// spawn, read from its spawner's as [`derived_posture`] reads it. `own` is
/// what its Provider's Setting gives it, and `ceiling` that of the Peer
/// heading the tree it stands in, where one does. It is recorded as applied,
/// since no Provider runs for the child yet and whatever Provider starts for
/// it starts under it.
pub(super) fn brokered_subagent_posture(
    spawner: Option<SessionApprovalPosture>,
    provider: &ProviderId,
    own: Option<ApprovalPosture>,
    ceiling: Option<PostureCeiling>,
) -> Option<SessionApprovalPosture> {
    derived_posture(spawner.as_ref(), provider, own, ceiling)
        .map(|held| held.reading(None, PostureDelivery::Settled))
}

/// What a brokered Subagent on `provider` holds, read from its spawner's
/// posture (CONTEXT.md: Approval Posture). On its spawner's Provider that is
/// the spawner's posture verbatim, a pin included, as a native Subagent's is.
/// On another it is the rough equivalent ADR 0036's table gives for the
/// spawner's value, still carrying the spawner's pin, so the reading says of
/// the whole tree whether it runs under an override or follows the Settings.
///
/// The table's column for the child is the one its own Provider's Setting
/// gives it a posture in, so every ACP Provider reads from the one ACP
/// column. A spawner with no posture Shaman can name — its Provider has none
/// — or a child whose Provider has no posture Setting leaves the child its
/// own Provider's Setting, `own`, as a top-level Session on that Provider
/// reads it.
///
/// Whichever it is, one past `ceiling` — that of the Peer whose tree the
/// child stands in, where one heads it — is held to it, and the reading says
/// so, as it does of a child whose spawner's was (ADR-0107).
fn derived_posture(
    spawner: Option<&SessionApprovalPosture>,
    provider: &ProviderId,
    own: Option<ApprovalPosture>,
    ceiling: Option<PostureCeiling>,
) -> Option<HeldPosture> {
    let derived = spawner
        .and_then(|spawner| {
            let value = if spawner.value.governs(provider) {
                Some(spawner.value.clone())
            } else {
                own.as_ref()
                    .and_then(PostureColumn::of)
                    .map(|column| PostureLevel::of(&spawner.value).canonical(column))
            }?;
            Some(HeldPosture {
                value,
                pinned: spawner.pinned,
                clamped: spawner.clamped,
            })
        })
        .or_else(|| {
            own.map(|value| HeldPosture {
                value,
                pinned: false,
                clamped: false,
            })
        })?;
    Some(
        match ceiling.and_then(|ceiling| ceiling.clamped(&derived.value)) {
            Some(value) => HeldPosture {
                value,
                clamped: true,
                ..derived
            },
            None => derived,
        },
    )
}

/// A posture a Session is to hold. How far it has reached the Session's
/// Provider is not said here: the Session's own reading says that.
#[derive(Clone)]
struct HeldPosture {
    value: ApprovalPosture,
    pinned: bool,
    /// Whether a Peer's ceiling holds it lower than it would otherwise be.
    clamped: bool,
}

impl HeldPosture {
    /// The reading of a Session that held `current` and now holds this. A
    /// value it held already keeps whatever application it had reached,
    /// except that a Settled delivery closes an Applying one; a new value is
    /// Applying where a live Provider is owed it, and applied at once where
    /// none exists to owe it to.
    fn reading(
        self,
        current: Option<&SessionApprovalPosture>,
        delivery: PostureDelivery,
    ) -> SessionApprovalPosture {
        let (application, _) = application_for_desired(current, self.value.clone(), false);
        let application = match delivery {
            PostureDelivery::Owed => application,
            PostureDelivery::Settled if application == ApprovalPostureApplication::Applying => {
                ApprovalPostureApplication::Applied
            }
            PostureDelivery::Settled => application,
        };
        SessionApprovalPosture {
            value: self.value,
            pinned: self.pinned,
            application,
            clamped: self.clamped,
        }
    }
}

fn application_for_desired(
    current: Option<&SessionApprovalPosture>,
    desired: ApprovalPosture,
    retry_failed: bool,
) -> (ApprovalPostureApplication, bool) {
    match current {
        Some(current) if current.value == desired => match current.application {
            ApprovalPostureApplication::Failed if retry_failed => {
                (ApprovalPostureApplication::Applying, true)
            }
            application => (application, false),
        },
        _ => (ApprovalPostureApplication::Applying, true),
    }
}

fn next_posture_generation(state: &mut SessionStoreState, session_id: SessionId) -> u64 {
    let generation = state.posture_generations.entry(session_id).or_default();
    *generation = generation.wrapping_add(1);
    *generation
}

/// Every native application still owed to a Provider actor: posture is
/// delivered to the actor, so only the Sessions that own one can owe it — a
/// top-level Session, or a brokered Subagent owed what was derived for it.
fn pending_posture_updates(state: &mut SessionStoreState) -> Vec<ApprovalPostureUpdate> {
    let owners = state
        .sessions
        .iter()
        .filter(|(_, record)| record.owns_provider_actor())
        .map(|(id, _)| *id)
        .collect::<Vec<_>>();
    owners
        .into_iter()
        .filter_map(|owner| state.outstanding_posture_update(owner))
        .collect()
}

/// Whether a posture that changes here has a live Provider to reach.
#[derive(Clone, Copy)]
enum PostureDelivery {
    /// The Session's Provider is owed the value, and a reader may consume
    /// that debt as an update to deliver.
    Owed,
    /// No Provider exists to owe it to, so the value is recorded as applied
    /// at once: whatever Provider starts next starts under it.
    Settled,
}

impl SessionStoreState {
    /// The posture `settings` give `provider`, as the kind the Server hosts
    /// it as at this moment: a Provider hosted as Native under an ID an ACP
    /// Provider could take has none, rather than an ACP Provider's. Of a
    /// Provider the Server does not host now, only a Native ID says its kind,
    /// since Native IDs are reserved (ADR-0091); any other has none, since
    /// whether it is an ACP Provider is a question of what hosts it. A store
    /// given no [`ProviderKinds`] — a test hosting no Provider — reads the
    /// kind from the ID.
    pub(super) fn setting_posture(
        &self,
        provider: &ProviderId,
        settings: &EffectiveSettings,
    ) -> Option<ApprovalPosture> {
        match &self.provider_kinds {
            Some(kinds) => kinds
                .kind(provider)
                .or_else(|| provider.is_native().then_some(ProviderKind::Native))
                .and_then(|kind| ApprovalPosture::for_provider(provider, Some(kind), settings)),
            None => ApprovalPosture::for_provider(provider, None, settings),
        }
    }

    /// Brings every Session in `hydrated` up to `settings`. A Session
    /// hydrated just now had no Provider actor, since every path that starts
    /// one hydrates first, so nothing is owed to a live Provider: a value
    /// that changes here, or one still reading Applying from the process this
    /// history outlived, is recorded as applied.
    pub(super) fn adopt_hydrated_postures(
        &mut self,
        storage: &StorageSink,
        hydrated: &[SessionId],
        settings: &EffectiveSettings,
    ) {
        let owners = hydrated
            .iter()
            .filter_map(|&id| self.actor_owner_of(id))
            .collect::<std::collections::HashSet<_>>();
        for &owner in &owners {
            self.follow_settings(storage, owner, settings, PostureDelivery::Settled);
        }
        self.inherit_tree_postures(storage, owners, settings, PostureDelivery::Settled);
    }

    /// Sets `owner`'s unpinned posture to what `settings` say for its
    /// Provider. A value that does not change keeps whatever application it
    /// had reached, except that a Settled delivery closes an Applying one.
    /// Only a top-level Session follows the Settings: a Subagent's Session
    /// never does, even one that owns its actor, since its reading is its
    /// spawner's, given it by [`Self::inherit_tree_postures`].
    fn follow_settings(
        &mut self,
        storage: &StorageSink,
        owner: SessionId,
        settings: &EffectiveSettings,
        delivery: PostureDelivery,
    ) {
        let Some(next) = self.sessions.get(&owner).and_then(|record| {
            let session = &record.snapshot.session;
            if session.is_subagent()
                || session
                    .approval_posture
                    .as_ref()
                    .is_some_and(|posture| posture.pinned)
            {
                return None;
            }
            let provider = &session.agent_selection.as_ref()?.provider;
            let value = self.setting_posture(provider, settings)?;
            Some(
                HeldPosture {
                    value,
                    pinned: false,
                    clamped: false,
                }
                .reading(session.approval_posture.as_ref(), delivery),
            )
        }) else {
            return;
        };
        self.hold_posture(storage, owner, next);
    }

    /// Every hydrated Session beneath the top-level Session of each tree an
    /// owner in `owners` belongs to takes its reading from the Session that
    /// spawned it, each after its spawner, so what one level derives is what
    /// the next derives from.
    ///
    /// A native Subagent's conversation rides the Provider actor of its
    /// nearest ancestor that owns one, so it reads its spawner's posture
    /// verbatim, how far that has been applied included: an inherited reading
    /// rather than an independently mutable value. A brokered Subagent owns
    /// an actor of its own, so it holds what [`derived_posture`] reads from
    /// its spawner's, and `delivery` says whether its own Provider is owed a
    /// value that changes here. Deferred Sessions take their readings when
    /// they are hydrated, and a line with no top-level Session to head it is
    /// passed over, since no actor can have run it. Reports whether every
    /// reading landed.
    ///
    /// A tree a Peer heads here is held to that Peer's ceiling as it stands
    /// now, its head first and then each reading passed down from it, so
    /// nothing that has one read leaves it past the ceiling (ADR-0107).
    fn inherit_tree_postures(
        &mut self,
        storage: &StorageSink,
        owners: impl IntoIterator<Item = SessionId>,
        settings: &EffectiveSettings,
        delivery: PostureDelivery,
    ) -> bool {
        let top_levels = owners
            .into_iter()
            .filter_map(|owner| self.top_level_of(owner))
            .collect::<HashSet<_>>();
        let mut landed = true;
        // The ceiling each Session of a Peer's tree is held to, as its
        // spawner's is.
        let mut ceilings = HashMap::new();
        for &head in &top_levels {
            if self.is_deferred(head) {
                continue;
            }
            if let Some(ceiling) = self.ceiling_over(head) {
                landed &= self.hold_head_to_ceiling(storage, head, ceiling, delivery);
                ceilings.insert(head, ceiling);
            }
        }
        for (spawner, child) in self.spawn_order_beneath(top_levels) {
            let ceiling = ceilings.get(&spawner).copied();
            ceilings.extend(ceiling.map(|ceiling| (child, ceiling)));
            let spawners_posture = self.sessions[&spawner]
                .snapshot
                .session
                .approval_posture
                .clone();
            let record = &self.sessions[&child];
            let current = record.snapshot.session.approval_posture.clone();
            if !record.is_brokered_subagent() {
                if current != spawners_posture {
                    landed &= self.commit_posture(storage, child, spawners_posture);
                }
                continue;
            }
            let Some(provider) = record
                .snapshot
                .session
                .agent_selection
                .as_ref()
                .map(|selection| selection.provider.clone())
            else {
                continue;
            };
            let own = self.setting_posture(&provider, settings);
            landed &= match derived_posture(spawners_posture.as_ref(), &provider, own, ceiling) {
                Some(held) => {
                    let next = held.reading(current.as_ref(), delivery);
                    self.hold_posture(storage, child, next)
                }
                None => current.is_none() || self.commit_posture(storage, child, None),
            };
        }
        landed
    }

    /// Every hydrated Session beneath `top_levels`, each paired with the
    /// Session that spawned it and reached after that Session: the order a
    /// reading passes down a tree in.
    fn spawn_order_beneath(
        &self,
        top_levels: impl IntoIterator<Item = SessionId>,
    ) -> Vec<(SessionId, SessionId)> {
        let mut children = HashMap::<SessionId, Vec<SessionId>>::new();
        for (&id, record) in &self.sessions {
            if let Some(parent) = record.snapshot.session.parent
                && !self.is_deferred(id)
            {
                children.entry(parent).or_default().push(id);
            }
        }
        let mut order = Vec::new();
        let mut spawners = top_levels
            .into_iter()
            .filter(|top_level| !self.is_deferred(*top_level))
            .collect::<Vec<_>>();
        while let Some(spawner) = spawners.pop() {
            for &child in children.get(&spawner).into_iter().flatten() {
                order.push((spawner, child));
                spawners.push(child);
            }
        }
        order
    }

    /// What each brokered Subagent beneath `session_id` is still owed: the
    /// native application re-deriving its posture left outstanding, as an
    /// update to deliver to that Subagent's own Provider actor.
    fn brokered_updates_beneath(&mut self, session_id: SessionId) -> Vec<ApprovalPostureUpdate> {
        let brokered = self
            .spawn_order_beneath([session_id])
            .into_iter()
            .map(|(_, child)| child)
            .filter(|child| self.sessions[child].is_brokered_subagent())
            .collect::<Vec<_>>();
        brokered
            .into_iter()
            .filter_map(|child| self.outstanding_posture_update(child))
            .collect()
    }

    /// The actor owner's native application still outstanding, as an update
    /// a reader may deliver to its Provider.
    fn outstanding_posture_update(&mut self, owner: SessionId) -> Option<ApprovalPostureUpdate> {
        let posture = self
            .sessions
            .get(&owner)?
            .snapshot
            .session
            .approval_posture
            .clone()?;
        (posture.application == ApprovalPostureApplication::Applying).then(|| {
            ApprovalPostureUpdate {
                session_id: owner,
                value: posture.value,
                generation: *self.posture_generations.entry(owner).or_default(),
            }
        })
    }

    /// Records `next` as the reading of `session_id`, a Session that owns its
    /// Provider actor, where it differs from what it reads now; a reading that
    /// begins Applying begins a new generation of the native application it
    /// owes. Reports whether the reading landed.
    fn hold_posture(
        &mut self,
        storage: &StorageSink,
        session_id: SessionId,
        next: SessionApprovalPosture,
    ) -> bool {
        if self.sessions[&session_id]
            .snapshot
            .session
            .approval_posture
            .as_ref()
            == Some(&next)
        {
            return true;
        }
        let applying = next.application == ApprovalPostureApplication::Applying;
        let landed = self.commit_posture(storage, session_id, Some(next));
        if landed && applying {
            next_posture_generation(self, session_id);
        }
        landed
    }

    /// Reconciliation is best-effort: a refusal is logged and the reading it
    /// would have corrected stands until the next reconcile.
    fn commit_posture(
        &mut self,
        storage: &StorageSink,
        session_id: SessionId,
        approval_posture: Option<SessionApprovalPosture>,
    ) -> bool {
        match self.commit(
            storage,
            session_id,
            vec![SessionChange::ApprovalPostureChanged { approval_posture }],
        ) {
            Ok(_) => {
                // A Subagent on a Remote is held to every posture above it,
                // which may move where none of its spawner's own does.
                self.remote_subagents.changed();
                true
            }
            Err(error) => {
                tracing::warn!(session = %session_id, "could not reconcile Approval Posture: {error:#}");
                false
            }
        }
    }
}
