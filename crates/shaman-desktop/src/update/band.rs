//! The band's quiet pill beside the Command Palette's button, saying an update is there to be had where there is
//! anything to tell, and the popover it drops, without a scrim, beneath it.

use rune::{Cursor, El, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner};
use shaman_client_model::status::StatusRole;
use shaman_client_model::update::{UpdateIndicator, download_percent};
use shaman_protocol::update::UpdateState;

use super::parts::{self, NotesFoot, UPDATE_ICON};
use super::{Surface, indicator, staged};
use crate::theme;
use crate::window::Window;

/// The pill's key, which the popover drops beneath.
pub(crate) const PILL_KEY: &str = "update-pill";

/// The popover's width, in points.
pub(crate) const POPOVER_WIDTH: f32 = 380.0;

/// How far beneath the pill the popover stands, in points.
const POPOVER_GAP: f32 = 6.0;

/// The least room kept between the popover and the window's edge, in points.
const POPOVER_MARGIN: f32 = 12.0;

/// What the pill says, where it says anything: its words and whether they are the reader's to act on now.
pub(crate) fn pill_words(indicator: &UpdateIndicator) -> String {
    match indicator {
        UpdateIndicator::Ready { version } => format!("Update {version}"),
        UpdateIndicator::Available { version } => format!("v{version}"),
        UpdateIndicator::ManualOnly { version } => format!("v{version} · manual"),
        UpdateIndicator::Downloading { percent, .. } => format!("{percent}%"),
        UpdateIndicator::Verifying { .. } => "Verifying".to_owned(),
        UpdateIndicator::Failed => "Update failed".to_owned(),
    }
}

/// The pill, where the updater has anything to tell: hidden while the reader snoozed the release, while it is up to
/// date or checking, and for a build that never checks.
pub(crate) fn pill(window: &Window, kit: &Kit) -> Option<El> {
    let indicator = indicator(window)?;
    let c = &kit.c;
    let words = pill_words(&indicator);
    let lead = match &indicator {
        UpdateIndicator::Ready { .. } => el()
            .size(6.0, 6.0)
            .radius(3.0)
            .fill(theme::role(kit, StatusRole::Info)),
        UpdateIndicator::Available { .. } => rune::icon(&UPDATE_ICON, 12.0).color(c.icon_muted),
        UpdateIndicator::ManualOnly { .. } => {
            rune::icon(&UPDATE_ICON, 12.0).color(theme::role(kit, StatusRole::Warning))
        }
        UpdateIndicator::Downloading { .. } | UpdateIndicator::Verifying { .. } => {
            Spinner::new().size(11.0).color(c.icon_muted).build(kit)
        }
        UpdateIndicator::Failed => text("×")
            .font(kit.ty.small_medium)
            .color(theme::role(kit, StatusRole::Error)),
    };
    let ink = match &indicator {
        UpdateIndicator::Ready { .. } => c.text_base,
        UpdateIndicator::Failed => theme::role(kit, StatusRole::Error),
        _ => c.text_muted,
    };
    let open = window.update.surface == Surface::Popover;
    let pill = row()
        .px(8.0)
        .py(3.0)
        .gap(5.0)
        .radius(999.0)
        .center_y()
        .fill(if open { c.layer_02 } else { c.layer_01 })
        .border(1.0, if open { c.border_strong } else { c.border_base })
        .child(lead)
        .child(
            text(words.clone())
                .key("update-pill-words")
                .font(kit.ty.small_medium)
                .color(ink),
        );
    Some(
        kit.interactive(pill)
            .key(PILL_KEY)
            .role("button")
            .label(format!("Software update: {words}"))
            .expanded(open)
            .help("Software update")
            .cursor(Cursor::Pointer)
            .preserve_focus_on_press(true)
            .on_layout(|window: &mut Window, rect| {
                if window.update.pill != Some(rect) {
                    window.update.pill = Some(rect);
                }
            })
            .on_press(Window::toggle_update_popover),
    )
}

/// What the popover's header says beneath the release's name.
fn standing_words(window: &Window) -> String {
    let standing = window.model.update();
    let Some(snapshot) = standing.snapshot() else {
        return "Reading how updates stand…".to_owned();
    };
    match &snapshot.state {
        UpdateState::Ready { .. } => "Ready to install".to_owned(),
        UpdateState::Available {
            manual_only: Some(_),
            ..
        } => "Install it by hand".to_owned(),
        UpdateState::Available { .. } => "Available to download".to_owned(),
        UpdateState::Downloading {
            bytes_downloaded,
            total_bytes,
            ..
        } => format!(
            "Downloading · {}%",
            download_percent(*bytes_downloaded, *total_bytes)
        ),
        UpdateState::Verifying { .. } => "Verifying its signature…".to_owned(),
        UpdateState::Failed { .. } => "The update failed".to_owned(),
        UpdateState::Checking => "Checking for updates…".to_owned(),
        UpdateState::Idle { .. } | UpdateState::UpToDate { .. } | UpdateState::Applying { .. } => {
            "Up to date".to_owned()
        }
    }
}

