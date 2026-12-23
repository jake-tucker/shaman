//! Where each window's Landing stands, and what the phone remembers of where
//! one was last stood (ADR-0129).
//!
//! Each window's Landing has an Origin and a Workspace of its own, a
//! [`WindowLanding`], which only its reader's choice of where to begin moves:
//! a Remote chosen on the Landing, or a Workspace in the picker opened from
//! it. Opening a Session, narrowing a listing and pairing move none. Three
//! things stand one somewhere nobody chose: while the phone holds one Remote
//! there is nowhere else, so a Landing that stands nowhere stands there; one
//! whose Remote's Pairing ends goes to the Remote last chosen that is still
//! held, or to none; and one whose Remote and the phone come to be too old
//! for each other goes to the one chosen before it that can be spoken with,
//! else to another that can, as [`apart`] says, and stays where none can.
//! That is no choice, so it changes nothing remembered, and a window made
//! once the two work together again stands there.
//!
//! The phone remembers the Remote last chosen, the Workspace last chosen on
//! each and one Agent for them all, by whichever window, in
//! [`RememberedLandings`]. A window reads them as it is made, and one already
//! open is moved by no other's choice.
//!
//! A Landing brought to a Remote and to no Workspace of it finds one there
//! itself, as [`finding`] says, and begins nothing until it has. So does one
//! nobody moves there, as a new window's: what is remembered is where it
//! looks first, and may be gone.

pub(crate) mod apart;
pub(crate) mod finding;

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, Weak},
};

use serde::{Deserialize, Serialize};
use shaman_client_model::{
    landing::place::Way, remote_access::RemoteAccess, repository_address::RepositoryAddress,
};
use shaman_pairing::{Redeemer, StoredRemote};
use shaman_protocol::{AgentSelection, Workspace, WorkspaceId};
use tokio::sync::watch;

use crate::remotes;

/// Where a window's Landing stands: at a Remote, or at none of those held,
/// and nowhere at all while the phone holds none, when the app offers pairing
/// alone.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum LandingOrigin {
    Nowhere,
    /// The phone holds Remotes, and the reader has yet to choose among them.
    Unchosen {
        begins_in: BeginsIn,
    },
    Remote {
        /// The name this phone knows the Remote by.
        name: String,
        /// Where a Session begun now would begin, or that none may there.
        begins_in: BeginsIn,
    },
}

impl LandingOrigin {
    /// Where a Session begun now would begin, while the phone holds a Remote.
    pub(crate) fn begins_in(&self) -> Option<&BeginsIn> {
        match self {
            Self::Nowhere => None,
            Self::Unchosen { begins_in } | Self::Remote { begins_in, .. } => Some(begins_in),
        }
    }
}

/// Where a Session begun now would begin, as the bottom bar says it: what
/// leads, over where, which is kept to one line however long, and the two as
/// one sentence, as it is spoken.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct BeginsIn {
    pub lead: String,
    pub place: String,
    pub said: String,
    /// Whether any Remote held lets this phone begin a Session, so the
    /// new-session screen is worth opening: where the one its Landing stands
    /// at does not, it says why, and offers the others' Workspaces.
    pub can_begin: bool,
}

impl BeginsIn {
    fn saying(lead: &str, place: String, can_begin: bool) -> Self {
        Self {
            lead: lead.to_owned(),
            said: format!("{lead} {place}"),
            place,
            can_begin,
        }
    }

    /// New Sessions beginning in the Remote `remote`, in its Workspace
    /// `workspace` where the Landing stands in one.
    pub fn remote(remote: &str, workspace: Option<&str>) -> Self {
        let place = match workspace {
            Some(workspace) => format!("{remote} · {workspace}"),
            None => remote.to_owned(),
        };
        Self::saying("New sessions begin in", place, true)
    }

    /// No Session beginning on the Remote `remote`, which `tag` says why of,
    /// as its Grant last said, though one may elsewhere where `can_begin`.
    fn nowhere_on(remote: &str, tag: Option<&str>, can_begin: bool) -> Self {
        let place = std::iter::once(remote)
            .chain(tag)
            .collect::<Vec<_>>()
            .join(" · ");
        Self::saying("No new sessions on", place, can_begin)
    }

