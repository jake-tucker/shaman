//! One bounded observation loop per Server. Catalog subscriptions express
//! interest; every Worktree of every Repository this Server knows is then read
//! once per poll, and Sessions sharing a checkout share that one reading.
use super::{SessionRecord, SessionStore, SessionStoreState};
use crate::{protocol::*, source_control::SourceControlService, storage::StorageSink};
use futures_util::{StreamExt, stream};
use std::{collections::HashMap, time::Duration};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CheckoutActivity {
    pub(crate) affected: usize,
    pub(crate) working: usize,
    /// Sessions not Working but waiting on a live Watch. Explicit removal
    /// asks only after Working, but Reclaim counts these too: a Watch may be
    /// a process still running in the Worktree, and its Session is not done.
    pub(crate) monitoring: usize,
    /// Sessions a pending Move has bound for the checkout, wherever they work
    /// now. Counted among `affected`, and never as Working or Monitoring here.
    pub(crate) pending_moves: usize,
    pub(crate) latest_updated_at: Option<SessionTimestamp>,
    /// A Session whose history cannot be read still owns its possible
    /// checkout. Automatic removal cannot safely rewrite its recovery facts,
    /// so it protects that checkout until explicitly deleted.
    pub(crate) unreadable: usize,
}

impl CheckoutActivity {
    /// Whether any Session referencing the checkout is still at work, Working
    /// or Monitoring, or bound there by a pending Move, which is what keeps
    /// housekeeping away from it.
    pub(crate) const fn unfinished(&self) -> bool {
        self.working != 0 || self.monitoring != 0 || self.pending_moves != 0
    }

    /// Whether a Session stands in the way of removing the checkout, even
    /// by force: one Working there, or a pending Move bound there.
    pub(crate) const fn blocks_removal(&self) -> bool {
        self.working != 0 || self.pending_moves != 0
    }
}

/// Monotonic generation and last update timestamp of guarded checkout
/// recordings for a single Worktree, kept long enough to reject stale
/// observations begun before a guarded mutation and pruned on idle sweeps once
/// the Worktree is gone.
pub(super) struct GuardedCheckoutRecording {
    generation: u64,
    updated_at: std::time::Instant,
}

impl SessionStore {
    /// Whether `directory` is where some Session here works: its Execution
    /// Directory, or the root of the Worktree it works in. Reading Git there is
    /// reading that Session, where any other directory is browsing this
    /// machine (ADR-0114).
    pub(crate) fn is_a_sessions_place(&self, directory: &std::path::Path) -> bool {
        let canonical = crate::paths::canonical(directory).ok();
        let asked = |held: &std::path::Path| {
            held == directory
                || canonical
                    .as_deref()
                    .is_some_and(|canonical| held == canonical)
        };
        let state = self.state.lock().unwrap();
        state.sessions.values().any(|record| {
            let session = &record.snapshot.session;
            asked(&session.execution_directory.path)
                || session
                    .checkout
                    .as_ref()
                    .is_some_and(|checkout| asked(&checkout.root))
        })
    }

    /// The Sessions Working in the Worktree `checkout`, as a reader knows
    /// them: a Subagent's only where no top-level one works there too, since
    /// that one is what the reader sees at work.
    pub(crate) fn working_in_checkout(
        &self,
        checkout: &crate::protocol::CheckoutId,
    ) -> Vec<crate::protocol::WorkingWorktreeSession> {
        let state = self.state.lock().unwrap();
        let working = state
            .sessions
            .iter()
            .filter(|(session_id, record)| {
                let session = &record.snapshot.session;
                session.working_since.is_some()
                    && session
                        .checkout
                        .as_ref()
                        .is_some_and(|association| association.id == *checkout)
                    && !state.left_behind_in(**session_id, checkout)
            })
            .collect::<Vec<_>>();
        let top_level = working
            .iter()
            .any(|(_, record)| !record.snapshot.session.is_subagent());
        working
            .into_iter()
            .filter(|(_, record)| !top_level || !record.snapshot.session.is_subagent())
            .map(
                |(session_id, record)| crate::protocol::WorkingWorktreeSession {
                    session_id: *session_id,
                    title: record.snapshot.title.clone(),
                },
            )
            .collect()
    }

