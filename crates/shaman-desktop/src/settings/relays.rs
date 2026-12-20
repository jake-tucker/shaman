//! Relay entries on this machine, separate from the configured address list.
use super::{SETTINGS_LIST_KEY, row_key};
use crate::{run::Ask, window::Window};
use rune::{El, TextEdit, Tx, col, text};
use rune_kit::{Button, Kit, TextInput};
use shaman_client_model::relays::{Answer, Operation, Outcome, confirmation, summary};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{holdable_relay_address, settings::SettingGroup};

const INPUT: &str = "relay-entry-address";

fn action_key(address: &str) -> String {
    format!("relay-entry-action-{address}")
}
impl Window {
    pub(crate) fn open_relays(&mut self, tx: &mut Tx) {
        if !self.settings.is_open() {
            self.open_settings(tx);
        }
        if self.settings.is_open() {
            self.show_settings_group(SettingGroup::RemoteAccess, false, tx);
            tx.scroll_into_view_in(SETTINGS_LIST_KEY, INPUT);
            tx.focus(INPUT, true);
            self.ask_relays(Operation::List);
        }
    }
    fn ask_relays(&mut self, operation: Operation) {
        if !self.model.access_reading().entries.busy() {
            self.model.ask_relay(operation, 0);
            self.reply(Vec::new());
        }
    }
    pub(crate) fn relay_asks(&mut self) -> Option<Ask> {
        self.model
            .take_relay_request()
            .map(|request| Ask::Runtime(RuntimeRequest::RelayEntries(request)))
    }
    fn add_entry(&mut self, tx: &mut Tx) {
        let input = &self.settings.relay_input.text;
        if let Some(operation) = self.model.relay_addition(input) {
            self.ask_relays(operation);
        } else if let Some(address) = holdable_relay_address(input.trim()) {
            tx.scroll_into_view_in(SETTINGS_LIST_KEY, action_key(&address));
            tx.focus(action_key(&address), true);
        }
    }
    pub(crate) fn relay_answer(&mut self, answer: Answer, tx: &mut Tx) {
        if let Some((_, Outcome::Added(Ok(entry)))) = self.model.take_relay_answer(answer) {
            if holdable_relay_address(self.settings.relay_input.text.trim()).as_ref()
                == Some(&entry.address)
            {
                self.settings.relay_input = TextEdit::new("");
            }
            if self.settings.group == SettingGroup::RemoteAccess && self.settings.open {
                tx.scroll_into_view_in(SETTINGS_LIST_KEY, action_key(&entry.address));
            }
        }
    }
}

pub(super) fn section(window: &Window, kit: &Kit) -> El {
    let access = window.model.access_reading();
    let entries = &access.entries;
    let help = "Adding an address does not log in or open access. Removing a configuration pin keeps the entry, login and serving choice.";
    let mut section = col()
        .key("relay-entries")
        .role("group")
        .label("Relays")
        .w_full()
        .min_w(0.)
        .px(12.)
        .gap(8.)
        .child(
            text("Relays")
                .key("relay-entries-heading")
                .role("heading")
                .level(3)
                .font(kit.ty.ui_medium)
                .color(kit.c.text_base),
        )
        .child(
            text(help)
                .key("relay-entries-help")
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
        .child(
            TextInput::new(&window.settings.relay_input)
                .label("Relay address")
                .placeholder("https://relay.example")
                .width(None)
                .on_edit(|w: &mut Window| &mut w.settings.relay_input)
                .build(kit)
                .key(INPUT),
        )
        .child(
            Button::new("Add relay")
                .disabled(entries.busy())
                .on_press(Window::add_entry)
                .build(kit)
                .key("relay-entry-add"),
        )
        .child(
            Button::new("Refresh relays")
                .disabled(entries.busy())
                .on_press(|w: &mut Window| w.ask_relays(Operation::List))
                .build(kit)
                .key("relay-entry-refresh"),
        );
    if !entries.notice.is_empty() {
        section = section.child(
            text(entries.notice.clone())
                .key("relay-entry-notice")
                .role("status")
                .color(kit.c.text_base),
        );
    }
    if entries.busy() || access.relays.as_ref().is_some_and(|l| l.relays.is_empty()) {
        let status = if entries.busy() {
            "Updating relays…"
        } else {
            "No relays added"
        };
        section = section.child(
            text(status)
                .key("relay-entry-state")
                .role("status")
                .color(kit.c.text_muted),
        );
    }
    for entry in access.relays.iter().flat_map(|l| &l.relays) {
        let address = entry.address.clone();
        let review = entries.review.as_ref().filter(|(a, _)| a == &address);
        let mut row = col()
            .key(format!("relay-entry-{address}"))
            .role("group")
            .label(address.clone())
            .gap(4.)
            .w_full()
            .child(
                text(address.clone())
                    .key(format!("relay-address-{address}"))
                    .font(kit.ty.ui_medium)
                    .color(kit.c.text_base),
            )
            .child(
                text(summary(entry))
                    .key(format!("relay-summary-{address}"))
                    .font(kit.ty.small)
                    .color(kit.c.text_muted),
            );
        let key = action_key(&address);
        if entry.pinned_in.is_some() {
            row = row.child(
                Button::new("Remove from configuration")
                    .on_press(|_: &mut Window, tx: &mut Tx| {
                        tx.scroll_into_view_in(SETTINGS_LIST_KEY, row_key("serving.relays"));
                        tx.focus(row_key("serving.relays"), true);
                    })
                    .build(kit)
                    .key(key),
            );
        } else {
            if let Some((_, review)) = review {
                let warning = confirmation(entry, review);
                row = row
                    .child(
                        text(warning)
                            .key(format!("relay-warning-{address}"))
                            .role("alert")
                            .color(kit.c.text_base),
                    )
                    .child(
                        Button::new("Cancel")
                            .on_press(|w: &mut Window| {
                                w.model.cancel_relay_review();
                            })
                            .build(kit)
                            .key(format!("relay-cancel-{address}")),
                    );
            }
            row = row.child(
                Button::new(if review.is_some() {
                    "Confirm removal"
                } else {
                    "Remove relay"
                })
                .disabled(entries.busy())
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    if let Some(request) = w.model.review_relay_removal(&address) {
                        w.ask_relays(request)
                    } else {
                        tx.focus(format!("relay-cancel-{address}"), true);
                    }
                })
                .build(kit)
                .key(key),
            );
        }
        section = section.child(row);
    }
    section
}
