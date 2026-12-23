//! A window of the app: a Client of its own over the device's core.
//!
//! Each window the app shows asks the device's [`ThinClient`] for one, and
//! holds for itself what a Client holds: where its Landing stands and what
//! the Landing says, its listing's scope, search and shelf, a Workspace
//! Picker's search, and which notices it has said. Everything else is the
//! device's, one for the phone however many windows it shows: the identity and
//! the name, the Pairings, relay logins and connections, what each Remote
//! says, the front, and every draft, which a window reads and writes through
//! here but never holds.

use std::sync::Arc;

use tokio::sync::watch;

use shaman_protocol::AgentSelection;

use crate::{
    ActError, Draft, DraftListener, LandingListener, LandingOriginListener, ListingListener,
    NoticeListener, OpenSession, PairingOutcome, PreparePairingOutcome, Subscription, ThinClient,
    TryInstead, WorkspacesListener, beginning,
    landing::{Stands, WindowLanding},
    listing::ListingView,
    models::{Choosing, Offer, OptionSet},
    notices::WindowNotices,
    pairing, session,
};

/// What one window holds for itself, while it lives.
pub(crate) struct Window {
    /// Which window it is, of all the core has handed out.
    pub(crate) id: u64,
    /// Where its Landing stands, and the Agent chosen on it.
    pub(crate) landing: Arc<WindowLanding>,
    /// The listing as this window narrows it.
    pub(crate) view: ListingView,
    pub(crate) notices: WindowNotices,
    /// What its Landing says of a Session begun from it and left before its
    /// Server was seen holding it.
    pub(crate) landing_note: Arc<watch::Sender<Option<String>>>,
    /// What its Workspace Picker is searched for, until it is opened again.
    pub(crate) workspace_query: watch::Sender<String>,
    /// The new-session screen its Landing was last followed for, as Swift
    /// tells one from another: what is searched for is that screen's.
    pub(crate) landing_screen: std::sync::Mutex<String>,
    /// What its model selector's sheet is searched for.
    pub(crate) model_query: watch::Sender<String>,
    /// Whether it was handed back where its scene kept its Landing, as it was
    /// made.
    pub(crate) handed_back: bool,
    /// Shared device-wide visibility tracker (cleaned up automatically on drop).
    pub(crate) visibility: Arc<crate::recovery::DeviceVisibility>,
}

impl Drop for Window {
    fn drop(&mut self) {
        self.visibility.remove_window(self.id);
    }
}

/// What a window's model selector chooses among.
pub(crate) struct ModelsChosenAmong {
    /// The Remote the window's Landing stands at, by name.
    pub remote: String,
    pub offer: Offer,
    /// What was last chosen on whichever Remote, where anything was.
    pub chosen: Option<AgentSelection>,
    /// The combinations kept for the Remote, the latest first.
    pub recents: Vec<AgentSelection>,
}

impl ModelsChosenAmong {
    fn choosing(&self) -> Choosing<'_> {
        Choosing {
            chosen: self.chosen.as_ref(),
            recents: &self.recents,
            query: "",
        }
    }
}

/// One window of the app over the device's core, which it holds open.
#[derive(uniffi::Object)]
pub struct ThinClientWindow {
    device: Arc<ThinClient>,
    window: Arc<Window>,
}

impl ThinClientWindow {
    pub(crate) fn new(device: Arc<ThinClient>, window: Arc<Window>) -> Arc<Self> {
        Arc::new(Self { device, window })
    }
}

#[cfg(test)]
impl ThinClientWindow {
    pub(crate) fn window(&self) -> &Window {
        &self.window
    }

    pub(crate) fn landing(&self) -> &WindowLanding {
        &self.window.landing
    }
}

impl ThinClientWindow {
    /// What this window's model selector chooses among; gone where its
    /// Landing stands none.
    fn models(&self) -> Result<ModelsChosenAmong, ActError> {
        self.device
            .inner
            .choosing(&self.window)
            .ok_or_else(|| ActError::Gone {
                message: "No model can be chosen here now".to_owned(),
            })
    }

