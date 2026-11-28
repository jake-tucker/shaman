//! What a Server says, as the model takes it: the lifecycle of the Client's
//! own Server, and what an Origin's catalog says of itself and of the open
//! Session. The share of a catalog event for the Sidebar's listing is the
//! Client's Sidebar's to take, through the listing's own acts.

use std::collections::HashSet;

use shaman_protocol::{Outlook, SessionReference};

use super::ClientModel;
use crate::{
    connection::Lifecycle, draft::DraftKey, entrance::Applied, events::ManagedEvent,
    sidebar::SidebarListingScope, submission::ProvisionalSession,
};

/// The words the composer line gives a Worktree preparation a replaced Server
/// interrupted.
const PREPARATION_INTERRUPTED: &str = "Worktree preparation interrupted by server replacement; submit again to resume the same preparation";

impl ClientModel {
    /// Takes an event of the Client's own Server's lifecycle stream, the
    /// Landing intending a new Worktree where `worktree_intended`.
    pub(crate) fn take_lifecycle_event(
        &mut self,
        event: &ManagedEvent,
        worktree_intended: bool,
    ) -> Applied {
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
        self.take_news(&Outlook::Local, event, worktree_intended)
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
        if matches!(
            event,
            ManagedEvent::Recovering(_) | ManagedEvent::RemoteRecovered
        ) {
            return Applied::default();
        }
        if origin != &self.outlook {
            return Applied::default();
        }
        self.take_news(origin, event, false)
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
            self.submissions.note_server_gone(remote);
        }
        self.remotes_followed = followed;
    }

    /// What an event of the Server the Outlook is turned toward says of the
    /// Client's own Server, its Settings and the open Session.
    fn take_news(
        &mut self,
        origin: &Outlook,
        event: &ManagedEvent,
        worktree_intended: bool,
    ) -> Applied {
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
        // Read before the lifecycle moves on: a Client launched afresh, after
        // a stop, has heard no instance, and its first answer replaces none.
        let same_instance = lifecycle_origin == &Outlook::Local
            && matches!(event, ManagedEvent::Connected(health)
                if self.connection.identity().is_some_and(|heard| heard.instance_id == health.instance_id));
        let mut news = Applied {
            lifecycle: Some(self.take_lifecycle(lifecycle_origin, event)),
            news_of_outlook: true,
            ..Applied::default()
        };
        match event {
            ManagedEvent::Connected(health) => {
                if news.lifecycle == Some(Lifecycle::Connected { replaced: true }) {
                    let (ended, released) = self.server_replaced(worktree_intended);
                    news.ended = ended;
                    news.released = released;
                } else if same_instance {
                    // The instance last heard answers again: whatever its
                    // stream lost, nothing stopped.
                    self.submissions.forget_loss(&Outlook::Local);
                }
                news.landing_selection_taken =
                    self.take_server_landing_selection(health.landing_agent_selection.clone());
            }
            ManagedEvent::SettingsSnapshot(snapshot) => {
                news.diagnostics = Some(self.take_settings(snapshot.clone()));
            }
            ManagedEvent::SessionDeleted(deleted) => {
                (news.ended, news.released) = self.session_deleted(deleted.session_id);
            }
            ManagedEvent::SessionCatalogReconciled(snapshot) => {
                if let Some(session_id) = self.open.projection().map(|open| open.session_id())
                    && !snapshot.session_ids.contains(&session_id)
                {
                    (news.ended, news.released) = self.session_deleted(session_id);
                }
            }
            _ => {}
        }
        news
    }

    /// The Client's own Server was replaced by another: a Worktree
    /// preparation the Landing intends is interrupted and its Prompt given
    /// back, the open Session's draft comes home to the Landing, and the
    /// Session is left, with what was asked of it.
    ///
    /// Where the open Session is the Client's own Server's, no Prompt this
    /// Client admitted to it and followed as pending, nor one it asked it to
    /// withdraw, outlives that Server: the new one withdrew whatever still
    /// waited, or never held it. Each goes back to the Session's draft once,
    /// by the rule a withdrawn Prompt has, those followed in the order
    /// admitted, ahead of the draft coming home, so the reader finds it there
    /// and nothing is sent again by itself. The Session is left unread, so
    /// nothing reads what the new Server holds of it. Those followed in the
    /// Client's own Server's other Sessions are settled as each is next read.
    ///
    /// Where it is a Remote's, it is left all the same, but its Server was not
    /// the one replaced: the Prompts followed there are kept, still waiting
    /// for all this Client knows, to settle as that Session is next read.
    fn server_replaced(
        &mut self,
        worktree_intended: bool,
    ) -> (Option<SessionReference>, Option<ProvisionalSession>) {
        let mut released = None;
        if worktree_intended && let Some(prompt_id) = self.pending_prompt_id() {
            released = self.fail_pending_submission(prompt_id, PREPARATION_INTERRUPTED.to_owned());
        }
        self.submissions.note_server_gone(&Outlook::Local);
        let ended = self.open.reference().cloned();
        if let Some(reference) = &ended {
            if reference.origin == Outlook::Local {
                for prompt in self.submissions.give_back_waiting_in(reference) {
                    self.drafts
                        .return_withdrawn_prompt(DraftKey::Session(reference.clone()), &prompt);
                }
            }
            self.drafts.recover_session_to_landing(reference.clone());
            self.drop_view(reference);
        }
        let (_, left_claim) = self.leave_session();
        self.selections.forget_session_selections();
        self.block_session_events();
        self.say(if worktree_intended {
            PREPARATION_INTERRUPTED
        } else {
            "Session ended because the shared server was replaced"
        });
        (ended, released.or(left_claim))
    }

    /// The open Session, where it is `session_id` on the Server the Outlook
    /// is turned toward, was deleted: its draft, its view and what was asked
    /// of it go with it, and the reader is told why it ended.
    fn session_deleted(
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
        self.drafts.discard_session(reference.clone());
        self.drop_view(&reference);
        self.submissions.forget_to(&reference);
        self.selections.forget_selections_of(&reference);
        let (_, released) = self.leave_session();
        self.block_session_events();
        self.keys.close();
        self.say("Session ended because it was deleted");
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
