//! What a Server says, as the model takes it: the lifecycle of the Client's
//! own Server, and what an Origin's catalog says of itself and of the open
//! Session. The share of a catalog event for the Sidebar's listing is the
//! Client's Sidebar's to take, through the listing's own acts.

use std::{collections::HashSet, time::Instant};

use shaman_protocol::{Outlook, RemoteStatus, SessionReference, SessionStatus};

use super::ClientModel;
use crate::{
    connection::Lifecycle,
    draft::DraftKey,
    entrance::{Applied, ClientTransition, Ending},
    events::ManagedEvent,
    remotes::RemoteLeftReason,
    session::AttachFailure,
    sidebar::SidebarListingScope,
    submission::{ClaimState, RemoteRetryAsk},
};

/// The words the composer line says where the open Session is one the Server
/// now answering does not hold, the Server it was read from having gone.
const NOT_HELD: &str = "Session ended because the server now running does not hold it";

impl ClientModel {
    /// Notes that this Client asked for a new instance of its own Server, as
    /// a start after a Manual stop or a Restart asks: the next to answer is
    /// that instance, and its answering raises no Notice that the Server
    /// restarted ([`Lifecycle::Replaced`]). It stays the Client's own
    /// Server's answer in all else, the open Session read afresh from it as
    /// from any other.
    pub fn note_new_instance_asked(&mut self) {
        self.connection.note_new_instance_asked();
    }

    /// Notes that the new instance this Client asked for will not answer, as
    /// a start that launched one and then failed says: the next to answer,
    /// started by anyone, is no instance this Client asked for.
    pub fn forget_new_instance_asked(&mut self) {
        self.connection.forget_new_instance_asked();
    }

    /// How many Sessions on `origin` currently have a working Turn.
    pub fn working_sessions_on(&self, origin: &Outlook) -> usize {
        let mut working = self.sidebar.listing().working_session_ids(origin);
        if let Some(reference) = self.open.reference()
            && &reference.origin == origin
            && let Some(snapshot) = self.open.snapshot()
        {
            if snapshot.working_since().is_some()
                || snapshot.session.status == SessionStatus::Active
            {
                working.insert(reference.session_id);
            } else {
                working.remove(&reference.session_id);
            }
        }
        if &self.outlook == origin
            && let Some(provisional) = self.provisional()
            && matches!(provisional.state(), ClaimState::Claimed { .. })
        {
            working.insert(provisional.session_id());
        }
        working.len()
    }

    /// How many Sessions on this machine's own Server (`Outlook::Local`)
    /// currently have a working Turn that a Restart would interrupt, whatever
    /// the Outlook is turned to. Sessions working on paired Remotes are never
    /// counted.
    pub fn local_working_sessions(&self) -> usize {
        self.working_sessions_on(&Outlook::Local)
    }

