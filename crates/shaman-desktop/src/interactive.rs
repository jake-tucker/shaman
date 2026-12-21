//! Private controls embedded in the issuing and discovery views.
use crate::{run::Ask, window::Window};
use rune::{El, Tx, text};
use rune_kit::{Button, Kit};
use shaman_client_model::{
    commands::SemanticCommandId as Id,
    exchange::*,
    interactive::{Attempt, EARLY_EXPIRY, FRESH_CODES, NO_WAITING, Side, Start, Update},
};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::interactive_pairing::*;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Clone)]
enum Action {
    Send(u64),
    Receive { pin: String, relay: String },
    End(Uuid),
    Verify(Uuid),
}
impl Action {
    fn command(&self) -> Id {
        match self {
            Self::Send(_) => Id::ServeInteractivePair,
            Self::Receive { .. } => Id::ConnectInteractivePair,
            Self::Verify(_) => Id::VerifyInteractiveCode,
            Self::End(_) => Id::EndInteractivePair,
        }
    }
}

impl Window {
    pub(crate) fn end_visible_attempt(&mut self, sending: bool, tx: &mut Tx) -> bool {
        let Some(attempt) = self
            .interactive
            .as_ref()
            .filter(|a| a.serial.is_some() == sending)
        else {
            return false;
        };
        self.interactive_action(Action::End(attempt.id), tx);
        true
    }