    /// Holds `chosen` as what is chosen on this window's Landing, none
    /// standing for the Server's own, and has the phone remember it for the
    /// next. The Server's own is held by its name, as another Server's may be
    /// another.
    fn choose(&self, among: &ModelsChosenAmong, chosen: Option<AgentSelection>) {
        let inner = self.device.inner.clone();
        let Some(chosen) = chosen.or_else(|| among.offer.standing(None)) else {
            return;
        };
        inner.landings.choose_agent(&self.window.landing, chosen);
        self.device
            .runtime()
            .spawn(async move { inner.remember_landings().await });
    }

    /// Whether this window's Landing may move to the Remote whose key's
    /// fingerprint is `remote`: refused, saying why, where it cannot, and
    /// false where something else was chosen, or what it was chosen from was
    /// left, while it was asked.
    async fn may_begin_on(&self, remote: &str) -> Result<bool, ActError> {
        let inner = self.device.inner.clone();
        let window = self.window.clone();
        let remote = remote.to_owned();
        self.device
            .run(async move { inner.may_begin_on(&window.landing, &remote).await })
            .await?
    }

    fn set_option(&self, option: &str, value: OptionSet<'_>) -> Result<(), ActError> {
        let among = self.models()?;
        let chosen = among.offer.setting(among.chosen.as_ref(), option, value)?;
        self.choose(&among, chosen);
        Ok(())
    }
}

#[uniffi::export]
impl ThinClientWindow {
    /// Tells `listener` where this window's Landing stands now, and again on
    /// every change, one that reads alike included, until the subscription is
    /// cancelled.
    pub fn watch_landing_origin(
        &self,
        listener: Arc<dyn LandingOriginListener>,
    ) -> Arc<Subscription> {
        self.device
            .watch(self.window.landing.origin(), move |origin| {
                listener.changed(origin);
            })
    }

    /// Tells `listener` what this window's listing shows now, and again on
    /// every change, until the subscription is cancelled.
    pub fn watch_listing(&self, listener: Arc<dyn ListingListener>) -> Arc<Subscription> {
        self.device
            .watch(self.window.view.listing(), move |listing| {
                listener.changed(listing);
            })
    }

    /// Tells `listener` what the core says of its own accord in this window
    /// now, beside what an act's failure says, and again on every change,
    /// until the subscription is cancelled: shown in the banner an act's
    /// failure is, until Swift says, by [`Self::notice_seen`], that it was
    /// seen. Each window says each for itself.
    pub fn watch_notices(&self, listener: Arc<dyn NoticeListener>) -> Arc<Subscription> {
        // Followed, the window stands, and says what was said as none stood.
        self.device.inner.stands(&self.window);
        self.device
            .inner
            .listing
            .notices()
            .stands(&self.window.notices);
        self.device
            .watch(self.window.notices.shown(), move |notice| {
                listener.changed(notice);
            })
    }

    /// Hears that the notice `id` names has been seen in this window, so its
    /// next is shown. This window never says it again.
    pub fn notice_seen(&self, id: u64) {
        self.window.notices.seen(id);
    }

    /// The unsent text of the composer of the Session `session` names, or of
    /// the Landing's under the key it names, asked for when its screen
    /// appears, with the version of it Swift hands back with each change:
    /// the device's, kept from one run to the next, whichever window wrote
    /// it last.
    pub fn draft(&self, session: String) -> Draft {
        self.device
            .inner
            .drafts
            .get_for(&session, Some(self.window.id))
    }

    /// Holds `text`, written over the version `version` of the draft, as the
    /// unsent text of the composer of the Session `session` names. Text the
    /// core gave back since that version stands ahead of it, and the
    /// draft's listeners are told. It is written to the directory a moment
    /// after the last change, and as the app leaves the front.
    pub fn set_draft(&self, session: String, text: String, version: u64) {
        let inner = &self.device.inner;
        // The Landing's is written for the Remote this window's stands at, and
        // dropped with it.
        let remote = (session == beginning::LANDING_DRAFT)
            .then(|| self.window.landing.stands_at())
            .flatten();
        inner
            .drafts
            .set_for(&session, text, version, remote, Some(self.window.id));
    }