    /// What references the checkout, and how. A native Subagent's Session
    /// left there by a Move of the Session whose Provider process it rides
    /// references nothing (see [`SessionStoreState::left_behind_in`]). A
    /// pending Move references the one Worktree its destination was read to
    /// lie in, on the Session's own row, so a restart finds the reference with
    /// the Move: whatever holds that Move may take a long while, and neither
    /// housekeeping nor an explicit removal takes the destination from under
    /// it. Once the Move is replaced, cancelled or failed the reference is
    /// gone with it.
    pub(crate) fn checkout_activity(&self, checkout: &CheckoutAssociation) -> CheckoutActivity {
        let state = self.state.lock().unwrap();
        let mut affected = 0;
        let mut working = 0;
        let mut monitoring = 0;
        let mut pending_moves = 0;
        let mut latest_updated_at = None;
        for (session_id, record) in &state.sessions {
            let session = &record.snapshot.session;
            let bound_for = session
                .pending_move
                .as_ref()
                .is_some_and(|pending| pending.checkout.as_ref() == Some(&checkout.id));
            let stands_in = session
                .checkout
                .as_ref()
                .is_some_and(|association| association.id == checkout.id)
                && !state.left_behind_in(*session_id, &checkout.id);
            if stands_in || bound_for {
                affected += 1;
                if stands_in {
                    working += usize::from(session.working_since.is_some());
                    monitoring += usize::from(session.monitoring_since.is_some());
                }
                pending_moves += usize::from(bound_for);
                latest_updated_at = Some(
                    latest_updated_at
                        .map_or(record.summary.updated_at, |latest: SessionTimestamp| {
                            latest.max(record.summary.updated_at)
                        }),
                );
            }
        }
        let mut unreadable = 0;
        for record in state.unreadable_sessions.values() {
            let possibly_references = match &record.checkout {
                Some(association) => association.id == checkout.id,
                None => match &record.execution_directory {
                    Some(directory) => directory.path.starts_with(&checkout.root),
                    None => record
                        .summary
                        .workspace
                        .as_ref()
                        .and_then(|workspace| workspace.repository.as_ref())
                        .is_none_or(|repository| repository.id == checkout.repository),
                },
            };
            if possibly_references {
                affected += 1;
                unreadable += 1;
                latest_updated_at = Some(
                    latest_updated_at.map_or(record.summary.updated_at, |latest| {
                        latest.max(record.summary.updated_at)
                    }),
                );
            }
        }
        CheckoutActivity {
            affected,
            working,
            monitoring,
            pending_moves,
            latest_updated_at,
            unreadable,
        }
    }

