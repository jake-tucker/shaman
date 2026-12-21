//! Private controls embedded in the issuing and discovery views.
use crate::{run::Ask, window::Window};
use rune::{El, Tx, text};
use rune_kit::{Button, Kit};
use shaman_client_model::{
    commands::SemanticCommandId as Id,
    interactive::{Attempt, NO_WAITING, Start},
};
use shaman_client_runtime::RuntimeRequest;
use uuid::Uuid;

#[derive(Clone)]
enum Action {
    Send(u64),
    Receive { pin: String, relay: String },
    End(Uuid),
}
impl Action {
    fn command(&self) -> Id {
        match self {
            Self::Send(_) => Id::ServeInteractivePair,
            Self::Receive { .. } => Id::ConnectInteractivePair,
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
                    tx.focus_when_shown(focus, true);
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
        if self.interactive.is_some() || !self.model.access_reading().ready {
            return;
        }
        if serial.is_some() {
            self.model.reveal_invite(false);
            self.model.show_invite_qr(false, self.invite_now());
        }
        self.interactive = Some(Attempt::opening(&start, serial));
        self.reply(vec![Ask::Runtime(RuntimeRequest::Interactive(start))]);
    }
    pub(crate) fn end_interactive(&mut self) {
        if let Some(a) = self.interactive.take() {
            self.reply(vec![Ask::Runtime(RuntimeRequest::EndInteractive(a.id))]);
        }
    }
    pub(crate) fn reconcile_interactive(&mut self) {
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
        return body.child(note(kit, &a.status)).child(button(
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
