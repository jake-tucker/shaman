//! The confirmation "Remove peer…" and "Remove all peers…" open ([`Confirmation`]), naming the Peer or how many there
//! are and what it ends at once. It goes by itself once what it would remove has gone by another hand.

use rune::{El, Tx, text};
use rune_kit::Kit;
pub(super) use shaman_client_model::access::RemovalTarget as Target;
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::paired_peers::RemovalWords;
use shaman_protocol::Peer;

use super::{REMOVE_ALL_KEY, part_key, peers_ask};
use crate::run::own::ProviderFailure;
use crate::settings::confirmation::Confirmation;
use crate::window::Window;

pub(crate) const END_INVITE_KEY: &str = "settings-peers-end-invite";
pub(crate) const DIALOG_KEY: &str = "peer-removal";
#[cfg(test)]
pub(crate) const PROMPT_KEY: &str = "peer-removal-prompt";
pub(crate) const EFFECTS_KEY: &str = "peer-removal-effects";
#[cfg(test)]
pub(crate) const ERROR_KEY: &str = "peer-removal-error";
pub(crate) const CANCEL_KEY: &str = "peer-removal-cancel";
#[cfg(test)]
pub(crate) const CONFIRM_KEY: &str = "peer-removal-confirm";

/// The confirmation, while it stands.
#[derive(Clone, Debug)]
pub(crate) struct RemovalDialog {
    target: Target,
    invite_opener: &'static str,
    machine: Option<(String, usize)>,
    /// The request under way, while one is.
    removing: Option<u64>,
    failure: Option<String>,
}

impl RemovalDialog {
    pub(super) fn of(target: Target) -> Self {
        Self {
            target,
            invite_opener: END_INVITE_KEY,
            machine: None,
            removing: None,
            failure: None,
        }
    }

    pub(super) fn awaits(&self, id: u64) -> bool {
        self.removing == Some(id)
    }

    /// What it asks, over the Peers as they stand.
    pub(super) fn words(&self, peers: &[Peer]) -> Option<RemovalWords> {
        self.target.words(peers)
    }

    /// The control that opened it.
    fn opener(&self) -> String {
        match &self.target {
            Target::Remote(target) => {
                super::super::serving::remote_part_key(&target.name, "remove")
            }
            Target::Invite(_) => self.invite_opener.to_owned(),
            Target::One(id, _) => part_key(id, "remove"),
            Target::Every(_) => REMOVE_ALL_KEY.to_owned(),
        }
    }
}

impl Window {
    /// Asks before removing the Peer `id`.
    pub(crate) fn open_removal_of_peer(&mut self, id: &str, tx: &mut Tx) {
        if let Some(peer) = self.model.peers().iter().find(|peer| peer.id == id) {
            self.review_removal(
                SemanticCommandId::ServeRemovePeer,
                Target::One(id.to_owned(), peer.paired_at),
                tx,
            );
        }
    }

    /// Asks before removing every Peer.
    pub(crate) fn open_removal_of_every_peer(&mut self, tx: &mut Tx) {
        self.review_removal(
            SemanticCommandId::ServeRemoveEveryPeer,
            Target::Every(self.model.inbound_review()),
            tx,
        );
    }

    pub(crate) fn review_removal(
        &mut self,
        command: SemanticCommandId,
        target: Target,
        tx: &mut Tx,
    ) {
        if matches!(
            (command, &target),
            (SemanticCommandId::ConnectRemoveRemote, Target::Remote(_))
                | (SemanticCommandId::ServeEndInvite, Target::Invite(_))
                | (SemanticCommandId::ServeRemovePeer, Target::One(..))
                | (SemanticCommandId::ServeRemoveEveryPeer, Target::Every(_))
        ) {
            self.open_peer_removal(target, tx);
        }
    }

