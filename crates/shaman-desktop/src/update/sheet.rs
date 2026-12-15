//! The split sheet, `760 pt` wide: every release the update brings, scrolled on its left, and on its right a rail of
//! `264 pt` with the version it moves between, the install it replaces, the checks the staged update passed, and what
//! may be done of it. What an apply interrupts is the confirmation's alone.

use rune::{El, col, el, row, text};
use rune_kit::{ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};
use shaman_client_model::update::{UpdateOffer, download_percent, install_kind_words, track_words};
use shaman_protocol::update::UpdateState;

use super::Surface;
use super::parts::{self, NotesFoot, UPDATE_ICON};
use crate::theme::Styles;
use crate::window::Window;

/// The sheet's width at most, in points.
pub(crate) const SHEET_WIDTH: f32 = 760.0;

/// The rail's width, in points.
pub(crate) const RAIL_WIDTH: f32 = 264.0;

/// How tall the release notes may grow before they scroll, in points.
const NOTES_HEIGHT: f32 = 380.0;

/// A label and its value on one line of the rail's card.
fn fact(key: &str, label: &str, value: String, kit: &Kit) -> El {
    let c = &kit.c;
    row()
        .key(key.to_owned())
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(label.to_owned())
                .font(kit.ty.small)
                .color(c.text_muted),
        )
        .child(el().grow(1.0))
        .child(
            text(value)
                .font(kit.ty.small_medium)
                .color(c.text_base)
                .truncate()
                .min_w(0.0),
        )
}

