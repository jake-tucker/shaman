//! The confirmation "Remove peer…" and "Remove all peers…" open ([`Confirmation`]), naming the Peer or how many there
//! are and what it ends at once. It goes by itself once what it would remove has gone by another hand.

use rune::{El, Tx, text};
use rune_kit::Kit;
use shaman_client_model::{access::MachineAccess, paired_peers::RemovalWords};
use shaman_protocol::Peer;

use super::{REMOVE_ALL_KEY, part_key, peers_ask, removal_words};
use crate::run::own::{PeersRequest, ProviderFailure};
use crate::settings::confirmation::Confirmation;
use crate::window::Window;

pub(crate) const DIALOG_KEY: &str = "peer-removal";
#[cfg(test)]
pub(crate) const PROMPT_KEY: &str = "peer-removal-prompt";
pub(crate) const EFFECTS_KEY: &str = "peer-removal-effects";
#[cfg(test)]
pub(crate) const ERROR_KEY: &str = "peer-removal-error";
pub(crate) const CANCEL_KEY: &str = "peer-removal-cancel";
#[cfg(test)]
pub(crate) const CONFIRM_KEY: &str = "peer-removal-confirm";

/// What a removal is of.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Target {
    /// The Peer of this id.
    One(String),
    Every,
}

/// The confirmation, while it stands.
#[derive(Clone, Debug)]
pub(crate) struct RemovalDialog {
    target: Target,
    /// The request under way, while one is.
    removing: Option<u64>,
    failure: Option<String>,
}

impl RemovalDialog {
    pub(super) fn of(target: Target) -> Self {
        Self {
            target,
            removing: None,
            failure: None,
        }
    }

    /// What it asks, over the Peers as they stand.
    pub(super) fn words(&self, peers: &[Peer]) -> Option<RemovalWords> {
        removal_words(&self.target, peers)
    }

    /// The control that opened it.
    fn opener(&self) -> String {
        match &self.target {
            Target::One(id) => part_key(id, "remove"),
            Target::Every => REMOVE_ALL_KEY.to_owned(),
        }
    }
}

impl Window {
    /// Asks before removing the Peer `id`.
    pub(crate) fn open_removal_of_peer(&mut self, id: &str, tx: &mut Tx) {
        self.open_peer_removal(Target::One(id.to_owned()), tx);
    }

    /// Asks before removing every Peer.
    pub(crate) fn open_removal_of_every_peer(&mut self, tx: &mut Tx) {
        self.open_peer_removal(Target::Every, tx);
    }

    fn open_peer_removal(&mut self, target: Target, tx: &mut Tx) {
        if !self.model.access_reading().ready {
            return;
        }
        self.settings.peers.removal = Some(RemovalDialog::of(target));
        tx.focus_when_shown(CANCEL_KEY, false);
    }

    /// Shuts the confirmation, unless the Server is working on it.
    pub(crate) fn cancel_peer_removal(&mut self, tx: &mut Tx) {
        let removal = &mut self.settings.peers.removal;
        if let Some(dialog) = removal.take_if(|dialog| dialog.removing.is_none()) {
            tx.focus_when_shown(dialog.opener(), false);
        }
    }

    /// Asks the Server for the removal confirmed.
    pub(crate) fn confirm_peer_removal(&mut self) {
        if !self.model.access_reading().ready {
            return;
        }
        let request_id = self.settings.peers.take_request_id();
        let Some(dialog) = self
            .settings
            .peers
            .removal
            .as_mut()
            .filter(|dialog| dialog.removing.is_none())
        else {
            return;
        };
        dialog.removing = Some(request_id);
        dialog.failure = None;
        let request = match &dialog.target {
            Target::One(peer_id) => PeersRequest::Remove {
                request_id,
                peer_id: peer_id.clone(),
            },
            Target::Every => PeersRequest::RemoveEvery { request_id },
        };
        self.reply(vec![peers_ask(request)]);
    }

    /// What the removal asked for came to: done, the confirmation shuts, the Peers told next being without what it
    /// removed.
    pub(super) fn land_peer_removal(
        &mut self,
        request_id: u64,
        result: Result<(), ProviderFailure>,
        tx: &mut Tx,
    ) {
        let removal = &mut self.settings.peers.removal;
        let Some(dialog) = removal
            .as_mut()
            .filter(|dialog| dialog.removing == Some(request_id))
        else {
            return;
        };
        match result {
            Ok(()) => {
                *removal = None;
                tx.focus_when_shown(REMOVE_ALL_KEY, false);
            }
            Err(failure) => {
                dialog.removing = None;
                dialog.failure = Some(failure.message);
            }
        }
    }
}

/// Draws the confirmation and its scrim into `layer` where one stands, over the settings sheet.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let Some(dialog) = &window.settings.peers.removal else {
        return;
    };
    let Some(words) = dialog.words(window.model.peers()) else {
        return;
    };
    let effects = match &dialog.target {
        Target::One(id) => window
            .model
            .machines()
            .into_iter()
            .find(|m| m.peer.is_some_and(|p| p.id == *id))
            .map(|m| m.removal_effects(&window.local_machine))
            .unwrap_or_default(),
        Target::Every => MachineAccess::remove_all_effects(&window.local_machine),
    };
    let effects = if effects.is_empty() {
        words.effects.to_owned()
    } else {
        format!("{effects} {}", words.effects)
    };
    Confirmation {
        key: DIALOG_KEY,
        label: words.question.clone(),
        header: None,
        question: words.question,
        effects: text(effects)
            .key(EFFECTS_KEY)
            .font(kit.ty.small)
            .color(kit.c.text_muted)
            .wrap(),
        failure: dialog.failure.clone(),
        confirm: words.confirm,
        running: dialog.removing.map(|_| "Removing…"),
        on_confirm: |w, _| w.confirm_peer_removal(),
        on_cancel: Window::cancel_peer_removal,
    }
    .draw(window, kit, layer);
}
