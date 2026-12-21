//! Private invitation preview and verified access. Rune owns only the focused field and selection.
use crate::window::Window;
use rune::{El, ScrollSpec, TextEdit, Tx, col, el, row, text};
use rune_kit::{Button, Kit, TextInput};
use shaman_client_model::{commands::SemanticCommandId as Command, invite::Review};

use shaman_client_model::invite::ReverseAccess;
#[derive(Clone)]
pub(crate) enum Opener {
    Control(String),
    Surface(shaman_client_model::keys::KeySurface),
}

impl Window {
    pub(crate) fn verify_machine(&mut self) {
        if let Some(ask) = self.model.verify_draft() {
            self.reply(vec![crate::run::Ask::Runtime(
                shaman_client_runtime::RuntimeRequest::VerifyInvite(ask),
            )]);
        }
    }
    pub(crate) fn present_invite(&mut self) {
        self.composer_completion.dismiss_active();
        self.show_draft();
        self.invite_field = TextEdit::new(match self.model.invite_review() {
            Some(Review::Ready { name, .. }) => name.as_str(),
            _ => "",
        });
    }
    pub(crate) fn close_invite(&mut self) {
        self.invite_opener = None;
        self.interactive_setup = None;
        if self
            .interactive
            .as_ref()
            .is_some_and(|a| a.serial.is_none())
        {
            self.end_interactive();
        }
        self.offer_setup = false;
        self.model.close_invite();
        self.invite_field = TextEdit::new("");
    }
    /// The explicit pairing command also searches. A private paste from
    /// the access bar opens only the offline field.
    pub(crate) fn pair_with_machine(&mut self, tx: &mut Tx) {
        let opener = if self.settings.is_open() {
            Opener::Control(format!("access-{}", Command::PairOpen.as_str()))
        } else {
            Opener::Surface(
                self.leave_look_into()
                    .unwrap_or_else(|| self.model.key_surface()),
            )
        };
        self.begin_pairing(None, opener, tx);
    }
    pub(crate) fn begin_pairing(&mut self, pin: Option<String>, opener: Opener, tx: &mut Tx) {
        if self.guard_access_switch(
            crate::settings::switch::Destination::Pair(pin.clone(), opener.clone()),
            tx,
        ) {
            return;
        }
        self.invite_opener = Some(opener);
        self.invite_action(Command::PairOpen, 0, tx);
        self.discover(false);
        if let Some(pin) = pin {
            self.model.expect_machine(pin);
        }
    }
    fn discover(&mut self, refresh: bool) {
        let request = self.model.start_discovery(refresh);
        self.reply(vec![crate::run::Ask::Runtime(
            shaman_client_runtime::RuntimeRequest::Discover(request),
        )]);
    }
    pub(crate) fn invite_action(&mut self, command: Command, index: usize, tx: &mut Tx) {
        match command {
            Command::ConnectPasteSelected => {
                self.model.expect_selected_machine();
                tx.focus_when_shown("invite-retry", true);
            }
            Command::PairOpen => {
                self.model.open_invite_entry();
                self.present_invite();

                tx.focus_when_shown("invite-retry", true);
            }
            Command::ConnectLookAgain if self.model.discovery.can_refresh() => self.discover(true),
            Command::RemoteAccessOpen => {
                if let Some(name) = self
                    .model
                    .discovery
                    .selected()
                    .and_then(|m| m.saved_remote(&self.model.machines()).map(str::to_owned))
                {
                    self.close_invite();
                    self.open_remote_access(
                        shaman_client_model::access::AccessTarget::Session(
                            &shaman_protocol::Outlook::Remote(name),
                        ),
                        crate::settings::AccessOpener::Surface(self.model.key_surface()),
                        tx,
                    );
                }
            }
            Command::ConnectPairBackAct => self.model.toggle_offer(),
            Command::WslOpen if self.model.verified_invite().is_some() => {
                if self.model.offer_selected() {
                    self.model.toggle_offer();
                }
                self.open_wsl_dialog(tx);
            }
            Command::ServeOpen | Command::SettingsRowOpen | Command::RelayOpen
                if self.model.verified_invite().is_some() =>
            {
                if self.model.offer_selected() {
                    self.model.toggle_offer();
                }
                self.offer_setup = true;
                if command == Command::RelayOpen {
                    self.open_relays(tx);
                } else {
                    if !self.settings.is_open() {
                        self.open_settings(tx);
                    }
                    if self.settings.is_open() {
                        self.show_settings_group(
                            shaman_protocol::settings::SettingGroup::RemoteAccess,
                            false,
                            tx,
                        );
                        let key = crate::settings::row_key(if command == Command::ServeOpen {
                            "serving.enabled"
                        } else {
                            "serving.bindAddress"
                        });
                        tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, key.clone());
                        tx.focus_when_shown(key, true);
                    }
                }
                self.offer_setup = self.settings.is_open();
            }
            Command::RelayOpen => {
                self.close_invite();
                self.run_command(Command::RelayOpen, tx);
            }
            Command::ConnectClose => {
                let opener = self.invite_opener.take();
                self.close_invite();
                match opener {
                    Some(Opener::Control(key)) => tx.focus_when_shown(key, true),
                    Some(Opener::Surface(surface)) => self.restore_focus_to(surface, tx),
                    None => {}
                }
            }
            Command::ConnectReviewBack if self.model.has_retarget_warning() => {
                self.model.back_to_discovery();
                self.present_invite();
                tx.focus_when_shown("invite-retry", true);
            }
            Command::ConnectReviewBack => self.model.leave_verification(),
            Command::OutlookSelect => {
                if let Some(saved) = self.model.paired_remote()
                    && let Some(target) = self
                        .model
                        .remotes()
                        .listed()
                        .iter()
                        .find(|r| r.fingerprint == saved.fingerprint)
                {
                    let outlook = shaman_protocol::Outlook::Remote(target.name.clone());
                    self.close_invite();
                    if self.settings.is_open() {
                        self.close_settings(tx);
                    }
                    self.turn_outlook(outlook);
                }
            }
            Command::ConnectConfirm if self.model.has_retarget_warning() => {
                self.model.accept_invite_target()
            }
            Command::ConnectConfirm if self.model.invite_login_open() => {
                self.model.begin_invite_login();
                self.reply(Vec::new());
            }
            Command::ConnectConfirm
                if self.model.pairing().needs_save() || self.model.verified_invite().is_some() =>
            {
                if let Some(command) = self
                    .model
                    .retry_pairing_save()
                    .or_else(|| self.model.pair_draft())
                {
                    self.model.show_pairing_progress();
                    self.reply(vec![crate::run::Ask::Runtime(
                        shaman_client_runtime::RuntimeRequest::Pair(command),
                    )]);
                }
            }
            Command::ConnectConfirm if self.model.invite_name_error().is_none() => {
                if self.model.verification_error().is_some() {
                    self.model.leave_verification()
                }
                if self.model.needs_first_use_identity() {
                    self.start_identity(
                        shaman_client_model::identity_step::IdentityUse::PrepareInvite,
                    )
                } else {
                    self.verify_machine()
                }
            }
            Command::ConnectCopyFingerprint => {
                if let Some(Review::Ready { preview, .. }) = self.model.invite_review() {
                    self.services
                        .clipboard
                        .copy(tx, preview.fingerprint.clone());
                }
            }
            Command::ConnectRestoreOrder => self.model.restore_invite_order(),
            Command::ConnectMoveAddressUp => self.model.move_invite_way(Some(index), -1),
            Command::ConnectMoveAddressDown => self.model.move_invite_way(Some(index), 1),
            _ => {}
        }
    }
}