/// The popover beneath the pill: the release's name, whether it is signed and verified, its highlights and how many
/// versions it skips, and what may be done of it.
pub(crate) fn popover(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    if window.update.surface != Surface::Popover {
        return;
    }
    let c = &kit.c;
    let standing = window.model.update();
    let version = standing
        .release()
        .map(|release| release.version.clone())
        .unwrap_or_default();

    let mut name = row().gap(6.0).center_y().child(
        text(format!("Shaman {version}"))
            .key("update-popover-title")
            .font(kit.ty.ui_medium)
            .color(c.text_base),
    );
    if staged(window) {
        name = name.child(parts::verified_pill(kit));
    }
    let header = row()
        .w_full()
        .px(14.0)
        .py(11.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            col().grow(1.0).min_w(0.0).gap(1.0).child(name).child(
                text(standing_words(window))
                    .key("update-popover-standing")
                    .font(kit.ty.small)
                    .color(c.text_muted),
            ),
        )
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Close")
                .on_press(Window::close_update_surface)
                .build(kit)
                .key("update-popover-close")
                .size(20.0, 20.0),
        );

    let state = standing.snapshot().map(|snapshot| &snapshot.state);
    let mut body = col().w_full().px(14.0).py(12.0).gap(10.0);
    match state {
        Some(UpdateState::Available {
            manual_only: Some(guidance),
            ..
        }) => {
            body = body.child(parts::manual_guidance(guidance, window.update.copied, kit));
        }
        Some(UpdateState::Downloading {
            bytes_downloaded,
            total_bytes,
            ..
        }) => {
            body = body.child(parts::progress_bar(
                download_percent(*bytes_downloaded, *total_bytes),
                4.0,
                kit,
            ));
        }
        Some(UpdateState::Failed { message, .. }) => {
            body = body.child(
                text(message.clone())
                    .key("update-popover-failure")
                    .font(kit.ty.small)
                    .color(c.danger.fg)
                    .wrap()
                    .selectable(true),
            );
        }
        _ => {}
    }
    if let Some(refusal) = standing.refusal() {
        body = body.child(
            text(refusal.to_owned())
                .key("update-popover-refusal")
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap(),
        );
    }
    if standing.release().is_some() {
        body = body.child(parts::release_notes(
            window,
            "update-popover-notes",
            200.0,
            true,
            NotesFoot::Sheet,
            kit,
        ));
    }

    let mut footer = row()
        .key("update-popover-actions")
        .w_full()
        .px(14.0)
        .py(10.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base);
    if standing.can_snooze() {
        footer = footer.child(
            Button::new("Snooze")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(Window::snooze_update)
                .build(kit)
                .key("update-popover-snooze"),
        );
    }
    footer = footer.child(el().grow(1.0));
    let primary = match state {
        Some(UpdateState::Ready { .. }) if standing.can_apply() => Some(
            Button::new("Update…")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(Window::open_update_confirm)
                .build(kit)
                .key("update-popover-update")
                .autofocus(),
        ),
        Some(UpdateState::Available {
            manual_only: None, ..
        }) if standing.can_stage() => Some(
            Button::new("Download")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(Window::stage_update)
                .build(kit)
                .key("update-popover-download")
                .autofocus(),
        ),
        Some(UpdateState::Failed { .. }) => Some(
            Button::new("Retry")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(Window::retry_update)
                .build(kit)
                .key("update-popover-retry")
                .autofocus(),
        ),
        _ => None,
    };
    footer = footer.child(primary.unwrap_or_else(|| {
        Button::new("Close")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(Window::close_update_surface)
            .build(kit)
            .key("update-popover-dismiss")
            .autofocus()
    }));

    let card = col()
        .key("update-popover")
        .role("dialog")
        .label("Software update")
        .w(POPOVER_WIDTH)
        .radius(kit.radius.xl)
        .clip_rounded(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .token_motion(kit.motion.overlay)
        .child(header)
        .child(body)
        .child(footer);
    let card = kit
        .elevate(card, &kit.elevation.overlay)
        .modal(true, Window::close_update_surface)
        .modal_click_outside(true)
        .on_key_preview(super::surface_key);

    let (x, y) = popover_origin(window);
    layer.push(col().key("update-popover-layer").absolute(x, y).child(card));
}

/// Where the popover's top-left corner stands: beneath the pill, its right edge with the pill's, kept inside the
/// window; beneath the band at the window's trailing end where the pill was not laid out.
fn popover_origin(window: &Window) -> (f32, f32) {
    let width = window.layout_width;
    let fallback = (
        width - POPOVER_WIDTH - 48.0,
        crate::window::BAND + POPOVER_GAP,
    );
    let (x, y) = match window.update.pill {
        Some([pill_x, pill_y, pill_w, pill_h]) => (
            pill_x + pill_w - POPOVER_WIDTH,
            pill_y + pill_h + POPOVER_GAP,
        ),
        None => fallback,
    };
    let x = x
        .min(width - POPOVER_WIDTH - POPOVER_MARGIN)
        .max(POPOVER_MARGIN);
    (x, y)
}
