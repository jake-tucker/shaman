//! Keeping a Remote in view while a Sidekick here is owed Reports of its
//! Sessions.
//!
//! A Sidekick that sends a Prompt to, or answers a Questionnaire of, a
//! Remote's Session is owed Sidekick Reports of the work it set going, which
//! the Remote owes it nothing of (see [`crate::sessions::SessionStore`]'s
//! Remote Reports). While it is — and no longer — this Server keeps the
//! Remote in view: it follows the Remote's catalog of Sessions through the
//! Pairing, reads the Remote's listing whenever it begins following it or
//! loses its place in it, and takes up every change after. Beside its
//! catalog, it follows the tree each Session owed Reports of heads there, so
//! whatever moves in it is heard of at once; each is followed only while
//! the Remote is, under the same Pairing.
//!
//! Each tree acted in there is read afresh — its outline, which the Remote
//! gives in one moment — whenever following begins or loses its place,
//! whenever the Remote's catalog or the tree's own stream says something
//! moved in it, and, for a tree no stream of its own is followed for, each
//! poll interval; never more often than the read interval allows, what moves
//! meanwhile read with it. The same reading judges an act whose answer never
//! came back. One read failing — a tree's outline, a Turn's final Message,
//! the listing — while the catalog answers is no outage: what is owed is
//! kept, and what failed is read again each poll interval. A tree that has
//! grown past what this Server reads of a Remote at once has each Sidekick
//! owed Reports in it told so once, and a Turn settled in a Session too
//! large to read is told without its final Message. A Remote is held as not
//! answering only where its catalog stops — ends, cannot be opened, or says
//! nothing for the silence limit — and it then does not answer when asked
//! whether it answers; it is tried again after the retry interval for as
//! long as anything is owed there. A Remote that stops answering so, or
//! whose Pairing ends, while Reports are owed from it through that Pairing
//! tells each Sidekick owed them so, once. A Remote that answers and does not
//! let this Server read its Sessions is neither: what is owed there stands,
//! and nothing more is asked of it until it does (ADR-0106).

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_util::StreamExt;
use shaman_client::{Parking, RecoveryBackoff};
use tokio::{sync::Notify, task::JoinHandle};

use super::{
    OriginRefusal, SessionOperations,
    origins::{Paired, RemoteReadFailure, SESSIONS_PATH},
};
use crate::protocol::{
    PeerCapability, SESSION_CATALOG_SNAPSHOT_EVENT, SESSION_CATALOG_UPDATED_EVENT,
    SUBAGENT_TREE_SNAPSHOT_EVENT, SUBAGENT_TREE_UPDATED_EVENT, SessionCatalogChange,
    SessionCatalogRevision, SessionCatalogSnapshot, SessionCatalogUpdate, SessionId,
    SessionTreeOutline, SnapshotWithSummary, SubagentTreeChange, SubagentTreeRevision,
    SubagentTreeUpdate,
};
use crate::provider::SidekickOriginLoss;
use crate::server::RemoteFollowLimits;
use crate::sessions::{RemoteRaise, settled_report, settled_report_past_budget};

/// Where the Session API streams its catalog of Sessions.
const CATALOG_EVENTS_PATH: &str = "/v1/session-events";

/// The Remotes this Server keeps in view, by name, each with what asks more
/// of following it.
#[derive(Clone)]
pub(crate) struct RemoteFollowing {
    running: Arc<Mutex<HashMap<String, Arc<Asked>>>>,
    /// How long a Remote that does not answer waits before it is tried
    /// again.
    retry: Duration,
    /// How often a Remote kept in view looks for whether anything is still
    /// owed there, and whether its Pairing still stands as it did.
    check: Duration,
    /// How long a Remote kept in view may say nothing at all — not even the
    /// keep-alive its stream sends — before it is held as not answering.
    silence_limit: Duration,
    /// How much keeping Remotes in view takes on.
    limits: RemoteFollowLimits,
    /// How many trees of Remotes' Sessions are followed now, across every
    /// Remote.
    trees_followed: Arc<AtomicUsize>,
    /// How often, at most, the trees of a Remote owed Reports are read
    /// again, however much moves in them meanwhile.
    report_read_interval: Duration,
    /// How often a tree owed Reports that no stream of its own is followed
    /// for is read again, whether or not the Remote said anything moved.
    report_poll_interval: Duration,
    /// How long Watches of a tree owed Reports, found ended having woken no
    /// one, are waited on for the Continuation they may have woken.
    report_wake_grace: Duration,
}

impl RemoteFollowing {
    pub(crate) fn new(
        retry: Duration,
        check: Duration,
        silence_limit: Duration,
        limits: RemoteFollowLimits,
    ) -> Self {
        Self {
            running: Arc::default(),
            retry,
            check,
            silence_limit,
            limits,
            trees_followed: Arc::default(),
            report_read_interval: Duration::ZERO,
            report_poll_interval: Duration::from_secs(5),
            report_wake_grace: Duration::from_secs(60),
        }
    }

