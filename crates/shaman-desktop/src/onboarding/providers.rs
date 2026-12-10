//! Step 1 of desktop onboarding: **Providers**.
//!
//! Draws a 2-column grid of provider cards backed by the real Server's `ProviderInventory`
//! (`window.settings.providers`) and `ModelCatalog` availability statuses, with live enablement
//! toggles, inline unavailability fix hints, Re-check availability, and the real ACP Registry
//! browser subview.

use rune::{Cursor, El, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Spinner, Switch};
use shaman_client_model::provider_management::{
    self, ProviderGroup, enabled_in, listed_with_natives,
};
use shaman_protocol::{Outlook, ProviderCatalogStatus, ProviderInventoryEntry, ProviderSource};

use super::{
    BROWSE_REGISTRY_KEY, RECHECK_KEY, REGISTRY_BACK_KEY, WSL_ESCAPE_KEY, provider_card_key,
    provider_fix_key, provider_status_key,
};
use crate::icons;
use crate::settings::providers::{self as settings_providers, ProvidersSubview};
use crate::settings::split::Geometry;
use crate::window::Window;

/// Whether the Providers step can advance: at least one provider is enabled and not unavailable,
/// and no provider enablement toggle is still in flight.
pub(crate) fn can_continue(window: &Window) -> bool {
    lock_reason(window).is_none()
}

/// Why the Providers step cannot advance yet, or `None` when it can.
pub(crate) fn lock_reason(window: &Window) -> Option<&'static str> {
    if !window.settings.providers.pending_toggles_empty() {
        return Some("Saving provider changes…");
    }
    let entries = listed_entries(window);
    let mut any_enabled = false;
    let mut any_usable = false;
    for (entry, _) in &entries {
        let on = window
            .settings
            .providers
            .shown_enabled(entry, window.model.settings());
        if !on {
            continue;
        }
        any_enabled = true;
        let status = availability_of(window, entry);
        if !matches!(status, ProviderCatalogStatus::Unavailable { .. }) {
            any_usable = true;
        }
    }
    if any_usable {
        None
    } else if !any_enabled {
        Some("Enable at least one provider to continue.")
    } else {
        Some("No enabled provider is currently available.")
    }
}

/// Short summary shown under "Providers" in the left rail.
pub(crate) fn summary(window: &Window) -> String {
    let entries = listed_entries(window);
    let mut usable = Vec::new();
    let mut unavailable = 0usize;
    for (entry, _) in &entries {
        if !window
            .settings
            .providers
            .shown_enabled(entry, window.model.settings())
        {
            continue;
        }
        if matches!(
            availability_of(window, entry),
            ProviderCatalogStatus::Unavailable { .. }
        ) {
            unavailable += 1;
        } else {
            usable.push(entry.display_name.clone());
        }
    }
    if usable.is_empty() {
        if unavailable > 0 {
            format!("{unavailable} enabled, none available")
        } else {
            "None enabled".to_owned()
        }
    } else if unavailable > 0 {
        format!("{} · {unavailable} needs setup", usable.join(", "))
    } else {
        usable.join(", ")
    }
}

fn listed_entries(window: &Window) -> Vec<(ProviderInventoryEntry, ProviderGroup)> {
    listed_with_natives(window.settings.providers.inventory.as_ref())
        .into_iter()
        .map(|(entry, group)| (entry.into_owned(), group))
        .collect()
}

/// Element key for a refused provider toggle error on Step 1.
pub(crate) const TOGGLE_ERROR_KEY: &str = "onboarding-provider-toggle-error";

fn availability_of(window: &Window, entry: &ProviderInventoryEntry) -> ProviderCatalogStatus {
    if !enabled_in(entry, window.model.settings()) {
        return ProviderCatalogStatus::Disabled;
    }
    if let Some(status) = window
        .model
        .model_picker()
        .status_for(&Outlook::Local, &entry.id)
    {
        return status.clone();
    }
    entry.availability.clone()
}

fn group_badge(entry: &ProviderInventoryEntry, group: ProviderGroup) -> &'static str {
    match group {
        ProviderGroup::Detected => "Detected on this machine",
        ProviderGroup::Configured => match entry.source {
            ProviderSource::Native => "Built-in",
            ProviderSource::Registry => "ACP registry",
            ProviderSource::Manual => "Manual ACP",
            ProviderSource::AutoDetected => "ACP",
        },
    }
}

