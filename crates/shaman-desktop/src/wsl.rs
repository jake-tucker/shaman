//! Windows WSL2 modal dialog, driven strictly by [`shaman_client_model::wsl::WslFlow`] and the local Windows Server's
//! loopback `Administration` API (Spec #1034 Sections 8–9; ADR-0083; ADR-0084; ADR-0096; ADR-0104).
//!
//! `shaman-desktop` never spawns `wsl.exe` or fetches release manifests directly: every action goes through `WslFlow`
//! into `RuntimeRequest::Wsl` and live `WslSnapshot` updates stream back over the local Server's lifecycle SSE stream.
//! Platform gating uses the value [`Platform::Windows`] so all desktop WSL scenes and tests run on every OS.

use rune::{Cursor, El, Key, KeyEvent, LiveRegion, ScrollSpec, TextEdit, Tx, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner, Switch,
    TextInput,
};
use shaman_client_model::chord::Key as ModelKey;
use shaman_client_model::keys::KeySurface;
use shaman_client_model::wsl::{
    DEFAULT_WINDOWS_REMOTE_NAME, WslConfirmationKind, WslConfirmationView, WslDistroAction,
    WslDistroReading, WslHandoffAction, WslHandoffReading, WslHostReading, WslIdentityConsentView,
    WslNotice, WslNoticeTone,
};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::wsl::{
    WslDistroState, WslIdentityConsentKind, WslIdentityConsentTarget, WslSetupPhase,
};
use shaman_protocol::{Outlook, SoftwareFallbackTier};

use crate::chords::{bare_chord, button_label_with_key, format_chord, tooltip_with_chord};
use crate::platform::Platform;
use crate::run::Ask;
use crate::theme;
use crate::whole_window::ServerStanding;
use crate::window::Window;

#[cfg(test)]
mod tests;

/// Maximum width of the WSL modal dialog, in points.
const DIALOG_WIDTH: f32 = 640.0;

/// Maximum height of the WSL modal dialog, in points.
const DIALOG_MAX_HEIGHT: f32 = 640.0;

/// Dialog title.
pub(crate) const TITLE: &str = "WSL2 distributions";

/// Element keys for the WSL modal dialog and its subviews.
pub(crate) const WSL_DIALOG_KEY: &str = "wsl-dialog";
pub(crate) const WSL_DIALOG_TITLE_KEY: &str = "wsl-dialog-title";
pub(crate) const WSL_DIALOG_VERSION_KEY: &str = "wsl-dialog-version";
pub(crate) const WSL_DIALOG_REFRESH_KEY: &str = "wsl-dialog-refresh";
pub(crate) const WSL_DIALOG_CLOSE_KEY: &str = "wsl-dialog-close";
pub(crate) const WSL_DIALOG_NOTICE_KEY: &str = "wsl-dialog-notice";

pub(crate) const WSL_HOST_LOADING_KEY: &str = "wsl-host-loading";
pub(crate) const WSL_HOST_UNSUPPORTED_KEY: &str = "wsl-host-unsupported";
pub(crate) const WSL_HOST_GUIDANCE_KEY: &str = "wsl-host-guidance";
pub(crate) const WSL_HOST_SUMMARY_KEY: &str = "wsl-host-summary";
pub(crate) const WSL_HOST_DETAIL_KEY: &str = "wsl-host-detail";
pub(crate) const WSL_HOST_COMMAND_KEY: &str = "wsl-host-command";
pub(crate) const WSL_HOST_COPY_KEY: &str = "wsl-host-copy";
pub(crate) const WSL_DISTRO_LIST_KEY: &str = "wsl-distro-list";

pub(crate) const WSL_OPTIONS_PANEL_KEY: &str = "wsl-options-panel";
pub(crate) const WSL_OPTION_REMOTE_NAME_KEY: &str = "wsl-option-remote-name";
pub(crate) const WSL_OPTION_PAIR_BACK_KEY: &str = "wsl-option-pair-back";
pub(crate) const WSL_OPTION_WINDOWS_REMOTE_NAME_KEY: &str = "wsl-option-windows-remote-name";

pub(crate) const WSL_CONSENT_KEY: &str = "wsl-consent";
pub(crate) const WSL_CONSENT_TARGET_KEY: &str = "wsl-consent-target";
pub(crate) const WSL_CONSENT_HEADING_KEY: &str = "wsl-consent-heading";
pub(crate) const WSL_CONSENT_SCOPE_KEY: &str = "wsl-consent-scope";
pub(crate) const WSL_CONSENT_CAUSE_KEY: &str = "wsl-consent-cause";
pub(crate) const WSL_CONSENT_REMEDIATION_KEY: &str = "wsl-consent-remediation";
pub(crate) const WSL_CONSENT_RISK_KEY: &str = "wsl-consent-risk";
pub(crate) const WSL_CONSENT_CANCEL_KEY: &str = "wsl-consent-cancel";
pub(crate) const WSL_CONSENT_ALLOW_KEY: &str = "wsl-consent-allow";

pub(crate) const WSL_CONFIRM_KEY: &str = "wsl-confirm";
pub(crate) const WSL_CONFIRM_HEADING_KEY: &str = "wsl-confirm-heading";
pub(crate) const WSL_CONFIRM_BODY_KEY: &str = "wsl-confirm-body";
pub(crate) const WSL_CONFIRM_CANCEL_KEY: &str = "wsl-confirm-cancel";
pub(crate) const WSL_CONFIRM_ACCEPT_KEY: &str = "wsl-confirm-accept";