    /// Tells `listener` the draft of the composer of the Session `session`
    /// names now, and again each time the core changes it on its own: a
    /// Prompt whose send failed, or that a stop withdrew, given back ahead of
    /// what is written, which each field of the Session, in every window, is
    /// to put ahead of its own text.
    pub fn watch_draft(
        &self,
        session: String,
        listener: Arc<dyn DraftListener>,
    ) -> Arc<Subscription> {
        let window = self.window.id;
        self.device
            .watch(self.device.inner.drafts.changes(&session), move |held| {
                listener.changed(held.draft_for(Some(window)));
            })
    }

    /// Tells `listener` what this window's Landing shows now, where it stands,
    /// and again on every change, until the subscription is cancelled; for the
    /// new-session screen `screen` names, as Swift tells one from another:
    /// another's model sheet starts searched for nothing. A Remote being asked
    /// whether the Landing can move to it moves it nowhere once this is
    /// cancelled.
    pub fn watch_landing(
        &self,
        screen: String,
        listener: Arc<dyn LandingListener>,
    ) -> Arc<Subscription> {
        let inner = self.device.inner.clone();
        let window = self.window.clone();
        {
            let mut followed = window
                .landing_screen
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if *followed != screen {
                *followed = screen;
                window.model_query.send_replace(String::new());
            }
        }
        let mut stood = window.landing.moved();
        let mut moved = inner.listing.moved();
        let mut noted = window.landing_note.subscribe();
        let mut chosen = window.landing.agent();
        let mut searched = window.model_query.subscribe();
        let mut kept = inner.agents.subscribe();
        let task = self.device.runtime().spawn(async move {
            // Held for as long as the Landing is answered, so a Workspace is
            // resolved for it only while it is up.
            let up = inner.listing.landing_up();
            let _chosen_from = ChosenFrom(window.landing.clone());
            let mut told = None;
            let mut asked = None;
            loop {
                stood.borrow_and_update();
                moved.borrow_and_update();
                noted.borrow_and_update();
                chosen.borrow_and_update();
                searched.borrow_and_update();
                kept.borrow_and_update();
                // What a new Session would get, and what its Workspace may
                // begin on, are read again as the screen opens and as it
                // turns elsewhere; and as the Remote comes back, by its
                // reader.
                let standing = inner.landings.standing(&window.landing);
                if standing != asked {
                    if let Some(stands) = &standing
                        && asked
                            .as_ref()
                            .is_none_or(|was: &Stands| was.fingerprint != stands.fingerprint)
                    {
                        inner.listing.ask_for_agent(&stands.remote);
                    }
                    up.aim(standing.as_ref().and_then(|stands| {
                        let workspace = stands.workspace.as_ref()?;
                        Some((stands.remote.as_str(), workspace.path.as_path()))
                    }));
                    asked = standing;
                }
                let landing = inner.landing(&window);
                if told.as_ref() != Some(&landing) {
                    listener.changed(landing.clone());
                    told = Some(landing);
                }
                tokio::select! {
                    changed = stood.changed() => if changed.is_err() { break },
                    changed = moved.changed() => if changed.is_err() { break },
                    changed = noted.changed() => if changed.is_err() { break },
                    changed = chosen.changed() => if changed.is_err() { break },
                    changed = searched.changed() => if changed.is_err() { break },
                    changed = kept.changed() => if changed.is_err() { break },
                }
            }
        });
        Subscription::of(task)
    }

    /// Chooses the combination the tile `tile` of this window's Landing
    /// names, its Model and its Model Options together, for the Session
    /// begun from it next. Gone where the Landing no longer stands that
    /// tile.
    pub fn choose_model_tile(&self, tile: String) -> Result<(), ActError> {
        let among = self.models()?;
        let chosen = among.offer.tile(&tile, among.choosing())?;
        self.choose(&among, chosen);
        Ok(())
    }

    /// Chooses the Model the row `model` of the model selector's sheet
    /// names, each of its Model Options at its own value, for the Session
    /// begun from this window's Landing next; the Model chosen already keeps
    /// what its options were set to. Refused where it cannot be chosen,
    /// saying why, and gone where it is no longer listed.
    pub fn choose_model(&self, model: String) -> Result<(), ActError> {
        let among = self.models()?;
        let chosen = among.offer.choosing_model(&model, among.chosen.as_ref())?;
        self.choose(&among, chosen);
        Ok(())
    }

