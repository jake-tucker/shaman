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
const NOT_HELD: &str = "Session ended because the restarted server does not hold it";

impl ClientModel {
    /// Notes that this Client asked for a new instance of its own Server, as
    /// a start after a Manual stop or a Restart asks: the next to answer is
    /// that instance, and its answering raises no Notice that the Server
    /// restarted ([`Applied::restarted`]). It stays the Client's own Server's
    /// answer in all else, the open Session read afresh from it as from any
    /// other.
    pub fn note_new_instance_asked(&mut self) {
        self.connection.ask_for_new_instance();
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
                if lifecycle_origin == &Outlook::Local {
                    let asked = self.connection.take_new_instance_asked();
                    let replaced = news.lifecycle == Some(Lifecycle::Connected { replaced: true });
                    if replaced {
                        self.server_replaced();
                        news.restarted = !asked;
                    } else if same_instance {
                        // The instance last heard answers again: whatever its
                        // stream lost, nothing stopped.
                        self.submissions.forget_loss(&Outlook::Local);
                    }
                    news.transition = self.ask_preparation_again(replaced);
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

    /// The Client's own Server answers as another instance than the one last
    /// heard, which stopped whatever was at work there. The reader stays
    /// where they were: in the open Session, which keeps its id across
    /// Servers and which its stream reads afresh from the new Server, its
    /// draft in the composer, or at the Landing. Nothing is said of the
    /// Session here: the Transcript's own rows say what was cut short, as
    /// the new Server settled it (ADR-0029), and what a Client tells its
    /// reader of the restart it tells as `Applied::restarted` says.
    ///
    /// What this Client follows waiting in the Client's own Server's
    /// Sessions, and what it asked them to withdraw, is settled as each is
    /// next read afresh, the open one by its stream's reading, by the rule a
    /// Prompt waiting at a stop has: one the new Server withdrew, or does not
    /// hold, goes back to the composer it was written in, and one it still
    /// holds to deliver, as it keeps the first Prompt of a Session whose
    /// Worktree preparation can still be rejoined, is left to it. What was
    /// asked of the open Session's Agent Selection is let go of, the new
    /// Server's reading saying where it stands, and an interrupt armed has
    /// nothing left to stop.
    fn server_replaced(&mut self) {
        self.submissions.note_server_gone(&Outlook::Local);
        if let Some(reference) = self
            .open
            .reference()
            .filter(|reference| reference.origin == Outlook::Local)
            .cloned()
        {
            self.selections.forget_selections_of(&reference);
            self.keys.disarm_interrupt();
        }
    }

    /// Asks the Client's own Server again for the Worktree preparation in
    /// progress the Prompt on its way waits on there, where that Server was
    /// `replaced` by another, which never heard it through, or where it
    /// failed as that Server went away: the request is the one asked before,
    /// so the Server takes up the preparation it names where it was left.
    fn ask_preparation_again(&mut self, replaced: bool) -> ClientTransition {
        self.submissions
            .ask_preparation_again(&Outlook::Local, replaced)
            .map_or(
                ClientTransition::Continue,
                |(attempt, prompt_id, request)| ClientTransition::PrepareCheckout {
                    attempt,
                    prompt_id,
                    request,
                },
            )
    }

    /// The open Session, where it is `session_id` on the Server the Outlook
    /// is turned toward, is not held there. Where that Server is the one the
    /// Session was last read from, it was deleted: its draft, its view and
    /// what was asked of it go with it, and the reader is told why it ended.
    /// Where that Server went away since, the one answering now does not
    /// hold it: the reader goes to the Landing with what they had written,
    /// and the Prompts this Client followed waiting there, which no Server
    /// holds to deliver, come back to that draft first.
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
        let not_held = self.submissions.unread_since_loss(&reference);
        if not_held {
            for prompt in self.submissions.give_back_waiting_in(&reference) {
                self.drafts
                    .return_withdrawn_prompt(DraftKey::Session(reference.clone()), &prompt);
            }
            self.drafts.recover_session_to_landing(reference.clone());
        } else {
            self.drafts.discard_session(reference.clone());
        }
        self.drop_view(&reference);
        self.submissions.forget_to(&reference);
        self.selections.forget_selections_of(&reference);
        let (_, released) = self.leave_session();
        self.block_session_events();
        self.keys.close();
        self.say(if not_held {
            NOT_HELD
        } else {
            "Session ended because it was deleted"
        });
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