pub(crate) const WSL_HANDOFF_KEY: &str = "wsl-handoff";
pub(crate) const WSL_HANDOFF_HEADING_KEY: &str = "wsl-handoff-heading";
pub(crate) const WSL_HANDOFF_SUMMARY_KEY: &str = "wsl-handoff-summary";
pub(crate) const WSL_HANDOFF_COMMAND_KEY: &str = "wsl-handoff-command";
pub(crate) const WSL_HANDOFF_COPY_KEY: &str = "wsl-handoff-copy";
pub(crate) const WSL_HANDOFF_PATH_HINT_KEY: &str = "wsl-handoff-path-hint";
pub(crate) const WSL_HANDOFF_PAIR_BACK_WARNING_KEY: &str = "wsl-handoff-pair-back-warning";
pub(crate) const WSL_HANDOFF_SWITCH_OUTLOOK_KEY: &str = "wsl-handoff-switch-outlook";
pub(crate) const WSL_HANDOFF_DONE_KEY: &str = "wsl-handoff-done";

/// Element key for one distro card.
pub(crate) fn distro_row_key(name: &str) -> String {
    format!("wsl-distro-{name}")
}

/// Element key for a distro card's status line.
pub(crate) fn distro_status_key(name: &str) -> String {
    format!("wsl-distro-{name}-status")
}

/// Element key for a distro card's quiet update badge.
pub(crate) fn distro_update_badge_key(name: &str) -> String {
    format!("wsl-distro-{name}-update-badge")
}

/// Element key for a distro card's detail line.
pub(crate) fn distro_detail_key(name: &str) -> String {
    format!("wsl-distro-{name}-detail")
}

/// Element key for a distro card's copyable command box.
pub(crate) fn distro_command_key(name: &str) -> String {
    format!("wsl-distro-{name}-command")
}

/// Element key for a distro card's copy-command button.
pub(crate) fn distro_copy_key(name: &str) -> String {
    format!("wsl-distro-{name}-copy")
}

/// Element key for a distro card's action button.
pub(crate) fn distro_action_key(name: &str, action: WslDistroAction) -> String {
    let slug = match action {
        WslDistroAction::SetUp => "setup",
        WslDistroAction::ToggleOptions => "options",
        WslDistroAction::CancelSetup => "cancel",
        WslDistroAction::SwitchOutlook => "switch-outlook",
        WslDistroAction::Start => "start",
        WslDistroAction::PairBack => "pair-back",
        WslDistroAction::Update => "update",
        WslDistroAction::SetUpAgain => "setup-again",
        WslDistroAction::Remove => "remove",
    };
    format!("wsl-distro-{name}-action-{slug}")
}

/// Identifies a distinct ADR-0096 identity-consent prompt so transitions (such as WSL2 distro -> Windows host)
/// re-focus Cancel and emit a fresh accessible announcement.
#[derive(Clone, Debug, Eq, PartialEq)]
struct ConsentMarker {
    distro: String,
    target: WslIdentityConsentTarget,
    kind: WslIdentityConsentKind,
    tier: SoftwareFallbackTier,
}

impl ConsentMarker {
    fn of(view: &WslIdentityConsentView) -> Self {
        Self {
            distro: view.distro.clone(),
            target: view.target,
            kind: view.kind,
            tier: view.tier,
        }
    }
}

#[derive(Clone, Debug)]
enum WslReturn {
    Surface(KeySurface),
    Settings(String),
    Sidebar,
}

/// Desktop-only transient view state held on [`Window`] beside [`shaman_client_model::wsl::WslFlow`].
#[derive(Clone, Debug)]
pub(crate) struct WslView {
    pub(crate) remote_name_input: TextEdit,
    pub(crate) windows_remote_name_input: TextEdit,
    synced_distro: Option<String>,
    return_to: Option<WslReturn>,
    announced_consent: Option<ConsentMarker>,
    announced_handoff: Option<String>,
}

impl Default for WslView {
    fn default() -> Self {
        Self {
            remote_name_input: TextEdit::new(""),
            windows_remote_name_input: TextEdit::new(""),
            synced_distro: None,
            return_to: None,
            announced_consent: None,
            announced_handoff: None,
        }
    }
}

impl WslView {
    fn reset_inputs(&mut self) {
        self.remote_name_input = TextEdit::new("");
        self.windows_remote_name_input = TextEdit::new("");
        self.synced_distro = None;
    }
}

/// Draws the Windows WSL2 modal dialog and its scrim into `layer` when open.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    if !window.model.wsl().is_open() {
        return;
    }
    let c = &kit.c;
    let flow = window.model.wsl();
    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));

    let consent = flow.active_identity_consent();
    let confirmation = flow.confirmation();
    let handoff = flow.handoff();
    let submodal_open = consent.is_some() || confirmation.is_some();
    let submitting_consent = consent.as_ref().is_some_and(|prompt| prompt.submitting);

    let host = flow.host_reading();
    let wsl_version = match &host {
        WslHostReading::Ready { wsl_version } | WslHostReading::NoDistros { wsl_version, .. } => {
            wsl_version.clone()
        }
        _ => None,
    };

    let mut title_row = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(TITLE)
                .key(WSL_DIALOG_TITLE_KEY)
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .truncate()
                .min_w(0.0),
        );
    if let Some(version) = wsl_version {
        title_row = title_row.child(
            text(format!("WSL {version}"))
                .key(WSL_DIALOG_VERSION_KEY)
                .font(kit.ty.small)
                .color(c.text_faint),
        );
    }

    let mut header = row()
        .key("wsl-dialog-header")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(title_row);

    if !submodal_open && handoff.is_none() && !matches!(host, WslHostReading::Unsupported) {
        let refreshing = flow.is_refreshing() || flow.is_loading();
        let refresh_label = if refreshing {
            "Refreshing…"
        } else {
            "Refresh"
        };
        header = header.child(
            Button::new(refresh_label)
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .disabled(refreshing)
                .on_press(Window::wsl_refresh)
                .build(kit)
                .key(WSL_DIALOG_REFRESH_KEY),
        );
    }

    let close_btn = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close")
        .disabled(submitting_consent)
        .build(kit)
        .key(WSL_DIALOG_CLOSE_KEY)
        .size(22.0, 22.0);
    let close_btn = if submitting_consent {
        close_btn
    } else {
        close_btn
            .help(tooltip_with_chord("Close", &esc_hint))
            .shortcut_hint(esc_hint.clone())
            .on_press(Window::wsl_handle_close_button)
    };
    header = header.child(close_btn);

    let notice_el = flow.notice().map(|notice| notice_banner(notice, kit));

    let body = if let Some(consent) = consent {
        consent_view(&consent, esc_hint, kit)
    } else if let Some(confirmation) = confirmation {
        confirmation_view(&confirmation, esc_hint, kit)
    } else if let Some(handoff) = handoff {
        handoff_view(&handoff, kit)
    } else {
        main_body_view(window, &host, kit)
    };

    let mut panel = col()
        .key(WSL_DIALOG_KEY)
        .role("dialog")
        .label(TITLE)
        .w_full()
        .max_w(DIALOG_WIDTH)
        .max_h(DIALOG_MAX_HEIGHT)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .instant_changes()
        .radius(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header);
    if let Some(notice) = notice_el {
        panel = panel.child(row().w_full().px(16.0).pt(12.0).child(notice));
    }
    panel = panel.child(body);

    let panel = kit.elevate(panel, &kit.elevation.overlay);
    let panel = if submitting_consent || submodal_open {
        panel.modal_trap()
    } else {
        panel
            .modal_tx(true, Window::close_wsl_dialog)
            .modal_click_outside(true)
    };
    let panel = panel.on_key_preview(wsl_key);

    layer.push(
        el().key("wsl-dialog-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("wsl-dialog-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(20.0)
            .center()
            .child(panel),
    );
}