    /// Reads the trees of a Remote owed Reports no more often than once each
    /// `read`, and a tree no stream of its own is followed for once each
    /// `poll` whatever the Remote says.
    pub(crate) fn with_report_reads(mut self, read: Duration, poll: Duration) -> Self {
        self.report_read_interval = read;
        self.report_poll_interval = poll;
        self
    }
}

impl RemoteFollowing {
    /// Waits `grace` on Watches of a tree owed Reports found ended, having
    /// woken no one, before telling that they did.
    pub(crate) fn with_report_wake_grace(mut self, grace: Duration) -> Self {
        self.report_wake_grace = grace;
        self
    }
}

/// What asks more of following a Remote than taking up what it says.
#[derive(Default)]
struct Asked {
    /// Read its listing again.
    reread: Notify,
    /// Read again the Sessions owed Reports that something moved in.
    stirred: Notify,
}

/// How following a Remote ended.
enum Followed {
    /// Nothing is owed there any more.
    NothingOwed,
    /// Its catalog stopped, or could not be opened: it did not answer, or
    /// stopped answering — where it does not answer when asked after.
    Silent,
    /// Its catalog stopped, or could not be opened, though it answers when
    /// asked after: followed afresh after the retry interval.
    Faltered,
    /// It answers, and does not let this Server read its Sessions, for want of
    /// the Capability it named.
    Forbidden(Option<PeerCapability>),
    /// Its Pairing has ended.
    Unpaired,
    /// Its name was paired anew, to another key, while it was followed, so
    /// nothing it said under the Pairing before is its to say any more.
    Repaired,
    /// The very same Pairing was renamed to another name, so a watch under the
    /// new name takes over without losing Reports or cached readings.
    Renamed,
}

/// How following the tree a Remote's Session heads there ended.
#[derive(Debug, PartialEq)]
enum TreeFollowed {
    /// It lost its place among the changes, so it is read afresh at once.
    Behind,
    /// The Remote did not say it, or stopped saying it.
    Silent,
}

/// The trees of a Remote's Sessions followed while the Remote is, each by
/// the Session heading it there.
#[derive(Default)]
struct TreeFollows {
    running: HashMap<SessionId, JoinHandle<()>>,
}

/// One of the trees of Remotes' Sessions this Server follows at once, given
/// back as the following of it ends, however it ends.
struct TreeSlot(Arc<AtomicUsize>);

impl TreeSlot {
    /// A slot among the `limit` this Server follows at once, counted by
    /// `followed`, where one is free.
    fn take(followed: &Arc<AtomicUsize>, limit: usize) -> Option<Self> {
        followed
            .try_update(Ordering::AcqRel, Ordering::Acquire, |taken| {
                (taken < limit).then_some(taken + 1)
            })
            .ok()
            .map(|_| Self(followed.clone()))
    }
}

impl Drop for TreeSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl From<OriginRefusal> for Followed {
    fn from(refusal: OriginRefusal) -> Self {
        match refusal {
            OriginRefusal::UnknownRemote(_) => Self::Unpaired,
            OriginRefusal::Silent(silent) if silent.is_repaired() => Self::Repaired,
            OriginRefusal::Silent(silent) => silent
                .forbidden()
                .map_or(Self::Silent, |refusal| Self::Forbidden(refusal.required)),
        }
    }
}

impl SessionOperations {
    /// Keeps the Remote `remote` in view where a Sidekick is owed Reports
    /// there, reading its listing again where `reread` — a Session newly
    /// acted on there must be read before it can be followed for what is
    /// owed of it.
    pub(super) fn keep_remote_in_view(&self, remote: &str, reread: bool) {
        let mut running = self
            .remote_following
            .running
            .lock()
            .expect("Remote following lock is not poisoned");
        if let Some(asked) = running.get(remote) {
            if reread {
                asked.reread.notify_one();
            }
            return;
        }
        if !self.sessions.is_owed_at_remote(remote) {
            return;
        }
        let asked = Arc::new(Asked::default());
        running.insert(remote.to_owned(), asked.clone());
        tokio::spawn(self.clone().keep_in_view(remote.to_owned(), asked));
    }

    /// Wakes any old following of `from` so it exits cleanly and keeps `to` in
    /// view where anything is owed there, after `SessionStore::rename_remote`
    /// has already re-keyed the Server's per-Remote state.
    pub(crate) fn finish_rename_remote(&self, from: &str, to: &str) {
        if let Some(old) = self
            .remote_following
            .running
            .lock()
            .expect("Remote following lock is not poisoned")
            .get(from)
            .cloned()
        {
            old.reread.notify_one();
        }
        self.keep_remote_in_view(to, true);
    }

