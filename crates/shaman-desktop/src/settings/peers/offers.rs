//! Local review stays with this window. Only the server can change an offer.
use super::{Ask, MAIN_TAB_INDEX, OwnRequest, PeersView, Window, reached};
use rune::{El, TextEdit, Tx, col, text};
use rune_kit::{Button, Kit};
use shaman_client_model::{
    access::{accept_or_rename_offer, decline_offer},
    commands::SemanticCommandId as Id,
    paired_peers::PairBackOfferReview,
};
use shaman_protocol::HeldOffer;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub(super) struct Review {
    pub(super) offer: HeldOffer,
    pub(super) name: TextEdit,
    sharing: bool,
    armed: bool,
    pub(super) busy: bool,
    error: Option<String>,
}
impl Review {
    fn new(o: &HeldOffer) -> Self {
        let name = o.answer.as_ref().map_or(&o.offered_name, |a| &a.name);
        Self {
            offer: o.clone(),
            name: TextEdit::new(name),
            sharing: PairBackOfferReview::of(o).initial_local_share,
            armed: false,
            busy: false,
            error: None,
        }
    }
    pub(super) fn has_input(&self) -> bool {
        let original = self
            .offer
            .answer
            .as_ref()
            .map_or(&self.offer.offered_name, |a| &a.name);
        !self.busy
            && (self.armed
                || self.name.text != *original
                || self.sharing != PairBackOfferReview::of(&self.offer).initial_local_share)
    }
}
impl PeersView {
    pub(super) fn disarm_offer(&mut self, tx: &mut Tx) -> bool {
        if let Some((_, pin)) = self.withdrawing.take() {
            tx.focus_when_shown(super::part_key(&pin, "withdraw"), true);
            return true;
        }
        if let Some(f) = self.offer.as_mut().filter(|f| f.armed && !f.busy) {
            f.armed = false;
            tx.focus_when_shown("settings-peer-offer-decline", true);
            return true;
        }
        false
    }
}
impl Window {
    pub(crate) fn offer_withdrawn(&mut self, id: Uuid, error: Option<String>, tx: &mut Tx) {
        if let Some((_, pin)) = self
            .settings
            .peers
            .withdrawal_pending
            .take_if(|(sent, _)| *sent == id)
        {
            if self.settings.is_open()
                && self.settings.group == shaman_protocol::settings::SettingGroup::RemoteAccess
                && self.settings.peers.managing.contains(&pin)
            {
                tx.focus_when_shown(super::part_key(&pin, "manage"), true);
            }
            self.settings.peers.offer_message = Some((
                pin,
                error.unwrap_or_else(|| shaman_client_model::access::WITHDRAWN.into()),
            ));
        }
    }
    fn close_offer(&mut self, removed: bool, message: Option<String>, tx: &mut Tx) {
        let Some(form) = self.settings.peers.offer.take() else {
            return;
        };
        let pin = form.offer.fingerprint;
        self.settings.peers.offer_message = message.map(|msg| (pin.clone(), msg));
        if self.settings.is_open()
            && self.settings.group == shaman_protocol::settings::SettingGroup::RemoteAccess
            && self.settings.peers.managing.contains(&pin)
            && (form.busy
                || tx
                    .focused()
                    .is_some_and(|key| key.starts_with("settings-peer-offer-")))
        {
            let key = super::part_key(&pin, if removed { "manage" } else { "review-offer" });
            tx.focus_when_shown(key.clone(), true);
            tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, key);
        }
    }
    pub(crate) fn follow_offer(&mut self, tx: &mut Tx) {
        let made = &self.model.access_reading().offers.made;
        self.settings
            .peers
            .withdrawing
            .take_if(|(id, _)| !made.iter().any(|o| o.id == *id && !o.withdrawn));
        let Some(f) = self.settings.peers.offer.as_ref().filter(|f| !f.busy) else {
            return;
        };
        let current = self
            .model
            .access_reading()
            .offers
            .held
            .iter()
            .find(|o| o.id == f.offer.id);
        if current.is_some_and(|o| o.same_review(&f.offer)) {
            return;
        }
        let message = if current.is_none() {
            "That offer no longer stands."
        } else {
            "That offer has changed. Review it again."
        };
        self.close_offer(current.is_none(), Some(message.into()), tx);
    }
    pub(crate) fn offer_answered(&mut self, id: Uuid, error: Option<String>, tx: &mut Tx) {
        let Some(f) = self
            .settings
            .peers
            .offer
            .as_mut()
            .filter(|f| f.offer.id == id && f.busy)
        else {
            return;
        };
        let ending = f.armed || shaman_client_model::access::check_pairing(&f.offer).is_some();
        if let Some(error) = error {
            let current = self
                .model
                .access_reading()
                .offers
                .held
                .iter()
                .find(|o| o.id == id);
            if current.is_some_and(|o| o.same_review(&f.offer)) {
                f.busy = false;
                f.error = Some(error);
                f.armed = false;
            } else {
                self.close_offer(current.is_none(), Some(error), tx);
            }
        } else {
            self.close_offer(ending, None, tx);
        }
    }
    pub(crate) fn offer_action(&mut self, id: Uuid, action: Id, tx: &mut Tx) {
        if action == Id::ConnectAcceptOffer
            && self.guard_access_switch(super::super::switch::Destination::Offer(id), tx)
        {
            return;
        }
        let flow = self.model.access_reading();
        let Some(o) = flow.offers.held.iter().find(|o| o.id == id && flow.ready) else {
            return;
        };
        let view = &mut self.settings.peers;
        if action == Id::ConnectAcceptOffer {
            if view.offer.as_ref().is_some_and(|form| form.busy) {
                return;
            }
            let pin = o.fingerprint.clone();
            view.withdrawing = None;
            view.offer_message = None;
            view.offer = Some(Review::new(o));
            view.manage(pin);
            let key = if o.is_name_locked() {
                "settings-peer-offer-later"
            } else {
                "settings-peer-offer-name"
            };
            tx.focus_when_shown(key, true);
            tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, key);
            return;
        }
        let Some(form) = view
            .offer
            .as_mut()
            .filter(|f| f.offer.same_review(o) && !f.busy)
        else {
            return;
        };
        let answer = match action {
            Id::ConnectReviewBack if form.armed => {
                view.disarm_offer(tx);
                return;
            }
            Id::ConnectReviewBack => {
                view.offer = None;
                tx.focus_when_shown(super::part_key(&o.fingerprint, "review-offer"), true);
                return;
            }
            Id::ConnectToggleOfferSharing
                if o.answer.is_none() && o.supports_network_sharing_review =>
            {
                form.sharing = !form.sharing;
                return;
            }
            Id::ConnectDeclineOffer if !form.armed => {
                view.withdrawing = None;
                form.armed = true;
                tx.focus_when_shown("settings-peer-offer-disarm", true);
                tx.scroll_into_view_in(
                    crate::settings::SETTINGS_LIST_KEY,
                    "settings-peer-offer-disarm",
                );
                return;
            }
            Id::ConnectDeclineOffer => decline_offer(o),
            Id::ConnectCheckOffer if !form.armed => {
                let Some(check) = shaman_client_model::access::check_pairing(o) else {
                    return;
                };
                check
            }
            Id::ConnectConfirm if !form.armed => {
                let names = self
                    .model
                    .remotes()
                    .listed()
                    .iter()
                    .map(|r| r.name.clone())
                    .collect::<Vec<_>>();
                match accept_or_rename_offer(o, &form.name.text, form.sharing, &names) {
                    Ok(answer) => answer,
                    Err(e) => {
                        form.error = Some(e);
                        return;
                    }
                }
            }
            _ => return,
        };
        form.busy = true;
        self.reply(vec![Ask::Own(OwnRequest::AnswerOffer(id, answer))]);
    }
    fn withdraw_action(&mut self, id: Uuid, pin: &str, action: Id, armed: bool, tx: &mut Tx) {
        let flow = self.model.access_reading();
        if !flow.ready || !flow.offers.made.iter().any(|o| o.id == id && !o.withdrawn) {
            return;
        }
        let view = &mut self.settings.peers;
        match action {
            Id::ConnectReviewBack => {
                view.disarm_offer(tx);
            }
            Id::ConnectWithdrawOffer if !armed => {
                if let Some(f) = view.offer.as_mut() {
                    f.armed = false;
                }
                view.withdrawing = Some((id, pin.to_owned()));
                tx.focus_when_shown(super::part_key(pin, "withdraw-cancel"), true);
            }
            Id::ConnectWithdrawOffer
                if view
                    .withdrawing
                    .as_ref()
                    .is_some_and(|(target, _)| *target == id)
                    && view.withdrawal_pending.is_none() =>
            {
                view.withdrawal_pending = view.withdrawing.take();
                self.reply(vec![Ask::Own(OwnRequest::WithdrawOffer(id))]);
            }
            _ => {}
        }
    }
}
pub(super) fn withdraw(w: &Window, pin: &str, o: &shaman_protocol::MadeOffer, kit: &Kit) -> El {
    let id = o.id;
    let view = &w.settings.peers;
    let armed = view
        .withdrawing
        .as_ref()
        .is_some_and(|(target, _)| *target == id);
    let button = |part: &str, label: &str, action: Id| {
        let key = super::part_key(pin, part);
        let pin = pin.to_owned();
        reached(
            Button::new(label.to_owned())
                .disabled(!w.model.access_reading().ready || view.withdrawal_pending.is_some())
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    w.withdraw_action(id, &pin, action, armed, tx);
                })
                .build(kit)
                .key(key)
                .label(label.to_owned()),
        )
    };
    if !armed {
        return button("withdraw", "Withdraw offer", Id::ConnectWithdrawOffer);
    }
    col()
        .key(super::part_key(pin, "withdraw-review"))
        .gap(6.)
        .child(
            text(shaman_client_model::access::withdraw_effects(&o.remote))
                .key(super::part_key(pin, "withdraw-effects"))
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap(),
        )
        .child(button("withdraw-cancel", "Cancel", Id::ConnectReviewBack))
        .child(button(
            "withdraw-confirm",
            "Confirm withdrawal",
            Id::ConnectWithdrawOffer,
        ))
}