fn notice_banner(notice: &WslNotice, kit: &Kit) -> El {
    let c = &kit.c;
    let (bg, border, fg) = match notice.tone {
        WslNoticeTone::Info => (c.info.bg, c.info.border, c.info.fg),
        WslNoticeTone::Success => (c.success.bg, c.success.border, c.success.fg),
        WslNoticeTone::Warning => (c.warning.bg, c.warning.border, c.warning.fg),
        WslNoticeTone::Error => (c.danger.bg, c.danger.border, c.danger.fg),
    };
    row()
        .key(WSL_DIALOG_NOTICE_KEY)
        .role("status")
        .live_region(LiveRegion::Polite)
        .w_full()
        .px(12.0)
        .py(8.0)
        .radius(kit.radius.md)
        .fill(bg)
        .border(1.0, border)
        .child(
            text(notice.message.clone())
                .font(kit.ty.small)
                .color(fg)
                .wrap()
                .min_w(0.0),
        )
}

fn command_box(
    key: String,
    copy_key: String,
    command: String,
    description: &'static str,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let copy_cmd = command.clone();
    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(
            text(command)
                .font(kit.ty.mono)
                .color(c.text_base)
                .selectable(true)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            Button::new("Copy")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(move |window: &mut Window, tx: &mut Tx| {
                    window.wsl_copy_command(tx, copy_cmd.clone(), description);
                })
                .build(kit)
                .key(copy_key),
        )
}

fn main_body_view(window: &Window, host: &WslHostReading, kit: &Kit) -> El {
    let c = &kit.c;
    match host {
        WslHostReading::Loading => row()
            .key(WSL_HOST_LOADING_KEY)
            .role("status")
            .live_region(LiveRegion::Polite)
            .w_full()
            .px(16.0)
            .py(24.0)
            .gap(10.0)
            .center_y()
            .child(Spinner::new().size(14.0).build(kit))
            .child(
                text("Checking WSL2 distributions…")
                    .font(kit.ty.body)
                    .color(c.text_muted),
            ),
        WslHostReading::Unsupported => col()
            .key(WSL_HOST_UNSUPPORTED_KEY)
            .w_full()
            .padding(16.0)
            .child(
                text("WSL2 management is only available on Windows.")
                    .font(kit.ty.body)
                    .color(c.text_muted)
                    .wrap(),
            ),
        WslHostReading::NotInstalled {
            detail,
            summary,
            command,
        }
        | WslHostReading::LegacyInboxWsl {
            detail,
            summary,
            command,
        } => {
            let mut body = col()
                .key(WSL_HOST_GUIDANCE_KEY)
                .w_full()
                .padding(16.0)
                .gap(12.0)
                .child(
                    text((*summary).to_owned())
                        .key(WSL_HOST_SUMMARY_KEY)
                        .font(kit.ty.body)
                        .color(c.text_base)
                        .wrap(),
                );
            if !detail.trim().is_empty() {
                body = body.child(
                    text(detail.clone())
                        .key(WSL_HOST_DETAIL_KEY)
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                );
            }
            body.child(command_box(
                WSL_HOST_COMMAND_KEY.to_owned(),
                WSL_HOST_COPY_KEY.to_owned(),
                (*command).to_owned(),
                command,
                kit,
            ))
        }
        WslHostReading::NoDistros {
            summary, command, ..
        } => col()
            .key(WSL_HOST_GUIDANCE_KEY)
            .w_full()
            .padding(16.0)
            .gap(12.0)
            .child(
                text((*summary).to_owned())
                    .key(WSL_HOST_SUMMARY_KEY)
                    .font(kit.ty.body)
                    .color(c.text_base)
                    .wrap(),
            )
            .child(command_box(
                WSL_HOST_COMMAND_KEY.to_owned(),
                WSL_HOST_COPY_KEY.to_owned(),
                (*command).to_owned(),
                command,
                kit,
            )),
        WslHostReading::Ready { .. } => {
            let distros = window.model.wsl().distros();
            if distros.is_empty() {
                return col()
                    .key(WSL_HOST_GUIDANCE_KEY)
                    .w_full()
                    .padding(16.0)
                    .child(
                        text("No WSL distributions were found.")
                            .font(kit.ty.body)
                            .color(c.text_muted),
                    );
            }
            let selected = window.model.wsl().selected_distro_name();
            let mut list = col().w_full().padding(14.0).gap(8.0);
            for distro in &distros {
                let is_selected = selected == Some(distro.name.as_str());
                list = list.child(distro_card(window, distro, is_selected, kit));
            }
            col()
                .key(WSL_DISTRO_LIST_KEY)
                .w_full()
                .shrink()
                .min_h(0.0)
                .instant_changes()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list)
        }
    }
}