    /// Takes an event of the Client's own Server's lifecycle stream.
    pub(crate) fn take_lifecycle_event(&mut self, event: &ManagedEvent, now: Instant) -> Applied {
        if let ManagedEvent::Relays(listing) = event
            && self
                .connection()
                .identity()
                .is_some_and(|run| run.instance_id != listing.instance)
        {
            return Applied::default();
        }
        match event {
            ManagedEvent::PairBack(offers) => self.observe_review_offers(offers),
            ManagedEvent::OwnFingerprint(pin)
                if self.remotes().own_fingerprint() != Some(pin.as_str()) =>
            {
                self.invalidate_review()
            }
            _ => {}
        }
        if let ManagedEvent::Relays(list) = event {
            self.discovery.observe(list);
        }
        let previous_run = self.access_reading.run;
        if self.access_reading.hear(event) {
            self.reset_pairing();
            self.identity_step = Default::default();
            self.close_invite();
            self.remotes.forget_own_fingerprint();
            self.peers_heard = false;
            self.identity_standing = None;
            self.last_identity = None;
            self.replacement_review = None;
            self.replacement_request = None;
            self.invite_sources = Default::default();
            self.invite_udp = Default::default();
            self.invite_choices = None;
            self.issuance.detach(previous_run, event);
            self.serving_listener = Default::default();
        }
        if let ManagedEvent::InviteStanding(standing) = event {
            self.issuance.observe(standing);
        }
        // The Remotes are the Client's own Server's to say, whichever
        // Outlook is turned to, and what they changed is the Client's to
        // carry out.
        if let ManagedEvent::Remotes(remotes) = event {
            self.observe_review(remotes);
            return self.hear_remotes(remotes.clone(), now);
        }
        // Its Peers are the Client's own Server's too, and change nothing here
        // but what is listed of them.
        if let ManagedEvent::Peers(peers) = event {
            self.peers.clone_from(peers);
            self.peers_heard = true;
            return Applied::default();
        }
        if let ManagedEvent::OwnFingerprint(fingerprint) = event {
            self.know_own_fingerprint(fingerprint.clone());
            return Applied::default();
        }
        self.sidebar.note_working_event(&Outlook::Local, event);
        self.take_departure(&Outlook::Local, event);
        self.take_server_loss(&Outlook::Local, event);
        // The stream belongs to the local Server; a Remote Outlook keeps only
        // what the Sidebar lists of it and what Notifications track of its
        // whole catalog.
        let mut news = if self.outlook != Outlook::Local
            && (event.moves_the_session_catalog()
                || matches!(event, ManagedEvent::SkillCatalogUpdated(_)))
        {
            Applied::default()
        } else {
            self.take_news(&Outlook::Local, event)
        };
        let open_route = self.open.route().cloned();
        let setting = self.settings.notifications.events;
        news.notifications
            .extend(self.notifications_mut().take_origin_event(
                &Outlook::Local,
                event,
                open_route.as_ref(),
                setting,
                now,
            ));
        news
    }