    /// New Sessions beginning at no Remote until one is chosen.
    fn unchosen(can_begin: bool) -> Self {
        Self::saying(
            "New sessions begin",
            "where you choose".to_owned(),
            can_begin,
        )
    }
}

/// A Workspace of a Remote, as a Landing stands in it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct LandingPlace {
    /// Its identity on the Remote.
    pub id: WorkspaceId,
    /// Its path on the Remote, as the Remote spells it.
    pub path: PathBuf,
    /// Its name, as the Remote names it.
    pub name: String,
    /// The URL its Repository was cloned from, as the Remote lists it, any
    /// credentials in it redacted there: what a Clone of it elsewhere is
    /// known by while the Remote says nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloned_from: Option<String>,
}

impl LandingPlace {
    /// `workspace`, as a Remote lists it, which calls it `name`.
    pub fn of(workspace: &Workspace, name: String) -> Self {
        Self {
            id: workspace.id.clone(),
            path: workspace.path.clone(),
            name,
            cloned_from: workspace
                .repository
                .as_ref()
                .and_then(|repository| repository.origin_url.clone()),
        }
    }

    /// It as the Workspace a Remote would list, as far as it says.
    pub fn workspace(&self) -> Workspace {
        Workspace {
            id: self.id.clone(),
            ..Workspace::directory(self.path.clone())
        }
    }
}

/// What the phone remembers of where a Landing was last stood, by any window,
/// each Remote by its key's fingerprint, which no renaming changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct RememberedLandings {
    /// The Remotes chosen, the last first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    remotes: Vec<String>,
    /// The Workspace last chosen on each.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    workspaces: BTreeMap<String, LandingPlace>,
    /// The Agent last chosen, on whichever Remote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent: Option<AgentSelection>,
}

impl RememberedLandings {
    fn choose_remote(&mut self, remote: &str) {
        self.remotes.retain(|chosen| chosen != remote);
        self.remotes.insert(0, remote.to_owned());
    }

    fn choose_workspace(&mut self, remote: &str, workspace: LandingPlace) {
        self.choose_remote(remote);
        self.workspaces.insert(remote.to_owned(), workspace);
    }

    /// Forgets the Remote `remote`, whose Pairing ended.
    fn forget(&mut self, remote: &str) {
        self.remotes.retain(|chosen| chosen != remote);
        self.workspaces.remove(remote);
    }

    /// The Remote last chosen that `held` still holds.
    fn last_chosen(&self, held: &[StoredRemote]) -> Option<&String> {
        self.remotes
            .iter()
            .find(|chosen| find(held, chosen).is_some())
    }
}

fn find<'a>(held: &'a [StoredRemote], fingerprint: &str) -> Option<&'a StoredRemote> {
    held.iter()
        .find(|stored| stored.remote.fingerprint == fingerprint)
}

/// Where one window's Landing stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Place {
    /// The Remote, by its key's fingerprint.
    remote: Option<String>,
    workspace: Option<LandingPlace>,
    /// How it came to a Remote it has yet to find a Workspace of, while it
    /// looks for one.
    finding: Option<Way>,
    /// The Repository it left for a Remote where nothing was found, which it
    /// still leaves as it is moved on.
    left: Option<RepositoryAddress>,
    /// How many times it has been stood somewhere, so that what was found or
    /// asked for one stand is no part of the next.
    stands: u64,
    /// The Remote it is to move to, by its fingerprint, once that is heard to
    /// speak with the phone.
    asking: Option<Asking>,
    /// How many Remotes it has asked so.
    askings: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Asking {
    remote: String,
    id: u64,
}

impl Place {
    fn stand(&mut self, remote: Option<String>, workspace: Option<LandingPlace>, way: Way) {
        self.finding = (remote.is_some() && workspace.is_none()).then_some(way);
        self.left = None;
        self.remote = remote;
        self.workspace = workspace;
        self.stands += 1;
        self.asking = None;
    }