fn distro_card(window: &Window, distro: &WslDistroReading, selected: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let raw_distro = window
        .model
        .wsl()
        .snapshot()
        .and_then(|snap| snap.distro(&distro.name));
    let download_progress = raw_distro.and_then(|entry| match &entry.state {
        WslDistroState::SettingUp {
            phase:
                WslSetupPhase::InstallingBinary {
                    bytes_downloaded: Some(done),
                    total_bytes: Some(total),
                    ..
                },
        } if *total > 0 => Some(((*done as u128 * 100) / (*total as u128)).min(100) as f32),
        _ => None,
    });

    let status_color = distro
        .status_tone
        .map(|tone| theme::role(kit, tone))
        .unwrap_or(c.text_muted);

    let mut head_left = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .wrap()
        .child(
            text(distro.name.clone())
                .key(format!("wsl-distro-{}-name", distro.name))
                .font(kit.ty.ui_medium)
                .color(if distro.disabled {
                    c.text_muted
                } else {
                    c.text_base
                }),
        )
        .child(pill(
            format!("WSL{}", distro.wsl_version),
            c.layer_02,
            c.border_base,
            c.text_faint,
            kit,
        ));

    if distro.is_default {
        head_left = head_left.child(pill(
            "default",
            c.layer_02,
            c.border_base,
            c.text_muted,
            kit,
        ));
    }

    if let Some(remote) = &distro.remote_name
        && remote != &distro.name
    {
        head_left = head_left.child(
            text(format!("remote: {remote}"))
                .font(kit.ty.small)
                .color(c.text_muted),
        );
    }

    if let Some(badge) = &distro.update_badge {
        head_left = head_left.child(
            pill(badge.clone(), c.info.bg, c.info.border, c.info.fg, kit)
                .key(distro_update_badge_key(&distro.name)),
        );
    }

    let mut status_row = row()
        .key(distro_status_key(&distro.name))
        .gap(6.0)
        .center_y();
    if distro.busy {
        status_row = status_row.child(Spinner::new().size(12.0).build(kit));
    }
    status_row = status_row.child(
        text(distro.status_label.clone())
            .font(kit.ty.small_medium)
            .color(status_color),
    );

    let header = row()
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .center_y()
        .child(head_left)
        .child(status_row);

    let mut card = col()
        .w_full()
        .padding(12.0)
        .gap(6.0)
        .radius(kit.radius.lg)
        .fill(if distro.disabled {
            c.layer_01
        } else {
            c.bg_base
        })
        .border(
            1.0,
            if selected && !distro.disabled {
                c.border_strong
            } else {
                c.border_base
            },
        )
        .child(header);

    if let Some(pct) = download_progress {
        card = card.child(progress_bar(pct, kit));
    }

    if let Some(detail) = &distro.detail {
        card = card.child(
            text(detail.clone())
                .key(distro_detail_key(&distro.name))
                .font(kit.ty.small)
                .color(if distro.disabled {
                    c.text_faint
                } else {
                    c.text_muted
                })
                .wrap()
                .min_w(0.0),
        );
    }

    if let Some(cmd) = &distro.copyable_command {
        card = card.child(command_box(
            distro_command_key(&distro.name),
            distro_copy_key(&distro.name),
            cmd.clone(),
            "WSL command",
            kit,
        ));
    }

    if !distro.actions.is_empty() {
        let mut actions_row = row().w_full().gap(8.0).center_y().wrap();
        for &action in &distro.actions {
            let distro_name = distro.name.clone();
            let variant = match action {
                WslDistroAction::SetUp
                | WslDistroAction::SwitchOutlook
                | WslDistroAction::Start
                | WslDistroAction::SetUpAgain => ButtonVariant::Contrast,
                WslDistroAction::Remove => ButtonVariant::Danger,
                WslDistroAction::ToggleOptions => ButtonVariant::Ghost,
                WslDistroAction::CancelSetup
                | WslDistroAction::PairBack
                | WslDistroAction::Update => ButtonVariant::Outline,
            };
            let label = if action == WslDistroAction::ToggleOptions
                && selected
                && window.model.wsl().options().expanded
            {
                "Hide options"
            } else {
                action.label()
            };
            actions_row = actions_row.child(
                Button::new(label)
                    .variant(variant)
                    .control_size(ControlSize::Small)
                    .on_press(move |window: &mut Window, tx: &mut Tx| {
                        window.wsl_run_distro_action(&distro_name, action, tx);
                    })
                    .build(kit)
                    .key(distro_action_key(&distro.name, action)),
            );
        }
        card = card.child(actions_row);
    }

    if selected
        && window.model.wsl().options().expanded
        && distro.actions.contains(&WslDistroAction::ToggleOptions)
    {
        card = card.child(options_panel(window, &distro.name, kit));
    }

    let select_name = distro.name.clone();
    let card = card.key(distro_row_key(&distro.name));
    if distro.disabled {
        card.opacity(0.75)
    } else {
        card.on_press(move |window: &mut Window| {
            window.wsl_select_distro(&select_name);
        })
    }
}