/// Renders the 2-column provider card grid for Step 1.
pub(crate) fn view(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let entries = listed_entries(window);
    let mut wrap = col().w_full().gap(16.0);

    if let Some(error) = &window.settings.providers.read_failure {
        wrap = wrap.child(super::notice_banner(error.clone(), true, kit));
    }

    for pair in entries.chunks(2) {
        let mut pair_row = row().w_full().gap(12.0).equal_columns(2);
        for (entry, group) in pair {
            pair_row = pair_row.child(provider_card(window, entry, *group, kit));
        }
        if pair.len() == 1 {
            pair_row = pair_row.child(el());
        }
        wrap = wrap.child(pair_row);
    }

    if window.settings.providers.failed_provider().is_some() {
        wrap = wrap.child(
            super::notice_banner(crate::settings::SAVE_FAILED_MESSAGE.to_owned(), true, kit)
                .key(TOGGLE_ERROR_KEY),
        );
    }

    if let Some(notice) = &window.settings.providers.foot_notice {
        let (danger, msg) = match notice {
            settings_providers::FootNotice::Note(msg) => (false, msg),
            settings_providers::FootNotice::Failure(msg) => (true, msg),
        };
        wrap = wrap.child(super::notice_banner(msg.clone(), danger, kit));
    }

    let rechecking = window.settings.providers.rechecking.is_some();
    let recheck_label = if rechecking {
        "Re-checking…"
    } else {
        "Re-check availability"
    };

    wrap = wrap.child(
        row()
            .w_full()
            .gap(10.0)
            .center_y()
            .child(
                Button::new(recheck_label)
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Regular)
                    .disabled(rechecking)
                    .on_press(Window::recheck_provider_availability)
                    .build(kit)
                    .key(RECHECK_KEY),
            )
            .child(
                Button::new("Browse ACP registry…")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Regular)
                    .on_press(Window::onboarding_open_registry)
                    .build(kit)
                    .key(BROWSE_REGISTRY_KEY),
            ),
    );

    if window.settings.providers.reading.is_some() && window.settings.providers.inventory.is_none()
    {
        wrap = wrap.child(
            row()
                .gap(8.0)
                .center_y()
                .child(Spinner::new().size(13.0).build(kit))
                .child(
                    text("Checking installed providers…")
                        .font(kit.ty.small)
                        .color(c.text_muted),
                ),
        );
    }

    if window.platform == crate::platform::Platform::Windows
        && window.model.wsl().has_wsl2_distros()
    {
        wrap = wrap.child(
            row().w_full().pt(4.0).child(
                Button::new(shaman_client_model::wsl::WSL_ESCAPE_HATCH_COPY)
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(Window::onboarding_skip_to_wsl)
                    .build(kit)
                    .key(WSL_ESCAPE_KEY),
            ),
        );
    }

    wrap
}