    /// Takes an event of `origin`'s catalog stream.
    pub(crate) fn take_catalog_event(
        &mut self,
        origin: &Outlook,
        event: &ManagedEvent,
        now: Instant,
    ) -> Applied {
        let mut notifications = Vec::new();
        match event {
            // A change passed over is the Origin's own news, whichever Outlook
            // the reader is turned toward.
            ManagedEvent::ChangeSkipped => {
                if let Outlook::Remote(name) = origin {
                    self.notices.receive_newer_remote(name);
                }
                return Applied {
                    newer: Some(origin.clone()).filter(|origin| *origin != Outlook::Local),
                    ..Applied::default()
                };
            }
            ManagedEvent::ModelCatalog(_) | ManagedEvent::WorkspaceListing(_) => {
                return Applied::default();
            }
            // A Remote the Client's own Server no longer holds recovers from
            // nothing, so nothing waits on it as Unreachable; whether it was
            // removed or renamed is that Server's listing of its Remotes to
            // say.
            ManagedEvent::RemoteRemoved => {
                self.end_recovery(origin);
                let open_route = self.open.route().cloned();
                let setting = self.settings.notifications.events;
                notifications.extend(self.notifications_mut().take_origin_event(
                    origin,
                    event,
                    open_route.as_ref(),
                    setting,
                    now,
                ));
                return Applied {
                    notifications,
                    ..Applied::default()
                };
            }
            // A Remote whose Pairing was revoked or whose Shaman cannot be
            // spoken with ends its participation: if the Outlook was turned to
            // it, close any open Session, move its draft to this machine's
            // Landing, turn to Local, and raise the Notice; otherwise drop its
            // rows and Notifications silently.
            ManagedEvent::RemoteFailed { status, message } => {
                return self.take_remote_failed(origin, *status, message, now);
            }
            _ => {}
        }
        self.take_departure(origin, event);
        self.take_server_loss(origin, event);
        let open_route = self.open.route().cloned();
        let setting = self.settings.notifications.events;
        notifications.extend(self.notifications_mut().take_origin_event(
            origin,
            event,
            open_route.as_ref(),
            setting,
            now,
        ));
        // Reachability is the Origin's own, whether or not the Outlook is
        // turned toward it: a Remote that stops answering blocks what goes to
        // that Remote and nothing else.
        let was_unreachable = self.connection.is_unreachable(origin);
        self.take_origin_reachability(origin, event);
        // What a remote Subagent owes stands withdrawn while its Remote does
        // not answer, and is raised again once it does.
        match (was_unreachable, self.connection.is_unreachable(origin)) {
            (false, true) => notifications.extend(self.notifications.note_unreachable(origin)),
            (true, false) => notifications.extend(self.notifications.note_reachable(
                origin,
                open_route.as_ref(),
                setting,
                now,
            )),
            _ => {}
        }
        let recovered = (was_unreachable && !self.connection.is_unreachable(origin))
            || matches!(
                event,
                ManagedEvent::RemoteRecovered | ManagedEvent::SessionCatalogReconciled(_)
            );
        if recovered
            && (self.outlook == *origin
                || self
                    .open
                    .route()
                    .is_some_and(|route| route.origin == *origin))
        {
            self.submissions.clear_unreachable_line();
        }
        let file_change_diffs = if recovered {
            self.retry_waiting_file_change_diffs(origin)
        } else {
            Vec::new()
        };
        let reattach = if recovered {
            self.open
                .resume_waiting_for_remote(origin, now + self.opening_loading_delay)
        } else {
            None
        };
        let resubscribe = if recovered && was_unreachable && reattach.is_none() {
            self.open
                .reference()
                .filter(|reference| reference.origin == *origin)
                .cloned()
        } else {
            None
        };
        let remote_retry_transition = if recovered && self.outlook == *origin {
            self.submissions
                .take_remote_beginning_retry(origin)
                .map(|ask| {
                    self.renew_transcript();
                    match ask {
                        RemoteRetryAsk::CreateSession { attempt, request } => {
                            ClientTransition::CreateSession { attempt, request }
                        }
                        RemoteRetryAsk::PrepareCheckout {
                            attempt,
                            prompt_id,
                            request,
                        } => ClientTransition::PrepareCheckout {
                            attempt,
                            prompt_id,
                            request,
                        },
                    }
                })
        } else {
            None
        };
        if matches!(
            event,
            ManagedEvent::Recovering(_) | ManagedEvent::RemoteRecovered
        ) {
            if matches!(event, ManagedEvent::Recovering(_)) && origin.remote_name().is_some() {
                // An unhydrated Remote Session whose attach is still in flight
                // when its Remote stops answering waits on that Remote at once
                // rather than hanging on Loading.
                if self.open.is_loading()
                    && self.open.opening_error().is_none()
                    && self
                        .open
                        .route()
                        .is_some_and(|route| route.origin == *origin)
                {
                    self.open.wait_for_remote();
                }
                // A beginning caught on its way when its Remote stops answering
                // keeps the Provisional Session with its row explaining why, to
                // ask again once when the Remote answers.
                if self.outlook == *origin && self.submissions.catch_remote_beginning(origin, None)
                {
                    self.renew_transcript();
                }
            }
            return Applied {
                transition: remote_retry_transition.unwrap_or(ClientTransition::Continue),
                reattach,
                resubscribe,
                file_change_diffs,
                notifications,
                ..Applied::default()
            };
        }
        if origin != &self.outlook {
            let mut applied = Applied {
                transition: remote_retry_transition.unwrap_or(ClientTransition::Continue),
                reattach,
                resubscribe,
                file_change_diffs,
                notifications,
                ..Applied::default()
            };
            // The open Session may live on a Server the Outlook is not turned
            // toward, as a remote Subagent opened from its parent's tree does:
            // its deletion there ends it all the same.
            if let ManagedEvent::SessionDeleted(deleted) = event
                && self
                    .open
                    .reference()
                    .is_some_and(|open| open.origin == *origin)
            {
                applied.take_ending(self.session_missing(deleted.session_id));
            }
            return applied;
        }
        let mut applied = self.take_news(origin, event);
        if applied.transition == ClientTransition::Continue
            && let Some(transition) = remote_retry_transition
        {
            applied.transition = transition;
        }
        if applied.reattach.is_none() {
            applied.reattach = reattach;
        }
        if applied.resubscribe.is_none() {
            applied.resubscribe = resubscribe;
        }
        applied.file_change_diffs.extend(file_change_diffs);
        applied.notifications.extend(notifications);
        applied
    }