    /// Follows the Remote `remote` for as long as a Sidekick is owed Reports
    /// there, trying it again after the retry interval while it does not
    /// answer. A Remote that stops answering, or is paired no longer, tells
    /// each Sidekick owed Reports there so, once, and owes them nothing more.
    async fn keep_in_view(self, remote: String, asked: Arc<Asked>) {
        let mut last_paired = None;
        let mut parking = Parking::default();
        let retry_initial = self.remote_following.retry;
        let retry_max = retry_initial
            .saturating_mul(16)
            .min(std::time::Duration::from_secs(30))
            .max(retry_initial);
        let mut backoff = RecoveryBackoff::new(retry_initial, retry_max);
        loop {
            // Only what was owed through the Pairing that was followed — or,
            // where none stood, through any made before it was looked for —
            // is lost with it: what was owed through a Pairing made anew by
            // the name meanwhile, even to the same key, is the next
            // following's.
            let (followed, ended) = self.follow(&remote, &asked, &mut last_paired).await;
            if !matches!(followed, Followed::Forbidden(_)) {
                parking.allowed();
            }
            match followed {
                // What it said under its old Pairing goes with that Pairing;
                // where the name is paired anew, it is followed afresh under
                // the new one.
                Followed::Unpaired | Followed::Repaired => {
                    backoff.reset();
                    self.sessions
                        .remote_reports_lost(&remote, ended, SidekickOriginLoss::Unpaired);
                    self.sessions.forget_remote_reading(&remote);
                    if self.let_go_unless_owed(&remote) {
                        return;
                    }
                }
                Followed::Silent => {
                    self.sessions.remote_silent(&remote);
                    self.sessions.remote_reports_lost(
                        &remote,
                        ended,
                        SidekickOriginLoss::StoppedAnswering,
                    );
                    if self.let_go_unless_owed(&remote) {
                        return;
                    }
                    let delay = backoff.next();
                    let bypassed = tokio::select! {
                        biased;
                        () = asked.reread.notified() => true,
                        () = tokio::time::sleep(delay) => false,
                    };
                    if bypassed {
                        backoff.reset();
                    }
                }
                Followed::Faltered => {
                    if self.let_go_unless_owed(&remote) {
                        return;
                    }
                    let delay = backoff.next();
                    let bypassed = tokio::select! {
                        biased;
                        () = asked.reread.notified() => true,
                        () = tokio::time::sleep(delay) => false,
                    };
                    if bypassed {
                        backoff.reset();
                    }
                }
                // Nothing is asked of it until it says this Server may, and
                // nothing it is owed is lost meanwhile: the moment it does,
                // what moved there is read.
                Followed::Forbidden(wanted) => {
                    if self.let_go_unless_owed(&remote) {
                        return;
                    }
                    let Some(paired) = last_paired.clone() else {
                        continue;
                    };
                    tokio::select! {
                        () = parking.wait(self.remotes.allowed_again(&remote, wanted), &mut backoff) => {}
                        _ = self.stopping(&paired) => {}
                    }
                }
                Followed::NothingOwed => {
                    if self.let_go_unless_owed(&remote) {
                        return;
                    }
                }
                // The Pairing still stands under a new name: release the old
                // following without touching Reports or readings.
                Followed::Renamed => {
                    if self.let_go_if_renamed(&remote) {
                        return;
                    }
                }
            }
        }
    }

    /// Lets go of the Remote `remote` unless something is owed there, and a
    /// Pairing stands by its name — whichever one, so a name paired anew while
    /// the following of the one before ended goes on being followed under the
    /// new one — answering whether it did. Decided under the same lock a
    /// Sidekick's new act takes, so interest arriving now is never lost: it
    /// either finds the following still running, and has it read afresh, or
    /// finds none, and begins one.
    fn let_go_unless_owed(&self, remote: &str) -> bool {
        let mut running = self
            .remote_following
            .running
            .lock()
            .expect("Remote following lock is not poisoned");
        if self.remotes.pairing(remote).is_ok() && self.sessions.is_owed_at_remote(remote) {
            return false;
        }
        running.remove(remote);
        self.sessions.forget_remote_reading(remote);
        true
    }

    /// Releases the old name's following after a rename without clearing
    /// what was read of it or what is owed there (which belong to the renamed
    /// Remote), unless a new Pairing under `remote` is already followed.
    fn let_go_if_renamed(&self, remote: &str) -> bool {
        let mut running = self
            .remote_following
            .running
            .lock()
            .expect("Remote following lock is not poisoned");
        if self.remotes.pairing(remote).is_ok() && self.sessions.is_owed_at_remote(remote) {
            return false;
        }
        running.remove(remote);
        true
    }