    /// Stands it where a Landing nobody moves begins: at the Remote `remote`,
    /// to find a Workspace there, the last chosen first, which may be gone
    /// since.
    fn stand_at_home(&mut self, remote: Option<String>) {
        self.stand(remote, None, Way::Home);
    }

    /// Moves it off a Remote it can begin nothing on, as nobody chose, to
    /// begin at the Remote `remote`: what its reader has since chosen is
    /// still asked.
    fn sent_to(&mut self, remote: String) {
        let asking = self.asking.take();
        self.stand_at_home(Some(remote));
        self.asking = asking;
    }
}

/// Where a Landing stands, as what draws it and what it begins read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stands {
    /// The Remote, by its key's fingerprint.
    pub fingerprint: String,
    /// The Remote, by the name it goes by now.
    pub remote: String,
    pub workspace: Option<LandingPlace>,
    /// Whether it is still finding a Workspace there.
    pub finding: bool,
}

/// One window's Landing, while the window lives.
pub(crate) struct WindowLanding {
    place: watch::Sender<Place>,
    /// The Agent chosen on it, or by the last window to choose one as this
    /// one was made.
    agent: watch::Sender<Option<AgentSelection>>,
    shown: watch::Sender<LandingOrigin>,
    /// Which Remote, by its key's fingerprint, and which Workspace `shown` was
    /// last told of, two of which may read alike.
    told_of: Mutex<(Option<String>, Option<WorkspaceId>)>,
}

impl WindowLanding {
    /// Where it stands, as the bottom bar says it, now, on every change of
    /// that, and as it comes to stand elsewhere, however alike the two read.
    pub fn origin(&self) -> watch::Receiver<LandingOrigin> {
        self.shown.subscribe()
    }

    /// Moves on each time it is stood somewhere, or finds or asks after
    /// somewhere to stand.
    pub fn moved(&self) -> watch::Receiver<Place> {
        self.place.subscribe()
    }

    /// The Remote it stands at, by its key's fingerprint.
    pub fn stands_at(&self) -> Option<String> {
        self.place.borrow().remote.clone()
    }

    pub fn agent(&self) -> watch::Receiver<Option<AgentSelection>> {
        self.agent.subscribe()
    }

    /// The Remote being asked whether it speaks with the phone, that it may
    /// move there.
    pub fn asking(&self) -> Option<String> {
        Some(self.place.borrow().asking.as_ref()?.remote.clone())
    }

    /// Notes that the Remote `remote` is being asked whether it speaks with
    /// the phone, in place of any asked before. Answers which asking it is.
    pub fn ask(&self, remote: &str) -> u64 {
        let mut asked = 0;
        self.place.send_modify(|place| {
            place.askings += 1;
            asked = place.askings;
            place.asking = Some(Asking {
                remote: remote.to_owned(),
                id: asked,
            });
        });
        asked
    }

    /// Ends the asking `asked`: whether its answer is still wanted, nothing
    /// else having been chosen and the reader not having left.
    pub fn asked(&self, asked: u64) -> bool {
        self.place.send_if_modified(|place| {
            let wanted = place
                .asking
                .as_ref()
                .is_some_and(|asking| asking.id == asked);
            if wanted {
                place.asking = None;
            }
            wanted
        })
    }

    /// The reader left what they chose from: no answer moves it any more.
    pub fn stop_asking(&self) {
        self.place
            .send_if_modified(|place| place.asking.take().is_some());
    }

    /// Which stand it is on now, as [`Self::found`] is told it.
    #[cfg(test)]
    pub fn stand(&self) -> u64 {
        self.place.borrow().stands
    }

    /// Stands it in `workspace`, found for its stand `stands`, or in none
    /// where nothing was; nothing where it was stood elsewhere since.
    pub fn found(&self, stands: u64, workspace: Option<LandingPlace>) -> bool {
        self.place.send_if_modified(|place| {
            let awaited = place.stands == stands && place.finding.is_some();
            if awaited {
                let way = place.finding.take();
                if let (None, Some(Way::Chosen { leaving })) = (&workspace, way) {
                    place.left = leaving;
                }
                place.workspace = workspace;
            }
            awaited
        })
    }
}