    pub(crate) fn review_invite_removal(&mut self, serial: u64, opener: &'static str, tx: &mut Tx) {
        self.review_removal(
            SemanticCommandId::ServeEndInvite,
            Target::Invite(serial),
            tx,
        );
        if let Some(dialog) = &mut self.settings.peers.removal {
            dialog.invite_opener = opener;
        }
    }

    pub(crate) fn reconcile_removal(&mut self, tx: &mut Tx) {
        let Some(dialog) = &self.settings.peers.removal else {
            return;
        };
        if dialog.removing.is_some() {
            return;
        }
        if !self.model.removal_current(&dialog.target)
            || matches!(dialog.target,Target::Invite(serial) if self.model.live_serial(self.invite_now())!=Some(serial))
        {
            self.finish_removal(tx);
            self.model
                .report_removal("Access changed. Review it again before removing anything.".into());
        }
    }

    fn open_peer_removal(&mut self, target: Target, tx: &mut Tx) {
        if !self.model.removal_current(&target) {
            return;
        }
        let machine = self
            .model
            .machines()
            .iter()
            .enumerate()
            .find(|(_, m)| match &target {
                Target::One(id, _) => m.peer.is_some_and(|peer| peer.id == *id),
                Target::Remote(remote) => m.fingerprint == remote.fingerprint,
                Target::Invite(_) | Target::Every(_) => false,
            })
            .map(|(index, m)| (m.fingerprint.to_owned(), index));
        let mut dialog = RemovalDialog::of(target);
        dialog.machine = machine;
        self.settings.peers.removal = Some(dialog);
        tx.focus_when_shown(CANCEL_KEY, false);
    }

    pub(super) fn finish_removal(&mut self, tx: &mut Tx) {
        let Some(dialog) = self.settings.peers.removal.take() else {
            return;
        };
        if !self.settings.is_open() {
            return;
        }
        let machines = self.model.machines();
        let row = match dialog.machine {
            Some((pin, index)) => machines
                .iter()
                .find(|m| m.fingerprint == pin)
                .or_else(|| machines.get(index))
                .or_else(|| machines.last()),
            None => machines.first(),
        };
        self.focus_machine(row.map(|m| m.fingerprint.to_owned()), false, tx);
    }

    /// Shuts the confirmation, unless the Server is working on it.
    pub(crate) fn cancel_peer_removal(&mut self, tx: &mut Tx) {
        let removal = &mut self.settings.peers.removal;
        if let Some(dialog) = removal.take_if(|dialog| dialog.removing.is_none()) {
            tx.focus_when_shown(dialog.opener(), false);
        }
    }

    /// Asks the Server for the removal confirmed.
    pub(crate) fn confirm_peer_removal(&mut self, tx: &mut Tx) {
        self.reconcile_removal(tx);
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
        let request = dialog.target.ask(request_id);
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
            Ok(()) => self.finish_removal(tx),
            Err(failure) if matches!(dialog.target, Target::Every(_)) => {
                // A refusal may precede the new listing. Never leave the old
                // bulk confirmation available for a second submission.
                self.finish_removal(tx);
                self.model.report_removal(failure.message);
            }
            Err(failure) => {
                dialog.removing = None;
                dialog.failure = Some(failure.message);
                self.reconcile_removal(tx);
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
    let effects = window
        .model
        .removal_effects(&dialog.target, &window.local_machine, &words);
    Confirmation {
        key: DIALOG_KEY,
        label: words.question.clone(),
        header: None,
        question: words.question,
        effects: text(effects)
            .key(EFFECTS_KEY)
            .role("note")
            .font(kit.ty.small)
            .color(kit.c.text_muted)
            .wrap(),
        failure: dialog.failure.clone(),
        confirm: words.confirm,
        running: dialog.removing.map(|_| {
            if matches!(dialog.target, Target::Invite(_)) {
                "Ending…"
            } else {
                "Removing…"
            }
        }),
        on_confirm: Window::confirm_peer_removal,
        on_cancel: Window::cancel_peer_removal,
    }
    .draw(window, kit, layer);
}