    /// Why following the Remote `paired` should stop now, where it should:
    /// nothing is owed there, or its Pairing does not stand as it did when
    /// following began.
    fn ought_to_stop(&self, paired: &Paired) -> Option<Followed> {
        if !self.sessions.is_owed_at_remote(&paired.remote.name) {
            return Some(Followed::NothingOwed);
        }
        match self.remotes.still_paired_by(paired) {
            Ok(()) => None,
            Err(OriginRefusal::UnknownRemote(_)) if self.remotes.renamed_from(paired) => {
                Some(Followed::Renamed)
            }
            Err(refusal) => Some(Followed::from(refusal)),
        }
    }

    /// Resolves once following the Remote `paired` should stop, looking each
    /// check interval and at every change to the Remotes paired, answering
    /// why.
    async fn stopping(&self, paired: &Paired) -> Followed {
        let mut check = tokio::time::interval(self.remote_following.check);
        check.reset();
        let mut pairings = self.remotes.pairing_changes();
        loop {
            tokio::select! {
                _ = check.tick() => {}
                _ = pairings.changed() => {}
            }
            if let Some(stop) = self.ought_to_stop(paired) {
                return stop;
            }
        }
    }

    /// Follows the Remote `remote`'s catalog of Sessions under the Pairing
    /// standing as it begins, reading its listing when it begins, when asked,
    /// and whenever it loses its place in the catalog or the Remote says what
    /// it holds is to be read again — until nothing is owed there, its Pairing
    /// changes, or it stops answering, or says nothing at all for the silence
    /// limit. Opening the catalog gives way as soon as following should stop.
    /// The trees its Sessions head there are followed beside it, and let go of
    /// with it.
    ///
    /// Everything following does — opening the catalog, reading the listing
    /// again, reading what is owed — gives way the moment following should
    /// stop, so nothing of it outlives the Pairing it began under.
    ///
    /// Answers how it ended, and the generation of the Pairing it followed —
    /// or, where none stood by that name, of the last made before it was looked
    /// for — every Pairing by the name up to which has ended.
    async fn follow(
        &self,
        remote: &str,
        asked: &Arc<Asked>,
        last_paired: &mut Option<Paired>,
    ) -> (Followed, u64) {
        let made = self.remotes.pairings_made();
        let paired = match self.remotes.pairing(remote) {
            Ok(paired) => {
                *last_paired = Some(paired.clone());
                paired
            }
            Err(OriginRefusal::UnknownRemote(_))
                if last_paired
                    .as_ref()
                    .is_some_and(|prior| self.remotes.renamed_from(prior)) =>
            {
                return (Followed::Renamed, made);
            }
            Err(OriginRefusal::UnknownRemote(_)) if !self.sessions.is_owed_at_remote(remote) => {
                return (Followed::NothingOwed, made);
            }
            Err(refusal) => return (refusal.into(), made),
        };
        let mut trees = TreeFollows::default();
        let followed = tokio::select! {
            followed = self.follow_with(&paired, asked, &mut trees) => followed,
            stop = self.stopping(&paired) => stop,
        };
        for (_, following) in trees.running.drain() {
            following.abort();
            let _ = following.await;
        }
        // Its catalog stopping is not enough to hold it as not answering:
        // only where it then does not answer when asked after is it so held.
        let followed = match followed {
            Followed::Silent => match self.remotes.answers(remote).await {
                Ok(_) => Followed::Faltered,
                Err(refusal) => refusal.into(),
            },
            followed => followed,
        };
        let followed = match followed {
            Followed::Unpaired if self.remotes.renamed_from(&paired) => Followed::Renamed,
            followed => followed,
        };
        (followed, paired.generation)
    }