fn provider_card(
    window: &Window,
    entry: &ProviderInventoryEntry,
    group: ProviderGroup,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let enabled = window
        .settings
        .providers
        .shown_enabled(entry, window.model.settings());
    let status = availability_of(window, entry);
    let toggling = window.settings.providers.is_toggling(&entry.id);

    let (status_fg, status_dot, status_text): (_, _, String) = if toggling {
        (
            c.text_muted,
            c.icon_muted,
            if enabled {
                "Turning on…".to_owned()
            } else {
                "Turning off…".to_owned()
            },
        )
    } else if !enabled {
        (c.text_faint, c.icon_faint, "Off".to_owned())
    } else {
        match &status {
            ProviderCatalogStatus::Fresh | ProviderCatalogStatus::Stale { .. } => {
                (c.success.fg, c.success.icon, "Available".to_owned())
            }
            ProviderCatalogStatus::Refreshing | ProviderCatalogStatus::Disabled => {
                (c.text_muted, c.icon_muted, "Checking…".to_owned())
            }
            ProviderCatalogStatus::Warning { .. } => {
                (c.warning.fg, c.warning.icon, "Warning".to_owned())
            }
            ProviderCatalogStatus::Failed { .. } | ProviderCatalogStatus::Unknown => {
                (c.danger.fg, c.danger.icon, "Error".to_owned())
            }
            ProviderCatalogStatus::Unavailable { reason, .. } => (
                c.danger.fg,
                c.danger.icon,
                crate::controls::sentence_case(reason.label()),
            ),
        }
    };

    let unavailable = enabled && matches!(status, ProviderCatalogStatus::Unavailable { .. });
    let border_color = if unavailable {
        c.danger.border
    } else if enabled {
        c.border_strong
    } else {
        c.border_base
    };

    let model_count = window
        .model
        .model_picker()
        .catalog_for(&Outlook::Local)
        .iter()
        .find(|p| p.provider == entry.id)
        .map(|p| p.models.len())
        .unwrap_or(0);

    let provider_id = entry.id.clone();
    let target_enabled = !enabled;

    let mut card = col()
        .key(provider_card_key(&entry.id))
        .role("checkbox")
        .label(format!("{} provider", entry.display_name))
        .w_full()
        .padding(16.0)
        .gap(10.0)
        .radius(10.0)
        .cursor(Cursor::Pointer)
        .fill(c.layer_01)
        .border(1.0, border_color)
        .hover_fill(c.hover)
        .on_press(move |w: &mut Window| w.set_provider_enabled(&provider_id, target_enabled))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(10.0)
                .child(
                    el().size(32.0, 32.0)
                        .radius(8.0)
                        .center()
                        .fill(c.layer_02)
                        .child(icons::glyph(
                            super::provider_glyph(&entry.id, Some(entry.kind)),
                            17.0,
                            if enabled { c.icon_base } else { c.icon_faint },
                        )),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(1.0)
                        .child(
                            text(entry.display_name.clone())
                                .font(kit.ty.ui_medium)
                                .color(if enabled { c.text_base } else { c.text_muted }),
                        )
                        .child(
                            text(group_badge(entry, group))
                                .font(kit.ty.small)
                                .color(c.text_faint),
                        ),
                )
                .child(Switch::new(enabled).build(kit).inert()),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(el().size(7.0, 7.0).radius(4.0).fill(status_dot))
                .child(
                    text(status_text)
                        .key(provider_status_key(&entry.id))
                        .font(kit.ty.small_medium)
                        .color(status_fg),
                )
                .child(el().grow(1.0))
                .child(if model_count > 0 && enabled {
                    text(format!(
                        "{model_count} model{}",
                        if model_count == 1 { "" } else { "s" }
                    ))
                    .font(kit.ty.small)
                    .color(c.text_faint)
                } else {
                    text("").font(kit.ty.small)
                }),
        );

    if enabled {
        match &status {
            ProviderCatalogStatus::Unavailable { fix, .. } => {
                let clean = provider_management::plain_text(fix);
                card = card.child(
                    el().key(provider_fix_key(&entry.id))
                        .w_full()
                        .px(10.0)
                        .py(6.0)
                        .radius(6.0)
                        .fill(c.danger.bg)
                        .child(text(clean).font(kit.ty.small).color(c.danger.fg).wrap()),
                );
            }
            ProviderCatalogStatus::Warning { message } => {
                card = card.child(
                    text(message.clone())
                        .font(kit.ty.small)
                        .color(c.warning.fg)
                        .wrap(),
                );
            }
            ProviderCatalogStatus::Failed { message } => {
                card = card.child(
                    text(message.clone())
                        .font(kit.ty.small)
                        .color(c.danger.fg)
                        .wrap(),
                );
            }
            _ => {}
        }
    }

    card
}

/// Renders the real ACP Registry browser inside onboarding's right canvas.
pub(crate) fn registry_view(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let header_h = 48.0;
    let body_height =
        (window.viewport[1] - crate::window::BAND - header_h - crate::settings::FOOTER_HEIGHT)
            .max(200.0);
    let narrow = (window.viewport[0] - super::RAIL_WIDTH) < 620.0;

    let head = row()
        .w_full()
        .h(header_h)
        .px(24.0)
        .gap(12.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            Button::new("← Back to providers")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(Window::onboarding_close_registry)
                .build(kit)
                .key(REGISTRY_BACK_KEY),
        )
        .child(
            text("ACP registry")
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        );

    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(head)
        .child(settings_providers::registry::body(
            window,
            kit,
            Geometry {
                body_height,
                narrow,
            },
        ))
}

impl Window {
    pub(crate) fn onboarding_open_registry(&mut self, tx: &mut rune::Tx) {
        self.open_registry_browser(tx);
    }

    pub(crate) fn onboarding_close_registry(&mut self, tx: &mut rune::Tx) {
        if self.settings.providers.subview == ProvidersSubview::Registry {
            self.leave_providers_subview(tx);
        }
    }
}