    /// Watch every Worktree of every Repository this Server knows, for as long
    /// as some catalog subscriber is interested.
    ///
    /// The observed set is not the Sessions' checkouts: it is every Worktree of
    /// every Repository a Workspace has been grouped for, whether that grouping
    /// came from a Session at startup or from a Workspace resolution since,
    /// together with the checkouts Sessions themselves name. A Worktree no
    /// Session works in is watched exactly like one that several share.
    ///
    /// Each tick re-enumerates, so a Worktree added or removed outside Shaman is
    /// picked up, and the work stays bounded: one listing per Repository, then
    /// one reading per distinct Worktree.
    pub(crate) fn observe_checkouts(
        &self,
        source_control: SourceControlService,
        interval: Duration,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) {
        let sessions = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval.max(Duration::from_millis(1)));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => break,
                    _ = ticker.tick() => {}
                }
                let session_checkouts = {
                    let mut state = sessions.state.lock().unwrap();
                    if !state.catalog.has_subscribers() {
                        // A later subscriber must not mistake an idle cached
                        // reading for an observation made during its interest.
                        for record in state.sessions.values_mut() {
                            record.summary.checkout_state = None;
                        }
                        state.observed_checkouts.clear();
                        continue;
                    }
                    state
                        .sessions
                        .values()
                        .filter(|record| record.snapshot.session.parent.is_none())
                        .filter_map(|record| record.snapshot.session.checkout.as_ref())
                        .map(|checkout| (checkout.id.clone(), checkout.clone()))
                        .collect::<HashMap<_, _>>()
                };
                let listings =
                    stream::iter(source_control.repositories().into_iter().map(|repository| {
                        let source_control = &source_control;
                        async move {
                            let listed = source_control.list_checkouts(&repository).await;
                            (repository.id, listed)
                        }
                    }))
                    .buffer_unordered(4);
                let mut checkouts = session_checkouts;
                if drain_until_shutdown(listings, &mut shutdown, |(repository, listed)| {
                    // A listing that could not be taken says nothing about which
                    // Worktrees this Repository has, so the ones last observed
                    // stand for this tick rather than being retired now and
                    // announced again the moment the listing answers.
                    let associations = match listed {
                        Ok(listed) => listed,
                        Err(error) => {
                            tracing::debug!(%error, "Repository Worktree listing failed");
                            sessions.observed_checkouts_of(&repository)
                        }
                    };
                    for association in associations {
                        // A Session's own association carries the recovery facts
                        // a listing cannot name.
                        checkouts
                            .entry(association.id.clone())
                            .or_insert(association);
                    }
                })
                .await
                .is_break()
                {
                    return;
                }
                sessions.retire_unobserved_checkouts(&checkouts);
                let readings = stream::iter(checkouts.into_values().map(|checkout| {
                    let source_control = &source_control;
                    let sessions = &sessions;
                    async move {
                        let began = sessions.guarded_recordings_of(&checkout.id);
                        (began, source_control.observe(&checkout).await)
                    }
                }))
                .buffer_unordered(8);
                if drain_until_shutdown(readings, &mut shutdown, |(began, reading)| {
                    if let Err(error) = sessions
                        .record_checkout_with_recovery(reading, Recording::Observed { began })
                    {
                        tracing::warn!(%error, "Checkout recovery facts could not be persisted");
                    }
                })
                .await
                .is_break()
                {
                    return;
                }
            }
        });
    }

    /// The Worktrees this Server last observed for one Repository, as the
    /// associations a fresh listing would have named them by. A tick whose
    /// listing failed stands on these, so a Repository that could not answer
    /// keeps the Worktrees it had rather than losing and regaining them.
    fn observed_checkouts_of(&self, repository: &RepositoryId) -> Vec<CheckoutAssociation> {
        self.state
            .lock()
            .unwrap()
            .observed_checkouts
            .values()
            .filter(|reading| &reading.association.repository == repository)
            .map(|reading| reading.association.clone())
            .collect()
    }

    /// Let go of the Worktrees this tick no longer observes, saying so once on
    /// the catalog exactly as an ended interest does.
    fn retire_unobserved_checkouts(&self, observed: &HashMap<CheckoutId, CheckoutAssociation>) {
        let mut state = self.state.lock().unwrap();
        let retired = state
            .observed_checkouts
            .keys()
            .filter(|id| !observed.contains_key(*id))
            .cloned()
            .collect::<Vec<_>>();
        for checkout_id in retired {
            state.observed_checkouts.remove(&checkout_id);
            for record in state.sessions.values_mut() {
                if record
                    .snapshot
                    .session
                    .checkout
                    .as_ref()
                    .is_some_and(|checkout| checkout.id == checkout_id)
                {
                    record.summary.checkout_state = None;
                }
            }
            state.publish_catalog_change(SessionCatalogChange::CheckoutStateChanged {
                checkout_id,
                checkout_state: None,
            });
        }
    }

    /// The latest guarded-recording generation of a Worktree, which an
    /// observation notes before it reads that Worktree.
    fn guarded_recordings_of(&self, checkout: &CheckoutId) -> u64 {
        self.state
            .lock()
            .unwrap()
            .guarded_checkout_recordings
            .get(checkout)
            .map_or(0, |recording| recording.generation)
    }

    /// Record a reading taken under source control's mutation guard. It stands
    /// over any observation reading begun before it, which may predate a
    /// mutation made under that guard.
    pub(crate) fn record_checkout(&self, reading: CheckoutSummary) -> anyhow::Result<()> {
        self.record_checkout_with_recovery(
            reading,
            Recording::Guarded {
                clears_reclaim: false,
            },
        )
    }

    /// Record a checkout validated by the guarded Prompt execution gate. It
    /// may clear a durable Reclaim explanation without the observation marker;
    /// an ordinary read must carry that marker so one started before removal
    /// cannot arrive late with Available state and stale branch facts.
    pub(crate) fn record_execution_checkout(&self, reading: CheckoutSummary) -> anyhow::Result<()> {
        self.record_checkout_with_recovery(
            reading,
            Recording::Guarded {
                clears_reclaim: true,
            },
        )
    }

    fn record_checkout_with_recovery(
        &self,
        mut reading: CheckoutSummary,
        recording: Recording,
    ) -> anyhow::Result<()> {
        // Recovery fields are never part of the live reading.
        reading.association.recovery_revision = None;
        let observed_reclaim = reading.association.reclaim.clone();
        let mut state = self.state.lock().unwrap();
        let clears_reclaim = match recording {
            Recording::Guarded { clears_reclaim } => {
                state.note_guarded_checkout_recording(reading.association.id.clone());
                clears_reclaim
            }
            // Nothing of it is published either, so clients never see the
            // Worktree step back to what it was before that guarded mutation.
            Recording::Observed { began } => {
                let guarded = state
                    .guarded_checkout_recordings
                    .get(&reading.association.id)
                    .map_or(0, |recording| recording.generation);
                if began != guarded {
                    return Ok(());
                }
                false
            }
        };
        let observed = state.catalog.has_subscribers();
        let mut invalidated = Vec::new();
        let mut shared_reading: Option<std::sync::Arc<CheckoutSummary>> = None;
        for record in state.sessions.values_mut() {
            let Some(checkout) = record.snapshot.session.checkout.as_ref() else {
                continue;
            };
            if checkout.id != reading.association.id {
                continue;
            }
            let fresh_after_reclaim = checkout.reclaim.as_ref().is_some_and(|reclaim| {
                reclaim.phase == CheckoutReclaimPhase::Removed
                    && Some(reclaim) == observed_reclaim.as_ref()
            });
            let clears_reclaim = reading.availability == SourceControlAvailability::Available
                && (clears_reclaim || fresh_after_reclaim);
            if !clears_reclaim && let Some(reclaim) = &checkout.reclaim {
                let target_availability = SourceControlAvailability::Unavailable {
                    reason: reclaim.reason.clone(),
                };
                if reading.availability != target_availability
                    || reading.association.reclaim.as_ref() != Some(reclaim)
                {
                    reading.availability = target_availability;
                    reading.association.reclaim = Some(reclaim.clone());
                    shared_reading = None;
                }
            } else if reading.availability == SourceControlAvailability::Available
                && reading.association.reclaim.take().is_some()
            {
                shared_reading = None;
            }
            let recovery_changed = reading.availability == SourceControlAvailability::Available
                && (checkout.recovery_revision != reading.revision
                    || (clears_reclaim && checkout.reclaim.is_some()));
            if recovery_changed {
                let mut checkout = checkout.clone();
                checkout.recovery_revision = reading.revision.clone();
                checkout.reclaim = None;
                // Only the current association is changed, under the same lock
                // used by regrouping. A completed read cannot overwrite a more
                // recently resolved Workspace or checkout association.
                persist_checkout_association(&self.storage, record, checkout)?;
            }
            record.summary.checkout_state = observed.then(|| {
                shared_reading
                    .get_or_insert_with(|| std::sync::Arc::new(reading.clone()))
                    .clone()
            });
            if recovery_changed && !record.snapshot.session.is_subagent() {
                invalidated.push(record.snapshot.session.id);
            }
        }
        publish_invalidations(&mut state, invalidated);
        publish_checkout_reading(&mut state, observed, reading);
        Ok(())
    }

    /// Persist the recovery revision and Reclaim explanation together before
    /// Git removes the checkout, without moving Session activity timestamps.
    pub(crate) fn record_reclaimed_checkout(
        &self,
        mut recovery: CheckoutSummary,
        reclaim: CheckoutReclaim,
    ) -> anyhow::Result<()> {
        recovery.association.recovery_revision = recovery.revision.clone();
        recovery.association.reclaim = Some(reclaim.clone());
        recovery.availability = SourceControlAvailability::Unavailable {
            reason: reclaim.reason,
        };
        let mut state = self.state.lock().unwrap();
        state.note_guarded_checkout_recording(recovery.association.id.clone());
        let observed = state.catalog.has_subscribers();
        let shared_recovery = observed.then(|| std::sync::Arc::new(recovery.clone()));
        let mut invalidated = Vec::new();
        for record in state.sessions.values_mut() {
            let Some(current) = record.snapshot.session.checkout.as_ref() else {
                continue;
            };
            if current.id != recovery.association.id {
                continue;
            }
            let mut checkout = current.clone();
            checkout.recovery_revision = recovery.revision.clone();
            checkout.reclaim = recovery.association.reclaim.clone();
            persist_checkout_association(&self.storage, record, checkout)?;
            record.summary.checkout_state = shared_recovery.clone();
            if !record.snapshot.session.is_subagent() {
                invalidated.push(record.snapshot.session.id);
            }
        }
        publish_invalidations(&mut state, invalidated);
        publish_checkout_reading(&mut state, observed, recovery);
        Ok(())
    }
}