pub(super) fn view(w: &Window, o: &HeldOffer, kit: &Kit) -> El {
    let id = o.id;
    let form = w
        .settings
        .peers
        .offer
        .as_ref()
        .filter(|f| f.offer.same_review(o));
    let button = |label: &str, key: String, action: Id| {
        reached(
            Button::new(label.to_owned())
                .disabled(!w.model.access_reading().ready || form.is_some_and(|f| f.busy))
                .on_press(move |w: &mut Window, tx: &mut Tx| w.offer_action(id, action, tx))
                .build(kit)
                .key(key)
                .label(label.to_owned()),
        )
    };
    let line = |s: String| text(s).font(kit.ty.small).color(kit.c.text_muted).wrap();
    let mut body = col()
        .key(super::part_key(&o.fingerprint, "offer"))
        .gap(6.)
        .role("group")
        .label(format!("Offer from {}", o.peer))
        .child(line(format!(
            "Offered {}",
            shaman_client_model::access::offer_age(o.made_at, w.session_clock.now())
        )));
    if o.answer.is_some() {
        body = body.child(
            line(shaman_client_model::access::held_detail(o).join(". "))
                .key(super::part_key(&o.fingerprint, "offer-detail")),
        );
    }
    let Some(form) = form else {
        return body.child(button(
            if o.answer.is_some() && !o.is_name_locked() {
                "Change name or cancel acceptance"
            } else {
                "Review offer"
            },
            super::part_key(&o.fingerprint, "review-offer"),
            Id::ConnectAcceptOffer,
        ));
    };
    let review = PairBackOfferReview::of(o);
    body = body
        .child(line(format!(
            "This machine → {} · {}",
            o.peer, o.fingerprint
        )))
        .child(line(review.terms()));
    if let Some(note) = review.legacy_note {
        body = body.child(line(note));
    }
    if !form.armed && !o.is_name_locked() {
        if o.answer.is_none() {
            let explanation = "Allow automatic pairing on these terms when the other machine connects. No access until pairing completes.";
            body = body.child(line(explanation.into()));
            if review.supports_review {
                body = body.child(line(review.disclosure.into()));
                body = body.child(
                    rune_kit::Checkbox::new(form.sharing)
                        .label(review.local_sharing_label)
                        .disabled(form.busy || !w.model.access_reading().ready)
                        .on_toggle_tx(move |w: &mut Window, tx: &mut Tx| {
                            w.offer_action(id, Id::ConnectToggleOfferSharing, tx)
                        })
                        .build(kit)
                        .key("settings-peer-offer-sharing")
                        .role("checkbox")
                        .checked(form.sharing)
                        .label(review.local_sharing_label)
                        .tab_index(MAIN_TAB_INDEX),
                );
            }
        }
        body = body
            .child(
                rune::text_input(&form.name, kit.ty.mono)
                    .label("Local name")
                    .role("textbox")
                    .color(kit.c.text_base)
                    .w_full()
                    .min_w(0.)
                    .placeholder("Local name", kit.c.text_faint)
                    .disabled(form.busy || !w.model.access_reading().ready)
                    .on_input_change(|w: &mut Window, _| {
                        if let Some(f) = w.settings.peers.offer.as_mut() {
                            f.error = None;
                        }
                    })
                    .on_edit(|w: &mut Window| {
                        &mut w.settings.peers.offer.as_mut().expect("active review").name
                    })
                    .key("settings-peer-offer-name")
                    .tab_index(MAIN_TAB_INDEX),
            )
            .child(button(
                if o.answer.is_some() {
                    "Save name"
                } else {
                    "Accept"
                },
                "settings-peer-offer-accept".into(),
                Id::ConnectConfirm,
            ));
    }
    if let Some(error) = &form.error {
        body = body.child(
            line(error.clone())
                .key("settings-peer-offer-error")
                .role("alert")
                .label(error.clone()),
        );
    }
    if form.armed {
        body = body
            .child(
                line(shaman_client_model::access::ending_offer(&o.peer))
                    .key("settings-peer-offer-effects"),
            )
            .child(button(
                "Cancel",
                "settings-peer-offer-disarm".into(),
                Id::ConnectReviewBack,
            ));
    }
    if !form.armed && shaman_client_model::access::check_pairing(o).is_some() {
        body = body.child(button(
            "Check pairing",
            "settings-peer-offer-check".into(),
            Id::ConnectCheckOffer,
        ));
    }
    let label = match (o.answer.is_some(), form.armed) {
        (false, false) => "Decline",
        (false, true) => "Confirm decline",
        (true, false) => "Cancel acceptance",
        (true, true) => "Confirm cancellation",
    };
    body = body.child(button(
        label,
        "settings-peer-offer-decline".into(),
        Id::ConnectDeclineOffer,
    ));
    if form.armed {
        body
    } else {
        body.child(button(
            "Later",
            "settings-peer-offer-later".into(),
            Id::ConnectReviewBack,
        ))
    }
}

