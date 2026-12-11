//! The confirmation "Remove peer…" and "Remove all peers…" open: a `440 pt` modal over the settings sheet, drawn as an
//! ACP Provider's removal is (`providers/removal.rs`), naming the Peer or how many there are and what it ends at once.
//! Keys start on "Cancel". While the Server works on it the dialog cannot be dismissed; what it refuses is said inside
//! it, and it stays open to be asked again. It goes by itself once what it would remove has gone by another hand.

use rune::{El, LiveRegion, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::chord::Key as ModelKey;
use shaman_client_model::paired_peers::RemovalWords;
use shaman_protocol::Peer;

use super::{CANCEL, REMOVE_ALL_KEY, part_key, peers_ask, removal_words};
use crate::chords::{bare_chord, button_label_with_key, format_chord};
use crate::run::own::{PeersRequest, ProviderFailure};
use crate::settings::providers::removal::DIALOG_WIDTH;
use crate::window::Window;

pub(crate) const DIALOG_KEY: &str = "peer-removal";
pub(crate) const PROMPT_KEY: &str = "peer-removal-prompt";
pub(crate) const EFFECTS_KEY: &str = "peer-removal-effects";
pub(crate) const ERROR_KEY: &str = "peer-removal-error";
pub(crate) const CANCEL_KEY: &str = "peer-removal-cancel";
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
    let c = &kit.c;
    let removing = dialog.removing.is_some();
    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));

    let mut body = col()
        .w_full()
        .px(16.0)
        .py(16.0)
        .gap(10.0)
        .child(
            text(words.question.clone())
                .key(PROMPT_KEY)
                .font(kit.ty.body_medium)
                .color(c.text_base)
                .wrap(),
        )
        .child(
            text(words.effects)
                .key(EFFECTS_KEY)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    if let Some(failure) = &dialog.failure {
        body = body.child(
            text(failure.clone())
                .key(ERROR_KEY)
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap(),
        );
    }
    let confirm = if removing {
        crate::controls::busy_button("Removing…", ControlSize::Regular, kit).key(CONFIRM_KEY)
    } else {
        Button::new(words.confirm)
            .variant(ButtonVariant::Danger)
            .control_size(ControlSize::Regular)
            .on_press(Window::confirm_peer_removal)
            .build(kit)
            .key(CONFIRM_KEY)
            .press_on_return()
    };
    let cancel = Button::new(CANCEL)
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Regular)
        .disabled(removing)
        .label_with(button_label_with_key(CANCEL, esc_hint))
        .on_press(Window::cancel_peer_removal)
        .build(kit)
        .key(CANCEL_KEY)
        .autofocus()
        .press_on_return();
    let panel = col()
        .key(DIALOG_KEY)
        .role("dialog")
        .label(words.question)
        .w_full()
        .max_w(DIALOG_WIDTH)
        .min_w(0.0)
        .radius(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(body)
        .child(
            row()
                .w_full()
                .px(16.0)
                .py(12.0)
                .gap(8.0)
                .center_y()
                .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
                .child(el().grow(1.0))
                .child(cancel)
                .child(confirm),
        );
    let panel = kit.elevate(panel, &kit.elevation.overlay);
    let panel = if removing {
        panel.modal_trap()
    } else {
        panel
            .modal_tx(true, Window::cancel_peer_removal)
            .modal_click_outside(true)
    };
    layer.push(
        el().key("peer-removal-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("peer-removal-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(16.0)
            .center()
            .child(panel),
    );
}