    fn interactive_action(&mut self, action: Action, tx: &mut Tx) {
        let (start, serial) = match (action.command(), action) {
            (Id::VerifyInteractiveCode, Action::Verify(id)) => {
                let now = self.exchange_now();
                if let Some(request) = self
                    .interactive
                    .as_mut()
                    .filter(|a| a.id == id)
                    .and_then(|a| a.submit(now))
                {
                    if let Some(a) = &mut self.interactive {
                        a.status = if a.serial.is_some() {
                            "Checking the second code before sending the invite…"
                        } else {
                            "Checking the first code…"
                        }
                        .into();
                    }
                    self.reply(vec![Ask::Runtime(RuntimeRequest::VerifyInteractive(
                        request,
                    ))]);
                    tx.focus_when_shown(
                        if self
                            .interactive
                            .as_ref()
                            .is_some_and(|a| a.serial.is_some())
                        {
                            "interactive-send-end"
                        } else {
                            "interactive-receive-end"
                        },
                        true,
                    );
                }
                return;
            }
            (Id::EndInteractivePair, Action::End(id)) => {
                if self.interactive.as_ref().is_some_and(|a| a.id == id) {
                    let focus = if let Some(pin) =
                        self.interactive.as_ref().and_then(|a| a.target.as_ref())
                    {
                        if self.model.discovery.selected_fingerprint() == Some(pin.as_str())
                            && self.model.discovery.selected().is_some()
                        {
                            format!("candidate-select-{pin}")
                        } else {
                            "invite-retry".to_owned()
                        }
                    } else {
                        "invite-copy".to_owned()
                    };
                    self.end_interactive();
                    if self.interactive.as_ref().is_some_and(|a| a.uncertain()) {
                        tx.focus_when_shown("interactive-replace", true);
                    } else {
                        tx.focus_when_shown(focus, true);
                    }
                }
                return;
            }
            (Id::ServeInteractivePair, Action::Send(serial)) if self.settings.is_open() => {
                let Ok(request) = self.model.send_interactively(serial, self.invite_now()) else {
                    return;
                };
                (Start::Send(request), Some(serial))
            }
            (Id::ConnectInteractivePair, Action::Receive { pin, relay })
                if self.model.invite_review().is_some() =>
            {
                let Ok(request) = self.model.receive_interactively(&pin, &relay) else {
                    return;
                };
                if self.model.needs_first_use_identity() {
                    if self.interactive.is_none() && !self.model.identity_step.is_open() {
                        self.interactive_setup = Some(request);
                        self.start_identity(
                            shaman_client_model::identity_step::IdentityUse::InteractiveLaptop,
                        );
                    }
                    return;
                }
                (Start::Receive(request), None)
            }
            _ => return,
        };
        self.launch_interactive(start, serial);
        tx.focus_when_shown(
            if serial.is_some() {
                "interactive-send-end"
            } else {
                "interactive-receive-end"
            },
            true,
        );
    }
    pub(crate) fn resume_interactive_receiver(&mut self) {
        let Some(original) = self.interactive_setup.take() else {
            return;
        };
        if !matches!(
            self.model.invite_review(),
            Some(
                shaman_client_model::invite::Review::Entry
                    | shaman_client_model::invite::Review::Error(_)
            )
        ) {
            return;
        }
        if let Ok(current) = self
            .model
            .receive_interactively(&original.expected_serving_pin, &original.selected_relay)
        {
            self.launch_interactive(Start::Receive(current), None);
        }
    }
    fn launch_interactive(&mut self, start: Start, serial: Option<u64>) {
        if self.interactive.as_ref().is_some_and(|a| !a.can_retry())
            || !self.model.access_reading().ready
        {
            return;
        }
        if serial.is_some() {
            self.model.reveal_invite(false);
            self.model.show_invite_qr(false, self.invite_now());
        }
        self.interactive = Some(Attempt::opening(&start, serial));
        self.reply(vec![Ask::Runtime(RuntimeRequest::Interactive(start))]);
    }
    pub(crate) fn exchange_now(&self) -> Instant {
        self.exchange_epoch + Duration::from_millis(self.session_clock.now().0)
    }
    pub(crate) fn receive_exchange(&mut self, id: Uuid, update: Update, tx: &mut Tx) {
        let now = self.exchange_now();
        let Some(a) = self.interactive.as_mut().filter(|a| a.id == id && !a.ended) else {
            return;
        };
        let input = matches!(
            update,
            Update::Sending(InteractiveDesktopState::ShowingFirstCode { .. })
                | Update::Receiving(InteractiveLaptopState::AwaitingFirstCode { .. })
        );
        if let Some((invite, preview)) = a.apply(id, update, now) {
            self.interactive = None;
            self.model.review_preview(invite, preview);
            self.present_invite();
            if matches!(
                self.model.invite_review(),
                Some(shaman_client_model::invite::Review::Ready { .. })
            ) {
                tx.focus_when_shown(format!("invite-{}-0", Id::ConnectConfirm.as_str()), true);
            }
        } else if a.sent() {
            tx.focus_when_shown("invite-copy", true);
        } else if a.uncertain() {
            tx.focus_when_shown("interactive-replace", true);
        } else if input {
            tx.focus_when_shown("interactive-input", true);
        }
    }
    pub(crate) fn poll_exchange(&mut self, tx: &mut Tx) -> bool {
        let now = self.exchange_now();
        let Some(a) = &mut self.interactive else {
            return false;
        };
        let Some(end) = a.deadline() else {
            return false;
        };
        let left = end.saturating_duration_since(now);
        if left.is_zero() {
            let id = a.id;
            let update = if a.serial.is_some() {
                Update::Sending(InteractiveDesktopState::Closed {
                    reason: if a.releasing() {
                        InteractiveDesktopCloseReason::UncertainDelivery
                    } else {
                        InteractiveDesktopCloseReason::TimedOut
                    },
                })
            } else {
                Update::Receiving(InteractiveLaptopState::Closed {
                    reason: InteractiveLaptopCloseReason::TimedOut,
                })
            };
            a.apply(id, update, now);
            self.reply(vec![Ask::Runtime(RuntimeRequest::EndInteractive(id))]);
            return true;
        }
        let fraction = left.subsec_nanos();
        tx.wake_after(if fraction == 0 {
            Duration::from_secs(1)
        } else {
            Duration::from_nanos(u64::from(fraction))
        });
        let display = (
            left.as_secs() + u64::from(fraction != 0),
            time_warning(left),
        );
        a.countdown.replace(display) != Some(display)
    }
    pub(crate) fn end_interactive(&mut self) {
        let now = self.exchange_now();
        if let Some(a) = self.interactive.as_mut().filter(|a| a.releasing()) {
            let id = a.id;
            a.apply(
                id,
                Update::Sending(InteractiveDesktopState::Closed {
                    reason: InteractiveDesktopCloseReason::UncertainDelivery,
                }),
                now,
            );
            self.reply(vec![Ask::Runtime(RuntimeRequest::EndInteractive(id))]);
            return;
        }
        if let Some(a) = self.interactive.take() {
            self.reply(vec![Ask::Runtime(RuntimeRequest::EndInteractive(a.id))]);
        }
    }
    pub(crate) fn reconcile_interactive(&mut self) {
        // Changing tabs and reconnecting must not dismiss the outcome.
        // Retire the warning only once fresh standing retires its invite.
        if let Some(a) = self.interactive.as_ref().filter(|a| a.uncertain()) {
            if self.model.access_reading().ready
                && self
                    .model
                    .private_invite(self.invite_now())
                    .is_none_or(|i| Some(i.serial) != a.serial)
            {
                self.interactive = None;
            }
            return;
        }
        if let Some(a) = &self.interactive
            && (!self.model.access_reading().ready
                || !self.model.settings().interactive_pairing
                || match a.serial {
                    Some(serial) => {
                        !self.settings.is_open()
                            || self.settings.group
                                != shaman_protocol::settings::SettingGroup::RemoteAccess
                            || self
                                .model
                                .private_invite(self.invite_now())
                                .is_none_or(|i| i.serial != serial)
                    }
                    None => !matches!(
                        self.model.invite_review(),
                        Some(
                            shaman_client_model::invite::Review::Entry
                                | shaman_client_model::invite::Review::Error(_)
                        )
                    ),
                })
        {
            self.end_interactive()
        }
    }
}