/// What the scene keeps of where a window's Landing stands: its Remote by the
/// fingerprint of its key, and the Workspace it stands in there, where it
/// stands in one.
#[derive(Serialize, Deserialize)]
struct Kept {
    remote: String,
    workspace: Option<LandingPlace>,
}

/// Every window's Landing, and what the phone remembers for the next.
#[derive(Clone)]
pub(crate) struct Landings {
    redeemer: Redeemer,
    /// Held as a Landing is stood somewhere, from seeing which Remotes are
    /// held to its standing there, so that a Pairing ending meanwhile either
    /// is seen or finds the Landing there to move.
    remembered: Arc<Mutex<RememberedLandings>>,
    windows: Arc<Mutex<Vec<Weak<WindowLanding>>>>,
    /// Held as they are shown, so none is shown as the Remotes were held
    /// before another showing.
    showing: Arc<Mutex<()>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

impl Landings {
    pub fn new(redeemer: Redeemer, remembered: RememberedLandings) -> Self {
        Self {
            redeemer,
            remembered: Arc::new(Mutex::new(remembered)),
            windows: Arc::default(),
            showing: Arc::default(),
        }
    }

    fn held(&self) -> Vec<StoredRemote> {
        remotes::held(&self.redeemer)
    }

    /// What the phone remembers now, for its file.
    pub fn remembered(&self) -> RememberedLandings {
        locked(&self.remembered).clone()
    }

    /// The Workspace last chosen on the Remote `remote`.
    fn last_chosen_on(&self, remote: &str) -> Option<LandingPlace> {
        locked(&self.remembered).workspaces.get(remote).cloned()
    }

    fn windows(&self) -> Vec<Arc<WindowLanding>> {
        locked(&self.windows)
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }

    /// The Landing of a window made now, standing where one was last stood by
    /// a choice, and moved by that window's own from then on.
    pub fn window(&self) -> Arc<WindowLanding> {
        self.stand_at_the_only_remote();
        let window = {
            let remembered = locked(&self.remembered);
            let mut place = Place::default();
            place.stand_at_home(remembered.last_chosen(&self.held()).cloned());
            let window = Arc::new(WindowLanding {
                place: watch::Sender::new(place),
                agent: watch::Sender::new(remembered.agent.clone()),
                shown: watch::Sender::new(LandingOrigin::Nowhere),
                told_of: Mutex::default(),
            });
            let mut windows = locked(&self.windows);
            windows.retain(|window| window.strong_count() > 0);
            windows.push(Arc::downgrade(&window));
            window
        };
        self.show();
        window
    }

    /// Whether a window made now would stand at the Remote `remote`.
    pub fn begins_at(&self, remote: &str) -> bool {
        locked(&self.remembered)
            .last_chosen(&self.held())
            .is_some_and(|chosen| chosen == remote)
    }

    /// Where the phone holds one Remote alone, stands there each Landing that
    /// stands nowhere, as the next will. It is remembered as chosen where none
    /// held is, so that pairing another leaves the next one standing there.
    pub fn stand_at_the_only_remote(&self) {
        let held = self.held();
        let [only] = held.as_slice() else {
            return;
        };
        let only = &only.remote.fingerprint;
        let mut remembered = locked(&self.remembered);
        if remembered.last_chosen(&held).is_none() {
            remembered.remotes.push(only.clone());
        }
        for window in self.windows() {
            window.place.send_if_modified(|place| {
                let nowhere = place.remote.is_none();
                if nowhere {
                    place.stand_at_home(Some(only.clone()));
                }
                nowhere
            });
        }
        drop(remembered);
        self.show();
    }

    /// Where `window`'s Landing stands; none where it stands at no Remote
    /// held.
    pub fn standing(&self, window: &WindowLanding) -> Option<Stands> {
        let place = window.place.borrow().clone();
        let fingerprint = place.remote?;
        Some(Stands {
            remote: find(&self.held(), &fingerprint)?.remote.name.clone(),
            fingerprint,
            workspace: place.workspace,
            finding: place.finding.is_some(),
        })
    }

