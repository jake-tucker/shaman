//! What a Server says, as the model takes it: the lifecycle of the Client's
//! own Server, and what an Origin's catalog says of itself and of the open
//! Session. The share of a catalog event for the Sidebar's listing is the
//! Client's Sidebar's to take, through the listing's own acts.

use std::collections::HashSet;

use shaman_protocol::{Outlook, SessionReference};

use super::ClientModel;
use crate::{
    connection::Lifecycle,
    draft::DraftKey,
    entrance::{Applied, ClientTransition},
    events::ManagedEvent,
    sidebar::SidebarListingScope,
    submission::ProvisionalSession,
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

    /// Notes that this Client lost its own Server unheard by its streams, as
    /// a desktop app's run that ends does: what it holds waiting there is
    /// judged as after a loss when next read, the Session open among them,
    /// and a Worktree preparation in progress, whose answer is lost with the
    /// run, is asked again as a Server answers.
    pub fn note_own_server_lost(&mut self) {
        self.submissions.note_server_gone(&Outlook::Local);
        self.submissions.interrupt_preparation(None);
    }

    /// Takes an event of the Client's own Server's lifecycle stream.
    pub(crate) fn take_lifecycle_event(&mut self, event: &ManagedEvent) -> Applied {
        self.take_departure(&Outlook::Local, event);
        self.take_server_loss(&Outlook::Local, event);
        // The stream belongs to the local Server; a Remote Outlook keeps only
        // what the Sidebar lists of it, which the Sidebar takes itself.
        if self.outlook != Outlook::Local
            && (event.moves_the_session_catalog()
                || matches!(event, ManagedEvent::SkillCatalogUpdated(_)))
        {
            return Applied::default();
        }
        self.take_news(&Outlook::Local, event)
    }

    /// Takes an event of `origin`'s catalog stream.
    pub(crate) fn take_catalog_event(&mut self, origin: &Outlook, event: &ManagedEvent) -> Applied {
        match event {
            // A change passed over is the Origin's own news, whichever Outlook
            // the reader is turned toward.
            ManagedEvent::ChangeSkipped => {
                return Applied {
                    newer: Some(origin.clone()).filter(|origin| *origin != Outlook::Local),
                    ..Applied::default()
                };
            }
            ManagedEvent::ModelCatalog(_) | ManagedEvent::WorkspaceListing(_) => {
                return Applied::default();
            }
            _ => {}
        }
        self.take_departure(origin, event);
        self.take_server_loss(origin, event);
        // Reachability is the Origin's own, whether or not the Outlook is
        // turned toward it: a Remote that stops answering blocks what goes to
        // that Remote and nothing else.
        self.take_origin_reachability(origin, event);
        if *origin != Outlook::Local
            && matches!(
                event,
                ManagedEvent::RemoteRecovered | ManagedEvent::SessionCatalogReconciled(_)
            )
        {
            self.submissions.server_answered(origin, false);
        }
        if matches!(
            event,
            ManagedEvent::Recovering(_) | ManagedEvent::RemoteRecovered
        ) {
            return Applied::default();
        }
        if origin != &self.outlook {
            return Applied::default();
        }
        self.take_news(origin, event)
    }

    /// What `event` says of `origin`'s Server going away, stopping or no
    /// longer answering, which a Prompt this Client follows there may not
    /// outlive: the next fresh reading of its Session says whether it did.
    fn take_server_loss(&mut self, origin: &Outlook, event: &ManagedEvent) {
        if matches!(
            event,
            ManagedEvent::Recovering(_) | ManagedEvent::ServerShutdown(_)
        ) {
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
            self.submissions.note_server_gone_unheard(remote);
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
        let mut news = Applied {
            lifecycle: Some(self.take_lifecycle(lifecycle_origin, event)),
            news_of_outlook: true,
            ..Applied::default()
        };
        match event {
            ManagedEvent::Connected(health) => {
                if lifecycle_origin == &Outlook::Local {
                    self.take_own_server_answering(&mut news);
                }
                news.landing_selection_taken =
                    self.take_server_landing_selection(health.landing_agent_selection.clone());
            }
            ManagedEvent::SettingsSnapshot(snapshot) => {
                news.diagnostics = Some(self.take_settings(snapshot.clone()));
            }
            ManagedEvent::SessionDeleted(deleted) => {
                (news.ended, news.released) = self.session_missing(deleted.session_id);
            }
            ManagedEvent::SessionCatalogReconciled(snapshot) => {
                if let Some(session_id) = self.open.projection().map(|open| open.session_id())
                    && !snapshot.session_ids.contains(&session_id)
                {
                    (news.ended, news.released) = self.session_missing(session_id);
                }
            }
            _ => {}
        }
        news
    }

    /// The Client's own Server answers, as `news` says it did. What was asked
    /// of it and cut off as it went is asked again, and what was judged
    /// while it was away is judged now that it is known whether it is the
    /// instance that went.
    fn take_own_server_answering(&mut self, news: &mut Applied) {
        let replaced = matches!(news.lifecycle, Some(Lifecycle::Replaced { .. }));
        if replaced {
            self.server_replaced();
        } else {
            // The instance last heard answers again, or the first to answer:
            // whatever its stream lost, nothing stopped.
            self.submissions.forget_loss(&Outlook::Local);
        }
        self.submissions.server_answered(&Outlook::Local, replaced);
        if let Some(reference) = self
            .missing_while_away
            .take()
            .filter(|missing| self.open.reference() == Some(missing))
        {
            (news.ended, news.released) = if replaced {
                self.session_not_held(reference)
            } else {
                self.session_deleted(reference)
            };
        }
        news.reattach = self
            .reattach_on_answer
            .take()
            .filter(|route| news.ended.is_none() && self.open.route() == Some(route));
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
        // The loss its stream told of already, where it did.
        self.submissions.note_server_gone(&Outlook::Local);
        self.submissions.interrupt_preparation(None);
        if let Some(reference) = self.open.reference().cloned() {
            self.selections.forget_selections_of(&reference);
            if reference.origin == Outlook::Local {
                self.keys.disarm_interrupt();
            }
        }
    }

    /// The route's attach failed, for `error`, the Server saying it does not
    /// hold the Session where `missing`. Where this machine's own Server,
    /// which every request goes through, is away, the attach is asked again
    /// as it answers; where the Session is one the Server now answering
    /// does not hold, its reader goes to the Landing with their draft; and
    /// otherwise the route stands, saying why it could not load.
    pub(crate) fn take_attach_failure(
        &mut self,
        error: &str,
        missing: bool,
    ) -> (Option<SessionReference>, Option<ProvisionalSession>) {
        let Some(route) = self.open.route().cloned() else {
            return (None, None);
        };
        if self.submissions.server_away(&Outlook::Local) {
            self.reattach_on_answer = Some(route);
        } else if missing && self.submissions.not_held(&route) {
            return self.session_not_held(route);
        }
        self.fail_opening(error);
        (None, None)
    }

    /// The open Session, where it is `session_id` on the Server the Outlook
    /// is turned toward, is not held there. One of this machine's own
    /// reported so while its Server is away is judged as that Server
    /// answers; one the Server now answering does not hold, having answered
    /// as another instance since the Session was read, sends its reader to
    /// the Landing with their draft; and any other was deleted.
    fn session_missing(
        &mut self,
        session_id: shaman_protocol::SessionId,
    ) -> (Option<SessionReference>, Option<ProvisionalSession>) {
        let Some(reference) = self
            .open
            .reference()
            .filter(|reference| reference.session_id == session_id)
            .cloned()
        else {
            return (None, None);
        };
        if reference.origin == Outlook::Local && self.submissions.server_away(&Outlook::Local) {
            self.missing_while_away = Some(reference);
            return (None, None);
        }
        if self.submissions.not_held(&reference) {
            self.session_not_held(reference)
        } else {
            self.session_deleted(reference)
        }
    }

    /// The open Session `reference` was deleted: its draft, its view and
    /// what was asked of it go with it, and the reader is told why it ended.
    fn session_deleted(
        &mut self,
        reference: SessionReference,
    ) -> (Option<SessionReference>, Option<ProvisionalSession>) {
        self.drafts.discard_session(reference.clone());
        self.end_session(reference, "Session ended because it was deleted")
    }

    /// The Session `reference` the reader has open is one the Server now
    /// answering does not hold: the reader goes to the Landing with what they
    /// had written, and the Prompts this Client followed waiting there, which
    /// no Server holds to deliver, come back to that draft first.
    fn session_not_held(
        &mut self,
        reference: SessionReference,
    ) -> (Option<SessionReference>, Option<ProvisionalSession>) {
        for prompt in self.submissions.give_back_waiting_in(&reference) {
            self.drafts
                .return_withdrawn_prompt(DraftKey::Session(reference.clone()), &prompt);
        }
        self.drafts.recover_session_to_landing(reference.clone());
        self.end_session(reference, NOT_HELD)
    }

    /// Ends the open Session `reference`, its draft already seen to: its
    /// view and what was asked of it go, and the composer line says `why`.
    fn end_session(
        &mut self,
        reference: SessionReference,
        why: &str,
    ) -> (Option<SessionReference>, Option<ProvisionalSession>) {
        self.drop_view(&reference);
        self.submissions.forget_to(&reference);
        self.selections.forget_selections_of(&reference);
        let (_, released) = self.leave_session();
        self.block_session_events();
        self.keys.close();
        self.say(why);
        (Some(reference), released)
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

    /// The Remote the Outlook is turned toward failed for good, which the
    /// composer line says.
    pub(crate) fn settle_remote_failure(&mut self, message: String) {
        let outlook = self.outlook.clone();
        self.end_recovery(&outlook);
        self.say(message);
    }
}
