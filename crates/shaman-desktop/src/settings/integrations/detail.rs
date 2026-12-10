//! The selected GitHub host, in the Integrations tab's detail pane, drawn from what the shared model offers of it
//! ([`IntegrationsSettings::items`](shaman_client_model::integrations::IntegrationsSettings::items)): a host not yet
//! read offers only its re-check and its token.

use rune::{El, LiveRegion, col, el, row, text};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, ControlSize, Kit, Spinner, Switch};
use shaman_client_model::integrations::{
    AuthBadge, HostBusy, HostItem, HostItemReading, HostReading, HostStanding,
    PERSONAL_ACCESS_TOKEN,
};
use shaman_client_model::settings::{diagnostics_for_keys, format_diagnostic};
use shaman_protocol::settings::keys::FORGE_HOSTS;

use super::{IntegrationsAct, does};
use crate::controls::busy_button;
use crate::settings::{diagnostic_strip, local_workspace_paths};
use crate::theme;
use crate::window::Window;

/// Element keys of the detail pane.
pub(crate) const DETAIL_KEY: &str = "settings-integration-detail";
pub(crate) const TITLE_KEY: &str = "settings-integration-title";
pub(crate) const STANDING_KEY: &str = "settings-integration-standing";
pub(crate) const STANDING_TEXT_KEY: &str = "settings-integration-standing-text";
pub(crate) const IDENTITY_KEY: &str = "settings-integration-identity";
pub(crate) const AUTH_KEY: &str = "settings-integration-auth";
pub(crate) const PROBLEM_KEY: &str = "settings-integration-problem";
pub(crate) const GH_HINT_KEY: &str = "settings-integration-gh-hint";
pub(crate) const NOTICE_KEY: &str = "settings-integration-notice";
pub(crate) const REMOVAL_KEY: &str = "settings-integration-removal";
pub(crate) const REMOVAL_QUESTION_KEY: &str = "settings-integration-removal-question";
pub(crate) const REMOVAL_CONFIRM_KEY: &str = "settings-integration-removal-confirm";
pub(crate) const REMOVAL_CANCEL_KEY: &str = "settings-integration-removal-cancel";

/// Element key of what carries out one of the selected host's items: its switch, or its button.
pub(crate) const fn item_key(item: HostItem) -> &'static str {
    match item {
        HostItem::Enabled => "settings-integration-enabled",
        HostItem::Recheck => "settings-integration-recheck",
        HostItem::Token => "settings-integration-token",
        HostItem::PreferredUser => "settings-integration-preferred-user",
        HostItem::SshAliases => "settings-integration-ssh-aliases",
        HostItem::RemoveHost => "settings-integration-remove",
    }
}

/// Element key of what one of the selected host's items stands at.
pub(crate) fn value_key(item: HostItem) -> String {
    format!("{}-value", item_key(item))
}

/// The dot a host stands by: in its status's colour, or faint for one turned off, which is a choice and no condition.
pub(super) fn standing_dot(standing: HostStanding, size: f32, kit: &Kit) -> El {
    el().size(size, size)
        .radius(size / 2.0)
        .fill(match standing.role() {
            Some(role) => theme::role(kit, role),
            None => kit.c.icon_faint,
        })
}