    /// [`Self::follow`] under the Pairing `paired`, following the trees its
    /// Sessions head there in `trees`.
    async fn follow_with(
        &self,
        paired: &Paired,
        asked: &Arc<Asked>,
        trees: &mut TreeFollows,
    ) -> Followed {
        let remote = paired.remote.name.as_str();
        let opening = async {
            let mut events = self
                .remotes
                .events(
                    remote,
                    CATALOG_EVENTS_PATH,
                    self.remote_following.silence_limit,
                )
                .await?;
            let opened = tokio::time::timeout(self.remotes.timeout(), events.next()).await;
            let Ok(Some(Ok(opened))) = opened else {
                return Ok(None);
            };
            let revision = (opened.event == SESSION_CATALOG_SNAPSHOT_EVENT)
                .then(|| serde_json::from_str::<SessionCatalogSnapshot>(&opened.data).ok())
                .flatten()
                .map(|snapshot| snapshot.revision);
            Ok::<_, OriginRefusal>(revision.map(|revision| (events, revision)))
        };
        let (mut events, mut revision) = match opening.await {
            Ok(Some(opened)) => opened,
            Ok(None) => return Followed::Silent,
            Err(refusal) => return refusal.into(),
        };
        if let Some(stop) = self.ought_to_stop(paired) {
            return stop;
        }
        // A listing that could not be read is read again each poll interval.
        let mut reread_due = false;
        if let Err(refusal) = self.read_remote(remote).await {
            if let Some(ended) = ended_by(refusal) {
                return ended;
            }
            reread_due = true;
        }
        if let Err(refusal) = self.follow_owed_reports(paired, true).await {
            return refusal.into();
        }
        // Every outline is read through one gate, no more often than the
        // read interval allows.
        let mut check = tokio::time::interval(self.remote_following.check);
        check.reset();
        let mut poll = tokio::time::interval(self.remote_following.report_poll_interval);
        poll.reset();
        let mut pairings = self.remotes.pairing_changes();
        let mut last_read = tokio::time::Instant::now();
        loop {
            // Nothing more owed there lets it go at once.
            if let Some(stop) = self.ought_to_stop(paired) {
                return stop;
            }
            self.follow_remote_trees(paired, trees, asked).await;
            tokio::select! {
                _ = pairings.changed() => {
                    if let Some(stop) = self.ought_to_stop(paired) {
                        return stop;
                    }
                }
                event = events.next() => {
                    let Some(Ok(event)) = event else {
                        return Followed::Silent;
                    };
                    // Nothing a Pairing no longer standing said is taken up.
                    if let Some(stop) = self.ought_to_stop(paired) {
                        return stop;
                    }
                    if event.event != SESSION_CATALOG_UPDATED_EVENT {
                        continue;
                    }
                    let Some(step) = catalog_step(&event.data, revision) else {
                        return Followed::Silent;
                    };
                    revision = step.update.revision;
                    let update = step.update;
                    if step.reread {
                        if let Err(refusal) = self.read_remote(remote).await {
                            if let Some(ended) = ended_by(refusal) {
                                return ended;
                            }
                            reread_due = true;
                        }
                        // Every tree owed Reports is read again too, with what
                        // else moves meanwhile.
                        self.sessions.stir_all_remote_reports(remote);
                        asked.stirred.notify_one();
                    } else {
                        // What moved is read for what is owed in it with what
                        // else moves meanwhile, no more often than the read
                        // interval allows.
                        if stirring(&update.change)
                            .is_some_and(|head| self.sessions.stir_remote_reports(remote, head))
                        {
                            asked.stirred.notify_one();
                        }
                        self.sessions.remote_changed(remote, update.change);
                    }
                }
                () = asked.reread.notified() => {
                    if let Err(refusal) = self.read_remote(remote).await {
                        if let Some(ended) = ended_by(refusal) {
                            return ended;
                        }
                        reread_due = true;
                    }
                    self.sessions.stir_all_remote_reports(remote);
                    asked.stirred.notify_one();
                }
                () = asked.stirred.notified() => {
                    tokio::time::sleep_until(last_read + self.remote_following.report_read_interval)
                        .await;
                    if let Err(refusal) = self.follow_owed_reports(paired, false).await {
                        return refusal.into();
                    }
                    last_read = tokio::time::Instant::now();
                }
                // A tree owed Reports that no stream of its own is followed
                // for is read all the same, so it is never left unheard; and
                // what failed to be read is read again.
                _ = poll.tick() => {
                    let unfollowed = self
                        .sessions
                        .remote_trees_wanted(remote)
                        .into_iter()
                        .filter(|head| !trees.running.contains_key(head))
                        .filter(|head| self.sessions.stir_remote_reports(remote, *head))
                        .count();
                    if self.sessions.stir_unread_remote_reports(remote) || unfollowed > 0 {
                        asked.stirred.notify_one();
                    }
                    if std::mem::take(&mut reread_due) {
                        asked.reread.notify_one();
                    }
                }
                _ = check.tick() => {
                    if let Some(stop) = self.ought_to_stop(paired) {
                        return stop;
                    }
                }
            }
        }
    }

    /// Follows the tree each Session of the Remote `paired` that heads what a
    /// Sidekick is owed Reports of there heads there, where it is not followed
    /// yet — or following it ended — within the trees followed of one
    /// Remote, and of every Remote at once; and lets go of each no longer
    /// wanted.
    async fn follow_remote_trees(
        &self,
        paired: &Paired,
        trees: &mut TreeFollows,
        asked: &Arc<Asked>,
    ) {
        let remote = paired.remote.name.as_str();
        let wanted = self.sessions.remote_trees_wanted(remote);
        let unwanted = trees
            .running
            .keys()
            .filter(|session_id| !wanted.contains(session_id))
            .copied()
            .collect::<Vec<_>>();
        for session_id in unwanted {
            if let Some(following) = trees.running.remove(&session_id) {
                following.abort();
                let _ = following.await;
            }
        }
        trees
            .running
            .retain(|_, following| !following.is_finished());
        let mut wanted = wanted.into_iter().collect::<Vec<_>>();
        wanted.sort_by_key(|session_id| session_id.as_uuid());
        for session_id in wanted {
            if trees.running.contains_key(&session_id) {
                continue;
            }
            // Those past the slots are read each poll interval instead.
            let Some(slot) = self.tree_slot(trees) else {
                continue;
            };
            trees.running.insert(
                session_id,
                tokio::spawn(self.clone().follow_remote_tree(
                    paired.clone(),
                    session_id,
                    asked.clone(),
                    slot,
                )),
            );
        }
    }