fn options_panel(window: &Window, distro_name: &str, kit: &Kit) -> El {
    let c = &kit.c;
    let options = window.model.wsl().options();
    let pair_back = options.pair_back;

    let remote_field = col()
        .w_full()
        .gap(4.0)
        .child(
            text("Remote name on Windows")
                .font(kit.ty.small_medium)
                .color(c.text_muted),
        )
        .child(
            TextInput::new(&window.wsl.remote_name_input)
                .label("Remote name on Windows")
                .placeholder(distro_name.to_owned())
                .width(None)
                .on_edit(|window: &mut Window| &mut window.wsl.remote_name_input)
                .on_change(|window: &mut Window, _| {
                    let value = window.wsl.remote_name_input.text.clone();
                    window.model.wsl_mut().options_mut().set_remote_name(value);
                })
                .build(kit)
                .key(WSL_OPTION_REMOTE_NAME_KEY),
        );

    let pair_back_row = row()
        .key(WSL_OPTION_PAIR_BACK_KEY)
        .role("checkbox")
        .label("Pair back to this Windows server")
        .checked(pair_back)
        .w_full()
        .py(4.0)
        .gap(10.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .on_press(|window: &mut Window| {
            window.model.wsl_mut().options_mut().toggle_pair_back();
        })
        .child(Switch::new(pair_back).build(kit).inert())
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text("Pair back to this Windows server")
                        .font(kit.ty.small_medium)
                        .color(c.text_base),
                )
                .child(
                    text("Lets WSL2 sessions and brokered subagents reach Windows workspaces.")
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                ),
        );

    let mut panel = col()
        .key(WSL_OPTIONS_PANEL_KEY)
        .w_full()
        .mt(4.0)
        .padding(12.0)
        .gap(10.0)
        .radius(kit.radius.md)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(remote_field)
        .child(pair_back_row);

    if pair_back {
        panel = panel.child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Windows remote name inside WSL2")
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                )
                .child(
                    TextInput::new(&window.wsl.windows_remote_name_input)
                        .label("Windows remote name inside WSL2")
                        .placeholder(DEFAULT_WINDOWS_REMOTE_NAME)
                        .width(None)
                        .on_edit(|window: &mut Window| &mut window.wsl.windows_remote_name_input)
                        .on_change(|window: &mut Window, _| {
                            let value = window.wsl.windows_remote_name_input.text.clone();
                            window
                                .model
                                .wsl_mut()
                                .options_mut()
                                .set_windows_remote_name(value);
                        })
                        .build(kit)
                        .key(WSL_OPTION_WINDOWS_REMOTE_NAME_KEY),
                ),
        );
    }

    panel
}

fn consent_view(consent: &WslIdentityConsentView, esc_hint: String, kit: &Kit) -> El {
    let c = &kit.c;
    let target_badge = match consent.target {
        WslIdentityConsentTarget::WslDistro => format!("WSL2 distro · {}", consent.distro),
        WslIdentityConsentTarget::WindowsHost => "This Windows server".to_owned(),
    };

    let mut body = col()
        .w_full()
        .px(16.0)
        .py(14.0)
        .gap(10.0)
        .child(
            row().child(
                pill(
                    target_badge,
                    c.warning.bg,
                    c.warning.border,
                    c.warning.fg,
                    kit,
                )
                .key(WSL_CONSENT_TARGET_KEY),
            ),
        )
        .child(
            text(consent.heading.clone())
                .key(WSL_CONSENT_HEADING_KEY)
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(kit.ty.body_medium)
                .color(c.text_base)
                .wrap(),
        )
        .child(
            text(consent.scope_note.clone())
                .key(WSL_CONSENT_SCOPE_KEY)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
        .child(
            text(consent.cause.clone())
                .key(WSL_CONSENT_CAUSE_KEY)
                .font(kit.ty.small)
                .color(c.text_base)
                .wrap(),
        );

    if let Some(remediation) = &consent.remediation {
        body = body.child(
            text(remediation.clone())
                .key(WSL_CONSENT_REMEDIATION_KEY)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }

    body = body.child(
        col()
            .key(WSL_CONSENT_RISK_KEY)
            .w_full()
            .px(12.0)
            .py(10.0)
            .radius(kit.radius.md)
            .fill(c.warning.bg)
            .border(1.0, c.warning.border)
            .child(
                text(consent.risk)
                    .font(kit.ty.small)
                    .color(c.warning.fg)
                    .wrap(),
            ),
    );

    let cancel_btn = Button::new(consent.cancel_label)
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Regular)
        .disabled(consent.submitting)
        .label_with(button_label_with_key(consent.cancel_label, esc_hint))
        .on_press(Window::wsl_consent_cancel)
        .build(kit)
        .key(WSL_CONSENT_CANCEL_KEY)
        .autofocus()
        .press_on_return();

    let allow_btn = if consent.submitting {
        crate::controls::busy_button("Applying…", ControlSize::Regular, kit)
            .key(WSL_CONSENT_ALLOW_KEY)
    } else {
        Button::new(consent.allow_label)
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Regular)
            .on_press(Window::wsl_consent_approve)
            .build(kit)
            .key(WSL_CONSENT_ALLOW_KEY)
            .press_on_return()
    };

    let footer = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(el().grow(1.0))
        .child(cancel_btn)
        .child(allow_btn);

    col()
        .key(WSL_CONSENT_KEY)
        .w_full()
        .child(body)
        .child(footer)
}

fn confirmation_view(confirm: &WslConfirmationView, esc_hint: String, kit: &Kit) -> El {
    let c = &kit.c;
    let danger = matches!(
        confirm.kind,
        WslConfirmationKind::Remove { .. }
            | WslConfirmationKind::Update {
                active_sessions: 1..,
                ..
            }
    );

    let body = col()
        .w_full()
        .px(16.0)
        .py(14.0)
        .gap(10.0)
        .child(
            text(confirm.heading.clone())
                .key(WSL_CONFIRM_HEADING_KEY)
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(kit.ty.body_medium)
                .color(c.text_base)
                .wrap(),
        )
        .child(
            text(confirm.body.clone())
                .key(WSL_CONFIRM_BODY_KEY)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );

    let cancel_btn = Button::new(confirm.cancel_label)
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Regular)
        .label_with(button_label_with_key(confirm.cancel_label, esc_hint))
        .on_press(Window::wsl_confirmation_cancel)
        .build(kit)
        .key(WSL_CONFIRM_CANCEL_KEY)
        .autofocus()
        .press_on_return();

    let accept_btn = Button::new(confirm.confirm_label)
        .variant(if danger {
            ButtonVariant::Danger
        } else {
            ButtonVariant::Contrast
        })
        .control_size(ControlSize::Regular)
        .on_press(Window::wsl_confirmation_accept)
        .build(kit)
        .key(WSL_CONFIRM_ACCEPT_KEY)
        .press_on_return();

    let footer = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(el().grow(1.0))
        .child(cancel_btn)
        .child(accept_btn);

    col()
        .key(WSL_CONFIRM_KEY)
        .w_full()
        .child(body)
        .child(footer)
}