fn action(kit: &Kit, label: impl Into<String>, command: Command, index: usize) -> El {
    let label = label.into();
    Button::new(label.clone())
        .on_press(move |w: &mut Window, tx: &mut Tx| w.invite_action(command, index, tx))
        .build(kit)
        .key(format!("invite-{}-{index}", command.as_str()))
        .press_on_return()
        .label(label)
}

fn discovery_body(w: &Window, kit: &Kit, mut body: El, line: impl Fn(String, String) -> El) -> El {
    use shaman_client_model::discovery::{GroupState, waiting_label};
    let found = &w.model.discovery;
    if found.request().is_none() {
        return body;
    }
    let saved = w.model.machines();
    body = crate::interactive::controls(w, kit, body, None);
    if w.interactive.as_ref().is_some_and(|a| a.serial.is_none()) {
        return body;
    }
    if let Some(status) = found.status() {
        body = body.child(line("discovery-status".into(), status.into()).role("status"));
    }
    if found.can_refresh() {
        body = body.child(action(kit, "Refresh", Command::ConnectLookAgain, 0));
    }
    if !found.any_relays()
        || found
            .groups()
            .iter()
            .any(|g| g.state == GroupState::LoginNeeded)
    {
        body = body.child(action(kit, "Log in to a relay", Command::RelayOpen, 0));
    }
    for group in found.groups() {
        body = body.child(
            line(
                format!("discovery-relay-{}", group.address),
                format!("{} · {}", group.address, group.status(found)),
            )
            .role("status"),
        );
    }
    if found.missing().is_some() {
        body =
            body.child(line("discovery-missing".into(), "No longer listed".into()).role("status"));
    }
    if let Some(machine) = found.details() {
        body = body.child(line(
            format!("candidate-details-{}", machine.fingerprint),
            machine.details(found, &saved),
        ));
        if found.selected().is_some() {
            body = body.child(action(
                kit,
                "Paste invite from this machine",
                Command::ConnectPasteSelected,
                0,
            ));
        }
        if found.missing().is_none() && machine.saved_remote(&saved).is_some() {
            body = body.child(action(kit, "Manage remote", Command::RemoteAccessOpen, 0));
        }
    }
    for waiting in [true, false] {
        let mut rows = found.section(waiting).peekable();
        if rows.peek().is_none() {
            continue;
        }
        body = body.child(
            line(
                format!("discovery-section-{waiting}"),
                format!("{} · Unverified", waiting_label(waiting)),
            )
            .role("heading"),
        );
        for machine in rows {
            let pin = machine.fingerprint.clone();
            let label = if found.stale(machine) {
                format!("Refreshing… · {}", machine.shown_name())
            } else {
                machine.shown_name()
            };
            let key = format!("candidate-select-{pin}");
            body = body.child(
                Button::new(label.clone())
                    .on_press(move |w: &mut Window| w.model.discovery.select(&pin))
                    .build(kit)
                    .key(key)
                    .press_on_return()
                    .role("button")
                    .label(label),
            );
            let access = machine.access(&saved);
            if !access.is_empty() {
                body = body.child(line(
                    format!("candidate-access-{}", machine.fingerprint),
                    access,
                ));
            }
        }
    }
    body
}
fn reverse_access(
    w: &Window,
    kit: &Kit,
    mut body: El,
    name: &str,
    ways: &[shaman_protocol::Way],
    line: &impl Fn(String, String) -> El,
) -> El {
    let c = &kit.c;
    if let Some(status) = w.model.reverse_access() {
        let selected = w.model.offer_selected();
        if status != ReverseAccess::Existing {
            body = body.child(line(
                "invite-offer-terms".into(),
                shaman_client_model::invite::OFFER_TERMS.into(),
            ));
        }
        if status == ReverseAccess::Existing && selected {
            body = body.child(action(
                kit,
                "Clear offer and continue one way",
                Command::ConnectPairBackAct,
                0,
            ));
        } else if status == ReverseAccess::Available || selected {
            let label = format!("Offer to let {name} access this machine");
            body = body.child(
                row()
                    .key("invite-connect.pair-back.act-0")
                    .role("checkbox")
                    .label(label.clone())
                    .checked(selected)
                    .cursor(rune::Cursor::Pointer)
                    .w_full()
                    .gap(8.)
                    .center_y()
                    .on_press(|w: &mut Window, tx: &mut Tx| {
                        w.invite_action(Command::ConnectPairBackAct, 0, tx)
                    })
                    .child(rune_kit::Switch::new(selected).build(kit).inert())
                    .child(
                        text(label)
                            .wrap()
                            .font(kit.ty.body_medium)
                            .color(c.text_base),
                    ),
            );
        }
        if selected && status != ReverseAccess::Available {
            body = body.child(line(
                "invite-offer-changed".into(),
                "The offer is unavailable. Fix it or clear the offer to pair one way.".into(),
            ));
        }
        match status {
            ReverseAccess::ServingOff => {
                body = body
                    .child(line(
                        "invite-serving-off".into(),
                        "Serving is off. You can still pair one way.".into(),
                    ))
                    .child(action(kit, "Review serving", Command::ServeOpen, 0))
            }
            ReverseAccess::NoWay | ReverseAccess::Overflow => {
                let reason = if status == ReverseAccess::Overflow {
                    "Too many direct addresses to deliver the offer. You can still pair one way."
                } else {
                    "No eligible way to deliver the offer. You can still pair one way."
                };
                body = body
                    .child(line("invite-no-way".into(), reason.into()))
                    .child(action(kit, "Review listener", Command::SettingsRowOpen, 0));
                if status == ReverseAccess::NoWay {
                    body = body.child(action(
                        kit,
                        "Review relay login and serving",
                        Command::RelayOpen,
                        0,
                    ));
                    if w.platform == crate::platform::Platform::Windows
                        && ways
                            .iter()
                            .any(|way| matches!(way, shaman_protocol::Way::Wsl { .. }))
                    {
                        body = body.child(action(kit, "Review WSL setup", Command::WslOpen, 0));
                    }
                }
            }
            _ => {}
        }
    }
    body
}
pub(crate) fn view(w: &Window, kit: &Kit, layer: &mut Vec<El>) {
    if w.offer_setup || w.model.wsl().is_open() {
        return;
    }
    let Some(review) = w.model.invite_review() else {
        return;
    };
    if w.model.identity_step.is_open() {
        if !w.settings.is_open() {
            crate::settings::identity::confirmation_view(w, kit, layer);
        }
        return;
    }
    let verified = w.model.verification_open();
    let refused = w.model.verification_error().is_some();
    let title = if matches!(review, Review::Completion(_)) {
        "Pairing"
    } else if matches!(review, Review::Entry | Review::Error(_))
        && w.model.discovery.request().is_some()
    {
        "Pair with a machine"
    } else if w.model.invite_login_open() {
        "Relay login"
    } else if refused {
        "Could not verify machine"
    } else if verified {
        "Review offered access"
    } else {
        "Review invite offline"
    };
    let c = &kit.c;
    let line = |key: String, value: String| {
        text(value.clone())
            .key(key)
            .role("text")
            .label(value)
            .w_full()
            .wrap()
            .font(kit.ty.ui)
            .color(c.text_base)
    };
    let mut body = col()
        .key("invite-body")
        .w_full()
        .gap(6.)
        .shrink()
        .min_h(0.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    match review {
        Review::Completion(message) => {
            if !w.model.pairing().needs_save() && !w.model.pairing().busy() {
                let mut lines = message.lines();
                body = body.child(line(
                    "invite-result".into(),
                    lines.next().unwrap_or_default().into(),
                ));
                for (i, detail) in lines.enumerate() {
                    body = body.child(line(format!("invite-result-detail-{i}"), detail.into()));
                }
            }
        }
        Review::Entry | Review::Error(_) => {
            let label = if let Review::Error(message) = review {
                body = body.child(line("invite-error".into(), (*message).into()));
                "Paste again"
            } else {
                "Paste invite"
            };
            body = body.child(
                rune::text_input(&w.invite_field, kit.ty.ui_medium)
                    .key("invite-retry")
                    .role("textbox")
                    .label(label)
                    .placeholder(label, c.text_muted)
                    .secure()
                    .w_full()
                    .padding(10.)
                    .radius(kit.radius.md)
                    .fill(c.layer_02)
                    .on_edit(|w: &mut Window| &mut w.invite_field)
                    .on_input_change(|w: &mut Window, _| w.invite_field = TextEdit::new(""))
                    .on_input_paste(|w: &mut Window, content, _| {
                        if !w.model.review_input(content.text()) {
                            w.model.review_raw(content.text());
                        }
                        w.present_invite();
                        true
                    }),
            );

            body = discovery_body(w, kit, body, line);
        }
        Review::Ready { preview, name, .. } if verified => {
            for (i, value) in w.model.verification_lines(name).into_iter().enumerate() {
                body = body.child(line(format!("invite-access-{i}"), value));
            }
            body = body.child(action(
                kit,
                "Copy fingerprint",
                Command::ConnectCopyFingerprint,
                0,
            ));
            for (i, way) in preview.ways.iter().enumerate() {
                body = body.child(line(
                    format!("invite-way-{i}"),
                    w.model
                        .invite_way(way, w.platform == crate::platform::Platform::Windows, None)
                        .to_string(),
                ));
            }
            body = reverse_access(w, kit, body, name, &preview.ways, &line);
            if let Some(verified) = w.model.verified_invite() {
                let review = shaman_client_model::paired_peers::PairingPreparationReview::of(
                    &verified.review.terms,
                    name,
                );
                body = body
                    .child(line("invite-sharing".into(), review.other_sharing_line))
                    .child(line(
                        "invite-local-sharing".into(),
                        format!(
                            "{}: {}",
                            review.local_sharing_label,
                            if review.initial_local_share {
                                "on"
                            } else {
                                "off"
                            }
                        ),
                    ))
                    .child(line("invite-disclosure".into(), review.disclosure.into()))
                    .child(line(
                        "invite-cancel-note".into(),
                        review.cancellation_note.into(),
                    ));
            }
        }
        Review::Ready { preview, .. } => {
            body = body
                .child(
                    text("Fingerprint")
                        .key("invite-pin-label")
                        .role("heading")
                        .label("Fingerprint")
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                )
                .child(line("invite-pin".into(), preview.fingerprint.clone()).font(kit.ty.mono))
                .child(action(
                    kit,
                    "Copy fingerprint",
                    Command::ConnectCopyFingerprint,
                    0,
                ));
            if let Some(warning) = w.model.retarget_warning() {
                body = body
                    .child(line("invite-mismatch".into(), warning))
                    .child(action(
                        kit,
                        "Continue with the invite’s machine",
                        Command::ConnectConfirm,
                        0,
                    ))
                    .child(action(kit, "Back", Command::ConnectReviewBack, 0));
            } else if w.model.invite_name_error().is_none() {
                body = body.child(action(kit, "Verify machine", Command::ConnectConfirm, 0));
            }
            for (i, value) in w.model.review_lines().into_iter().enumerate() {
                body = body.child(line(format!("invite-detail-{i}"), value));
            }
            body = body
                .child(
                    text("Local name")
                        .key("invite-name-label")
                        .role("text")
                        .label("Local name")
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                )
                .child(
                    TextInput::new(&w.invite_field)
                        .label("Local name")
                        .width(None)
                        .on_edit(|w: &mut Window| &mut w.invite_field)
                        .on_change(|w: &mut Window, _| {
                            w.model.set_invite_name(&w.invite_field.text);
                        })
                        .build(kit)
                        .key("invite-name"),
                )
                .child(
                    text("Ways to connect in preference order")
                        .key("invite-order")
                        .role("heading")
                        .label("Ways to connect in preference order")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                );
            body = body.child(action(
                kit,
                "Restore original order",
                Command::ConnectRestoreOrder,
                0,
            ));
            for (i, way) in preview.ways.iter().enumerate() {
                let mut controls = row()
                    .key(format!("invite-controls-{i}"))
                    .gap(8.)
                    .role("group")
                    .label(format!("Preference {}", i + 1));
                if i > 0 {
                    controls =
                        controls.child(action(kit, "Move up", Command::ConnectMoveAddressUp, i));
                }
                if i + 1 < preview.ways.len() {
                    controls = controls.child(action(
                        kit,
                        "Move down",
                        Command::ConnectMoveAddressDown,
                        i,
                    ));
                }
                body = body
                    .child(line(
                        format!("invite-way-{i}"),
                        format!(
                            "{}. {}",
                            i + 1,
                            w.model.invite_way(
                                way,
                                w.platform == crate::platform::Platform::Windows,
                                None
                            )
                        ),
                    ))
                    .child(controls);
            }
        }
    }
    let panel = col()
        .key("invite-dialog")
        .role("dialog")
        .label(title)
        .w_full()
        .max_w(640.)
        .max_h(680.)
        .shrink()
        .min_h(0.)
        .padding(20.)
        .gap(12.)
        .radius(kit.radius.xl)
        .fill(c.layer_01)
        .border(1., c.border_base)
        .child(
            text(title)
                .key("invite-title")
                .role("heading")
                .label(title)
                .font(kit.ty.body_medium)
                .color(c.text_base),
        )
        .child(body);
    let panel = if let Some(saved) = w.model.paired_remote() {
        panel.child(action(
            kit,
            format!("Look into {}", saved.name),
            Command::OutlookSelect,
            0,
        ))
    } else if w.model.pairing().needs_save() {
        panel
            .child(line(
                "invite-save-warning".into(),
                shaman_client_model::invite::UNSAVED.into(),
            ))
            .child(action(kit, "Retry saving", Command::ConnectConfirm, 0))
    } else if w.model.pairing().busy() {
        panel.child(line(
            "invite-busy".into(),
            "Pairing in progress. Closing lets accepted work finish.".into(),
        ))
    } else if verified {
        let panel = if let Some(message) = w.model.invite_login_text() {
            let panel = panel.child(line("invite-login".into(), message));
            if let Some(label) = w.model.invite_login_action() {
                panel.child(action(kit, label, Command::ConnectConfirm, 0))
            } else if let Some(display) = w
                .model
                .invite_login_display()
                .filter(|d| d.login.instructions.is_some())
            {
                crate::settings::relays::login_actions(
                    panel,
                    display.login.attempt,
                    w.model
                        .access_reading()
                        .entries
                        .browser_failed(display.login.attempt),
                    kit,
                )
            } else {
                panel
            }
        } else if refused {
            panel
                .child(action(kit, "Try again", Command::ConnectConfirm, 0))
                .child(action(kit, "Use another invite", Command::PairOpen, 0))
        } else if w.model.offer_selected()
            && w.model.reverse_access() != Some(ReverseAccess::Available)
        {
            panel
        } else if let Some(label) = w.model.pair_label() {
            panel.child(action(kit, label, Command::ConnectConfirm, 0))
        } else {
            panel
        };
        panel.child(action(kit, "Back", Command::ConnectReviewBack, 0))
    } else {
        panel
    };
    let panel = panel
        .child(action(
            kit,
            if verified {
                "Cancel"
            } else if w.model.paired_remote().is_some() {
                "Done"
            } else {
                "Close"
            },
            Command::ConnectClose,
            0,
        ))
        .modal_tx(true, move |w: &mut Window, tx: &mut Tx| {
            if w.end_visible_attempt(false, tx) {
                return;
            }
            let command =
                if verified || w.model.has_retarget_warning() || w.model.invite_login_open() {
                    Command::ConnectReviewBack
                } else {
                    Command::ConnectClose
                };
            w.invite_action(command, 0, tx)
        })
        .modal_click_outside(true);
    let panel = kit.elevate(panel, &kit.elevation.overlay);
    layer.push(
        el().key("invite-scrim")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("invite-layer")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .padding(20.)
            .center()
            .child(panel),
    );
}

#[cfg(any(test, debug_assertions))]
pub(crate) fn example() -> String {
    use shaman_protocol::Way;
    example_with_ways(vec![
        Way::Direct("10.1.2.3:7777".parse().unwrap()),
        Way::Relay("https://relay.example.org".into()),
    ])
}
#[cfg(any(test, debug_assertions))]
pub(crate) fn example_with_ways(ways: Vec<shaman_protocol::Way>) -> String {
    use shaman_pairing::invite_v2::{IdentityPin, InviteToken, InviteV2, encode_invite_v2};
    encode_invite_v2(&InviteV2 {
        serving_pin: IdentityPin::from_bytes([0x42; 32]),
        token: InviteToken::from_bytes([17; 32]),
        hostname: "studio".into(),
        ways,
    })
    .unwrap()
    .0
}

#[cfg(any(test, debug_assertions))]
pub(crate) fn pose_discovery(w: &mut Window, missing: bool) {
    use shaman_protocol::{RelayMachine, RelayMachines, RelayMachinesAnswer};
    w.model.open_invite_entry();
    let pin = "42".repeat(32);
    for iteration in 0..=usize::from(missing) {
        let req = w.model.start_discovery(iteration != 0);
        let found = &mut w.model.discovery;
        let address = "https://home.example".to_owned();
        found.receive(
            req,
            shaman_client_model::discovery::Answer::Listing(
                shaman_client_model::discovery::LoginSnapshot::logged_in(vec![
                    address.clone(),
                    "https://office.example".into(),
                ]),
            ),
        );
        let _ = found.take_searches();
        found.answered(
            req,
            RelayMachines {
                address,
                answer: RelayMachinesAnswer::Listed {
                    machines: vec![
                        RelayMachine {
                            fingerprint: if iteration == 0 {
                                pin.clone()
                            } else {
                                "43".repeat(32)
                            },
                            hostname: "Studio".into(),
                            waiting: true,
                            remote: None,
                        },
                        RelayMachine {
                            fingerprint: "ab".repeat(32),
                            hostname: "Phone".into(),
                            waiting: false,
                            remote: None,
                        },
                    ],
                    cut_short: false,
                },
            },
        );
        if iteration == 0 {
            found.select(&pin);
        }
    }
    w.present_invite();
}

#[cfg(any(test, debug_assertions))]
pub(crate) fn login_fixture(
    w: &Window,
) -> (shaman_protocol::RelayListing, shaman_protocol::RelayLogin) {
    use shaman_protocol::*;
    let mut list = w
        .model
        .access_reading()
        .relays
        .clone()
        .unwrap_or(RelayListing {
            instance: Default::default(),
            revision: 0,
            relays: vec![],
        });
    list.revision += 1;
    list.relays = vec![Relay {
        address: "https://relay.example.org".into(),
        state: RelayState::LoginNeeded,
        account: None,
        serve_through: false,
        unreachable: None,
        pinned_in: None,
        login_needed_notice: None,
        login: None,
    }];
    let login = RelayLogin {
        attempt: uuid::Uuid::from_u128(1337),
        outcome: RelayLoginOutcome::Pending,
        instructions: Some(RelayLoginInstructions {
            verification_uri: "https://example.org/device".into(),
            user_code: "SAMP-LE42".into(),
        }),
    };
    (list, login)
}

#[cfg(any(test, debug_assertions))]
pub(crate) fn pose_login(w: &mut Window) {
    use shaman_client_model::{
        invite::VerificationAnswer,
        relays::{Answer, LoginAnswer, Outcome},
    };
    let (mut list, login) = login_fixture(w);
    let address = list.relays[0].address.clone();
    w.model.relay_listing(&list);
    w.model.review_raw(&example());
    let ask = w.model.verify_draft().unwrap();
    w.model
        .receive_verification(VerificationAnswer::LoginNeeded(ask.id, address.clone()));
    w.model.begin_invite_login();
    let ticket = w.model.take_relay_request().unwrap().ticket;
    list.revision += 1;
    list.relays[0].login = Some(login.clone());
    w.model.take_relay_answer(Answer {
        ticket,
        outcome: Outcome::Login(Box::new(LoginAnswer {
            address,
            problem: None,
            refreshed: Some(list.public_progress()),
            result: Ok(shaman_protocol::RelayLoginStanding::Begun { login }),
        })),
    });
    let _ = w.model.take_relay_request();
    w.present_invite();
}
