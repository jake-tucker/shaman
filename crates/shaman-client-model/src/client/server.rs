//! What a Server says, as the model takes it: the lifecycle of the Client's
//! own Server, and what an Origin's catalog says of itself and of the open
//! Session. The share of a catalog event for the Sidebar's listing is the
//! Client's Sidebar's to take, through the listing's own acts.

use shaman_protocol::{Outlook, SessionReference, SettingsDiagnostic};

use super::ClientModel;
use crate::{connection::Lifecycle, events::ManagedEvent, submission::ProvisionalSession};

/// The words the composer line gives a Worktree preparation a replaced Server
/// interrupted.
const PREPARATION_INTERRUPTED: &str = "Worktree preparation interrupted by server replacement; submit again to resume the same preparation";

/// What an event a Server sent came to.
#[derive(Debug, Default)]
pub(crate) struct ServerNews {
    /// What the event said of the Client's own Server's lifecycle.
    pub(crate) lifecycle: Option<Lifecycle>,
    /// The problems the Server found in its configuration, where the event
    /// pushed Settings.
    pub(crate) diagnostics: Option<Vec<SettingsDiagnostic>>,
    /// The open Session the event ended, where it ended one.
    pub(crate) ended: Option<SessionReference>,
    /// The claim the event let go of.
    pub(crate) released: Option<ProvisionalSession>,
    /// Whether the Landing in view took the Agent Selection the Server said.
    pub(crate) landing_selection_taken: bool,
    /// The Origin the event says is newer than this Client.
    pub(crate) newer: Option<Outlook>,
}

impl ClientModel {
    /// Takes an event of the Client's own Server's lifecycle stream, the
    /// Landing intending a new Worktree where `worktree_intended`.
    pub(crate) fn take_lifecycle_event(
        &mut self,
        event: &ManagedEvent,
        worktree_intended: bool,
    ) -> ServerNews {
        self.take_departure(&Outlook::Local, event);
        // The stream belongs to the local Server; a Remote Outlook keeps only
        // what the Sidebar lists of it, which the Sidebar takes itself.
        if self.outlook != Outlook::Local
            && (event.moves_the_session_catalog()
                || matches!(event, ManagedEvent::SkillCatalogUpdated(_)))
        {
            return ServerNews::default();
        }
        self.take_news(&Outlook::Local, event, worktree_intended)
    }

    /// Takes an event of `origin`'s catalog stream.
    pub(crate) fn take_catalog_event(
        &mut self,
        origin: &Outlook,
        event: &ManagedEvent,
    ) -> ServerNews {
        match event {
            // A change passed over is the Origin's own news, whichever Outlook
            // the reader is turned toward.
            ManagedEvent::ChangeSkipped => {
                return ServerNews {
                    newer: Some(origin.clone()).filter(|origin| *origin != Outlook::Local),
                    ..ServerNews::default()
                };
            }
            ManagedEvent::ModelCatalog(_) | ManagedEvent::WorkspaceListing(_) => {
                return ServerNews::default();
            }
            _ => {}
        }
        self.take_departure(origin, event);
        // Reachability is the Origin's own, whether or not the Outlook is
        // turned toward it: a Remote that stops answering blocks what goes to
        // that Remote and nothing else.
        self.take_origin_reachability(origin, event);
        if matches!(
            event,
            ManagedEvent::Recovering(_) | ManagedEvent::RemoteRecovered
        ) {
            return ServerNews::default();
        }
        if origin != &self.outlook {
            return ServerNews::default();
        }
        self.take_news(origin, event, false)
    }

    /// What an event of the Server the Outlook is turned toward says of the
    /// Client's own Server, its Settings and the open Session.
    fn take_news(
        &mut self,
        origin: &Outlook,
        event: &ManagedEvent,
        worktree_intended: bool,
    ) -> ServerNews {
        // A fatal error is the managed Client's own, whichever way it reached
        // the Client, so it is the Client's own Server's to take.
        let lifecycle_origin = if matches!(event, ManagedEvent::Fatal(_)) {
            &Outlook::Local
        } else {
            origin
        };
        let mut news = ServerNews {
            lifecycle: Some(self.take_lifecycle(lifecycle_origin, event)),
            ..ServerNews::default()
        };
        match event {
            ManagedEvent::Connected(health) => {
                if news.lifecycle == Some(Lifecycle::Connected { replaced: true }) {
                    let (ended, released) = self.server_replaced(worktree_intended);
                    news.ended = ended;
                    news.released = released;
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
    /// A Prompt this Client holds as pending is let go of as it stands; the
    /// rule that hands one the new Server does not hold back to its writer
    /// comes here (#836).
    fn server_replaced(
        &mut self,
        worktree_intended: bool,
    ) -> (Option<SessionReference>, Option<ProvisionalSession>) {
        let mut released = None;
        if worktree_intended && let Some(prompt_id) = self.pending_prompt_id() {
            released = self.fail_pending_submission(prompt_id, PREPARATION_INTERRUPTED.to_owned());
        }
        let ended = self.open.reference().cloned();
        if let Some(reference) = &ended {
            self.drafts.recover_session_to_landing(reference.clone());
            self.drop_view(reference);
            self.submissions.forget_steers_to(reference);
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
    /// past, and the Landing's selection remembered there is forgotten.
    pub(crate) fn end_pairing(&mut self, outlook: &Outlook) {
        self.end_recovery(outlook);
        self.forget_landing_selection(outlook);
    }

    /// The Remote the Outlook is turned toward failed for good, which the
    /// composer line says.
    pub(crate) fn settle_remote_failure(&mut self, message: String) {
        let outlook = self.outlook.clone();
        self.end_recovery(&outlook);
        self.say(message);
    }
}
