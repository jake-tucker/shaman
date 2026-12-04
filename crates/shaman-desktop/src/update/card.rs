//! The "Software update" card heading the settings view's General tab: the version running, how the updater stands,
//! the install it replaces and the track it follows, "Review" or "Check now", and beneath a divider the `updates.mode`
//! Setting as a segmented control, pinned through the same administration call every row of the tab makes.
//!
//! `updates.mode` is a Server Setting, which the tab's generic rows never list (`settings::lists_setting`), so it
//! stands here alone and never twice.

use rune::{Color, Cursor, El, TextStyle, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, SegmentedMetrics};
use shaman_client_model::status::StatusRole;
use shaman_client_model::update::{Pending, download_percent, track_words};
use shaman_protocol::settings::{SCHEMA, SettingDescriptor, keys};
use shaman_protocol::update::{UpdateEligibility, UpdateState};

use super::parts::{self, REFRESH_ICON};
use crate::settings::choice_words;
use crate::theme;
use crate::window::Window;

/// The card's key.
pub(crate) const CARD_KEY: &str = "settings-update-card";

/// The key of `updates.mode`'s segment for the choice spelled `value`.
pub(crate) fn mode_segment_key(value: &str) -> String {
    format!("settings-update-mode-{value}")
}

/// `updates.mode` as the schema declares it.
pub(crate) fn mode_descriptor() -> &'static SettingDescriptor {
    SCHEMA
        .iter()
        .find(|descriptor| descriptor.key == keys::UPDATES_MODE)
        .expect("the schema declares updates.mode")
}

/// What the card says of how the updater stands, in the colour it says it in.
fn status(window: &Window, kit: &Kit) -> (String, Color) {
    let c = &kit.c;
    let info = theme::role(kit, StatusRole::Info);
    let standing = window.model.update();
    if standing.pending() == Some(Pending::Checking) {
        return ("Checking…".to_owned(), c.text_muted);
    }
    let Some(snapshot) = standing.snapshot() else {
        return ("Not checked yet".to_owned(), c.text_muted);
    };
    match &snapshot.eligibility {
        UpdateEligibility::DevBuild => return ("Development build".to_owned(), c.text_muted),
        UpdateEligibility::NonLastingPath => {
            return ("Runs from a temporary location".to_owned(), c.text_muted);
        }
        _ => {}
    }
    match &snapshot.state {
        UpdateState::Ready { release, .. } => {
            (format!("v{} ready to install", release.version), info)
        }
        UpdateState::Available {
            release,
            manual_only: Some(_),
        } => (
            format!("v{} · install it by hand", release.version),
            theme::role(kit, StatusRole::Warning),
        ),
        UpdateState::Available { release, .. } => (format!("v{} available", release.version), info),
        UpdateState::Downloading {
            release,
            bytes_downloaded,
            total_bytes,
        } => (
            format!(
                "Downloading v{} · {}%",
                release.version,
                download_percent(*bytes_downloaded, *total_bytes)
            ),
            info,
        ),
        UpdateState::Verifying { release } => (format!("Verifying v{}…", release.version), info),
        UpdateState::Checking => ("Checking…".to_owned(), c.text_muted),
        UpdateState::Applying { target_version } => {
            (format!("Updating to v{target_version}…"), info)
        }
        UpdateState::Failed { .. } => (
            "The last check failed".to_owned(),
            theme::role(kit, StatusRole::Error),
        ),
        UpdateState::UpToDate { .. } => (
            "Up to date".to_owned(),
            theme::role(kit, StatusRole::Success),
        ),
        UpdateState::Idle { .. } => ("Not checked yet".to_owned(), c.text_muted),
    }
}

/// The card's button: "Review v<target>" where there is a release to review, "Check now" where a check may be asked
/// for, busy while one is under way.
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
    if let Some(release) = standing.release() {
        return Some(
            Button::new(format!("Review v{}", release.version))
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(Window::open_update_sheet)
                .build(kit)
                .key("settings-update-review"),
        );
    }
    standing.can_check().then(|| {
        Button::new("Check now")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .label_with(|font, ink| {
                row()
                    .gap(5.0)
                    .center_y()
                    .child(rune::icon(&REFRESH_ICON, 12.0).color(ink))
                    .child(text("Check now").font(font).color(ink))
            })
            .on_press(Window::check_for_update)
            .build(kit)
            .key("settings-update-check")
    })
}

/// The card, `stacked` where the sheet is too narrow to set the mode's control beside its words.
pub(crate) fn view(window: &Window, stacked: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let standing = window.model.update();
    let snapshot = standing.snapshot();
    let (status_words, status_ink) = status(window, kit);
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
                    .child(
                        text(status_words)
                            .key("settings-update-status")
                            .font(kit.ty.small_medium)
                            .color(status_ink),
                    ),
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

/// `updates.mode`'s segmented control: a radio group of its choices, each pinned as it is pressed or chosen by keys.
fn mode_control(window: &Window, descriptor: &'static SettingDescriptor, kit: &Kit) -> El {
    let c = &kit.c;
    let shaman_protocol::settings::SettingValues::Fixed(choices) = descriptor.values else {
        return el();
    };
    let current = window
        .settings
        .displayed_choice_index(descriptor, window.model.settings());
    let m = kit
        .metrics
        .segmented
        .unwrap_or_else(|| SegmentedMetrics::kit(kit));
    let inner_h = m.height - 2.0 * m.inset;
    let inner_r = (m.radius - m.inset).max(0.0);
    let font = TextStyle {
        line_height: 13.0,
        ..kit.ty.ui
    };
    let mut track = row()
        .key("settings-update-mode")
        .role("radiogroup")
        .label(descriptor.label)
        .focus_group()
        .equal_columns(choices.len())
        .h(m.height)
        .center_y()
        .radius(m.radius)
        .fill(c.layer_01)
        .padding(m.inset)
        .gap(m.gap)
        .instant_changes()
        .box_shadow(rune::Shadow {
            spread: 0.5,
            color: c.border_base,
            ..Default::default()
        });
    if let Some(selected) = current {
        track = track.child(
            el().key("settings-update-mode-indicator")
                .grid_cell(selected)
                .h(inner_h)
                .radius(inner_r)
                .fill(c.bg_base)
                .box_shadow(rune::Shadow {
                    spread: 0.5,
                    color: c.border_strong,
                    ..Default::default()
                })
                .token_motion(kit.motion.control),
        );
    }
    for (index, choice) in choices.iter().enumerate() {
        let on = current == Some(index);
        let words = choice_words(choice);
        let segment = row()
            .key(mode_segment_key(choice.value))
            .role("radio")
            .label(words.clone())
            .checked(on)
            .position_in_set(index + 1, choices.len())
            .focusable(true)
            .focus_selected(on)
            .grid_cell(index)
            .grow(1.0)
            .shrink()
            .h(inner_h)
            .px(m.padding_x)
            .center()
            .radius(inner_r)
            .cursor(Cursor::Pointer)
            .on_press_tx(move |window: &mut Window, _: &mut Tx| {
                window.apply_descriptor_choice(mode_descriptor(), index);
            })
            .child(
                text(words)
                    .font(font)
                    .color(if on { c.text_base } else { c.text_muted })
                    .truncate(),
            );
        track = track.child(if on {
            segment
        } else {
            kit.interactive(segment)
        });
    }
    track
}
