//! The "Software update" card heading the settings view's General tab: the version running, how the updater stands,
//! the install it replaces and the track it follows, "Review" or "Check now", and beneath a divider the `updates.mode`
//! Setting as a segmented control, pinned through the same administration call every row of the tab makes.
//!
//! `updates.mode` is a Server Setting, which the tab's generic rows never list (`settings::lists_setting`), so it
//! stands here alone and never twice.

use rune::{El, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, SegmentedControl};
use shaman_client_model::update::{Pending, UpdateOffer, track_words};
use shaman_protocol::settings::{SCHEMA, SettingDescriptor, SettingValues, keys};
use shaman_protocol::update::UpdateState;

use super::parts::{self, REFRESH_ICON};
use crate::settings::choice_words;
use crate::window::Window;

/// The card's key.
pub(crate) const CARD_KEY: &str = "settings-update-card";

/// The key of what holds `updates.mode`'s segmented control, whose segments are Rune's `segment<i>`.
pub(crate) const MODE_KEY: &str = "settings-update-mode";

/// `updates.mode` as the schema declares it.
pub(crate) fn mode_descriptor() -> &'static SettingDescriptor {
    SCHEMA
        .iter()
        .find(|descriptor| descriptor.key == keys::UPDATES_MODE)
        .expect("the schema declares updates.mode")
}

/// The card's button: "Review v<target>" where there is a release newer than the one running, busy while a check is
/// under way, and otherwise the check or retry the updater offers.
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
                .key("settings-update-review"),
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
            .key(key),
    )
}

/// The card, `stacked` where the sheet is too narrow to set the mode's control beside its words.
pub(crate) fn view(window: &Window, stacked: bool, kit: &Kit) -> El {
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

    let descriptor = mode_descriptor();
    let words = col()
        .gap(1.0)
        .min_w(0.0)
        .child(
            text(descriptor.label)
                .key("settings-update-mode-label")
                .font(kit.ty.small_medium)
                .color(c.text_base),
        )
        .child(
            text(descriptor.description)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    let mode = if stacked {
        col()
            .w_full()
            .gap(8.0)
            .child(words.w_full())
            .child(mode_control(window, descriptor, kit))
    } else {
        row()
            .w_full()
            .gap(12.0)
            .center_y()
            .child(words.grow(1.0).shrink())
            .child(mode_control(window, descriptor, kit))
    };
    let mut mode_block = col()
        .w_full()
        .pt(10.0)
        .gap(6.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(mode);
    if let Some(error) = window.settings.error_of(descriptor.key) {
        mode_block = mode_block.child(
            text(error)
                .key("settings-update-mode-error")
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap(),
        );
    }

    col()
        .key(CARD_KEY)
        .w_full()
        .gap(4.0)
        .pb(6.0)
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
        .child(
            col()
                .w_full()
                .padding(14.0)
                .gap(10.0)
                .radius(kit.radius.lg)
                .fill(c.bg_base)
                .border(1.0, c.border_base)
                .child(summary)
                .child(mode_block),
        )
}

/// `words` with their first letter capitalised, as a fact of the card begins.
fn words_capitalised(words: &str) -> String {
    let mut chars = words.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// `updates.mode`'s segmented control: Rune's own, a radio group of its choices, one Tab stop, each choice pinned as
/// it is picked by the pointer or the arrow keys.
fn mode_control(window: &Window, descriptor: &'static SettingDescriptor, kit: &Kit) -> El {
    let SettingValues::Fixed(choices) = descriptor.values else {
        return el();
    };
    let words: Vec<String> = choices.iter().map(choice_words).collect();
    let current = window
        .settings
        .displayed_choice_index(descriptor, window.model.settings());
    col().key(MODE_KEY).child(
        SegmentedControl::new(&words, current)
            .label(descriptor.label)
            .on_pick(|window: &mut Window, index, _: &mut Tx| {
                window.apply_descriptor_choice(mode_descriptor(), index);
            })
            .build(kit),
    )
}