    /// A slot among the trees followed of the Remote `trees` follows, and
    /// among those of every Remote, where one is free.
    fn tree_slot(&self, trees: &TreeFollows) -> Option<TreeSlot> {
        (trees.running.len() < self.remote_following.limits.trees_per_remote)
            .then(|| {
                TreeSlot::take(
                    &self.remote_following.trees_followed,
                    self.remote_following.limits.trees_overall,
                )
            })
            .flatten()
    }

    /// Follows the tree the Session `session_id` of the Remote `remote`
    /// heads there until it is let go of or the Remote says it is deleted:
    /// read afresh at once whenever it loses its place among the changes,
    /// and — forgotten — tried again after the retry interval while the
    /// Remote does not say it. Whatever moves in it has what is owed there
    /// read again, through `asked`.
    async fn follow_remote_tree(
        self,
        paired: Paired,
        session_id: SessionId,
        asked: Arc<Asked>,
        _slot: TreeSlot,
    ) {
        let path = format!("/v1/sessions/{session_id}/subagent-tree");
        loop {
            match self
                .follow_remote_tree_once(&paired, session_id, &path, &asked)
                .await
            {
                Some(TreeFollowed::Behind) => continue,
                Some(TreeFollowed::Silent) => {
                    tokio::time::sleep(self.remote_following.retry).await;
                }
                None => return,
            }
        }
    }

    /// Reads the tree the Session `session_id` of the Remote `remote` heads
    /// there, through `path`, and each change to it after, having what is
    /// owed there read again at each, answering how that ended — `None`
    /// where the Remote said it is deleted, with all beneath it.
    async fn follow_remote_tree_once(
        &self,
        paired: &Paired,
        session_id: SessionId,
        path: &str,
        asked: &Asked,
    ) -> Option<TreeFollowed> {
        let remote = paired.remote.name.as_str();
        let Ok(mut events) = self
            .remotes
            .events(remote, path, self.remote_following.silence_limit)
            .await
        else {
            return Some(TreeFollowed::Silent);
        };
        let mut revision = None;
        while let Some(Ok(event)) = events.next().await {
            // Nothing a Pairing no longer standing said is taken up.
            if self.remotes.still_paired_by(paired).is_err() {
                return None;
            }
            if event.event == SUBAGENT_TREE_SNAPSHOT_EVENT {
                let Ok(tree) = serde_json::from_str::<TreeRead>(&event.data) else {
                    return Some(TreeFollowed::Silent);
                };
                revision = Some(tree.revision);
            } else if event.event == SUBAGENT_TREE_UPDATED_EVENT {
                revision = match tree_step(&event.data, revision) {
                    Ok(next) => Some(next),
                    Err(followed) => return followed,
                };
            } else {
                continue;
            }
            if self.sessions.stir_remote_reports(remote, session_id) {
                asked.stirred.notify_one();
            }
        }
        Some(TreeFollowed::Silent)
    }

