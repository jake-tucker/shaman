//! The machine new Sessions begin on, chosen from `/connect`'s list: this machine, then each paired Remote in the
//! order the Server lists them, and beneath them the offers to answer and the ways to manage and to pair.
//!
//! The Landing says which machine it stands on first of its readings, and the list opens at that reading, which is a
//! control. Asked for where the Landing is not in view, or says no machine, it opens in the Sidebar's head instead, in
//! place of the scopes, peeking the Sidebar where it is shut. It is the same list and the same command either way.
//!
//! A machine chosen moves the Landing there and shows it. One the Landing can't be moved to is refused on its own row,
//! the list staying open and the Landing where it is; which those are, and why, is the model's to say. One the model has
//! asked again first says so on its row until it answers, and an answer to a list since closed moves nothing.

use rune::{LiveRegion, Tx};
use rune_kit::{Kit, Menu, MenuItem};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::keys::KeySurface;
use shaman_client_model::remotes::{
    RemoteChosen, choose_to_begin_on, machine_label, why_not_begin_on,
};
use shaman_protocol::{Origin, Remote, RemoteStatus};

use crate::landing::MACHINE_KEY;
use crate::platform::Platform;
use crate::run::{Ask, OwnRequest};
use crate::sessions::head::machine_item;
use crate::window::Window;

#[cfg(test)]
mod tests;

/// What heads the machines to begin on.
pub(crate) const BEGIN_ON: &str = "Begin on";

/// The pairing action at the end of the list.
pub(crate) const PAIR_HINT: &str = "Pair with a machine…";

/// What a Remote's row says while it is asked again whether new Sessions can begin on it.
const CHECKING: &str = "Checking…";

/// Element key of the Windows-only WSL item in the list.
pub(crate) const MACHINE_WSL_KEY: &str = "machine-wsl";

/// The list of machines standing open, and what closing it returns to.
#[derive(Clone, Debug)]
pub(crate) struct MachineChoice {
    /// The surface that held the keys.
    surface: KeySurface,
    /// Whether the Landing's own reading held them.
    from_reading: bool,
    place: Place,
    /// The machine last chosen that the Landing can't be moved to, and why.
    refused: Option<(Origin, String)>,
    /// The key of the Remote last chosen, while it is asked again whether the Landing can be moved there.
    asked: Option<String>,
}

impl MachineChoice {
    /// The list open at the Landing's reading, `machine` just refused as `why` says, as a scene poses it.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn refusing(machine: Origin, why: String) -> Self {
        Self {
            surface: KeySurface::Composer,
            from_reading: false,
            place: Place::Landing,
            refused: Some((machine, why)),
            asked: None,
        }
    }
}

/// Where the list stands open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Place {
    /// At the Landing's reading of its machine.
    Landing,
    /// In the Sidebar's head, the Sidebar `peeked` for it where it was shut.
    SidebarHead { peeked: bool },
}

/// The key of the entry for `origin`.
pub(crate) fn machine_key(origin: &Origin) -> String {
    match origin {
        Origin::Local => "machine-local".to_owned(),
        Origin::Remote(name) => format!("machine-remote-{name}"),
    }
}

/// `menu` with the machines to begin on, the one the Landing stands on marked, and one just refused saying why.
pub(crate) fn with_machines(window: &Window, mut menu: Menu, kit: &Kit) -> Menu {
    let landing_origin = window.model.landing_origin();
    let choice = window.machine_choice.as_ref();
    let refused = choice.and_then(|choice| choice.refused.as_ref());
    let asked = window
        .machine_being_asked()
        .map(|remote| remote.name.as_str());
    let remotes = window.model.remotes().listed();
    let remotes = remotes
        .iter()
        .map(|remote| Origin::Remote(remote.name.clone()));
    menu = menu.group_label(BEGIN_ON);
    for origin in std::iter::once(Origin::Local).chain(remotes) {
        let mut item = machine_item(window, &origin, kit);
        if let Some((_, why)) = refused.filter(|(machine, _)| *machine == origin) {
            item = item.description(why.clone()).a11y_label(why.clone());
        } else if origin.remote_name().is_some() && origin.remote_name() == asked {
            item = item
                .description(CHECKING)
                .a11y_label(format!("{}, {CHECKING}", machine_label(&origin)));
        }
        menu = menu.item(
            item.key(machine_key(&origin))
                .checked(*landing_origin == origin)
                .on_select_tx(move |window: &mut Window, tx: &mut Tx| {
                    window.choose_machine(origin.clone(), tx);
                }),
        );
    }
    menu
}