impl SessionStoreState {
    /// Stamps a globally unique guarded-recording generation for `checkout_id`
    /// so no observation begun before this guarded mutation can match it even
    /// if an earlier entry was pruned in between.
    fn note_guarded_checkout_recording(&mut self, checkout_id: CheckoutId) {
        self.next_guarded_checkout_recording =
            self.next_guarded_checkout_recording.saturating_add(1);
        let generation = self.next_guarded_checkout_recording;
        self.guarded_checkout_recordings.insert(
            checkout_id,
            GuardedCheckoutRecording {
                generation,
                updated_at: std::time::Instant::now(),
            },
        );
    }

    /// Drops guarded recording counters for Worktrees that are neither
    /// currently observed nor referenced by any Session (or pending Move) once
    /// their last guarded recording has aged past `idle`.
    pub(super) fn prune_stale_checkout_recordings(
        &mut self,
        idle: Duration,
        now: std::time::Instant,
    ) {
        if self.guarded_checkout_recordings.is_empty() {
            return;
        }
        let mut active: std::collections::HashSet<CheckoutId> =
            self.observed_checkouts.keys().cloned().collect();
        for record in self.sessions.values() {
            if let Some(checkout) = record.snapshot.session.checkout.as_ref() {
                active.insert(checkout.id.clone());
            }
            if let Some(checkout) = record
                .snapshot
                .session
                .pending_move
                .as_ref()
                .and_then(|pending| pending.checkout.as_ref())
            {
                active.insert(checkout.clone());
            }
        }
        self.guarded_checkout_recordings
            .retain(|checkout_id, recording| {
                active.contains(checkout_id)
                    || now.saturating_duration_since(recording.updated_at) < idle
            });
    }