#[cfg(any(debug_assertions, test))]
#[derive(Clone, Copy)]
pub(crate) enum Pose {
    Notice,
    Review,
    Waiting,
    Redeeming,
    Paused,
    Check,
    Withdraw,
    Decline,
    Cancel,
    Error,
}

#[cfg(any(debug_assertions, test))]
impl Window {
    pub(crate) fn pose_offer(&mut self, pose: Pose) {
        use shaman_protocol::{OfferAcceptance, OfferHeldUp, PairBackOffers};
        if matches!(pose, Pose::Withdraw) {
            let pin = "a12bc123".repeat(8);
            let id = Uuid::from_u128(56);
            crate::fixtures::peers(self, vec![]);
            crate::fixtures::remotes(
                self,
                vec![crate::fixtures::remote(
                    "studio",
                    &pin,
                    shaman_protocol::RemoteStatus::Unavailable,
                )],
            );
            let made = shaman_protocol::MadeOffer {
                id,
                remote: "studio".into(),
                made_at: self.session_clock.now(),
                withdrawn: false,
                held_up: None,
                grant: None,
                network_sharing: None,
            };
            let _ = self.apply(shaman_client_model::entrance::ClientEvent::Lifecycle {
                event: Box::new(shaman_client_model::events::ManagedEvent::PairBack(
                    PairBackOffers {
                        made: vec![made],
                        ..Default::default()
                    },
                )),
                moment: std::time::Instant::now(),
            });
            self.settings.peers.manage(pin.clone());
            self.settings.peers.withdrawing = Some((id, pin));
            return;
        }
        let peer = &self.model.peers()[0];
        let o = HeldOffer {
            id: Uuid::from_u128(55),
            peer: peer.name.clone(),
            fingerprint: peer.fingerprint.clone(),
            offered_name: "studio".into(),
            made_at: self.session_clock.now(),
            notice: matches!(pose, Pose::Notice),
            answer: matches!(
                pose,
                Pose::Waiting | Pose::Redeeming | Pose::Paused | Pose::Check | Pose::Cancel
            )
            .then(|| OfferAcceptance {
                name: "studio".into(),
                network_sharing: Some(true),
                redeeming: matches!(pose, Pose::Redeeming),
                held_up: match pose {
                    Pose::Paused => Some(OfferHeldUp::TermsChanged),
                    Pose::Check => Some(OfferHeldUp::RedemptionFailed {
                        why: shaman_protocol::RedemptionFailure::OutcomeUnknown,
                    }),
                    _ => None,
                },
            }),
            proposed_network_read: Some(true),
            peer_network_sharing: Some(true),
            supports_network_sharing_review: true,
        };
        let _ = self.apply(shaman_client_model::entrance::ClientEvent::Lifecycle {
            event: Box::new(shaman_client_model::events::ManagedEvent::PairBack(
                PairBackOffers {
                    held: vec![o.clone()],
                    ..Default::default()
                },
            )),
            moment: std::time::Instant::now(),
        });
        if matches!(pose, Pose::Notice) {
            self.sync_notices();
            self.claim_offer(o.id);
            self.offer_claimed(o.id, true);
        } else {
            self.settings.peers.manage(o.fingerprint.clone());
            let mut form = Review::new(&o);
            form.armed = matches!(pose, Pose::Decline | Pose::Cancel);
            if matches!(pose, Pose::Error) {
                form.name = TextEdit::new("Everywhere");
                form.error = accept_or_rename_offer(&o, &form.name.text, false, &[]).err();
            }
            self.settings.peers.offer = Some(form);
        }
    }
}