fn handoff_view(handoff: &WslHandoffReading, kit: &Kit) -> El {
    let c = &kit.c;
    let badge_text = if handoff.ready { "Ready" } else { "Paired" };
    let (badge_bg, badge_border, badge_fg) = if handoff.ready {
        (c.success.bg, c.success.border, c.success.fg)
    } else {
        (c.info.bg, c.info.border, c.info.fg)
    };

    let mut body = col()
        .w_full()
        .px(16.0)
        .py(14.0)
        .gap(12.0)
        .child(row().child(pill(badge_text, badge_bg, badge_border, badge_fg, kit)))
        .child(
            text(handoff.heading.clone())
                .key(WSL_HANDOFF_HEADING_KEY)
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(kit.ty.body_medium)
                .color(c.text_base)
                .wrap(),
        )
        .child(
            text(handoff.summary.clone())
                .key(WSL_HANDOFF_SUMMARY_KEY)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );

    if handoff.show_command {
        body = body.child(command_box(
            WSL_HANDOFF_COMMAND_KEY.to_owned(),
            WSL_HANDOFF_COPY_KEY.to_owned(),
            handoff.wsl_command.clone(),
            "WSL command",
            kit,
        ));
    }

    if let Some(hint) = &handoff.path_hint {
        body = body.child(
            text(hint.clone())
                .key(WSL_HANDOFF_PATH_HINT_KEY)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }

    if let Some(warning) = &handoff.pair_back_warning {
        body = body.child(
            row()
                .key(WSL_HANDOFF_PAIR_BACK_WARNING_KEY)
                .w_full()
                .px(12.0)
                .py(8.0)
                .radius(kit.radius.md)
                .fill(c.warning.bg)
                .border(1.0, c.warning.border)
                .child(
                    text(warning.clone())
                        .font(kit.ty.small)
                        .color(c.warning.fg)
                        .wrap(),
                ),
        );
    }

    let remote_name = handoff.remote_name.clone();
    let switch_label = handoff.switch_outlook_label.clone();

    let mut footer = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(el().grow(1.0));

    if handoff.actions.contains(&WslHandoffAction::Done) {
        footer = footer.child(
            Button::new("Done")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .on_press(Window::wsl_dismiss_handoff)
                .build(kit)
                .key(WSL_HANDOFF_DONE_KEY),
        );
    }

    if handoff.actions.contains(&WslHandoffAction::SwitchOutlook) {
        footer = footer.child(
            Button::new(switch_label)
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Regular)
                .on_press(move |window: &mut Window, tx: &mut Tx| {
                    window.wsl_switch_outlook(remote_name.clone(), tx);
                })
                .build(kit)
                .key(WSL_HANDOFF_SWITCH_OUTLOOK_KEY)
                .autofocus()
                .press_on_return(),
        );
    }

    col()
        .key(WSL_HANDOFF_KEY)
        .w_full()
        .child(body)
        .child(footer)
}

fn pill(
    label: impl Into<String>,
    bg: rune::Color,
    border: rune::Color,
    fg: rune::Color,
    kit: &Kit,
) -> El {
    row()
        .px(6.0)
        .py(2.0)
        .radius(kit.radius.sm)
        .fill(bg)
        .border(1.0, border)
        .center_y()
        .child(text(label.into()).font(kit.ty.small_medium).color(fg))
}

fn progress_bar(percent: f32, kit: &Kit) -> El {
    let pct = percent.clamp(0.0, 100.0);
    let fill = el()
        .h(4.0)
        .radius(2.0)
        .fill(kit.c.info.icon)
        .grow(pct.max(0.01));
    let rest = el().h(4.0).grow((100.0 - pct).max(0.0));
    row()
        .w_full()
        .h(4.0)
        .radius(2.0)
        .fill(kit.c.border_base)
        .child(fill)
        .child(rest)
}

/// Keys while the WSL modal dialog stands open: `Escape` cancels the innermost modal (consent -> confirmation ->
/// handoff -> expanded options -> dialog). `Return` and `Tab` are handled by Rune on the focused control (with Cancel
/// autofocused on every guarded consent and confirmation).
fn wsl_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        if !tx.key_repeat() {
            window.wsl_escape(tx);
        }
        return true;
    }
    false
}

impl Window {
    /// Drains queued WSL2 administration asks from [`shaman_client_model::wsl::WslFlow`] when attached to a run.
    pub(crate) fn wsl_asks(&mut self) -> Vec<Ask> {
        if self.replier.is_none() || self.platform != Platform::Windows {
            return Vec::new();
        }
        self.model
            .wsl_mut()
            .take_asks()
            .into_iter()
            .map(|ask| Ask::Runtime(RuntimeRequest::Wsl(ask)))
            .collect()
    }

    /// Opens the WSL2 modal dialog (Windows only; no-op on macOS and Linux).
    pub(crate) fn open_wsl_dialog(&mut self, tx: &mut Tx) -> bool {
        let opener = self.settings.is_open().then(|| {
            tx.focused()
                .filter(|_| tx.focus_within(crate::settings::SETTINGS_SHEET_KEY))
                .map(str::to_owned)
                .unwrap_or_else(|| crate::settings::nav_key(self.settings.group))
        });
        self.open_wsl_from(opener, tx)
    }