    /// Whether `session_id` is a native Subagent's Session standing in
    /// `checkout` only because the Session whose Provider process it rides has
    /// Moved on. It stays where it was (ADR 0059), but it cannot work on its
    /// own, so it references a Worktree only through that Session. One still
    /// Working or Monitoring has a process to answer for and is not left
    /// behind, nor is one whose lineage cannot be read.
    fn left_behind_in(&self, session_id: SessionId, checkout: &CheckoutId) -> bool {
        let Some(record) = self.sessions.get(&session_id) else {
            return false;
        };
        let session = &record.snapshot.session;
        if record.owns_provider_actor()
            || session.working_since.is_some()
            || session.monitoring_since.is_some()
        {
            return false;
        }
        self.actor_owner_of(session_id)
            .and_then(|owner| self.sessions.get(&owner))
            .is_some_and(|owner| {
                owner
                    .snapshot
                    .session
                    .checkout
                    .as_ref()
                    .is_none_or(|held| held.id != *checkout)
            })
    }
}

/// Whose reading is being recorded, which decides what it may overwrite.
enum Recording {
    /// Taken under source control's mutation guard, so nothing Shaman does to
    /// the Worktree came between the reading and its recording. One from the
    /// Prompt execution gate `clears_reclaim` without the observation marker.
    Guarded { clears_reclaim: bool },
    /// Taken by background observation without the guard, once `began`
    /// guarded readings of the Worktree had been recorded. A guarded one
    /// recorded since may name what a mutation left, which this reading,
    /// however late it arrives, cannot.
    Observed { began: u64 },
}

fn persist_checkout_association(
    storage: &StorageSink,
    record: &mut SessionRecord,
    checkout: CheckoutAssociation,
) -> anyhow::Result<()> {
    let revision = SessionRevision(
        record
            .snapshot
            .revision
            .0
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("Session revision exhausted"))?,
    );
    let update = SessionUpdate {
        session_id: record.snapshot.session.id,
        revision,
        changes: vec![SessionChange::WorkspaceChanged {
            workspace: record.snapshot.session.workspace.clone(),
            checkout: Some(checkout.clone()),
        }],
    };
    let mut next = record.snapshot.session.clone();
    next.checkout = Some(checkout);
    storage.location_changed(
        record.take_save()?,
        next,
        crate::storage::LocationLanding::keeping(record.moved_from.as_deref().cloned()),
        revision,
    )?;
    crate::session_projection::apply_update(&mut record.snapshot, &update)?;
    record.updates.send(update);
    Ok(())
}