/// The selected host's detail.
pub(super) fn view(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let tab = window.model.integrations();
    let Some(host) = tab.selected_host() else {
        return col();
    };
    let items = tab.items();
    let item = |wanted: HostItem| items.iter().find(|item| item.item == wanted);
    let mut content = col()
        .w_full()
        .px(20.0)
        .py(16.0)
        .gap(14.0)
        .min_w(0.0)
        .child(heading(&host, item(HostItem::Enabled).is_some(), kit));
    let paths = local_workspace_paths(window);
    let diagnostics = diagnostics_for_keys(window.model.settings_diagnostics(), &[FORGE_HOSTS]);
    for (index, diagnostic) in diagnostics.into_iter().enumerate() {
        content = content.child(diagnostic_strip(
            FORGE_HOSTS,
            index,
            diagnostic.severity,
            format_diagnostic(diagnostic, &paths),
            false,
            kit,
        ));
    }
    content = content.child(standing_card(&host, kit));
    if let Some(hint) = tab.gh_hint() {
        content = content.child(
            text(hint)
                .key(GH_HINT_KEY)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }
    if let Some(notice) = tab.notice() {
        let tone = theme::role_tone(kit, notice.role);
        content = content.child(
            note(tone.bg, tone.border, kit).child(
                text(notice.text.clone())
                    .key(NOTICE_KEY)
                    .role("status")
                    .live_region(LiveRegion::Polite)
                    .font(kit.ty.small)
                    .color(tone.fg)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            ),
        );
    }
    let mut held = col()
        .w_full()
        .pt(4.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted);
    for wanted in [
        HostItem::Token,
        HostItem::PreferredUser,
        HostItem::SshAliases,
    ] {
        if let Some(reading) = item(wanted) {
            held = held.child(item_row(reading, kit));
        }
    }
    content = content.child(held);
    if let Some(removal) = item(HostItem::RemoveHost) {
        content = content.child(remove_host(&host, removal, kit));
    }
    content
}

/// The host's name, and the switch turning it on or off where it may be turned.
fn heading(host: &HostReading, switched: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let heading = row().w_full().gap(8.0).center_y().child(
        text(host.host.clone())
            .key(TITLE_KEY)
            .role("heading")
            .level(3)
            .font(kit.ty.body_medium)
            .color(c.text_base)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );
    if !switched {
        return heading;
    }
    let says = match host.busy {
        Some(busy @ HostBusy::Saving) => busy.label(),
        _ if host.enabled => "On",
        _ => "Off",
    };
    heading
        .child(text(says).font(kit.ty.small).color(c.text_muted))
        .child(
            Switch::new(host.enabled)
                .label(format!("Turn on {}", host.host))
                .hide_label()
                .on_toggle_tx(does(IntegrationsAct::Item(HostItem::Enabled)))
                .build(kit)
                .key(item_key(HostItem::Enabled)),
        )
}

/// How the host stands, whom it is signed in as and from where, and why it cannot be used where it cannot, with what
/// checks it again.
fn standing_card(host: &HostReading, kit: &Kit) -> El {
    let c = &kit.c;
    let (fill, border, ink) = match host.standing.role() {
        // Being checked is no condition of the host's, and neither is being off.
        Some(role) if host.standing != HostStanding::Checking => {
            let tone = theme::role_tone(kit, role);
            (tone.bg, tone.border, tone.fg)
        }
        _ => (c.layer_02, c.border_muted, c.text_muted),
    };
    let lead = if host.standing == HostStanding::Checking {
        Spinner::new().size(12.0).color(c.text_muted).build(kit)
    } else {
        standing_dot(host.standing, 7.0, kit)
    };
    let recheck = if host.busy == Some(HostBusy::Rechecking) {
        busy_button(HostBusy::Rechecking.label(), ControlSize::Mini, kit)
    } else {
        Button::new("Re-check")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Mini)
            .disabled(host.busy.is_some())
            .on_press(does(IntegrationsAct::Item(HostItem::Recheck)))
            .build(kit)
    };
    let mut head = row().w_full().gap(8.0).center_y().child(lead).child(
        text(host.standing.label())
            .key(STANDING_TEXT_KEY)
            .font(kit.ty.small_medium)
            .color(ink),
    );
    if let Some(identity) = &host.identity {
        head = head.child(
            text(identity.clone())
                .key(IDENTITY_KEY)
                .font(kit.ty.small_medium)
                .color(c.text_base)
                .truncate()
                .min_w(0.0),
        );
    }
    let mut card = col()
        .key(STANDING_KEY)
        .role("group")
        .label("Sign-in")
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(6.0)
        .radius(kit.radius.md)
        .fill(fill)
        .border(1.0, border)
        .child(
            head.child(el().grow(1.0))
                .child(recheck.key(item_key(HostItem::Recheck))),
        );
    if let Some(problem) = &host.problem {
        card = card.child(
            text(problem.clone())
                .key(PROBLEM_KEY)
                .font(kit.ty.small)
                .color(c.text_base)
                .wrap()
                .pl(15.0),
        );
    }
    // That it is signed in nowhere is said once, by how it stands, and not before it is known.
    if host.auth == AuthBadge::NotSignedIn
        && matches!(
            host.standing,
            HostStanding::NotSignedIn | HostStanding::Checking
        )
    {
        return card;
    }
    card.child(
        row().pl(15.0).child(
            Badge::new(host.auth.label())
                .variant(BadgeVariant::Neutral)
                .build(kit)
                .key(AUTH_KEY),
        ),
    )
}