    /// Reads afresh the outline of each tree of the Remote `paired` a
    /// Sidekick is owed Reports of — every one, where `all`, and otherwise
    /// those something moved in — takes up what each says, and tells each
    /// Sidekick what it finds owed: a Turn's settling once the Session it
    /// settled in is read for what its Agent wrote. A tree the Remote does
    /// not hold, or cannot read, has nothing more to follow. One whose read
    /// failed is no outage: what is owed in it is kept, and it is read again
    /// each poll interval — and where it has grown past what this Server
    /// reads of a Remote at once, each Sidekick owed Reports in it is told
    /// so, once. A Turn's settling in a Session too large to read is told
    /// without its final Message; one whose Session failed to be read is
    /// told once a later read of its tree reads it. Refused only where the
    /// Pairing it was read through no longer stands.
    pub(super) async fn follow_owed_reports(
        &self,
        paired: &Paired,
        all: bool,
    ) -> Result<(), OriginRefusal> {
        let remote = paired.remote.name.as_str();
        let pairing = paired.pairing();
        let Some(own) = self.remotes.own_fingerprint() else {
            return Ok(());
        };
        let reading = self.sessions.remote_reports_to_read(remote, all);
        for read_by in reading.trees {
            let outline = self
                .remotes
                .get::<SessionTreeOutline>(remote, &format!("{SESSIONS_PATH}/{read_by}/outline"))
                .await;
            // Nothing a Pairing no longer standing said is taken up.
            self.remotes.still_paired_by(paired)?;
            let outline = match outline {
                Ok(outline) => outline,
                Err(RemoteReadFailure::SessionNotFound | RemoteReadFailure::SessionUnreadable) => {
                    self.sessions
                        .let_go_of_remote_reports(remote, read_by, reading.covered);
                    continue;
                }
                Err(RemoteReadFailure::Origin(refusal)) => {
                    self.sessions.remote_tree_unread(
                        remote,
                        &pairing,
                        read_by,
                        refusal.is_past_budget(),
                    );
                    continue;
                }
            };
            let following = self.sessions.follow_remote_outline(
                remote,
                &pairing,
                &own,
                reading.covered,
                read_by,
                &outline,
                self.remote_following.report_wake_grace,
            );
            let mut told = Vec::new();
            let mut withheld = false;
            for raise in following.raises {
                match raise {
                    RemoteRaise::Report {
                        sidekick,
                        report,
                        told: owed,
                    } => told.push((sidekick, report, owed)),
                    RemoteRaise::Settled {
                        sidekick,
                        session_id,
                        turn_id,
                        subject,
                        watches,
                        subagents_work_on,
                        owed,
                    } => {
                        // What its Agent wrote is read from the Session
                        // itself, as a Sidekick's reading of it is.
                        let read = self
                            .remotes
                            .get::<SnapshotWithSummary>(
                                remote,
                                &format!("{SESSIONS_PATH}/{session_id}/with-summary"),
                            )
                            .await;
                        self.remotes.still_paired_by(paired)?;
                        let report = match read {
                            Ok(read) => read
                                .snapshot
                                .turns
                                .iter()
                                .find(|turn| turn.id == turn_id)
                                .and_then(|turn| {
                                    settled_report(
                                        subject,
                                        &read.snapshot,
                                        turn,
                                        watches,
                                        subagents_work_on,
                                    )
                                }),
                            // Gone meanwhile: nothing is left to tell of it.
                            Err(
                                RemoteReadFailure::SessionNotFound
                                | RemoteReadFailure::SessionUnreadable,
                            ) => continue,
                            // Too large to read, it is told as the outline
                            // gives it, without its final Message.
                            Err(RemoteReadFailure::Origin(refusal)) if refusal.is_past_budget() => {
                                outline
                                    .sessions
                                    .iter()
                                    .find(|snapshot| snapshot.session.id == session_id)
                                    .and_then(|snapshot| {
                                        let turn = snapshot
                                            .turns
                                            .iter()
                                            .find(|turn| turn.id == turn_id)?;
                                        settled_report_past_budget(
                                            subject,
                                            snapshot,
                                            turn,
                                            watches,
                                            subagents_work_on,
                                        )
                                    })
                            }
                            // Not read now, it is told once it is.
                            Err(RemoteReadFailure::Origin(_)) => {
                                withheld = true;
                                continue;
                            }
                        };
                        if let Some(report) = report {
                            told.push((sidekick, report, vec![owed]));
                        }
                    }
                }
            }
            // Nothing is let go of while something found owed waits on a
            // read: the tree is read again, and finds it again.
            let spent = if withheld {
                self.sessions
                    .remote_tree_unread(remote, &pairing, read_by, false);
                Vec::new()
            } else {
                following.spent
            };
            self.sessions
                .tell_remote_reports(remote, &pairing, following.tree, told, &spent);
        }
        Ok(())
    }

    /// Reads what the Remote `remote` holds now, for the Sessions owed there.
    async fn read_remote(&self, remote: &str) -> Result<(), OriginRefusal> {
        let pairing = self.pairing_of(remote);
        let listed = self.remotes.sessions_of(remote).await?;
        self.sessions.remote_read(remote, &pairing, listed);
        Ok(())
    }
}

/// What following a Remote asks of a read of it that failed for `refusal`:
/// to end, where the Pairing it was read through no longer stands — and
/// otherwise nothing, one read failing while the catalog answers being no
/// evidence the Remote stopped answering.
fn ended_by(refusal: OriginRefusal) -> Option<Followed> {
    match Followed::from(refusal) {
        Followed::Silent => None,
        // Refused its listing, it is refused its catalog too, which says so.
        ended => Some(ended),
    }
}

/// The Session whose work `change`, a Remote's catalog said, may have moved
/// on — a Turn begun or settled, an Intervention asked or settled, its work
/// beneath it working or not — where it says of one.
/// What following a Remote's catalog does with one update, `data`, its last
/// revision `revision`.
#[derive(Debug, PartialEq)]
struct CatalogStep {
    update: SessionCatalogUpdate,
    /// Whether the listing is read again, rather than the change taken in
    /// place.
    reread: bool,
}