    /// What `event` says of `origin`'s Server going away, stopping or no
    /// longer answering, which a Prompt this Client follows there may not
    /// outlive: the next fresh reading of its Session says whether it did.
    /// It is noted once for each loss: this machine's own Server's by the
    /// record of its loss, and a Remote's where it was not unreachable
    /// already, before its reachability is taken.
    fn take_server_loss(&mut self, origin: &Outlook, event: &ManagedEvent) {
        if !matches!(
            event,
            ManagedEvent::Recovering(_) | ManagedEvent::ServerShutdown(_)
        ) {
            return;
        }
        if *origin == Outlook::Local {
            self.lose_own_server();
        } else if !self.connection.is_unreachable(origin) {
            self.submissions.note_server_gone(origin);
        }
    }

    /// The Remotes whose catalog streams this Client follows as things stand:
    /// under Everywhere, every Remote taking part, and otherwise the
    /// Outlook's own where it is a Remote. A Client may follow more for a
    /// surface of its own, which only makes this ask too little of them.
    fn remotes_followed_now(&self) -> HashSet<Outlook> {
        if *self.sidebar.scope() == SidebarListingScope::Everywhere {
            return self
                .sidebar
                .everywhere_origins()
                .iter()
                .filter(|origin| matches!(origin, Outlook::Remote(_)))
                .cloned()
                .collect();
        }
        match &self.outlook {
            Outlook::Local => HashSet::new(),
            remote @ Outlook::Remote(_) => HashSet::from([remote.clone()]),
        }
    }

    /// Notes each Remote whose catalog stream this Client has stopped
    /// following as possibly gone: its Server may stop and start again
    /// unheard while nothing follows it, so the next fresh reading of each of
    /// its Sessions judges what this Client holds waiting there as after a
    /// loss. That may give back to its writer a Prompt another Client
    /// cancelled meanwhile, as well as to whoever cancelled it, but never
    /// sends one again. A Remote followed throughout, as Everywhere follows
    /// every one, is marked by its own stream instead.
    pub(crate) fn note_remotes_no_longer_followed(&mut self) {
        let followed = self.remotes_followed_now();
        for remote in self.remotes_followed.difference(&followed) {
            self.submissions.note_server_gone(remote);
        }
        self.remotes_followed = followed;
    }