fn button(kit: &Kit, sending: bool, key: String, label: String, action: Action) -> El {
    let tab = if sending {
        crate::settings::MAIN_TAB_INDEX
    } else {
        0
    };
    Button::new(label.clone())
        .on_press(move |w: &mut Window, tx: &mut Tx| w.interactive_action(action.clone(), tx))
        .build(kit)
        .key(key)
        .tab_index(tab)
        .role("button")
        .label(label)
        .press_on_return()
}
fn note(kit: &Kit, sending: bool, s: &str) -> El {
    text(s.to_owned())
        .key(if sending {
            "interactive-send-status"
        } else {
            "interactive-receive-status"
        })
        .role("status")
        .live_region(rune::LiveRegion::Polite)
        .label(s.to_owned())
        .font(kit.ty.ui)
        .color(kit.c.text_base)
        .wrap()
}

pub(crate) fn controls(w: &Window, kit: &Kit, mut body: El, serial: Option<u64>) -> El {
    let sending = serial.is_some();
    let note = |kit: &Kit, s: &str| note(kit, sending, s);
    if let Some(a) = w.interactive.as_ref().filter(|a| a.serial == serial) {
        let choose = a.ended
            && a.target
                .as_deref()
                .is_some_and(|pin| w.model.discovery.waiting_relays(pin).len() > 1);
        body = body.child(note(kit, &a.status));
        if a.uncertain() {
            return body;
        }
        if let Some(relay) = a.selected_relay() {
            let label = format!("Relay: {relay}");
            body = body.child(
                text(label.clone())
                    .key("interactive-relay")
                    .role("text")
                    .label(label)
                    .font(kit.ty.ui)
                    .color(kit.c.text_base)
                    .wrap(),
            );
        }
        if a.can_retry() {
            let retry = match (&a.side, serial) {
                (Side::Sender(_), Some(serial)) => {
                    Some(("Start new attempt", Action::Send(serial)))
                }
                (Side::Receiver(x), None) => a
                    .target
                    .as_ref()
                    .zip(x.available_relays.get(x.selected_relay_index))
                    .map(|(pin, relay)| {
                        (
                            "Try again",
                            Action::Receive {
                                pin: pin.clone(),
                                relay: relay.clone(),
                            },
                        )
                    }),
                _ => None,
            };
            if let Some((label, action)) = retry {
                body = body
                    .child(
                        text(FRESH_CODES)
                            .key("interactive-fresh")
                            .role("text")
                            .font(kit.ty.ui)
                            .color(kit.c.text_base)
                            .wrap(),
                    )
                    .child(button(
                        kit,
                        sending,
                        "interactive-retry".into(),
                        label.into(),
                        action,
                    ));
            }
        }
        if !sending && a.deadline().is_some() {
            body = body.child(
                text(EARLY_EXPIRY)
                    .key("interactive-expiry")
                    .role("text")
                    .font(kit.ty.ui)
                    .color(kit.c.text_base),
            );
        }
        if let Some(end) = a.deadline() {
            let left = end.saturating_duration_since(w.exchange_now());
            body = body.child(
                text(format_countdown(left))
                    .key("interactive-time")
                    .role("text")
                    .font(kit.ty.ui_medium)
                    .color(kit.c.text_base),
            );
            if let Some(warning) = time_warning(left) {
                body = body.child(
                    text(warning)
                        .key("interactive-warning")
                        .role("alert")
                        .live_region(rune::LiveRegion::Assertive)
                        .label(warning)
                        .font(kit.ty.ui)
                        .color(kit.c.text_base),
                );
            }
        }
        let (shown, input) = match &a.side {
            Side::Sender(x) => match &x.phase {
                DesktopInteractivePhase::ShowingFirstCode {
                    d_to_l_code,
                    typed,
                    error,
                    submitting: false,
                    ..
                } => (Some(d_to_l_code), Some((typed, error))),
                _ => (None, None),
            },
            Side::Receiver(x) => match &x.phase {
                LaptopInteractivePhase::AwaitingFirstCode {
                    typed,
                    error,
                    submitting: false,
                    ..
                } => (None, Some((typed, error))),
                LaptopInteractivePhase::ShowingSecondCode { l_to_d_code, .. } => {
                    (Some(l_to_d_code), None)
                }
                _ => (None, None),
            },
        };
        if shown.is_some() || input.is_some() {
            body = body.child(
                text(DIRECT_TRANSFER_INSTRUCTION)
                    .key("interactive-direct")
                    .role("text")
                    .wrap()
                    .font(kit.ty.ui)
                    .color(kit.c.text_base),
            );
        }
        if let Some(code) = shown {
            let spoken = code
                .as_str()
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            body = body.child(
                text(code.as_str().to_owned())
                    .key("interactive-code")
                    .role("text")
                    .label(spoken)
                    .font(kit.ty.ui_medium)
                    .color(kit.c.text_base),
            );
        }
        if let Some((typed, error)) = input {
            let id = a.id;
            let label = if sending {
                "Step 2 of 2. Enter the second code from the receiving machine."
            } else {
                "First verification code"
            };
            let value = typed.display_upper();
            body = body
                .child(
                    text(label)
                        .key("interactive-prompt")
                        .role("status")
                        .live_region(rune::LiveRegion::Polite)
                        .label(label)
                        .font(kit.ty.ui)
                        .color(kit.c.text_base)
                        .wrap(),
                )
                .child(
                    text(if value.is_empty() {
                        "XXXX XXXX".to_owned()
                    } else {
                        value
                    })
                    .key("interactive-input")
                    .role("textbox")
                    .focusable(true)
                    .label(label)
                    .tab_index(if sending {
                        crate::settings::MAIN_TAB_INDEX
                    } else {
                        0
                    })
                    .font(kit.ty.ui_medium)
                    .color(kit.c.text_base)
                    .fill(kit.c.layer_02)
                    .padding(10.)
                    .wrap()
                    .on_key(
                        move |w: &mut Window, e: &rune::KeyEvent, tx: &mut Tx| {
                            use rune::Key;

                            if e.mods.ctrl || e.mods.cmd || e.mods.alt || e.mods.logo {
                                return false;
                            }
                            let Some(a) = w.interactive.as_mut().filter(|a| a.id == id) else {
                                return false;
                            };
                            match &e.key {
                                Key::Enter => w.interactive_action(Action::Verify(id), tx),
                                Key::Backspace => match &mut a.side {
                                    Side::Sender(x) => x.delete_backward(),
                                    Side::Receiver(x) => x.delete_backward(),
                                },
                                Key::Text(c) if c.chars().count() == 1 => match &mut a.side {
                                    Side::Sender(x) => x.insert_text(c),
                                    Side::Receiver(x) => x.insert_text(c),
                                },
                                _ => return false,
                            }
                            true
                        },
                    ),
                );
            if let Some(error) = error {
                body = body.child(
                    text(error.clone())
                        .key("interactive-error")
                        .role("alert")
                        .live_region(rune::LiveRegion::Assertive)
                        .label(error.clone())
                        .wrap()
                        .font(kit.ty.ui)
                        .color(kit.c.text_base),
                );
            }
            body = body.child(button(
                kit,
                sending,
                "interactive-verify".into(),
                "Verify code".into(),
                Action::Verify(id),
            ));
        }
        return body.child(button(
            kit,
            sending,
            if sending {
                "interactive-send-end"
            } else {
                "interactive-receive-end"
            }
            .into(),
            if choose {
                "Choose another relay"
            } else if a.ended {
                "Back"
            } else {
                "Cancel attempt"
            }
            .into(),
            Action::End(a.id),
        ));
    }
    if let Err(reason) = w.model.interactive_available() {
        return body.child(note(kit, reason));
    }
    if let Some(serial) = serial {
        return match w.model.interactive_offers(serial, w.invite_now()) {
            Err(reason) => body.child(note(kit, reason)),
            Ok(relays) => body
                .child(note(
                    kit,
                    &format!(
                        "Use the same account on both machines. This invite offers {}",
                        relays.join(", ")
                    ),
                ))
                .child(button(
                    kit,
                    sending,
                    "interactive-send".into(),
                    "Pair interactively".into(),
                    Action::Send(serial),
                )),
        };
    }
    let Some(pin) = w.model.discovery.selected_fingerprint() else {
        return body;
    };
    let relays = w.model.discovery.waiting_relays(pin);
    if relays.is_empty() {
        return body.child(note(kit, NO_WAITING));
    }
    body = body.child(note(
        kit,
        "Use the same account on a relay offered by the invite. A listing does not show whether an attempt is open.",
    ));
    for relay in relays {
        body = body.child(button(
            kit,
            sending,
            format!("interactive-receive-{relay}"),
            format!("Pair interactively via {relay}"),
            Action::Receive {
                pin: pin.to_owned(),
                relay,
            },
        ))
    }
    body
}

pub(crate) fn keep_invite(kit: &Kit, id: Uuid) -> El {
    button(
        kit,
        true,
        "interactive-send-end".into(),
        "Keep invite".into(),
        Action::End(id),
    )
}