/// The step `data` asks of following a Remote's catalog after `revision`,
/// or `None` where it does not read, which ends the following. A change of
/// a kind this build does not know, from a newer Remote, is taken in place
/// as moving nothing, and the following carries on (ADR-0078).
fn catalog_step(data: &str, revision: SessionCatalogRevision) -> Option<CatalogStep> {
    let update = serde_json::from_str::<SessionCatalogUpdate>(data).ok()?;
    // A Session begun there may be one a Sidekick here is about to name, a
    // change missed leaves the reading behind, and the Remote may say what it
    // holds is to be read again, so each reads the listing again.
    let reread = !update.revision.immediately_follows(revision)
        || matches!(
            update.change,
            SessionCatalogChange::Created { .. } | SessionCatalogChange::Invalidated { .. }
        );
    Some(CatalogStep { update, reread })
}

/// What following a Remote's tree reads of its snapshot: only where it
/// stands, since what moved in it is read from its outline.
#[derive(serde::Deserialize)]
struct TreeRead {
    revision: SubagentTreeRevision,
}

/// The revision the change `data` carries moves following a Remote's tree
/// after `revision` on to, or how the following ends, as
/// [`SessionOperations::follow_remote_tree_once`] answers: a change it cannot
/// read leaves the tree unread, one out of sequence leaves it behind, and its
/// deletion ends it. A change of a kind this build does
/// not know, from a newer Remote, is taken up as moving nothing, and the
/// following carries on (ADR-0078).
fn tree_step(
    data: &str,
    revision: Option<SubagentTreeRevision>,
) -> Result<SubagentTreeRevision, Option<TreeFollowed>> {
    let Ok(update) = serde_json::from_str::<SubagentTreeUpdate>(data) else {
        return Err(Some(TreeFollowed::Silent));
    };
    // A change missed leaves the reading behind.
    if !revision.is_some_and(|revision| update.revision.immediately_follows(revision)) {
        return Err(Some(TreeFollowed::Behind));
    }
    if update.change == SubagentTreeChange::TreeDeleted {
        return Err(None);
    }
    Ok(update.revision)
}

fn stirring(change: &SessionCatalogChange) -> Option<SessionId> {
    match change {
        SessionCatalogChange::WorkingChanged { session_id, .. }
        | SessionCatalogChange::MonitoringChanged { session_id, .. }
        | SessionCatalogChange::StandingInputsChanged { session_id, .. }
        | SessionCatalogChange::UsageChanged { session_id, .. } => Some(*session_id),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn following_a_remotes_catalog_carries_on_past_a_change_this_build_does_not_know() {
        let unknown = serde_json::json!({
            "revision": 4,
            "change": { "type": "session_mood_changed", "session_id": SessionId::new() },
        })
        .to_string();

        let step = catalog_step(&unknown, SessionCatalogRevision(3))
            .expect("a newer Remote's change does not end the following");

        assert_eq!(
            step,
            CatalogStep {
                update: SessionCatalogUpdate {
                    revision: SessionCatalogRevision(4),
                    change: SessionCatalogChange::Unknown,
                },
                reread: false,
            },
            "it is taken in place, its revision counted"
        );
        assert_eq!(stirring(&step.update.change), None, "it stirs nothing");
        assert!(
            catalog_step("not json at all", SessionCatalogRevision(3)).is_none(),
            "what does not read at all still ends it"
        );
    }

    #[test]
    fn following_a_remotes_tree_carries_on_past_a_change_this_build_does_not_know() {
        let update = |revision: u64, change: serde_json::Value| {
            serde_json::json!({ "revision": revision, "change": change }).to_string()
        };

        let step = tree_step(
            &update(5, serde_json::json!({ "type": "subagent_mood_changed" })),
            Some(SubagentTreeRevision(4)),
        );

        assert_eq!(
            step,
            Ok(SubagentTreeRevision(5)),
            "it is taken up, its revision counted, and the following goes on"
        );
        assert_eq!(
            tree_step(
                &update(6, serde_json::json!({ "type": "tree_deleted" })),
                Some(SubagentTreeRevision(5)),
            ),
            Err(None),
            "the change after it follows in sequence"
        );
        assert_eq!(
            tree_step("not json at all", Some(SubagentTreeRevision(5))),
            Err(Some(TreeFollowed::Silent))
        );
    }

    #[test]
    fn no_more_trees_are_followed_at_once_than_there_are_slots() {
        let followed = Arc::new(AtomicUsize::new(0));
        let first = TreeSlot::take(&followed, 2).expect("a slot is free");
        let second = TreeSlot::take(&followed, 2).expect("so is another");
        assert!(TreeSlot::take(&followed, 2).is_none(), "but no third");
        drop(first);
        let third = TreeSlot::take(&followed, 2).expect("one given back is free again");
        drop((second, third));
        assert_eq!(followed.load(Ordering::Acquire), 0, "every slot given back");
    }
}