    /// Sets the Model Option `option` of the Model chosen on this window's
    /// Landing to its choice `choice`. Gone where that Model no longer
    /// offers it, and forbidden where its Server does not let this phone set
    /// it.
    pub fn choose_model_option(&self, option: String, choice: String) -> Result<(), ActError> {
        self.set_option(&option, OptionSet::Choice(&choice))
    }

    /// Turns the Model Option `option` of the Model chosen on this window's
    /// Landing on or off. Gone where that Model no longer offers it, and
    /// forbidden where its Server does not let this phone set it.
    pub fn toggle_model_option(&self, option: String, on: bool) -> Result<(), ActError> {
        self.set_option(&option, OptionSet::Toggle(on))
    }

    /// Has the next Session begun from this window's Landing name no Agent, so
    /// that its Server gives it its own, as [`LandingWaits::own`] offers where
    /// its Models can't be read. The phone goes on remembering what was chosen
    /// for the windows made after.
    ///
    /// [`LandingWaits::own`]: crate::LandingWaits::own
    pub fn leave_model_to_server(&self) {
        self.device.inner.landings.leave_agent(&self.window.landing);
    }

    /// Searches the model selector's sheet by name, of Model or Provider,
    /// for `text`, until another new-session screen follows the Landing; an
    /// empty one searches for nothing.
    pub fn search_models(&self, text: String) {
        self.window.model_query.send_replace(text);
    }

    /// Tells `listener` what this window's Workspace Picker shows now,
    /// searched for nothing, and again on every change, until the
    /// subscription is cancelled: every Remote's Workspaces, the one the
    /// Landing stands in ticked.
    pub fn watch_workspaces(&self, listener: Arc<dyn WorkspacesListener>) -> Arc<Subscription> {
        let inner = self.device.inner.clone();
        let window = self.window.clone();
        // Each time the picker opens, it opens unsearched, and asks every
        // Remote for its Workspaces afresh.
        window.workspace_query.send_replace(String::new());
        inner.listing.ask_for_workspaces();
        let mut stood = window.landing.moved();
        let mut moved = inner.listing.moved();
        let mut query = window.workspace_query.subscribe();
        let task = self.device.runtime().spawn(async move {
            let _chosen_from = ChosenFrom(window.landing.clone());
            let mut told = None;
            loop {
                stood.borrow_and_update();
                moved.borrow_and_update();
                let searched = query.borrow_and_update().clone();
                let standing = inner.landings.standing(&window.landing);
                let picker = inner.listing.workspaces(
                    standing.as_ref().and_then(|stands| {
                        let workspace = stands.workspace.as_ref()?;
                        Some((stands.fingerprint.as_str(), &workspace.id))
                    }),
                    &searched,
                );
                if told.as_ref() != Some(&picker) {
                    listener.changed(picker.clone());
                    told = Some(picker);
                }
                tokio::select! {
                    changed = stood.changed() => if changed.is_err() { break },
                    changed = moved.changed() => if changed.is_err() { break },
                    changed = query.changed() => if changed.is_err() { break },
                }
            }
        });
        Subscription::of(task)
    }

    /// Searches this window's Workspace Picker by name for `text`, until it
    /// is opened again; an empty one searches for nothing.
    pub fn search_workspaces(&self, text: String) {
        self.window.workspace_query.send_replace(text);
    }

    /// Moves this window's Landing to the Remote `remote`, as a row of the
    /// Landing's Remotes hands it back, to find a Workspace of it to stand in,
    /// and has the phone remember it for the next. One Unreachable may be
    /// chosen; one that it and the phone can no longer work together across is
    /// asked again there and then, and refused, naming the side to update,
    /// unless it answers. What is written on the Landing stays.
    pub async fn choose_remote(&self, remote: String) -> Result<(), ActError> {
        if !self.may_begin_on(&remote).await? {
            return Ok(());
        }
        let inner = &self.device.inner;
        let landing = &self.window.landing;
        let leaving = inner.landings.standing(landing).and_then(|stands| {
            inner
                .listing
                .repository(&stands.fingerprint, stands.workspace.as_ref()?)
        });
        if !inner.landings.choose_remote(landing, &remote, leaving) {
            return Err(crate::remotes::gone());
        }
        self.landing_moved(remote).await
    }