    /// The Workspace `window`'s Landing leaves as its reader moves it, with
    /// the Remote it is of, by its key's fingerprint. One standing where
    /// nobody moved it, still looking first in the Workspace last chosen
    /// there, as after a cold start with that Remote quiet, leaves that one.
    pub fn leaving(&self, window: &WindowLanding) -> Option<(String, LandingPlace)> {
        let place = window.place.borrow().clone();
        let remote = place.remote?;
        let workspace = match place.finding {
            Some(Way::Home) => self.last_chosen_on(&remote),
            _ => place.workspace,
        }?;
        Some((remote, workspace))
    }

    /// Moves `window`'s Landing to the Remote `remote`, as its reader chose,
    /// to find a Workspace of it to stand in: one of the Repository `leaving`,
    /// which it leaves, before any other. One already there stays as it is.
    /// Answers whether it did: nothing moves, nor is remembered, where the
    /// Remote is held no more.
    #[must_use]
    pub fn choose_remote(
        &self,
        window: &WindowLanding,
        remote: &str,
        leaving: Option<RepositoryAddress>,
    ) -> bool {
        let mut remembered = locked(&self.remembered);
        if find(&self.held(), remote).is_none() {
            return false;
        }
        remembered.choose_remote(remote);
        window.place.send_modify(|place| {
            if place.remote.as_deref() == Some(remote) {
                place.asking = None;
                return;
            }
            // One yet to stand anywhere where it came to, or that found nowhere
            // there, still leaves where it was before that.
            let way = match (place.finding.take(), place.left.take()) {
                (Some(way @ Way::Chosen { leaving: Some(_) }), _) => way,
                (_, Some(left)) => Way::Chosen {
                    leaving: Some(left),
                },
                _ => Way::Chosen { leaving },
            };
            place.stand(Some(remote.to_owned()), None, way);
        });
        drop(remembered);
        self.show();
        true
    }

    /// Stands `window`'s Landing in `workspace` of the Remote `remote`, as its
    /// reader chose. Answers whether it did, as [`Self::choose_remote`] does.
    #[must_use]
    pub fn choose_workspace(
        &self,
        window: &WindowLanding,
        remote: &str,
        workspace: LandingPlace,
    ) -> bool {
        let mut remembered = locked(&self.remembered);
        if find(&self.held(), remote).is_none() {
            return false;
        }
        remembered.choose_workspace(remote, workspace.clone());
        window.place.send_modify(|place| {
            place.stand(Some(remote.to_owned()), Some(workspace), Way::Home);
        });
        drop(remembered);
        self.show();
        true
    }

    /// Has `window`'s Landing begin Sessions with `agent`, as its reader
    /// chose, on whichever Remote offers it.
    pub fn choose_agent(&self, window: &WindowLanding, agent: AgentSelection) {
        locked(&self.remembered).agent = Some(agent.clone());
        window.agent.send_replace(Some(agent));
    }

    /// Has `window`'s Landing begin Sessions with whichever Agent the Server
    /// gives, what the phone remembers standing.
    pub fn leave_agent(&self, window: &WindowLanding) {
        window.agent.send_replace(None);
    }

    /// Forgets the Remote `remote`, whose Pairing ended: each Landing that
    /// stood there goes to the Remote last chosen that is still held, or to
    /// none, and no other moves.
    pub fn leave(&self, remote: &str) {
        let mut remembered = locked(&self.remembered);
        let held = self.held();
        remembered.forget(remote);
        let next = remembered.last_chosen(&held);
        for window in self.windows() {
            window.place.send_if_modified(|place| {
                if place
                    .asking
                    .as_ref()
                    .is_some_and(|asking| asking.remote == remote)
                {
                    place.asking = None;
                }
                let stood_there = place.remote.as_deref() == Some(remote);
                if stood_there {
                    place.stand_at_home(next.cloned());
                }
                stood_there
            });
        }
        drop(remembered);
        self.stand_at_the_only_remote();
        self.show();
    }