/// `menu` with what follows the machines, and the Sidebar's scopes: the offers to answer, and the ways to manage and
/// to pair.
pub(crate) fn with_access_entries(window: &Window, mut menu: Menu) -> Menu {
    menu = menu.separator();
    for machine in window.model.machines() {
        let Some(offer) = machine.held_offer() else {
            continue;
        };
        let id = offer.id;
        let label = format!("Review offer from {}", machine.label());
        menu = menu.item(
            MenuItem::new(label.clone())
                .key(format!("machine-offer-{id}"))
                .a11y_label(label)
                .on_select_tx(move |w: &mut Window, tx: &mut Tx| {
                    w.manage_from_sidebar(tx);
                    w.offer_action(id, SemanticCommandId::ConnectAcceptOffer, tx);
                }),
        );
    }
    menu = menu.item(
        MenuItem::new("Manage remote access…")
            .key("machine-manage")
            .on_select_tx(Window::manage_from_sidebar),
    );
    if window.platform == Platform::Windows {
        let wsl_label = window.model.wsl().entry_label();
        menu = menu.item(MenuItem::new(wsl_label).key(MACHINE_WSL_KEY).on_select_tx(
            |window: &mut Window, tx: &mut Tx| {
                let _ = window.run_command(SemanticCommandId::WslOpen, tx);
            },
        ));
    }
    menu.item(
        MenuItem::new(PAIR_HINT)
            .key("machine-pair-hint")
            .on_select_tx(|window: &mut Window, tx: &mut Tx| {
                window.run_command(SemanticCommandId::PairOpen, tx);
            }),
    )
}

impl Window {
    /// Whether a menu of the Sidebar's scopes or of the machines to begin on stands open, and so holds the keys.
    pub(crate) fn choosing_scope_or_machine(&self) -> bool {
        self.sidebar.choosing_scope || self.machine_choice.is_some()
    }

    /// Whether the machines stand open at the Landing's reading.
    pub(crate) fn choosing_machine_at_the_landing(&self) -> bool {
        self.machine_choice
            .as_ref()
            .is_some_and(|choice| choice.place == Place::Landing)
    }

    /// Whether the machines stand open in the Sidebar's head.
    pub(crate) fn choosing_machine_in_the_sidebar(&self) -> bool {
        self.machine_choice.is_some() && !self.choosing_machine_at_the_landing()
    }

    /// Whether the Landing is what the main view shows.
    fn landing_in_view(&self) -> bool {
        self.model.open().route().is_none()
            && self.model.provisional().is_none()
            && !self.dedicated_view_open()
    }

    /// Whether the main view shows the Landing's reading of its machine.
    fn landing_shows_its_machine(&self) -> bool {
        self.landing_in_view() && self.model.landing_says_its_machine()
    }

    /// Opens the machines to begin on, at the Landing's reading where it is in view and in the Sidebar's head where it
    /// is not, focused on the one the Landing stands on.
    pub(crate) fn choose_where_to_begin(&mut self, tx: &mut Tx) {
        if self.machine_choice.is_none() {
            let place = if self.landing_shows_its_machine() {
                Place::Landing
            } else {
                let peeked = !self.panes.sidebar.is_open() && !self.panes.sidebar.is_peeking();
                if peeked {
                    self.panes.sidebar.peek();
                }
                Place::SidebarHead { peeked }
            };
            self.sidebar.choosing_scope = false;
            self.machine_choice = Some(MachineChoice {
                surface: self.model.key_surface(),
                from_reading: tx.focus_within(MACHINE_KEY),
                place,
                refused: None,
                asked: None,
            });
        }
        tx.focus_when_shown(machine_key(self.model.landing_origin()), true);
    }

    /// Opens the Sidebar's scopes, in place of the machines to begin on: one of the two menus stands open at a time.
    pub(crate) fn open_scopes(&mut self) {
        self.machine_choice = None;
        self.sidebar.choosing_scope = true;
    }

    /// Closes whichever menu of scopes or machines stands open, saying which surface held the keys as the machines
    /// were opened.
    pub(crate) fn leave_machine_choice(&mut self) -> Option<KeySurface> {
        self.close_machine_choice().map(|choice| choice.surface)
    }

    fn close_machine_choice(&mut self) -> Option<MachineChoice> {
        self.sidebar.choosing_scope = false;
        let choice = self.machine_choice.take()?;
        if choice.place == (Place::SidebarHead { peeked: true }) {
            self.panes.sidebar.end_peek();
        }
        Some(choice)
    }