    /// Stands this window's Landing in the Workspace a row of the Workspace
    /// Picker hands back, so the next Session begun in it begins there, and
    /// has the phone remember it for the next. Refused where its Server cannot
    /// read it, or where its Remote may not be chosen, as
    /// [`Self::choose_remote`] says.
    pub async fn choose_workspace(&self, workspace: String) -> Result<(), ActError> {
        let inner = &self.device.inner;
        let (remote, workspace) = inner.listing.choosing(&workspace)?;
        if !self.may_begin_on(&remote).await? {
            return Ok(());
        }
        if !inner
            .landings
            .choose_workspace(&self.window.landing, &remote, workspace)
        {
            return Err(crate::remotes::gone());
        }
        self.landing_moved(remote).await
    }

    /// Begins a Session with the Prompt `text` where this window's Landing
    /// stands, on its Workspace's main Worktree or, where `new_worktree`, in
    /// a new one its Server prepares first, under an identity the core
    /// chooses, and opens it at once as the Provisional Session for the
    /// Landing's screen to turn into: until its Server answers with the
    /// Session it made, which replaces it in place, or refuses it, which
    /// stands in its conversation. The beginning goes on whatever becomes of
    /// the screen, as an act under way. Refused at once where nothing is
    /// written, where the Landing stands in no Workspace or is still finding
    /// one, where it is a bare Repository, or where a new Worktree is asked of a
    /// Workspace the Landing offers none in.
    pub fn begin_session(
        &self,
        text: String,
        new_worktree: bool,
    ) -> Result<Arc<OpenSession>, ActError> {
        let inner = &self.device.inner;
        let text = text.trim().to_owned();
        if text.is_empty() {
            return Err(ActError::Invalid {
                message: "Write something to send".to_owned(),
            });
        }
        let landing = inner.landing(&self.window);
        let Some(Stands {
            fingerprint,
            workspace: Some(workspace),
            ..
        }) = inner.landings.standing(&self.window.landing)
        else {
            return Err(ActError::Invalid {
                message: landing
                    .finding
                    .or(landing.asks)
                    .unwrap_or_else(|| beginning::FINDING.to_owned()),
            });
        };
        let session_id = shaman_protocol::SessionId::new();
        let reference = format!("{fingerprint}/{session_id}");
        let origin = inner
            .listing
            .opening(&reference)
            .and_then(|opening| opening.listed.origin);
        let place = origin
            .into_iter()
            .chain([workspace.name.clone()])
            .collect::<Vec<_>>()
            .join(" · ");
        if let Some(withheld) = landing.withheld {
            return Err(ActError::Forbidden { message: withheld });
        }
        if let Some(working_copy) = landing.working_copy {
            return Err(ActError::Invalid {
                message: working_copy,
            });
        }
        // Asked apart from what the Landing shows, which says a nearer reason
        // first: another Agent is begun with in silence for none.
        if let Some(waits) = inner.waits(&self.window) {
            return Err(ActError::Invalid {
                message: waits.words,
            });
        }
        if new_worktree && landing.worktree.is_none() {
            return Err(ActError::Invalid {
                message: "No new worktree can be made in this workspace".to_owned(),
            });
        }
        // Kept in the Landing's draft until its Server answers with the
        // Session, so it is there the next run should the app end first.
        let sent = inner
            .drafts
            .sending(beginning::LANDING_DRAFT, &text, Some(fingerprint.clone()));
        // Its own composer's draft is not dropped by a listing that does not
        // hold it yet.
        inner.drafts.beginning(&reference);
        let provisional =
            beginning::Provisional::new(session_id, workspace.path.clone(), text, place)
                .sent_from_landing(sent);
        let provisional = if new_worktree {
            provisional.in_new_worktree()
        } else {
            provisional
        };
        // On the Agent chosen, where the Landing stands a selector and its
        // Remote still offers what was chosen; left to its Server otherwise.
        let provisional = match inner.choosing(&self.window) {
            Some(among) => {
                // Once its Server holds it, the combination it runs on is
                // kept among the Remote's latest, which its tiles stand from
                // then on: a beginning refused, or never answered, keeps
                // nothing.
                let provisional = provisional.on(among.offer.named(among.chosen.as_ref()));
                match among.offer.standing(among.chosen.as_ref()) {
                    Some(used) => {
                        let keeping = Arc::downgrade(inner);
                        let runtime = self.device.runtime().handle().clone();
                        let (remote, offer) = (among.remote, among.offer);
                        provisional.keeping(used, move |used| {
                            let Some(keeping) = keeping.upgrade() else {
                                return;
                            };
                            let (remote, offer) = (remote.clone(), offer.clone());
                            runtime.spawn(async move {
                                if let Err(error) = keeping
                                    .change_record(move |record| {
                                        record.began_with(&remote, used, &offer);
                                    })
                                    .await
                                {
                                    tracing::warn!(
                                        "the agent a session began with was not kept: {error}"
                                    );
                                }
                            });
                        })
                    }
                    None => provisional,
                }
            }
            None => provisional,
        };
        // A Session begun anew says nothing more of one left before.
        self.window.landing_note.send_replace(None);
        Ok(session::begin(
            self.device.runtime().handle(),
            &inner.listing,
            &reference,
            self.device.pacing(),
            self.device.asked(&self.window),
            provisional,
        ))
    }

