//! Shared per-directed-pairing connection sharing row, pending withdrawal
//! warning, refusal banner, and inline expansion review panel rendered for both
//! incoming `Paired peers` and outgoing `Paired remotes` (#1291).

use rune::{El, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, Kit};
use shaman_client_model::paired_peers::{
    NetworkSharingReview, PresentedNetworkSharing, locally_known_network_readers,
};
use shaman_client_model::status::StatusRole;

use super::MAIN_TAB_INDEX;
use crate::theme;
use crate::window::Window;

/// Action target distinguishing incoming `Paired peers` from outgoing
/// `Paired remotes` while sharing one view builder.
#[derive(Clone, Copy)]
pub(super) enum SharingTarget {
    Peer,
    Remote,
}

fn reached(button: El) -> El {
    button
        .tab_index(MAIN_TAB_INDEX)
        .press_on_return()
        .on_key(|_: &mut Window, _, _| false)
}

/// Renders the local sharing choice, confirmed effective sharing status, and
/// toggle button (`Share connection details` / `Stop sharing`), kept separate
/// from `network:read`.
pub(super) fn sharing_row(
    ready: bool,
    target: SharingTarget,
    id: &str,
    other_name: &str,
    sharing: &PresentedNetworkSharing,
    key_for: &impl Fn(&str) -> String,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let status_color = sharing
        .effective
        .status_role()
        .map_or(c.text_faint, |role| theme::role(kit, role));
    let id_for_toggle = id.to_owned();
    let local_share = sharing.local_share;
    let toggle = reached(
        Button::new(sharing.toggle_action_label())
            .disabled(!ready)
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(move |window: &mut Window, tx: &mut Tx| match target {
                SharingTarget::Peer => {
                    if local_share {
                        window.set_peer_network_sharing(&id_for_toggle, false);
                    } else {
                        window.open_peer_sharing_review(&id_for_toggle, tx);
                    }
                }
                SharingTarget::Remote => {
                    if local_share {
                        window.set_remote_network_sharing(&id_for_toggle, false);
                    } else {
                        window.open_remote_sharing_review(&id_for_toggle, tx);
                    }
                }
            })
            .build(kit)
            .key(key_for("sharing-toggle")),
    )
    .label(sharing.toggle_a11y_label(other_name));

    row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .wrap()
        .child(
            text(sharing.local_label)
                .key(key_for("sharing-local"))
                .font(kit.ty.small)
                .color(c.text_muted),
        )
        .child(
            text(sharing.status_line.clone())
                .key(key_for("sharing-status"))
                .font(kit.ty.small)
                .color(status_color),
        )
        .child(toggle)
}

/// Appends any pending withdrawal warning, sharing refusal banner, and open
/// inline expansion review panel to `card`.
#[allow(clippy::too_many_arguments)]
pub(super) fn append_sharing_panels(
    mut card: El,
    window: &Window,
    target: SharingTarget,
    id: &str,
    other_name: &str,
    sharing: &PresentedNetworkSharing,
    refusal: Option<&str>,
    review_confirmed: Option<bool>,
    key_for: &impl Fn(&str) -> String,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    if let Some(warning) = &sharing.pending_withdrawal_warning {
        card = card.child(
            text(warning.clone())
                .key(key_for("sharing-warning"))
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
    }
    if let Some(sync_note) = &sharing.pending_sync_note {
        card = card.child(
            text(sync_note.clone())
                .key(key_for("sharing-pending-sync"))
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }
    if let Some(refusal) = refusal {
        card = card.child(
            text(refusal.to_owned())
                .key(key_for("sharing-refusal"))
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap(),
        );
    }
    if let Some(confirmed) = review_confirmed {
        let local_readers = locally_known_network_readers(window.model.peers());
        let review = NetworkSharingReview::for_expansion(other_name, &local_readers);
        let confirm_id = id.to_owned();
        let enable_id = id.to_owned();
        card = card.child(
            col()
                .key(key_for("sharing-review"))
                .w_full()
                .min_w(0.0)
                .padding(10.0)
                .gap(6.0)
                .radius(kit.radius.md)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(
                    text(review.heading)
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(review.local_readers_summary)
                        .key(key_for("sharing-review-readers"))
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .wrap(),
                )
                .child(
                    text(review.explanation)
                        .key(key_for("sharing-review-explanation"))
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                )
                .child(
                    Checkbox::new(confirmed)
                        .label(review.confirm_label)
                        .on_toggle(move |window: &mut Window| match target {
                            SharingTarget::Peer => {
                                window.toggle_peer_sharing_review_confirm(&confirm_id);
                            }
                            SharingTarget::Remote => {
                                window.toggle_remote_sharing_review_confirm(&confirm_id);
                            }
                        })
                        .build(kit)
                        .key(key_for("sharing-review-confirm")),
                )
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(reached(
                            Button::new(review.enable_label)
                                .variant(ButtonVariant::Outline)
                                .control_size(ControlSize::Small)
                                .disabled(!window.model.access_reading().ready || !confirmed)
                                .on_press(move |window: &mut Window, _tx: &mut Tx| match target {
                                    SharingTarget::Peer => {
                                        window.set_peer_network_sharing(&enable_id, true);
                                    }
                                    SharingTarget::Remote => {
                                        window.set_remote_network_sharing(&enable_id, true);
                                    }
                                })
                                .build(kit)
                                .key(key_for("sharing-review-enable")),
                        ))
                        .child(reached(
                            Button::new("Cancel")
                                .variant(ButtonVariant::Ghost)
                                .control_size(ControlSize::Small)
                                .on_press(move |window: &mut Window, _tx: &mut Tx| match target {
                                    SharingTarget::Peer => window.cancel_peer_sharing_review(),
                                    SharingTarget::Remote => window.cancel_remote_sharing_review(),
                                })
                                .build(kit)
                                .key(key_for("sharing-review-cancel")),
                        )),
                ),
        );
    }
    card
}