/// Pushes the split sheet and its scrim into `layer` while it stands; it stays beneath the confirmation it opens. Until
/// the updater has said how it stands the sheet says it is reading it, and with no release newer than the one running
/// it says how the updater stands and offers a check.
pub(crate) fn view(window: &Window, styles: &Styles, styles_version: u64, layer: &mut Vec<El>) {
    if window.update.surface != Surface::Sheet {
        return;
    }
    let kit = &styles.kit;
    let c = &kit.c;
    let standing = window.model.update();
    let newer = standing
        .newer_release()
        .map(|release| release.version.clone());
    let title = match &newer {
        Some(target) => format!("Update to Shaman {target}"),
        None => "Software update".to_owned(),
    };

    let header = row()
        .w_full()
        .px(20.0)
        .py(14.0)
        .gap(10.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(rune::icon(&UPDATE_ICON, 16.0).color(c.text_base))
        .child(
            text(title.clone())
                .key("update-sheet-title")
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(el().grow(1.0))
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .label("Close")
                .on_press(Window::close_update_surface)
                .build(kit)
                .key("update-sheet-close")
                .size(22.0, 22.0),
        );

    let content = match standing.snapshot() {
        None => row().w_full().padding(20.0).child(
            text("Reading how updates stand…")
                .key("update-sheet-reading")
                .font(kit.ty.body)
                .color(c.text_muted),
        ),
        Some(snapshot) => {
            let left = col()
                .key("update-sheet-left")
                .grow(1.0)
                .min_w(0.0)
                .padding(20.0)
                .gap(10.0);
            let left = match &newer {
                Some(_) => left
                    .child(
                        text(format!("What's new since v{}", snapshot.current_version))
                            .font(kit.ty.small_medium)
                            .color(c.text_muted),
                    )
                    .child(parts::release_notes(
                        window,
                        "update-sheet-notes",
                        NOTES_HEIGHT,
                        false,
                        NotesFoot::GitHub,
                        styles,
                        styles_version,
                    )),
                None => left.child(
                    text(match (&snapshot.state, standing.never_checks_words()) {
                        (_, Some(never)) => never.to_owned(),
                        (UpdateState::Failed { message, .. }, None) => message.clone(),
                        (UpdateState::Checking, None) => "Checking for a newer Shaman…".to_owned(),
                        (_, None) => format!(
                            "Shaman v{} is the newest release known.",
                            snapshot.current_version
                        ),
                    })
                    .key("update-sheet-standing")
                    .font(kit.ty.body)
                    .color(c.text_muted)
                    .wrap()
                    .selectable(true),
                ),
            };
            let version = match &newer {
                Some(target) => format!("v{} → v{target}", snapshot.current_version),
                None => format!("v{}", snapshot.current_version),
            };
            let mut card = col()
                .key("update-sheet-facts")
                .w_full()
                .padding(12.0)
                .gap(8.0)
                .radius(kit.radius.lg)
                .fill(c.bg_base)
                .border(1.0, c.border_base)
                .child(fact("update-sheet-version", "Version", version, kit))
                .child(fact(
                    "update-sheet-install",
                    "Install",
                    format!(
                        "{} · {}",
                        install_kind_words(snapshot.install_kind),
                        track_words(snapshot.track)
                    ),
                    kit,
                ))
                .child(
                    text(snapshot.install_path.display().to_string())
                        .key("update-sheet-path")
                        .font(kit.ty.small)
                        .color(c.text_faint)
                        .truncate()
                        .selectable(true),
                )
                .child(parts::status(window, "update-sheet-status", kit));
            if let UpdateState::Ready { checks, .. } = &snapshot.state {
                card = card.child(
                    col()
                        .w_full()
                        .pt(6.0)
                        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
                        .child(parts::verification_badges(checks, kit)),
                );
            }
            let rail = col()
                .key("update-sheet-rail")
                .w(RAIL_WIDTH)
                .padding(16.0)
                .gap(12.0)
                .fill(c.layer_02)
                .border_sides([0.0, 0.0, 0.0, 1.0], c.border_base)
                .child(card)
                .child(el().grow(1.0))
                .child(actions(window, newer.as_deref(), kit));
            row().w_full().min_h(0.0).child(left).child(rail)
        }
    };

    let panel = col()
        .key("update-sheet")
        .role("dialog")
        .label(title)
        .w_full()
        .max_w(SHEET_WIDTH)
        .min_w(0.0)
        .radius(kit.radius.xl)
        .clip_rounded(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .token_motion(kit.motion.overlay)
        .child(header)
        .child(content);
    let panel = kit
        .elevate(panel, &kit.elevation.overlay)
        .modal(true, Window::close_update_surface)
        .modal_click_outside(true)
        .on_key_preview(super::surface_key);

    layer.push(
        el().key("update-sheet-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .token_motion(kit.motion.overlay)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("update-sheet-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(24.0)
            .center()
            .child(panel),
    );
}

/// What the sheet's primary button says for `offer`, the update moving to `target`.
fn primary_words(offer: UpdateOffer, target: Option<&str>) -> String {
    match (offer, target) {
        (UpdateOffer::Apply, _) => "Update…".to_owned(),
        (UpdateOffer::Download, Some(target)) => format!("Download v{target}"),
        (UpdateOffer::Download, None) => "Download".to_owned(),
        (UpdateOffer::RetryDownload, _) => "Retry download".to_owned(),
        (UpdateOffer::RetryCheck, _) => "Retry check".to_owned(),
        _ => "Check now".to_owned(),
    }
}

/// What may be done of the update as the updater stands, at the foot of the rail.
fn actions(window: &Window, target: Option<&str>, kit: &Kit) -> El {
    let c = &kit.c;
    let standing = window.model.update();
    let state = standing.snapshot().map(|snapshot| &snapshot.state);
    let mut actions = col().key("update-sheet-actions").w_full().gap(6.0);
    if let Some(refusal) = standing.refusal() {
        actions = actions.child(
            text(refusal.to_owned())
                .key("update-sheet-refusal")
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap(),
        );
    }
    match state {
        Some(
            UpdateState::Available {
                manual_only: Some(guidance),
                ..
            }
            | UpdateState::Failed {
                manual: Some(guidance),
                ..
            },
        ) => {
            actions = actions.child(parts::manual_guidance(guidance, window.update.copied, kit));
        }
        Some(UpdateState::Downloading {
            bytes_downloaded,
            total_bytes,
            ..
        }) => {
            let percent = download_percent(*bytes_downloaded, *total_bytes);
            actions = actions
                .child(
                    text(format!("Downloading… {percent}%"))
                        .key("update-sheet-downloading")
                        .font(kit.ty.small_medium)
                        .color(c.text_base),
                )
                .child(parts::progress_bar(percent, 4.5, kit));
        }
        Some(UpdateState::Failed { message, .. }) if target.is_some() => {
            actions = actions.child(
                text(message.clone())
                    .key("update-sheet-failure")
                    .font(kit.ty.small)
                    .color(c.danger.fg)
                    .wrap()
                    .selectable(true),
            );
        }
        _ => {}
    }
    if let Some(offer) = parts::primary_offer(window) {
        let variant = if offer == UpdateOffer::Check {
            ButtonVariant::Outline
        } else {
            ButtonVariant::Contrast
        };
        actions = actions.children(
            parts::offer_button(
                offer,
                primary_words(offer, target),
                variant,
                ControlSize::Regular,
                "update-sheet",
                kit,
            )
            .map(|button| button.w_full().autofocus()),
        );
    }
    if standing.offers().contains(&UpdateOffer::Snooze) {
        actions = actions.children(
            parts::offer_button(
                UpdateOffer::Snooze,
                "Snooze".to_owned(),
                ButtonVariant::Ghost,
                ControlSize::Small,
                "update-sheet",
                kit,
            )
            .map(El::w_full),
        );
    }
    actions
}