    /// Opens the Session `session` names for a screen pushed to read it,
    /// framed at once by what the listing knows of it, and read from the
    /// Remote it lives on, wherever this window's Landing stands. Closing it
    /// cancels nothing on the Server.
    pub fn open_session(&self, session: String) -> Arc<OpenSession> {
        let inner = &self.device.inner;
        session::open(
            self.device.runtime().handle(),
            &inner.listing,
            &session,
            self.device.pacing(),
            self.device.asked(&self.window),
        )
    }

    /// Opens the Session `session` names for a screen pushed from inside the
    /// tree of the Session `within` references, as an entry of its tree or a
    /// row of its Turn's work leads to it, framed at once by what the listing
    /// knows of it. One living on another Server than the one heading that
    /// tree shows that tree as its own, steps back to the Session it was
    /// pushed over should this phone's Pairing with that Server end, and says
    /// so. Closing it cancels nothing on the Server.
    pub fn open_session_within(&self, session: String, within: String) -> Arc<OpenSession> {
        session::open_within(
            self.device.runtime().handle(),
            &self.device.inner.listing,
            &session,
            &within,
            self.device.pacing(),
            self.device.asked(&self.window),
        )
    }

    /// Expands or collapses this window's settled shelf.
    pub fn toggle_settled(&self) {
        self.window.view.toggle_settled();
    }

    /// The top-level Session the main view is for, including while in its tree.
    pub fn set_listing_open_session(&self, session: Option<String>) {
        self.window.view.set_open_session(session);
    }

    /// Binds this window to its UIKit `UIWindowScene` identifier so its
    /// foreground/background visibility follows that scene individually across
    /// multi-window layouts (ADR-0123).
    pub fn bind_scene(&self, scene_id: String) {
        self.window
            .visibility
            .bind_window_scene(self.window.id, scene_id);
    }

    /// Reports the actual Session currently visible in this window
    /// (`"<remote_fingerprint>/<session_id>"`), or `None` when showing only a
    /// listing or unsubmitted Landing (ADR-0123). Counts the actual session
    /// origin wherever this window's Landing stands, and counts settled readers;
    /// listings alone are idle. Kept strictly separate from the server's Viewed record.
    pub fn set_visible_session(&self, session: Option<String>) {
        self.window
            .visibility
            .set_window_visible_session(self.window.id, session);
    }

    /// Brings up the next of the settled shelf's rows in this window, while
    /// it lives.
    pub fn show_more_settled(&self) {
        self.window.view.show_more();
    }

    /// Narrows this window's listing to the scope `scope` names, as a choice
    /// of the menu its title opens carries it, while the window lives; one
    /// naming no Remote held shows every Workspace.
    pub fn narrow_listing(&self, scope: String) {
        self.window.view.narrow(&scope);
    }

    /// Narrows this window's listing to the scope `scope` names, as Swift
    /// kept it from a listing in scene state and hands it back after a cold
    /// start. A scope that is gone shows every Workspace: one naming a Remote not
    /// held, or a Workspace its Remote no longer offers once it has said what
    /// it offers; until then it stands as handed back.
    pub fn restore_listing(&self, scope: String) {
        self.window.view.restore(&scope);
    }