fn publish_invalidations(state: &mut SessionStoreState, invalidated: Vec<SessionId>) {
    for session_id in invalidated {
        state.publish_catalog_change(SessionCatalogChange::Invalidated { session_id });
    }
}

/// Publish the Worktree's reading according to its own prior value, including
/// Worktrees no Session currently references.
fn publish_checkout_reading(
    state: &mut SessionStoreState,
    observed: bool,
    reading: CheckoutSummary,
) {
    let checkout_id = reading.association.id.clone();
    let changed = if observed {
        state
            .observed_checkouts
            .insert(checkout_id.clone(), reading.clone())
            .as_ref()
            != Some(&reading)
    } else {
        state.observed_checkouts.remove(&checkout_id).is_some()
    };
    if changed {
        state.publish_catalog_change(SessionCatalogChange::CheckoutStateChanged {
            checkout_id,
            checkout_state: observed.then_some(reading),
        });
    }
}

/// Hand every finished piece of work in `stream` to `handle`, and give the
/// whole observation up the moment shutdown is asked for: a tick already in
/// flight is never worth waiting out. Breaking says the loop must return
/// rather than go on to its next stage.
async fn drain_until_shutdown<S: futures_util::Stream>(
    stream: S,
    shutdown: &mut tokio::sync::watch::Receiver<bool>,
    mut handle: impl FnMut(S::Item),
) -> std::ops::ControlFlow<()> {
    tokio::pin!(stream);
    loop {
        tokio::select! {
            biased;
            _ = shutdown.changed() => return std::ops::ControlFlow::Break(()),
            item = stream.next() => {
                let Some(item) = item else {
                    return std::ops::ControlFlow::Continue(());
                };
                handle(item);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::restoration_tests::{persisted, restore};
    use super::*;
    use crate::storage::{PersistedSession, StorageWriter};
    use std::path::Path;

    fn worktree(root: &Path) -> CheckoutAssociation {
        let repository = RepositoryId("reference-fixture".to_owned());
        CheckoutAssociation {
            id: CheckoutId::from_root(&repository, root),
            repository,
            root: root.to_owned(),
            kind: CheckoutKind::Linked,
            recovery_revision: None,
            reclaim: None,
        }
    }

    fn standing_in(
        mut session: PersistedSession,
        checkout: Option<&CheckoutAssociation>,
    ) -> PersistedSession {
        session.summary.session.checkout = checkout.cloned();
        session.snapshot.session.checkout = checkout.cloned();
        session
    }

    /// What references `there` once `sessions` are restored, each standing
    /// where the fixture put it.
    async fn references(
        directory: &Path,
        sessions: Vec<PersistedSession>,
        there: &CheckoutAssociation,
    ) -> (CheckoutActivity, SessionStore, StorageWriter) {
        let (store, writer) = restore(directory, sessions).await;
        (store.checkout_activity(there), store, writer)
    }

    /// What a restart reads back: the pending Move on the Session's own row,
    /// with none of its history read yet. It holds the Worktree it names, and no
    /// other: the main Worktree's root contains every Managed Worktree's.
    #[tokio::test]
    async fn a_pending_move_references_exactly_the_worktree_it_is_bound_for_across_a_restart() {
        let directory = tempfile::tempdir().unwrap();
        let main = worktree(&directory.path().join("main"));
        let there = worktree(&main.root.join(MANAGED_WORKTREE_DIRECTORY).join("there"));
        let elsewhere = worktree(&directory.path().join("elsewhere"));
        let mut bound = standing_in(persisted(directory.path(), None), Some(&elsewhere));
        let pending = PendingMove {
            activity_id: ActivityId::new(),
            destination: ExecutionDirectory {
                path: there.root.join("beneath"),
            },
            checkout: Some(there.id.clone()),
        };
        bound.summary.session.pending_move = Some(pending.clone());
        bound.snapshot.session.pending_move = Some(pending);

        let (activity, store, writer) = references(directory.path(), vec![bound], &there).await;

        assert_eq!(
            (activity.affected, activity.working, activity.pending_moves),
            (1, 0, 1),
            "it stands as bound there, not as Working there"
        );
        assert!(activity.unfinished() && activity.blocks_removal());
        let containing = store.checkout_activity(&main);
        assert_eq!(containing.affected, 0, "the main Worktree is not counted");
        assert!(!containing.unfinished());
        let left = store.checkout_activity(&elsewhere);
        assert_eq!(
            (left.affected, left.working),
            (1, 0),
            "where it stands is referenced as ever"
        );
        writer.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_native_subagent_beside_its_parent_counts_as_it_always_did() {
        let directory = tempfile::tempdir().unwrap();
        let there = worktree(&directory.path().join("there"));
        let parent = standing_in(persisted(directory.path(), None), Some(&there));
        let child = standing_in(
            persisted(directory.path(), Some(parent.snapshot.session.id)),
            Some(&there),
        );

        let (activity, _store, writer) =
            references(directory.path(), vec![parent, child], &there).await;

        assert_eq!(activity.affected, 2);
        writer.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_native_subagent_whose_parent_moved_on_references_nothing_at_any_depth() {
        let directory = tempfile::tempdir().unwrap();
        let there = worktree(&directory.path().join("there"));
        let elsewhere = worktree(&directory.path().join("elsewhere"));
        for parent_stands_in in [Some(&elsewhere), None] {
            let parent = standing_in(persisted(directory.path(), None), parent_stands_in);
            let child = standing_in(
                persisted(directory.path(), Some(parent.snapshot.session.id)),
                Some(&there),
            );
            let grandchild = standing_in(
                persisted(directory.path(), Some(child.snapshot.session.id)),
                Some(&there),
            );
            let state = tempfile::tempdir().unwrap();

            let (activity, _store, writer) =
                references(state.path(), vec![parent, child, grandchild], &there).await;

            assert_eq!(activity.affected, 0, "parent in {parent_stands_in:?}");
            assert_eq!(activity.latest_updated_at, None);
            writer.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_brokered_subagent_counts_wherever_its_parent_went_and_so_does_what_rides_it() {
        let directory = tempfile::tempdir().unwrap();
        let there = worktree(&directory.path().join("there"));
        let elsewhere = worktree(&directory.path().join("elsewhere"));
        let parent = standing_in(persisted(directory.path(), None), Some(&elsewhere));
        let mut brokered = standing_in(
            persisted(directory.path(), Some(parent.snapshot.session.id)),
            Some(&there),
        );
        brokered.brokered = true;
        let riding = standing_in(
            persisted(directory.path(), Some(brokered.snapshot.session.id)),
            Some(&there),
        );

        let (activity, _store, writer) =
            references(directory.path(), vec![parent, brokered, riding], &there).await;

        assert_eq!(activity.affected, 2);
        writer.shutdown().await.unwrap();
    }

    /// Restoration keeps a child whose parent is gone, and no actor can have
    /// run it, but nothing here says where its parent stood.
    #[tokio::test]
    async fn a_native_subagent_whose_lineage_cannot_be_read_still_counts() {
        let directory = tempfile::tempdir().unwrap();
        let there = worktree(&directory.path().join("there"));
        let orphan = standing_in(
            persisted(directory.path(), Some(SessionId::new())),
            Some(&there),
        );

        let (activity, _store, writer) = references(directory.path(), vec![orphan], &there).await;

        assert_eq!(activity.affected, 1);
        writer.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_native_subagent_still_at_work_counts_wherever_its_parent_went() {
        let directory = tempfile::tempdir().unwrap();
        let there = worktree(&directory.path().join("there"));
        let elsewhere = worktree(&directory.path().join("elsewhere"));
        let parent = standing_in(persisted(directory.path(), None), Some(&elsewhere));
        let child = standing_in(
            persisted(directory.path(), Some(parent.snapshot.session.id)),
            Some(&there),
        );
        let child_id = child.snapshot.session.id;

        let (idle, store, writer) = references(directory.path(), vec![parent, child], &there).await;
        assert_eq!(idle.affected, 0);

        store
            .start_watch(
                child_id,
                crate::provider::ProviderWatchId::new("the build"),
                "the build".to_owned(),
            )
            .unwrap();
        let monitoring = store.checkout_activity(&there);
        assert_eq!((monitoring.affected, monitoring.monitoring), (1, 1));

        store.settle_watch(
            child_id,
            &crate::provider::ProviderWatchId::new("the build"),
            false,
        );
        store.begin_subagent_turn(child_id, None).unwrap();
        let working = store.checkout_activity(&there);
        assert_eq!((working.affected, working.working), (1, 1));
        writer.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn sessions_on_the_same_checkout_share_checkout_summary_arc() {
        let directory = tempfile::tempdir().unwrap();
        let there = worktree(&directory.path().join("there"));
        let first = standing_in(persisted(directory.path(), None), Some(&there));
        let second = standing_in(persisted(directory.path(), None), Some(&there));
        let first_id = first.snapshot.session.id;
        let second_id = second.snapshot.session.id;
        let (store, writer) = restore(directory.path(), vec![first, second]).await;
        let _catalog_feed = store.subscribe_catalog(Default::default());

        let reading = CheckoutSummary {
            association: there.clone(),
            availability: SourceControlAvailability::Available,
            revision: Some(crate::protocol::CheckoutRevision::Detached {
                commit: "abc1234".to_owned(),
            }),
        };
        store.record_checkout(reading.clone()).unwrap();
        let first_arc = store
            .checkout_state_arc(first_id)
            .expect("first has checkout summary");
        let second_arc = store
            .checkout_state_arc(second_id)
            .expect("second has checkout summary");
        assert!(
            std::sync::Arc::ptr_eq(&first_arc, &second_arc),
            "sessions on the same checkout share one Arc<CheckoutSummary>"
        );

        // Reclaimed checkouts also share one Arc across sessions carrying the
        // same reclaim metadata.
        let reclaim = crate::protocol::CheckoutReclaim {
            operation_id: crate::protocol::ReclaimOperationId(uuid::Uuid::new_v4()),
            phase: CheckoutReclaimPhase::Removed,
            reason: "worktree reclaimed".to_owned(),
        };
        {
            let mut state = store.state.lock().unwrap();
            for id in [first_id, second_id] {
                state
                    .sessions
                    .get_mut(&id)
                    .unwrap()
                    .snapshot
                    .session
                    .checkout = Some(CheckoutAssociation {
                    reclaim: Some(reclaim.clone()),
                    ..there.clone()
                });
            }
        }
        store.record_checkout(reading).unwrap();
        let reclaimed_first = store
            .checkout_state_arc(first_id)
            .expect("first has reclaimed checkout summary");
        let reclaimed_second = store
            .checkout_state_arc(second_id)
            .expect("second has reclaimed checkout summary");
        assert!(
            std::sync::Arc::ptr_eq(&reclaimed_first, &reclaimed_second),
            "reclaimed sessions on the same checkout share one Arc<CheckoutSummary>"
        );
        writer.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn observed_recording_does_not_allocate_zero_guarded_counter() {
        let directory = tempfile::tempdir().unwrap();
        let there = worktree(&directory.path().join("there"));
        let (store, writer) = restore(directory.path(), Vec::new()).await;
        let reading = CheckoutSummary {
            association: there.clone(),
            availability: SourceControlAvailability::Available,
            revision: None,
        };
        store
            .record_checkout_with_recovery(reading.clone(), Recording::Observed { began: 0 })
            .unwrap();
        assert!(
            !store
                .state
                .lock()
                .unwrap()
                .guarded_checkout_recordings
                .contains_key(&there.id),
            "plain observed recording must not insert a zero guarded counter"
        );
        // Once a guarded recording occurs, a stale observation with began == 0 is ignored.
        store.record_checkout(reading.clone()).unwrap();
        let first_gen = store.guarded_recordings_of(&there.id);
        assert_eq!(first_gen, 1);
        store
            .record_checkout_with_recovery(reading.clone(), Recording::Observed { began: 0 })
            .unwrap();
        assert_eq!(store.guarded_recordings_of(&there.id), first_gen);
        // Pruning the stale entry and recording a new guarded mutation assigns
        // a strictly higher monotonic generation, so an observation that began
        // at `first_gen` cannot reuse the pruned slot.
        store
            .state
            .lock()
            .unwrap()
            .prune_stale_checkout_recordings(Duration::ZERO, std::time::Instant::now());
        assert_eq!(store.guarded_recordings_of(&there.id), 0);
        store.record_checkout(reading).unwrap();
        assert!(store.guarded_recordings_of(&there.id) > first_gen);
        writer.shutdown().await.unwrap();
    }
}