    // Capture the settings control before a discard confirmation takes focus.
    pub(crate) fn open_wsl_from(&mut self, opener: Option<String>, tx: &mut Tx) -> bool {
        if self.platform != Platform::Windows
            || !matches!(self.server, ServerStanding::Attached)
            || self.reconnect_overlay_open()
            || self.applying_overlay_open()
            || self.restart_dialog_open()
        {
            return false;
        }
        if self.guard_access_switch(
            crate::settings::switch::Destination::Wsl(opener.clone()),
            tx,
        ) {
            return true;
        }
        let sidebar = self.sidebar.choosing_scope;
        let previous = self.leave_look_into();
        self.sidebar.menu = None;
        self.sidebar.unreachable_menu = None;
        if self.model.command_palette().is_open() {
            self.close_palette_quietly();
        }
        // Keep settings beneath this modal to preserve selection, scroll and opener.
        let picker_asks = self.close_all_pickers();
        self.wsl.return_to = Some(if let Some(key) = opener {
            WslReturn::Settings(key)
        } else if sidebar && previous.is_none() {
            WslReturn::Sidebar
        } else {
            WslReturn::Surface(previous.unwrap_or_else(|| self.model.key_surface()))
        });
        self.composer.focused = false;
        self.sidebar.search.focused = false;
        self.aside_focused = false;
        self.queue.focused = false;
        self.wsl.announced_consent = None;
        self.wsl.announced_handoff = None;
        self.model.wsl_mut().open();
        self.sync_wsl_option_inputs();
        self.sync_wsl_after_update(tx);
        self.reply(picker_asks);
        true
    }

    /// Closes the WSL2 modal dialog without restoring focus (used when another transition or run-end takes over).
    pub(crate) fn close_wsl_quietly(&mut self) {
        self.model.wsl_mut().close();
        self.wsl.return_to = None;
        self.wsl.announced_consent = None;
        self.wsl.announced_handoff = None;
        self.wsl.reset_inputs();
    }

    /// Closes the WSL2 modal dialog and restores keyboard focus to the surface that opened it.
    pub(crate) fn close_wsl_dialog(&mut self, tx: &mut Tx) {
        if !self.model.wsl().is_open() {
            return;
        }
        let return_to = self.wsl.return_to.take();
        self.close_wsl_quietly();
        self.synced_surface = None;
        match return_to {
            Some(WslReturn::Settings(key)) if self.settings.is_open() => {
                if key == crate::settings::WSL_KEY {
                    tx.scroll_into_view_in(
                        crate::settings::SETTINGS_LIST_KEY,
                        crate::settings::WSL_KEY,
                    );
                }
                tx.focus_when_shown(key, true);
            }
            _ if self.overlay_open() => {}
            Some(WslReturn::Sidebar)
                if self.panes.sidebar.is_open() || self.panes.sidebar.is_peeking() =>
            {
                self.synced_surface = Some(self.model.key_surface());
                tx.focus_when_shown("sidebar-scope", true);
            }
            Some(WslReturn::Surface(target)) => self.restore_focus_to(target, tx),
            _ => self.restore_focus_to(self.model.key_surface(), tx),
        }
    }

    /// Handles the dialog header's close button: cancels a guarded confirmation/consent if open, otherwise closes the
    /// dialog.
    fn wsl_handle_close_button(&mut self, tx: &mut Tx) {
        if self.model.wsl().active_identity_consent().is_some() {
            self.wsl_consent_cancel(tx);
        } else if self.model.wsl().confirmation().is_some() {
            self.wsl_confirmation_cancel(tx);
        } else {
            self.close_wsl_dialog(tx);
        }
    }

    /// Handles `Escape` inside the WSL modal dialog, stepping out one layer at a time.
    fn wsl_escape(&mut self, tx: &mut Tx) {
        if self.model.wsl().active_identity_consent().is_some() {
            self.wsl_consent_cancel(tx);
        } else if self.model.wsl().confirmation().is_some() {
            self.wsl_confirmation_cancel(tx);
        } else if self.model.wsl().handoff().is_some() {
            self.wsl_dismiss_handoff();
        } else if self.model.wsl().options().expanded {
            self.model.wsl_mut().options_mut().collapse();
        } else {
            self.close_wsl_dialog(tx);
        }
    }

    /// Requests a fresh non-waking WSL discovery snapshot.
    pub(crate) fn wsl_refresh(&mut self) {
        self.model.wsl_mut().refresh();
        self.reply(Vec::new());
    }

    /// Selects `distro` in the WSL flow and synchronizes option text inputs.
    pub(crate) fn wsl_select_distro(&mut self, distro: &str) {
        if self.model.wsl_mut().select_distro(distro) {
            self.sync_wsl_option_inputs();
        }
    }

    /// Executes a per-distro action button from a distro card.
    pub(crate) fn wsl_run_distro_action(
        &mut self,
        distro: &str,
        action: WslDistroAction,
        tx: &mut Tx,
    ) {
        let selected_changed = self.model.wsl_mut().select_distro(distro);
        if selected_changed && self.wsl.synced_distro.as_deref() != Some(distro) {
            self.sync_wsl_option_inputs();
        }
        match action {
            WslDistroAction::SetUp => {
                if self.model.wsl_mut().start_setup(distro) {
                    self.sync_wsl_option_inputs();
                    self.reply(Vec::new());
                }
            }
            WslDistroAction::ToggleOptions => {
                if self.model.wsl_mut().toggle_options() {
                    self.sync_wsl_option_inputs();
                }
            }
            WslDistroAction::CancelSetup => {
                if self.model.wsl_mut().cancel_setup(distro) {
                    self.reply(Vec::new());
                }
            }
            WslDistroAction::SwitchOutlook => {
                if let Some(remote_name) = self
                    .model
                    .wsl()
                    .snapshot()
                    .and_then(|snap| snap.distro(distro))
                    .and_then(|entry| entry.remote_name.clone())
                {
                    self.wsl_switch_outlook(remote_name, tx);
                }
            }
            WslDistroAction::Start => {
                if self.model.wsl_mut().start_distro(distro) {
                    self.reply(Vec::new());
                }
            }
            WslDistroAction::PairBack => {
                if self.model.wsl_mut().pair_back(distro, None) {
                    self.reply(Vec::new());
                }
            }
            WslDistroAction::Update => {
                let active_sessions = self
                    .model
                    .wsl()
                    .snapshot()
                    .and_then(|snap| snap.distro(distro))
                    .and_then(|entry| entry.remote_name.as_deref())
                    .map(|remote| {
                        self.model
                            .working_sessions_on(&Outlook::Remote(remote.to_owned()))
                    })
                    .unwrap_or(0);
                if self.model.wsl_mut().request_update(distro, active_sessions) {
                    self.focus_and_announce_wsl_confirmation(tx);
                    self.reply(Vec::new());
                }
            }
            WslDistroAction::SetUpAgain => {
                if self.model.wsl_mut().request_set_up_again(distro) {
                    self.focus_and_announce_wsl_confirmation(tx);
                    self.reply(Vec::new());
                }
            }
            WslDistroAction::Remove => {
                if self.model.wsl_mut().request_remove(distro) {
                    self.focus_and_announce_wsl_confirmation(tx);
                    self.reply(Vec::new());
                }
            }
        }
    }