    /// What the scene is to keep of where this window's Landing stands now,
    /// its Remote and the Workspace it stands in there, as a plain string
    /// Swift keeps beside the listing's scope and hands back by
    /// [`ThinClient::window`] after a cold start; none while it stands at no
    /// Remote. It changes only as [`Self::watch_landing_origin`] tells of.
    pub fn kept_landing(&self) -> Option<String> {
        self.device.inner.landings.kept(&self.window.landing)
    }

    /// Searches this window's listing by Title for `text`, while the window
    /// lives; an empty one searches for nothing.
    pub fn search_listing(&self, text: String) {
        self.window.view.search(&text);
    }

    /// Pairs with the Server `invite` is from, naming it `remote_name` and
    /// this phone `device_name`; where this phone holds that Server already,
    /// the new Pairing replaces the old. No Landing moves for it, but that one
    /// standing nowhere stands at the only Remote there is. Keeps
    /// dialling for a few seconds while no way answers, and keeps nothing
    /// where it fails.
    ///
    /// This unreviewed flow never enables network sharing on a fresh pairing
    /// and preserves any existing local choice on retained re-pairing (#1274,
    /// #1294). Use [`Self::confirm_pairing_reviewed`] when the pairing
    /// confirmation screen presented the sharing review.
    pub async fn confirm_pairing(
        &self,
        invite: String,
        remote_name: String,
        device_name: String,
    ) -> PairingOutcome {
        self.confirm_pairing_inner(invite, remote_name, device_name, None)
            .await
    }

    /// Runs authenticated `Prepare` on `invite` without spending the invite or
    /// modifying local pairing state, returning actual proposed access and both
    /// sharing choices for review before commit (#1274, #1292).
    pub async fn prepare_pairing(&self, invite: String) -> PreparePairingOutcome {
        let inner = self.device.inner.clone();
        let under_way = inner.acts.begin();
        let prepared = self.device.run(async move {
            let _under_way = under_way;
            pairing::prepare(&inner, &invite).await
        });
        prepared
            .await
            .unwrap_or_else(|error| PreparePairingOutcome::Failed {
                message: error.to_string(),
                again: TryInstead::TryAgain,
            })
    }

    /// Pairs with the Server `invite` is from after the user reviewed the
    /// phone's network sharing choice `share_connection_details` on the
    /// confirmation screen (#1274, #1294). When the server does not support
    /// per-pairing network sharing, sharing stays private.
    pub async fn confirm_pairing_reviewed(
        &self,
        invite: String,
        remote_name: String,
        device_name: String,
        share_connection_details: bool,
    ) -> PairingOutcome {
        self.confirm_pairing_inner(
            invite,
            remote_name,
            device_name,
            Some(share_connection_details),
        )
        .await
    }
}

impl ThinClientWindow {
    async fn confirm_pairing_inner(
        &self,
        invite: String,
        remote_name: String,
        device_name: String,
        reviewed_network_sharing: Option<bool>,
    ) -> PairingOutcome {
        let inner = self.device.inner.clone();
        let under_way = inner.acts.begin();
        let confirmed = self.device.run(async move {
            let _under_way = under_way;
            pairing::confirm(
                &inner,
                &invite,
                &remote_name,
                &device_name,
                reviewed_network_sharing,
            )
            .await
        });
        confirmed
            .await
            .unwrap_or_else(|error| PairingOutcome::Failed {
                message: error.to_string(),
                again: TryInstead::TryAgain,
            })
    }

    /// This window's Landing was moved to the Remote `remote` by choice: what
    /// is written on it is written for that Remote now, and the phone keeps
    /// what it remembers of the choice.
    async fn landing_moved(&self, remote: String) -> Result<(), ActError> {
        let inner = self.device.inner.clone();
        inner
            .drafts
            .written_for(beginning::LANDING_DRAFT, remote, self.window.id);
        self.device
            .run(async move { inner.remember_landings().await })
            .await
    }
}

/// Holds that a window's reader is where they choose what its Landing stands
/// on from: once they leave, nothing they chose there is waited on.
struct ChosenFrom(Arc<WindowLanding>);

impl Drop for ChosenFrom {
    fn drop(&mut self) {
        self.0.stop_asking();
    }
}
