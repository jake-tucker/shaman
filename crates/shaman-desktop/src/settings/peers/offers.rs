//! Local review stays with this window. Only the server can change an offer.
use super::{Ask, MAIN_TAB_INDEX, OwnRequest, PeersView, Window, reached};
use rune::{El, TextEdit, Tx, col, text};
use rune_kit::{Button, Kit};
use shaman_client_model::{
    access::{approve_offer, decline_offer},
    commands::SemanticCommandId as Id,
    paired_peers::PairBackOfferReview,
};
use shaman_protocol::HeldOffer;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub(super) struct Review {
    pub(super) offer: HeldOffer,
    name: TextEdit,
    sharing: bool,
    armed: bool,
    pub(super) busy: bool,
    error: Option<String>,
}
impl PeersView {
    pub(crate) fn follow_offer(&mut self, held: &[HeldOffer]) {
        self.offer.take_if(|draft| {
            !held
                .iter()
                .any(|o| o.id == draft.offer.id && o.answer == draft.offer.answer)
        });
    }
}
impl Window {
    pub(crate) fn offer_answered(&mut self, id: Uuid, error: Option<String>) {
        let view = &mut self.settings.peers;
        if let Some(form) = view.offer.as_mut().filter(|f| f.offer.id == id && f.busy) {
            if error.is_none() {
                view.offer = None;
            } else {
                form.busy = false;
                form.error = error;
                form.armed = false;
            }
        }
    }
    pub(crate) fn offer_action(&mut self, id: Uuid, action: Id, tx: &mut Tx) {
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
            let name = o.answer.as_ref().map_or(&o.offered_name, |a| &a.name);
            view.offer = Some(Review {
                offer: o.clone(),
                name: TextEdit::new(name),
                sharing: PairBackOfferReview::of(o).initial_local_share,
                armed: false,
                busy: false,
                error: None,
            });
            view.manage(pin);
            let key = if locked(o) {
                "offer-decline"
            } else {
                "offer-name"
            };
            tx.focus_when_shown(key, true);
            tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, key);
            return;
        }
        let Some(form) = view
            .offer
            .as_mut()
            .filter(|f| f.offer.id == id && f.offer.answer == o.answer && !f.busy)
        else {
            return;
        };
        let answer = match action {
            Id::ConnectReviewBack => {
                view.offer = None;
                tx.focus_when_shown(super::part_key(&o.fingerprint, "review-offer"), true);
                return;
            }
            Id::ConnectFocusNext if o.answer.is_none() && o.supports_network_sharing_review => {
                form.sharing = !form.sharing;
                return;
            }
            Id::ConnectDeclineOffer if !form.armed => {
                form.armed = true;
                return;
            }
            Id::ConnectDeclineOffer => decline_offer(o),
            Id::ConnectConfirm if !form.armed => {
                let names = self
                    .model
                    .remotes()
                    .listed()
                    .iter()
                    .map(|r| r.name.clone())
                    .collect::<Vec<_>>();
                match approve_offer(o, &form.name.text, form.sharing, &names) {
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
}
fn locked(o: &HeldOffer) -> bool {
    o.is_paused() || o.answer.as_ref().is_some_and(|a| a.redeeming)
}
pub(super) fn view(w: &Window, o: &HeldOffer, kit: &Kit) -> El {
    let id = o.id;
    let form = w
        .settings
        .peers
        .offer
        .as_ref()
        .filter(|f| f.offer.id == id && f.offer.answer == o.answer);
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
    if let Some(a) = &o.answer {
        body = body.child(line(format!(
            "Local name: {}. {}",
            a.name,
            if a.redeeming {
                "Pairing now. The name is locked."
            } else if o.is_paused() {
                "Pairing paused."
            } else {
                "Waiting for the other machine. No access yet."
            }
        )));
    }
    let Some(form) = form else {
        return body.child(button(
            if o.answer.is_some() && !locked(o) {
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
    if !form.armed && !locked(o) {
        if o.answer.is_none() {
            let explanation = "Allow automatic pairing on these terms when the other machine connects. No access until pairing completes.";
            body = body.child(line(explanation.into()));
            if review.supports_review {
                body = body.child(line(review.disclosure.into()));
                body = body.child(button(
                    &format!(
                        "{}: {}",
                        review.local_sharing_label,
                        if form.sharing { "on" } else { "off" }
                    ),
                    "offer-sharing".into(),
                    Id::ConnectFocusNext,
                ));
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
                    .on_edit(|w: &mut Window| {
                        &mut w.settings.peers.offer.as_mut().expect("active review").name
                    })
                    .key("offer-name")
                    .tab_index(MAIN_TAB_INDEX),
            )
            .child(button(
                if o.answer.is_some() {
                    "Save name"
                } else {
                    "Accept"
                },
                "offer-accept".into(),
                Id::ConnectConfirm,
            ));
    }
    if let Some(error) = &form.error {
        body = body.child(
            line(error.clone())
                .key("offer-error")
                .role("alert")
                .label(error.clone()),
        );
    }
    let label = match (o.answer.is_some(), form.armed) {
        (false, false) => "Decline",
        (false, true) => "Confirm decline",
        (true, false) => "Cancel acceptance",
        (true, true) => "Confirm cancellation",
    };
    body.child(button(
        label,
        "offer-decline".into(),
        Id::ConnectDeclineOffer,
    ))
    .child(button("Later", "offer-later".into(), Id::ConnectReviewBack))
}