    /// Places keyboard focus on the confirmation's Cancel button and announces the dialog politely.
    fn focus_and_announce_wsl_confirmation(&self, tx: &mut Tx) {
        if let Some(confirm) = self.model.wsl().confirmation() {
            tx.focus_when_shown(WSL_CONFIRM_CANCEL_KEY, false);
            tx.announce(
                format!("{}. Focus is on Cancel.", confirm.heading),
                LiveRegion::Polite,
            );
        }
    }

    /// Cancels the active ADR-0096 identity-consent prompt (`allow_tier: None`).
    pub(crate) fn wsl_consent_cancel(&mut self, tx: &mut Tx) {
        if self.model.wsl_mut().consent_cancel() {
            tx.announce("Cancelled identity key consent.", LiveRegion::Polite);
            self.reply(Vec::new());
        }
    }

    /// Approves the active ADR-0096 identity-consent prompt (`allow_tier: Some(tier)`).
    pub(crate) fn wsl_consent_approve(&mut self, tx: &mut Tx) {
        if self.model.wsl_mut().consent_approve() {
            tx.announce("Approved identity key fallback.", LiveRegion::Polite);
            self.reply(Vec::new());
        }
    }

    /// Cancels the active guarded confirmation without mutating anything.
    pub(crate) fn wsl_confirmation_cancel(&mut self, tx: &mut Tx) {
        if self.model.wsl_mut().confirmation_cancel() {
            tx.announce("Cancelled.", LiveRegion::Polite);
        }
    }

    /// Confirms and dispatches the active guarded confirmation (`Remove`, `Update`, or `Set up again`).
    pub(crate) fn wsl_confirmation_accept(&mut self) {
        if self.model.wsl_mut().confirmation_accept() {
            self.reply(Vec::new());
        }
    }

    /// Dismisses the post-setup handoff screen (`Done`).
    pub(crate) fn wsl_dismiss_handoff(&mut self) {
        self.model.wsl_mut().dismiss_handoff();
        self.wsl.announced_handoff = None;
    }

    /// Switches Outlook to the paired WSL2 Remote and closes the WSL modal dialog.
    pub(crate) fn wsl_switch_outlook(&mut self, remote_name: String, tx: &mut Tx) {
        self.model.wsl_mut().dismiss_handoff();
        self.close_wsl_quietly();
        if self.settings.is_open() {
            self.close_settings(tx);
        }
        self.turn_outlook(Outlook::Remote(remote_name));
        self.synced_surface = None;
        if !self.overlay_open() {
            self.focus_main_foot(tx);
        }
    }

    /// Copies a WSL command via [`crate::os::Clipboard`], notes it in the inline banner, and announces politely.
    pub(crate) fn wsl_copy_command(&mut self, tx: &mut Tx, command: String, description: &str) {
        self.services.clipboard.copy(tx, command);
        self.model.wsl_mut().note_copied(description);
        tx.announce(
            format!("Copied {description} to clipboard."),
            LiveRegion::Polite,
        );
    }

    /// Synchronizes desktop option text fields with [`shaman_client_model::wsl::WslFlow::options`].
    pub(crate) fn sync_wsl_option_inputs(&mut self) {
        let selected = self.model.wsl().selected_distro_name().map(str::to_owned);
        let options = self.model.wsl().options();
        if self.wsl.synced_distro != selected
            || self.wsl.remote_name_input.text != options.remote_name
        {
            self.wsl.remote_name_input = TextEdit::new(&options.remote_name);
        }
        if self.wsl.synced_distro != selected
            || self.wsl.windows_remote_name_input.text != options.windows_remote_name
        {
            self.wsl.windows_remote_name_input = TextEdit::new(&options.windows_remote_name);
        }
        self.wsl.synced_distro = selected;
    }

    /// Synchronizes focus and polite live announcements after a live `WslSnapshot` or `WslAnswer` lands.
    pub(crate) fn sync_wsl_after_update(&mut self, tx: &mut Tx) {
        if !self.model.wsl().is_open() {
            self.wsl.announced_consent = None;
            self.wsl.announced_handoff = None;
            return;
        }
        self.sync_wsl_option_inputs();
        if let Some(consent) = self.model.wsl().active_identity_consent() {
            let marker = ConsentMarker::of(&consent);
            if self.wsl.announced_consent.as_ref() != Some(&marker) {
                self.wsl.announced_consent = Some(marker);
                tx.focus_when_shown(WSL_CONSENT_CANCEL_KEY, false);
                tx.announce(
                    format!("{}. Focus is on Cancel.", consent.heading),
                    LiveRegion::Polite,
                );
            }
        } else {
            self.wsl.announced_consent = None;
        }
        if let Some(handoff) = self.model.wsl().handoff() {
            if self.wsl.announced_handoff.as_deref() != Some(handoff.distro.as_str()) {
                self.wsl.announced_handoff = Some(handoff.distro.clone());
                tx.announce(
                    format!("{}. {}", handoff.heading, handoff.summary),
                    LiveRegion::Polite,
                );
            }
        } else {
            self.wsl.announced_handoff = None;
        }
    }
}
