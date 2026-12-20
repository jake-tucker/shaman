//! Relay entries on this machine, separate from the configured address list.
use super::{SETTINGS_LIST_KEY, row_key};
use crate::{run::Ask, window::Window};
use rune::{El, TextEdit, Tx, col, text};
use rune_kit::{Button, Kit, TextInput};
use shaman_client_model::relays::{Answer, Entries, Request, removal_message, summary};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{holdable_relay_address, settings::SettingGroup};

const INPUT: &str = "relay-entry-address";

#[derive(Clone)]
pub(crate) struct View {
    pub(crate) entries: Entries,
    input: TextEdit,
    queued: Option<Request>,
}
impl Default for View {
    fn default() -> Self {
        Self {
            input: TextEdit::new(""),
            entries: Entries::default(),
            queued: None,
        }
    }
}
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
            self.ask_relays(Request::List);
        }
    }
    fn ask_relays(&mut self, request: Request) {
        let view = &mut self.settings.relays;
        if !view.entries.busy {
            view.entries.busy = true;
            view.entries.review = None;
            view.entries.notice.clear();
            view.queued = Some(request);
        }
    }
    pub(crate) fn relay_asks(&mut self) -> Option<Ask> {
        self.settings
            .relays
            .queued
            .take()
            .map(|ask| Ask::Runtime(RuntimeRequest::RelayEntries(ask)))
    }
    fn add_entry(&mut self, tx: &mut Tx) {
        let view = &mut self.settings.relays;
        let Some(address) = holdable_relay_address(view.input.text.trim()) else {
            view.entries.notice = "Use an HTTPS address or HTTP on loopback only.".into();
            return;
        };
        if view.entries.listing.as_ref().is_some_and(|list| {
            shaman_client_model::relays::duplicate(&list.relays, &address).is_some()
        }) {
            view.entries.notice = format!("Already listed · {address}");
            tx.scroll_into_view_in(SETTINGS_LIST_KEY, action_key(&address));
            tx.focus(action_key(&address), true);
            return;
        }
        self.ask_relays(Request::Add(address))
    }
    pub(crate) fn relay_answer(&mut self, answer: Answer, tx: &mut Tx) {
        let view = &mut self.settings.relays;
        view.entries.busy = false;
        match answer {
            Answer::List(Ok(list)) => {
                // Only lifecycle pushes establish a new server instance. A delayed
                // read from before reconnect must not replace its entries.
                if view
                    .entries
                    .listing
                    .as_ref()
                    .is_none_or(|held| held.instance == list.instance)
                {
                    view.entries.receive(list);
                }
            }
            Answer::Added(Ok(entry)) => {
                if holdable_relay_address(view.input.text.trim()).as_ref() == Some(&entry) {
                    view.input = TextEdit::new("");
                }
                view.entries.notice =
                    format!("Listed {entry}. Login and serving choices are unchanged.");
                if self.settings.group == SettingGroup::RemoteAccess
                    && self.settings.open
                    && view
                        .entries
                        .listing
                        .as_ref()
                        .is_some_and(|list| list.relays.iter().any(|r| r.address == entry))
                {
                    tx.scroll_into_view_in(SETTINGS_LIST_KEY, action_key(&entry));
                }
            }
            Answer::Removed(Ok(result)) => view.entries.notice = removal_message(&result),
            Answer::List(Err(error)) | Answer::Added(Err(error)) | Answer::Removed(Err(error)) => {
                view.entries.notice = error
            }
        }
    }
}

pub(super) fn section(window: &Window, kit: &Kit) -> El {
    let view = &window.settings.relays;
    let entries = &view.entries;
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
            TextInput::new(&view.input)
                .label("Relay address")
                .placeholder("https://relay.example")
                .width(None)
                .on_edit(|w: &mut Window| &mut w.settings.relays.input)
                .build(kit)
                .key(INPUT),
        )
        .child(
            Button::new("Add relay")
                .disabled(entries.busy)
                .on_press(Window::add_entry)
                .build(kit)
                .key("relay-entry-add"),
        )
        .child(
            Button::new("Refresh relays")
                .disabled(entries.busy)
                .on_press(|w: &mut Window| w.ask_relays(Request::List))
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
    if entries.busy
        || entries
            .listing
            .as_ref()
            .is_some_and(|l| l.relays.is_empty())
    {
        let status = if entries.busy {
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
    for entry in entries.listing.iter().flat_map(|l| &l.relays) {
        let address = entry.address.clone();
        let confirm = entries.review.as_ref().is_some_and(|(a, _)| a == &address);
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
            if confirm {
                let affected = shaman_client_model::relays::affected_machines(
                    &address,
                    window.model.remotes().listed(),
                );
                let warning = format!(
                    "Remove {address}? Any pending login ends and serving through this relay stops.{affected} Pairings and grants remain. Other ways may work."
                );
                row = row
                    .child(
                        text(warning)
                            .key(format!("relay-warning-{address}"))
                            .role("alert")
                            .color(kit.c.text_base),
                    )
                    .child(
                        Button::new("Cancel")
                            .on_press(|w: &mut Window| w.settings.relays.entries.review = None)
                            .build(kit)
                            .key(format!("relay-cancel-{address}")),
                    );
            }
            row = row.child(
                Button::new(if confirm {
                    "Confirm removal"
                } else {
                    "Remove relay"
                })
                .disabled(entries.busy)
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    if let Some(request) = w.settings.relays.entries.remove(&address) {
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