    /// What an event of the Server the Outlook is turned toward says of the
    /// Client's own Server, its Settings and the open Session.
    fn take_news(&mut self, origin: &Outlook, event: &ManagedEvent) -> Applied {
        // A fatal error, and a Server of another release, are the managed
        // Client's own, whichever way they reached the Client, so they are the
        // Client's own Server's to take.
        let lifecycle_origin = if matches!(
            event,
            ManagedEvent::Fatal(_) | ManagedEvent::AnotherRelease(_)
        ) {
            &Outlook::Local
        } else {
            origin
        };
        // While this Client watches an apply, the Server going and another
        // answering is what it asked for or heard asked, never news.
        if lifecycle_origin == &Outlook::Local
            && matches!(event, ManagedEvent::Connected(_))
            && self.update.apply().is_some()
        {
            self.connection.note_new_instance_asked();
        }
        let mut news = Applied {
            lifecycle: Some(self.take_lifecycle(lifecycle_origin, event)),
            news_of_outlook: true,
            ..Applied::default()
        };
        match event {
            ManagedEvent::Connected(health) => {
                if lifecycle_origin == &Outlook::Local {
                    self.local_onboarded = Some(health.onboarded);
                    if matches!(news.lifecycle, Some(Lifecycle::Replaced { .. })) {
                        self.sidebar.clear_working(&Outlook::Local);
                    }
                    if matches!(news.lifecycle, Some(Lifecycle::Replaced { asked: false })) {
                        self.notices
                            .receive_server_restarted(*health.instance_id.as_bytes());
                    }
                    self.take_own_server_answering(&mut news);
                    news.update_handoff = self.update.hear_connected(
                        &health.identity.build_identity,
                        matches!(news.lifecycle, Some(Lifecycle::Replaced { .. })),
                    );
                }
                news.landing_selection_taken =
                    self.take_server_landing_selection(health.landing_agent_selection.clone());
            }
            ManagedEvent::Onboarded(onboarded) => {
                if lifecycle_origin == &Outlook::Local
                    && (*onboarded || self.local_onboarded != Some(true))
                {
                    self.local_onboarded = Some(*onboarded);
                }
            }
            // The lifecycle stream is the local Server's, so how its identity
            // key stands is always the Client's own Server's.
            ManagedEvent::IdentityStanding(standing) => {
                self.notices.receive_identity_standing(standing);
                self.hear_identity_standing(standing.clone());
            }
            ManagedEvent::ServingListener(state, running) => {
                if !running {
                    self.cancel_invite_ways();
                    self.issuance.stop();
                    self.access_reading.invite = Default::default();
                }
                self.access_reading.running = Some(*running);
                self.hear_serving_listener(state.clone());
            }
            ManagedEvent::ServingDirectAddresses(addresses) => {
                self.hear_serving_direct_addresses(addresses.clone());
            }
            ManagedEvent::SettingsSnapshot(snapshot) => {
                let (diagnostics, withdrawals) = self.take_settings(snapshot.clone());
                self.notices.receive_settings_diagnostics(&diagnostics);
                news.diagnostics = Some(diagnostics);
                news.notifications.extend(withdrawals);
                news.file_change_diffs = self.reconcile_file_change_diffs();
            }
            ManagedEvent::SessionDeleted(deleted) => {
                news.take_ending(self.session_missing(deleted.session_id));
            }
            // The updater is this machine's Server's, whichever Server the
            // event came by.
            ManagedEvent::UpdateStatus(snapshot) => self.update.hear(snapshot.as_ref().clone()),
            // Live WSL2 snapshots come strictly from this machine's Server.
            ManagedEvent::WslStatus(snapshot) => self.wsl.hear(snapshot.as_ref().clone()),
            // An update's helper may be what stopped it, which its journal
            // says.
            ManagedEvent::Recovering(_) if lifecycle_origin == &Outlook::Local => {
                self.update.server_lost();
            }
            ManagedEvent::SessionCatalogReconciled(snapshot) => {
                if let Some(session_id) = self.open.projection().map(|open| open.session_id())
                    && !snapshot.session_ids.contains(&session_id)
                {
                    news.take_ending(self.session_missing(session_id));
                }
            }
            _ => {}
        }
        news
    }

    /// The Client's own Server answers, as `news` says it did. What was asked
    /// of it and cut off as it went is asked again, a Worktree preparation or
    /// the Session a claim asked for as a run ended, and what was judged
    /// while it was away is judged now that it is known whether it is the
    /// instance that went.
    fn take_own_server_answering(&mut self, news: &mut Applied) {
        let was_lost = self.own_loss.is_some();
        let replaced = matches!(news.lifecycle, Some(Lifecycle::Replaced { .. }));
        if replaced {
            self.server_replaced();
        }
        let (owed, over) = self.own_server_answered(replaced);
        if over && !replaced {
            // The instance last heard answers again, or the first to answer,
            // with nothing an earlier replacement cut off still to judge:
            // whatever its stream lost, nothing stopped.
            self.submissions.forget_loss(&Outlook::Local);
        }
        if let Some(reference) = owed
            .missing
            .filter(|missing| self.open.reference() == Some(missing))
        {
            news.take_ending(self.judge_missing(reference));
        }
        news.reattach = owed
            .reattach
            .or_else(|| replaced.then(|| self.open.route().cloned()).flatten())
            .filter(|route| news.ended.is_none() && self.open.route() == Some(route));
        if was_lost || replaced {
            news.file_change_diffs
                .extend(self.retry_incomplete_file_change_diffs());
        }
        news.transition = self
            .submissions
            .ask_interrupted_preparation_again(&self.outlook)
            .map_or(
                ClientTransition::Continue,
                |(attempt, prompt_id, request)| ClientTransition::PrepareCheckout {
                    attempt,
                    prompt_id,
                    request,
                },
            );
        if news.transition == ClientTransition::Continue
            && let Some((attempt, request)) =
                self.submissions.ask_cut_off_creation_again(&self.outlook)
        {
            news.transition = ClientTransition::CreateSession { attempt, request };
        }
    }