    /// Closes whichever menu of scopes or machines stands open, returning the keys to where they were.
    pub(crate) fn dismiss_machine_choice(&mut self, tx: &mut Tx) {
        if let Some(choice) = self.close_machine_choice() {
            self.return_from(&choice, tx);
        }
    }

    fn return_from(&mut self, choice: &MachineChoice, tx: &mut Tx) {
        if choice.from_reading && self.landing_shows_its_machine() {
            self.composer.focused = false;
            self.synced_surface = Some(self.model.key_surface());
            tx.focus_when_shown(MACHINE_KEY, true);
        } else {
            self.restore_focus_to(choice.surface, tx);
        }
    }

    /// Has new Sessions begin on `origin`, as choosing it in the list does: moves the Landing there and shows it, says
    /// on its row why it can't be, or has it asked again first.
    fn choose_machine(&mut self, origin: Origin, tx: &mut Tx) {
        let Some(choice) = &mut self.machine_choice else {
            return;
        };
        choice.refused = None;
        let asked = choice.asked.take();
        let Some(name) = origin.remote_name() else {
            self.begin_on(origin, tx);
            return;
        };
        // The list is drawn afresh as a Remote leaves it.
        let Some(remote) = self.model.remotes().named(name) else {
            return;
        };
        match choose_to_begin_on(name, remote.status) {
            RemoteChosen::Begin => self.begin_on(origin, tx),
            RemoteChosen::Refused(why) => self.refuse_machine(origin, why, tx),
            RemoteChosen::AskAgain => {
                let fingerprint = remote.fingerprint.clone();
                choice.asked = Some(fingerprint.clone());
                // Chosen again, it is asked already.
                if asked.as_ref() != Some(&fingerprint) {
                    tx.announce(format!("Checking {name}…"), LiveRegion::Polite);
                    let remote = name.to_owned();
                    self.reply(vec![Ask::Own(OwnRequest::AskChosenRemote {
                        remote,
                        fingerprint,
                    })]);
                }
            }
        }
    }

    /// The Remote chosen in the list that stands open, while it is asked again.
    fn machine_being_asked(&self) -> Option<&Remote> {
        let asked = self.machine_choice.as_ref()?.asked.as_ref()?;
        self.model
            .remotes()
            .listed()
            .iter()
            .find(|remote| remote.fingerprint == *asked)
    }

    /// Takes the Remote of `fingerprint` as having answered as of the status `answered`, or not been asked at all:
    /// where it was chosen in the list and that still waits on it, the Landing moves there, or its row says why it
    /// can't.
    pub(crate) fn take_chosen_remotes_answer(
        &mut self,
        fingerprint: &str,
        answered: Option<RemoteStatus>,
        tx: &mut Tx,
    ) {
        let Some(remote) = self
            .machine_being_asked()
            .filter(|remote| remote.fingerprint == fingerprint)
        else {
            return;
        };
        let refused = why_not_begin_on(&remote.name, answered.unwrap_or(remote.status));
        let origin = Origin::Remote(remote.name.clone());
        if let Some(choice) = &mut self.machine_choice {
            choice.asked = None;
        }
        match refused {
            Some(why) => self.refuse_machine(origin, why, tx),
            None => self.begin_on(origin, tx),
        }
    }

    /// Says on `origin`'s row, and aloud, why the Landing can't be moved there.
    fn refuse_machine(&mut self, origin: Origin, why: String, tx: &mut Tx) {
        tx.announce(why.clone(), LiveRegion::Polite);
        if let Some(choice) = &mut self.machine_choice {
            choice.refused = Some((origin, why));
        }
    }

    /// Closes the list and shows the Landing on `origin`, chosen in it.
    fn begin_on(&mut self, origin: Origin, tx: &mut Tx) {
        let Some(choice) = self.close_machine_choice() else {
            return;
        };
        let stands_there = *self.model.landing_origin() == origin;
        if !stands_there || !self.landing_in_view() {
            self.close_network_map_quietly();
            self.close_metrics_quietly();
            self.close_issues_quietly();
            if stands_there {
                self.leave_session();
            } else {
                self.move_landing(origin);
            }
        }
        self.return_from(&choice, tx);
    }

    /// Closes the machines standing open at the Landing's reading once it is no longer there to stand at.
    pub(crate) fn poll_machine_choice(&mut self, tx: &mut Tx) -> bool {
        let gone = self.choosing_machine_at_the_landing() && !self.landing_shows_its_machine();
        if gone {
            self.dismiss_machine_choice(tx);
        }
        gone
    }
}
