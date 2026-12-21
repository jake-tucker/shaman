//! Relay entries on this machine, separate from the configured address list.
use super::{SETTINGS_LIST_KEY, row_key};
use crate::{run::Ask, window::Window};
use rune::{El, TextEdit, Tx, col, text};
use rune_kit::{Button, Kit, TextInput};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::relays::{Answer, Operation, Outcome, confirmation, summary};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{holdable_relay_address, settings::SettingGroup};

const INPUT: &str = "relay-entry-address";

fn action_key(address: &str) -> String {
    format!("relay-entry-action-{address}")
}
impl Window {
    pub(crate) fn recover_at_relay(&mut self, tx: &mut Tx, address: &str) {
        self.open_relay_remedy(tx, address, self.model.relay_remedy(address));
    }

    pub(crate) fn open_relay_remedy(
        &mut self,
        tx: &mut Tx,
        address: &str,
        remedy: shaman_client_model::relays::RelayRemedy,
    ) {
        use shaman_client_model::commands::SemanticCommandId;
        use shaman_client_model::relays::RelayRemedy;
        self.sidebar.unreachable_menu = None;
        if self.has_picker_open() {
            self.close_pickers_and_focus_composer();
        }
        if !self.settings.is_open() && !self.run_command(SemanticCommandId::RemoteAccessOpen, tx) {
            return;
        }
        if !self.settings.is_open() {
            return;
        }
        self.show_settings_group(SettingGroup::RemoteAccess, false, tx);
        let target = match remedy {
            RelayRemedy::Refresh => {
                self.open_relays(tx);
                return;
            }
            RelayRemedy::Add => {
                if self.settings.relay_input.text.is_empty() {
                    self.settings.relay_input = TextEdit::new(address);
                }
                INPUT.to_owned()
            }
            RelayRemedy::Login => {
                self.start_relay_login(address, false);
                format!("relay-login-{address}")
            }
            RelayRemedy::Review => {
                let access = self.model.access_reading();
                if access
                    .entries
                    .display()
                    .is_some_and(|d| d.address == address)
                {
                    "relay-login-browser".into()
                } else if let Some(entry) = access
                    .relays
                    .iter()
                    .flat_map(|l| &l.relays)
                    .find(|r| r.address == address)
                {
                    if shaman_client_model::relays::usable(entry)
                        && shaman_client_model::relays::login_label(entry).is_some()
                    {
                        format!("relay-login-{address}")
                    } else {
                        format!("relay-entry-{address}")
                    }
                } else {
                    self.open_relays(tx);
                    return;
                }
            }
        };
        tx.scroll_into_view_in(SETTINGS_LIST_KEY, target.clone());
        tx.focus_when_shown(target, true);
    }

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
    pub(super) fn ask_relays(&mut self, operation: Operation) {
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
    pub(super) fn relay_serving_command(
        &mut self,
        command: SemanticCommandId,
        address: &str,
        on: bool,
        tx: &mut Tx,
    ) {
        match command {
            SemanticCommandId::RelayServeThroughToggle
                if self.model.access_reading().ready
                    && !self.model.access_reading().entries.busy() =>
            {
                if let Some(operation) = self.model.review_relay_serving(address, on) {
                    self.ask_relays(operation);
                    tx.focus_when_shown(format!("relay-serve-{address}"), true);
                } else {
                    tx.focus_when_shown(format!("relay-serve-cancel-{address}"), true);
                }
            }
            SemanticCommandId::RelayClose => {
                self.model.cancel_relay_serving();
                tx.focus_when_shown(format!("relay-serve-{address}"), true);
            }
            _ => {}
        }
    }
    fn start_relay_login(&mut self, address: &str, renew: bool) {
        if !self.model.access_reading().ready {
            return;
        }
        let Some(operation) = self.model.relay_login_operation(address, renew) else {
            return;
        };
        if self.model.identity_standing().is_some_and(|s| {
            matches!(
                s.record,
                Some(shaman_protocol::LocalIdentityRecordState::Absent)
            )
        }) {
            self.model.defer_relay_login(address, renew);
            self.start_identity(shaman_client_model::identity_step::IdentityUse::RelayLogin(
                address.into(),
            ));
        } else {
            self.ask_relays(operation);
        }
    }
    fn add_entry(&mut self, tx: &mut Tx, login: bool) {
        let input = &self.settings.relay_input.text;
        let operation = if login {
            self.model.add_then_login(input)
        } else {
            self.model.relay_addition(input)
        };
        if let Some(operation) = operation {
            self.ask_relays(operation);
        } else if let Some(address) = holdable_relay_address(input.trim()) {
            tx.scroll_into_view_in(SETTINGS_LIST_KEY, action_key(&address));
            tx.focus(action_key(&address), true);
        }
    }
    pub(crate) fn relay_answer(&mut self, answer: Answer, tx: &mut Tx) {
        let Some((_, outcome)) = self.model.take_relay_answer(answer) else {
            if let Some(problem) = self.model.take_invite_login_problem() {
                self.recover_invite_identity(&problem);
            }
            return;
        };
        if let Outcome::Login(reply) = &outcome
            && reply.result.is_err()
            && let Some(problem) = &reply.problem
        {
            self.recover_login_identity(&reply.address, problem);
            return;
        }
        if matches!(outcome, Outcome::Login(_))
            && let Some(display) = self.model.access_reading().entries.display()
        {
            tx.scroll_into_view_in(SETTINGS_LIST_KEY, "relay-login-warning");
            tx.focus_when_shown("relay-login-browser", true);
            self.model.ask_relay(
                Operation::Follow(display.address.clone(), display.login.attempt),
                0,
            );
        } else if let Outcome::Added(Ok(entry), _) = outcome {
            if self.model.take_added_login(&entry.address) {
                self.start_relay_login(&entry.address, false);
            }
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
    let help = "Adding an address saves it here. Logging in lets machines on the same account find each other. Pairing and serving are separate choices.";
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
                .wrap()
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
                .on_press(|w: &mut Window, tx: &mut Tx| w.add_entry(tx, false))
                .build(kit)
                .key("relay-entry-add"),
        )
        .child(
            Button::new("Add and log in")
                .disabled(!access.ready || entries.busy())
                .on_press(|w: &mut Window, tx: &mut Tx| w.add_entry(tx, true))
                .build(kit)
                .key("relay-entry-add-login"),
        )
        .child(
            Button::new("Refresh relays")
                .disabled(entries.busy())
                .on_press(|w: &mut Window| w.ask_relays(Operation::List))
                .build(kit)
                .key("relay-entry-refresh"),
        );
    let notice_on_entry = access
        .relays
        .iter()
        .flat_map(|list| &list.relays)
        .any(|row| {
            shaman_client_model::relays::usable(row)
                && row
                    .login
                    .as_ref()
                    .and_then(|login| {
                        shaman_client_model::relays::login_ended(&row.address, &login.outcome)
                    })
                    .is_some_and(|end| end.failed && end.text == entries.notice)
        });
    if !entries.notice.is_empty() && !notice_on_entry {
        section = section.child(
            text(entries.notice.clone())
                .wrap()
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
                    .wrap()
                    .key(format!("relay-address-{address}"))
                    .font(kit.ty.ui_medium)
                    .color(kit.c.text_base),
            )
            .child(
                text(summary(
                    entry,
                    Some(window.model.settings().serving.enabled),
                ))
                .wrap()
                .key(format!("relay-summary-{address}"))
                .font(kit.ty.small)
                .color(kit.c.text_muted),
            );
        use shaman_client_model::relays;
        if relays::usable(entry) {
            let on = !entry.serve_through;
            let reviewing = entries
                .serving_review
                .as_ref()
                .is_some_and(|review| review.address == address);
            if reviewing {
                let target = address.clone();
                row = row
                    .child(
                        text(relays::serving_confirmation(&address, on))
                            .wrap()
                            .key(format!("relay-serve-warning-{address}"))
                            .role("alert")
                            .color(kit.c.text_base),
                    )
                    .child(
                        Button::new("Cancel")
                            .on_press(move |w: &mut Window, tx: &mut Tx| {
                                w.relay_serving_command(
                                    SemanticCommandId::RelayClose,
                                    &target,
                                    on,
                                    tx,
                                )
                            })
                            .build(kit)
                            .key(format!("relay-serve-cancel-{address}")),
                    );
            }
            let target = address.clone();
            let label = match (reviewing, on) {
                (false, true) => "Serve through this relay",
                (false, false) => "Stop serving through this relay",
                (true, true) => "Confirm serving through this relay",
                (true, false) => "Confirm stop serving through this relay",
            };
            row = row.child(
                Button::new(label)
                    .disabled(entries.busy() || !access.ready)
                    .on_press(move |w: &mut Window, tx: &mut Tx| {
                        w.relay_serving_command(
                            SemanticCommandId::RelayServeThroughToggle,
                            &target,
                            on,
                            tx,
                        )
                    })
                    .build(kit)
                    .key(format!("relay-serve-{address}"))
                    .label(format!("{label} · {address}")),
            );
            if let Some(login) = &entry.login
                && let Some(end) = relays::login_ended(&address, &login.outcome)
                && end.failed
            {
                row = row.child(
                    text(end.text)
                        .wrap()
                        .key(format!("relay-failure-{address}"))
                        .role("status")
                        .color(kit.c.text_base),
                );
            }
            if !window.model.invite_login_open()
                && let Some(display) = entries.display().filter(|d| d.address == address)
                && let Some(instructions) = &display.login.instructions
            {
                row = row.child(login_panel(
                    entry,
                    display,
                    entries.browser_failed(display.login.attempt),
                    instructions,
                    window.model.settings().serving.enabled,
                    kit,
                ));
            } else if let Some(label) = relays::login_label(entry) {
                if let Some(warning) =
                    relays::resume_warning(entry, window.model.settings().serving.enabled)
                {
                    row = row.child(
                        text(warning)
                            .wrap()
                            .role("status")
                            .key(format!("relay-resume-{address}"))
                            .color(kit.c.text_base),
                    );
                }
                let target = address.clone();
                row = row.child(
                    Button::new(label)
                        .disabled(entries.busy() || !access.ready)
                        .on_press(move |w: &mut Window| w.start_relay_login(&target, true))
                        .build(kit)
                        .key(format!("relay-login-{address}")),
                );
            }
        }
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
                            .wrap()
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

fn login_panel(
    entry: &shaman_protocol::Relay,
    display: &shaman_client_model::relays::LoginDisplay,
    browser_failed: bool,
    instructions: &shaman_protocol::RelayLoginInstructions,
    serving: bool,
    kit: &Kit,
) -> El {
    use shaman_client_model::relays;
    let attempt = display.login.attempt;
    let mut row = col()
        .key("relay-login-instructions")
        .role("group")
        .label("Login instructions")
        .gap(4.)
        .w_full()
        .child(
            text(relays::login_warning(entry, serving))
                .wrap()
                .key("relay-login-warning")
                .role("status")
                .color(kit.c.text_base),
        )
        .child(
            text(instructions.verification_uri.clone())
                .wrap()
                .key("relay-login-website")
                .role("text")
                .label(format!(
                    "Verification website {}",
                    instructions.verification_uri
                ))
                .color(kit.c.text_base),
        )
        .child(
            text(instructions.user_code.clone())
                .wrap()
                .key("relay-login-code")
                .role("text")
                .label(format!("Login code {}", instructions.user_code))
                .color(kit.c.text_base),
        );
    row = login_actions(row, attempt, browser_failed, kit);
    row = row.child(
        Button::new("Back")
            .on_press(move |w: &mut Window, tx: &mut Tx| {
                if let Some(d) = w
                    .model
                    .access_reading()
                    .entries
                    .display()
                    .filter(|d| d.login.attempt == attempt)
                {
                    tx.focus_when_shown(format!("relay-login-{}", d.address), true);
                    w.model.hide_relay_login();
                }
            })
            .build(kit)
            .key("relay-login-back"),
    );
    row
}

pub(crate) fn login_actions(
    mut row: El,
    attempt: uuid::Uuid,
    browser_failed: bool,
    kit: &Kit,
) -> El {
    use SemanticCommandId::{RelayCopyAddress, RelayCopyCode, RelayOpenBrowser};
    for (name, key, command) in [
        ("Open browser", "relay-login-browser", RelayOpenBrowser),
        ("Copy website", "relay-copy-website", RelayCopyAddress),
        ("Copy code", "relay-copy-code", RelayCopyCode),
    ] {
        row = row.child(
            Button::new(name)
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    if w.model
                        .access_reading()
                        .entries
                        .display()
                        .is_some_and(|d| d.login.attempt == attempt)
                    {
                        w.relay_instruction(command, tx);
                    }
                })
                .build(kit)
                .key(key),
        );
    }
    if browser_failed {
        let message = shaman_client_model::relays::BROWSER_FAILED;
        row = row.child(
            text(message)
                .wrap()
                .key("relay-login-browser-error")
                .role("alert")
                .label(message)
                .color(kit.c.text_base),
        );
    }
    row
}

impl Window {
    pub(crate) fn relay_instruction(&mut self, command: SemanticCommandId, tx: &mut Tx) -> bool {
        use SemanticCommandId::{RelayCopyAddress, RelayCopyCode, RelayOpenBrowser};
        let Some(display) = self.model.access_reading().entries.display() else {
            return false;
        };
        let Some(i) = &display.login.instructions else {
            return false;
        };
        let attempt = display.login.attempt;
        match command {
            RelayCopyAddress => self.services.clipboard.copy(tx, i.verification_uri.clone()),
            RelayCopyCode => self.services.clipboard.copy(tx, i.user_code.clone()),
            RelayOpenBrowser => {
                let failed = move |window: &mut Window| {
                    if window
                        .model
                        .access_reading()
                        .entries
                        .display()
                        .is_some_and(|d| d.login.attempt == attempt)
                    {
                        window.model.relay_browser_failed(attempt);
                    }
                };
                if !self
                    .services
                    .links
                    .try_open(tx, &i.verification_uri, Some(Box::new(failed)))
                {
                    self.model.relay_browser_failed(attempt);
                }
            }
            _ => return false,
        }

        true
    }
}