    /// The Client's own Server answers as another instance than the one last
    /// heard, which stopped whatever was at work there. The reader stays
    /// where they were: in the open Session, which keeps its id across
    /// Servers and which its stream reads afresh from the new Server, its
    /// draft in the composer, or at the Landing. Nothing is said of the
    /// Session here: the Transcript's own rows say what was cut short, as
    /// the new Server settled it (ADR-0029), and what a Client tells its
    /// reader of the new instance it tells as [`Lifecycle::Replaced`] says.
    ///
    /// What this Client follows waiting in the Client's own Server's
    /// Sessions, and what it asked them to withdraw, is settled as each is
    /// next read afresh, the open one by its stream's reading, by the rule a
    /// Prompt waiting at a stop has: one the new Server withdrew, or does not
    /// hold, goes back to the composer it was written in, and one it still
    /// holds to deliver, as it keeps the first Prompt of a Session whose
    /// Worktree preparation can still be rejoined, is left to it.
    ///
    /// Every request goes through this machine's own Server, a Remote's
    /// among them, so whatever was asked of the old one is cut off: a
    /// Worktree preparation in progress is asked again, and what was asked
    /// of the open Session's Agent Selection is let go of, its Server's
    /// fresh reading saying where it stands. An interrupt armed in a Session
    /// of this machine's has nothing left to stop.
    fn server_replaced(&mut self) {
        self.discovery.invalidate();
        // The loss its stream told of already, where it did.
        self.note_own_server_lost();
        if let Some(reference) = self.open.reference().cloned() {
            self.selections.forget_selections_of(&reference);
            if reference.origin == Outlook::Local {
                self.keys.disarm_interrupt();
            }
        }
    }

    /// The route's attach failed, as `failure` says. Where this machine's
    /// own Server, which every request goes through, is away, the attach is
    /// asked again as it answers; where the Session is one the Server now
    /// answering does not hold, its reader goes to the Landing with their
    /// draft; where the route's Remote could not be reached, the route waits
    /// and opens automatically when that Remote answers; and otherwise the
    /// route stands, saying why it could not load.
    pub(crate) fn take_attach_failure(&mut self, failure: &AttachFailure) -> Ending {
        let Some(route) = self.open.route().cloned() else {
            return Ending::default();
        };
        if self.own_server_away() {
            self.reattach_on_answer(route);
        } else if failure.session_not_found && self.not_held(&route) {
            self.judged_since_loss(&route);
            return self.session_not_held(route);
        } else if route.origin.remote_name().is_some()
            && !failure.session_not_found
            && failure.remote_unreachable
        {
            self.open.wait_for_remote();
            return Ending::default();
        }
        // One that may not be read is attached again once it may.
        let withheld = self.access_in_view().why_unreadable();
        self.fail_opening(withheld.as_ref().unwrap_or(&failure.error));
        Ending::default()
    }

    /// The open Session, where it is `session_id` on the Server the Outlook
    /// is turned toward, is not held there. One of this machine's own
    /// reported so while its Server is away is judged as that Server
    /// answers; any other is judged now.
    fn session_missing(&mut self, session_id: shaman_protocol::SessionId) -> Ending {
        let Some(reference) = self
            .open
            .reference()
            .filter(|reference| reference.session_id == session_id)
            .cloned()
        else {
            return Ending::default();
        };
        if reference.origin == Outlook::Local && self.own_server_away() {
            self.hold_missing_until_answer(reference);
            return Ending::default();
        }
        self.judge_missing(reference)
    }

    /// The open Session `reference` is missing from the Server answering:
    /// one it does not hold ([`Self::not_held`]) sends its reader to the
    /// Landing with their draft, and any other was deleted.
    fn judge_missing(&mut self, reference: SessionReference) -> Ending {
        let not_held = self.not_held(&reference);
        self.judged_since_loss(&reference);
        if not_held {
            self.session_not_held(reference)
        } else {
            self.session_deleted(reference)
        }
    }

