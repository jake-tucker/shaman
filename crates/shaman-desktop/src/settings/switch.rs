//! A pending destination belongs to this sheet. It holds no editor contents.
//! Cancellation leaves the original editor mounted and its draft untouched.
use super::{SettingGroup, SettingsView, confirmation::Confirmation, group_rows, text_setting};
use crate::{network_map::model::MapSelection, window::Window};
use rune::{El, TextEdit, Tx, text};
use rune_kit::Kit;
use shaman_client_model::access::{DISCARD_EFFECTS, DISCARD_QUESTION};

#[derive(Clone)]
pub(crate) enum Destination {
    Group(SettingGroup),
    Pair(Option<String>, crate::invite::Opener),
    Invite(shaman_client_model::commands::SemanticCommandId),
    Offer(uuid::Uuid),
    Peer {
        id: String,
        fingerprint: String,
    },
    Remote {
        name: String,
        fingerprint: String,
        revision: uuid::Uuid,
    },
    Map(MapSelection),
    Wsl(Option<String>),
}

impl SettingsView {
    fn has_access_input(&self, window: &Window) -> bool {
        let settings = window.model.settings();
        let editor = &window.model.access_reading().editor;
        let remote_input = !editor.busy()
            && editor.draft().is_some_and(|edit| {
                self.remote_name.text != edit.reviewed_name
                    || edit.icon != edit.reviewed_icon
                    || !self.remote_icon_query.text.is_empty()
            });
        remote_input
            || self.peers.has_input()
            || self.serving.has_input()
            || !self.list_input(super::serving::ADDRESS).text.is_empty()
            || self.fleet_sharing.has_input()
            || !self.relay_input.text.is_empty()
            || group_rows(self.schema, SettingGroup::RemoteAccess)
                .into_iter()
                .any(|row| {
                    self.list_inputs
                        .get(row.key)
                        .is_some_and(|draft| !draft.text.is_empty())
                        || self.text_drafts.get(row.key).is_some_and(|draft| {
                            text_setting::text_choice(row).is_some_and(|choice| {
                                draft.text != self.displayed_text(row, choice, settings)
                            })
                        })
                        || self.numeric_drafts.get(row.key).is_some_and(|draft| {
                            self.row_has_active_numeric_input(row, settings)
                                .is_some_and(|choice| {
                                    draft.text != self.displayed_numeric_text(row, choice, settings)
                                })
                        })
                })
    }

    fn discard_access_input(&mut self) {
        self.peers.discard_input();
        self.serving.cancel_review();
        self.list_inputs.remove(super::serving::ADDRESS);
        self.fleet_sharing.discard_input();
        self.remote_name = TextEdit::new("");
        self.remote_icon_query = TextEdit::new("");
        self.relay_input = TextEdit::new("");
        for row in group_rows(self.schema, SettingGroup::RemoteAccess) {
            self.list_inputs.remove(row.key);
            self.text_drafts.remove(row.key);
            self.numeric_drafts.remove(row.key);
            self.errors.remove(row.key);
        }
    }
}

impl Window {
    pub(crate) fn guard_access_switch(&mut self, destination: Destination, tx: &mut Tx) -> bool {
        if !self.settings.is_open() || self.settings.group != SettingGroup::RemoteAccess {
            return false;
        }
        if self.settings.switch.is_some() {
            return true;
        }
        if !self.settings.has_access_input(self) {
            return false;
        }
        self.settings.switch = Some(destination);
        tx.focus_when_shown("access-discard-cancel", true);
        true
    }

    fn keep_access_input(&mut self, tx: &mut Tx) {
        self.settings.switch = None;
        if self.model.access_reading().editor.draft().is_some() {
            tx.focus_when_shown("remote-edit-name", true);
        } else if self.settings.peers.edit().is_some() {
            tx.focus_when_shown(super::peers::CANCEL_KEY, true);
        } else {
            self.focus_rail_group(SettingGroup::RemoteAccess, tx);
        }
    }

    fn discard_and_switch(&mut self, tx: &mut Tx) {
        let Some(destination) = self.settings.switch.take() else {
            return;
        };
        if let Destination::Peer { id, fingerprint } = &destination
            && !self
                .model
                .peers()
                .iter()
                .any(|peer| peer.id == *id && peer.fingerprint == *fingerprint)
        {
            self.keep_access_input(tx);
            return;
        }
        if let Destination::Remote {
            name,
            fingerprint,
            revision,
        } = &destination
            && (!self.model.access_reading().ready
                || self.model.access_reading().editor.busy()
                || !self
                    .model
                    .remotes()
                    .named(name)
                    .is_some_and(|r| r.fingerprint == *fingerprint && r.edit_revision == *revision))
        {
            self.keep_access_input(tx);
            return;
        }
        self.model.remote_editor().close();
        self.model.cancel_relay_review();
        self.model.cancel_relay_serving();
        self.settings.discard_access_input();
        match destination {
            Destination::Pair(pin, opener) => self.begin_pairing(pin, opener, tx),
            Destination::Invite(command) => {
                self.open_serving(command, tx);
            }
            Destination::Offer(id) => self.offer_action(
                id,
                shaman_client_model::commands::SemanticCommandId::ConnectAcceptOffer,
                tx,
            ),
            Destination::Group(group) => self.show_settings_group(group, true, tx),
            Destination::Peer { id, .. } => self.edit_peer(&id, tx),
            Destination::Remote { name, .. } => self.open_remote_edit(&name, tx),
            Destination::Map(selection) => self.open_network_map_with(selection, true, tx),
            Destination::Wsl(opener) => {
                self.open_wsl_from(opener, tx);
            }
        }
    }
}

pub(super) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    if window.settings.switch.is_none() {
        return;
    }
    Confirmation {
        key: "access-discard",
        label: DISCARD_QUESTION.into(),
        question: DISCARD_QUESTION.into(),
        effects: text(DISCARD_EFFECTS)
            .key("access-discard-effects")
            .role("status")
            .font(kit.ty.small)
            .color(kit.c.text_muted)
            .wrap(),
        header: None,
        failure: None,
        confirm: "Discard",
        running: None,
        on_confirm: Window::discard_and_switch,
        on_cancel: Window::keep_access_input,
    }
    .draw(window, kit, layer);
}
