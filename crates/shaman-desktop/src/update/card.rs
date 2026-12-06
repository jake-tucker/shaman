//! The "Software update" card heading the settings view's General group: the version running, how the updater stands,
//! the install it replaces and the track it follows, inline eligibility/failure/refusal copy, and "Review" or "Check
//! now".
//!
//! Visually, the card is split cleanly into two joined halves:
//! - [`summary_view`] renders the heading and top half outside the settings rows `focus_group` so the action button is
//!   its own Tab stop ahead of the list.
//! - [`mode_slot`] wraps `updates.mode`'s shared Setting row inside the `General` rows `focus_group` as row `0`,
//!   keeping `updates.mode` visually attached to the card while giving it full keyboard navigation, pinned indicator,
//!   and Reset parity without duplicating it in `General`'s generic rows.

use rune::{El, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::update::{Pending, UpdateOffer, track_words};
use shaman_protocol::settings::{SCHEMA, SettingDescriptor, keys};
use shaman_protocol::update::UpdateState;

use super::parts::{self, REFRESH_ICON};
use crate::window::Window;

/// The card's key (holding the heading and summary top half).
pub(crate) const CARD_KEY: &str = "settings-update-card";

/// Key for the inline non-checking eligibility copy (`DEV_BUILD` / `NON_LASTING`).
pub(crate) const NEVER_KEY: &str = "settings-update-never";

/// Key for the inline check-failure copy (when no newer release is available).
pub(crate) const FAILURE_KEY: &str = "settings-update-failure";

/// Key for the inline refusal copy.
pub(crate) const REFUSAL_KEY: &str = "settings-update-refusal";

/// `updates.mode` as the schema declares it.
pub(crate) fn mode_descriptor() -> &'static SettingDescriptor {
    SCHEMA
        .iter()
        .find(|descriptor| descriptor.key == keys::UPDATES_MODE)
        .expect("the schema declares updates.mode")
}

/// The card's button: "Review v<target>" strictly where there is a release newer than the one running, busy while a
/// check is under way, and otherwise the check or retry the updater offers.
fn action(window: &Window, kit: &Kit) -> Option<El> {
    let standing = window.model.update();
    if standing.pending() == Some(Pending::Checking)
        || matches!(
            standing.snapshot().map(|snapshot| &snapshot.state),
            Some(UpdateState::Checking)
        )
    {
        return Some(
            crate::controls::busy_button("Checking…", ControlSize::Small, kit)
                .key("settings-update-checking"),
        );
    }
    if let Some(release) = standing.newer_release() {
        return Some(
            Button::new(format!("Review v{}", release.version))
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(Window::open_update_sheet)
                .build(kit)
                .key("settings-update-review")
                .tab_index(crate::settings::MAIN_TAB_INDEX)
                // Keep the sheet's header action in Tab order even when macOS Keyboard Navigation is off.
                .on_key(|_: &mut Window, _, _| false),
        );
    }
    let (words, handler, key): (&'static str, fn(&mut Window), &str) =
        match parts::primary_offer(window)? {
            UpdateOffer::RetryDownload => (
                "Retry download",
                Window::retry_update,
                "settings-update-retry",
            ),
            UpdateOffer::RetryCheck => {
                ("Retry check", Window::retry_update, "settings-update-retry")
            }
            UpdateOffer::Check => (
                "Check now",
                Window::check_for_update,
                "settings-update-check",
            ),
            _ => return None,
        };
    Some(
        Button::new(words)
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .label_with(move |font, ink| {
                row()
                    .gap(5.0)
                    .center_y()
                    .child(rune::icon(&REFRESH_ICON, 12.0).color(ink))
                    .child(text(words).font(font).color(ink))
            })
            .on_press(handler)
            .build(kit)
            .key(key)
            .tab_index(crate::settings::MAIN_TAB_INDEX)
            // Keep the sheet's header action in Tab order even when macOS Keyboard Navigation is off.
            .on_key(|_: &mut Window, _, _| false),
    )
}

/// The heading and top summary half of the Software update card (rendered outside `settings-rows` so its action
/// button sits ahead of the list in Tab order).
pub(crate) fn summary_view(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let standing = window.model.update();
    let snapshot = standing.snapshot();
    let mut facts = Vec::new();
    if let Some(snapshot) = snapshot {
        facts.push(snapshot.install_path.display().to_string());
        facts.push(words_capitalised(track_words(snapshot.track)));
        if let UpdateState::Ready { checks, .. } = &snapshot.state
            && parts::all_passed(checks)
        {
            facts.push("Signed & verified".to_owned());
        }
    }
    let version = snapshot.map_or_else(
        || "Shaman".to_owned(),
        |snapshot| format!("Shaman v{}", snapshot.current_version),
    );

    let mut summary = row().w_full().center_y().gap(10.0).child(
        col()
            .grow(1.0)
            .min_w(0.0)
            .gap(2.0)
            .child(
                row()
                    .gap(8.0)
                    .center_y()
                    .child(
                        text(version)
                            .key("settings-update-version")
                            .font(kit.ty.ui_medium)
                            .color(c.text_base),
                    )
                    .child(parts::status(window, "settings-update-status", kit)),
            )
            .child(
                text(facts.join(" · "))
                    .key("settings-update-facts")
                    .font(kit.ty.small)
                    .color(c.text_faint)
                    .truncate()
                    .selectable(true),
            ),
    );
    if let Some(action) = action(window, kit) {
        summary = summary.child(action);
    }

    let mut top_box = col()
        .w_full()
        .padding(14.0)
        .gap(8.0)
        .corners([kit.radius.lg, kit.radius.lg, 0.0, 0.0])
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(summary);

    if standing.newer_release().is_none() {
        if let Some(UpdateState::Failed { message, .. }) = snapshot.map(|s| &s.state) {
            top_box = top_box.child(
                text(message.clone())
                    .key(FAILURE_KEY)
                    .font(kit.ty.small)
                    .color(c.danger.fg)
                    .wrap()
                    .selectable(true),
            );
        }
        if let Some(never) = standing.never_checks_words() {
            top_box = top_box.child(
                text(never)
                    .key(NEVER_KEY)
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap(),
            );
        }
    }

    if let Some(refusal) = standing.refusal() {
        top_box = top_box.child(
            text(refusal.to_owned())
                .key(REFUSAL_KEY)
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap(),
        );
    }

    col()
        .key(CARD_KEY)
        .w_full()
        .gap(4.0)
        .child(
            text("Software update")
                .key("settings-update-heading")
                .role("heading")
                .level(2)
                .font(kit.ty.small)
                .color(c.text_muted)
                .px(8.0)
                .pt(4.0)
                .pb(4.0),
        )
        .child(top_box)
}

/// Wraps the `updates.mode` Setting row in the bottom half of the Software update card so it joins flush beneath
/// [`summary_view`] while remaining row `0` inside `General`'s keyboard-navigable rows `focus_group`.
pub(crate) fn mode_slot(row_el: El, kit: &Kit) -> El {
    col()
        .w_full()
        .px(4.0)
        .py(4.0)
        .mb(10.0)
        .corners([0.0, 0.0, kit.radius.lg, kit.radius.lg])
        .fill(kit.c.bg_base)
        .border_sides([0.0, 1.0, 1.0, 1.0], kit.c.border_base)
        .child(row_el)
}

/// `words` with their first letter capitalised, as a fact of the card begins.
fn words_capitalised(words: &str) -> String {
    let mut chars = words.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}