    /// The open Session `reference` was deleted: its draft, its view and
    /// what was asked of it go with it, and the reader is told why it ended.
    fn session_deleted(&mut self, reference: SessionReference) -> Ending {
        self.drafts.discard_session(reference.clone());
        self.end_session(reference, "Session ended because it was deleted")
    }

    /// The Session `reference` the reader has open is one the Server now
    /// answering does not hold: the reader goes to the Landing with what they
    /// had written, and the Prompts this Client followed waiting there, which
    /// no Server holds to deliver, come back to that draft first.
    fn session_not_held(&mut self, reference: SessionReference) -> Ending {
        for prompt in self.submissions.give_back_waiting_in(&reference) {
            self.drafts
                .return_withdrawn_prompt(DraftKey::Session(reference.clone()), &prompt);
        }
        self.drafts.recover_session_to_landing(reference.clone());
        self.end_session(reference, NOT_HELD)
    }

    /// Ends the open Session `reference`, its draft already seen to: its
    /// view and what was asked of it go, and the composer line says `why`.
    fn end_session(&mut self, reference: SessionReference, why: &str) -> Ending {
        self.drop_view(&reference);
        self.submissions.forget_to(&reference);
        self.selections.forget_selections_of(&reference);
        let (_, released) = self.leave_session();
        self.block_session_events();
        self.keys.close();
        self.say(why);
        Ending {
            ended: Some(reference),
            released,
        }
    }

    /// Everything held for a Remote whose Pairing has ended: its recovery is
    /// past, and the Landing's selection remembered there and the Prompts
    /// held waiting in its Sessions are forgotten, since none will be read
    /// again.
    pub(crate) fn end_pairing(&mut self, outlook: &Outlook) {
        self.end_recovery(outlook);
        self.forget_landing_selection(outlook);
        self.submissions.forget_origin(outlook);
    }

    /// Takes a terminal Remote failure (`Revoked`, `Behind`, or `Ahead`) from
    /// either that Remote's catalog stream or its open Session's stream.
    fn take_remote_failed(
        &mut self,
        origin: &Outlook,
        status: RemoteStatus,
        message: &str,
        now: Instant,
    ) -> Applied {
        let Outlook::Remote(name) = origin else {
            return Applied::default();
        };
        let Some(reason) = RemoteLeftReason::from_terminal_status(status) else {
            return Applied::default();
        };
        let (_, way_back) = self.change_remotes(|known| known.record_status(name, status));
        let mut applied = Applied::default();
        self.origin_ended(
            origin,
            name,
            reason,
            message.to_owned(),
            &way_back,
            now,
            &mut applied,
        );
        if status == RemoteStatus::Revoked {
            applied
                .notifications
                .extend(self.purge_removed_origin(origin));
        } else {
            applied
                .notifications
                .extend(self.purge_incompatible_origin(origin));
        }
        applied
    }

    /// The Remote the Outlook is turned toward failed for good, which the
    /// composer line says.
    pub(crate) fn settle_remote_failure(&mut self, message: String) {
        let outlook = self.outlook.clone();
        self.end_recovery(&outlook);
        self.say(message);
    }
}

#[cfg(test)]
mod discovery_tests {
    use crate::discovery::{Answer, LoginSnapshot};
    #[test]
    fn replacement_retires_even_the_current_listing_ticket() {
        let mut model = crate::fixtures::model();
        let ticket = model.start_discovery(false);
        model.server_replaced();
        let listing = || Answer::Listing(LoginSnapshot::logged_in(vec!["relay".into()]));
        model.discovery.receive(ticket, listing());
        assert!(model.discovery.take_searches().is_empty());
        let next = model.start_discovery(false);
        assert_ne!(ticket, next);
        model.discovery.receive(ticket, listing());
        assert!(model.discovery.take_searches().is_empty());
        model.discovery.receive(next, listing());
        assert_eq!(model.discovery.take_searches(), [(next, "relay".into())]);
    }
}