/// One of the host's values beside what edits it in a subview: its token, its account or its aliases.
fn item_row(item: &HostItemReading, kit: &Kit) -> El {
    let c = &kit.c;
    // A token's own label is what its button does: "Set token…" or "Replace token…".
    let (title, action, named) = match item.item {
        HostItem::Token => (PERSONAL_ACCESS_TOKEN, item.label, item.label.to_owned()),
        _ => (item.label, "Edit…", format!("Edit {}…", item.label)),
    };
    let value = match item.value.as_deref() {
        // What the model says of an empty value begins a line here, where a hint, an account or an alias is spelled as
        // it is.
        Some("none") => "None",
        Some(value) => value,
        None => "None saved",
    };
    row()
        .w_full()
        .py(8.0)
        .gap(12.0)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(text(title).font(kit.ty.ui).color(c.text_base))
                .child(
                    text(value.to_owned())
                        .key(value_key(item.item))
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap_anywhere()
                        .min_w(0.0),
                ),
        )
        .child(
            Button::new(action)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(does(IntegrationsAct::Item(item.item)))
                .build(kit)
                .key(item_key(item.item))
                .label(named),
        )
}

/// What removes a host added by hand: a button, and once it is asked, the question standing in its place, asked twice.
fn remove_host(host: &HostReading, item: &HostItemReading, kit: &Kit) -> El {
    if let Some(question) = &item.confirming {
        return confirm(
            Confirm {
                key: REMOVAL_KEY,
                question: (REMOVAL_QUESTION_KEY, question.clone()),
                cancel: REMOVAL_CANCEL_KEY,
                yes: (
                    REMOVAL_CONFIRM_KEY,
                    item.label,
                    IntegrationsAct::Item(HostItem::RemoveHost),
                ),
            },
            kit,
        );
    }
    let remove = if host.busy == Some(HostBusy::RemovingHost) {
        busy_button(HostBusy::RemovingHost.label(), ControlSize::Small, kit)
    } else {
        Button::new(format!("{}…", item.label))
            .variant(ButtonVariant::Danger)
            .control_size(ControlSize::Small)
            .disabled(host.busy.is_some())
            .on_press(does(IntegrationsAct::Item(HostItem::RemoveHost)))
            .build(kit)
    };
    row()
        .w_full()
        .pt(10.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_muted)
        .child(el().grow(1.0))
        .child(remove.key(item_key(HostItem::RemoveHost)))
}

/// A removal asked and not yet confirmed, each part under its element key.
pub(super) struct Confirm {
    pub(super) key: &'static str,
    pub(super) question: (&'static str, String),
    /// "Cancel", which takes it back.
    pub(super) cancel: &'static str,
    /// What confirms it: what it is called, and what it does.
    pub(super) yes: (&'static str, &'static str, IntegrationsAct),
}

/// `confirm` drawn in the place of what asked it: the question over "Cancel" and what confirms it.
pub(super) fn confirm(confirm: Confirm, kit: &Kit) -> El {
    let c = &kit.c;
    let (question_key, question) = confirm.question;
    let (yes_key, yes, act) = confirm.yes;
    col()
        .key(confirm.key)
        .role("group")
        .label(yes)
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(8.0)
        .radius(kit.radius.md)
        .fill(c.danger.bg)
        .border(1.0, c.danger.border)
        .child(
            text(question)
                .key(question_key)
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(kit.ty.small)
                .color(c.text_base)
                .wrap(),
        )
        .child(
            row()
                .gap(8.0)
                .child(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(does(IntegrationsAct::Keep))
                        .build(kit)
                        .key(confirm.cancel),
                )
                .child(
                    Button::new(yes)
                        .variant(ButtonVariant::Danger)
                        .control_size(ControlSize::Small)
                        .on_press(does(act))
                        .build(kit)
                        .key(yes_key),
                ),
        )
}

/// A box a note stands in.
fn note(fill: rune::Color, border: rune::Color, kit: &Kit) -> El {
    row()
        .w_full()
        .px(12.0)
        .py(9.0)
        .radius(kit.radius.md)
        .fill(fill)
        .border(1.0, border)
}