    /// Moves `window`'s Landing off the Remote `remote`, which the phone can
    /// no longer speak with, to the one chosen before it that `speaks` says it
    /// can, else to another held that it can, in the order they were paired:
    /// no choice, so nothing remembered changes. Answers where to, by its
    /// key's fingerprint, where it moved: it stays where there is nowhere
    /// better, or where it stands elsewhere by now.
    fn send_on(
        &self,
        window: &WindowLanding,
        remote: &str,
        speaks: impl Fn(&str) -> bool,
    ) -> Option<String> {
        let remembered = locked(&self.remembered);
        let held = self.held();
        let next = remembered
            .remotes
            .iter()
            .filter(|chosen| find(&held, chosen).is_some())
            .chain(held.iter().map(|stored| &stored.remote.fingerprint))
            .find(|next| *next != remote && speaks(next))?
            .clone();
        let moved = window.place.send_if_modified(|place| {
            let there = place.remote.as_deref() == Some(remote);
            if there {
                place.sent_to(next.clone());
            }
            there
        });
        drop(remembered);
        self.show();
        moved.then_some(next)
    }

    /// What the scene keeps of where `window`'s Landing stands now, as a plain
    /// string Swift hands back unread after a cold start; none while it stands
    /// at no Remote held.
    pub fn kept(&self, window: &WindowLanding) -> Option<String> {
        let stands = self.standing(window)?;
        serde_json::to_string(&Kept {
            remote: stands.fingerprint,
            workspace: stands.workspace,
        })
        .ok()
    }

    /// Stands `window`'s Landing back where `kept`, what the scene kept of it,
    /// says it stood, which is remembered as no choice. One whose Remote is no
    /// longer held, or that this build cannot read, moves nothing, so the
    /// Landing stands where a new window's does. Answers the Remote `kept`
    /// names, held or not, by its key's fingerprint, where it can be read.
    pub fn restore(&self, window: &WindowLanding, kept: &str) -> Option<String> {
        let kept = serde_json::from_str::<Kept>(kept).ok()?;
        let remembered = locked(&self.remembered);
        if find(&self.held(), &kept.remote).is_some() {
            window.place.send_modify(|place| match kept.workspace {
                Some(workspace) => {
                    place.stand(Some(kept.remote.clone()), Some(workspace), Way::Home);
                }
                None => place.stand_at_home(Some(kept.remote.clone())),
            });
            drop(remembered);
            self.show();
        }
        Some(kept.remote)
    }

    /// Shows where each window's Landing stands as the Remotes are held now.
    /// One whose Remote is not held this moment, as while it is paired with
    /// again, goes on showing what it did.
    pub fn show(&self) {
        let _showing = locked(&self.showing);
        let held = self.held();
        let begins = |stored: &StoredRemote| RemoteAccess::of(&stored.remote).operates();
        let any_begins = held.iter().any(begins);
        for window in self.windows() {
            let place = window.place.borrow().clone();
            let origin = match place.remote.as_ref().map(|remote| find(&held, remote)) {
                _ if held.is_empty() => LandingOrigin::Nowhere,
                None => LandingOrigin::Unchosen {
                    begins_in: BeginsIn::unchosen(any_begins),
                },
                Some(None) => continue,
                Some(Some(stored)) => {
                    let name = stored.remote.name.clone();
                    LandingOrigin::Remote {
                        begins_in: if begins(stored) {
                            BeginsIn::remote(
                                &name,
                                place
                                    .workspace
                                    .as_ref()
                                    .map(|workspace| workspace.name.as_str()),
                            )
                        } else {
                            BeginsIn::nowhere_on(
                                &name,
                                RemoteAccess::of(&stored.remote).tag().as_deref(),
                                any_begins,
                            )
                        },
                        name,
                    }
                }
            };
            let stands_at = (place.remote, place.workspace.map(|workspace| workspace.id));
            let elsewhere =
                std::mem::replace(&mut *locked(&window.told_of), stands_at.clone()) != stands_at;
            window.shown.send_if_modified(|shown| {
                let changed = *shown != origin || elsewhere;
                *shown = origin;
                changed
            });
        }
    }
}
