//! PROTOTYPE (throwaway): Three variants of desktop update surfacing, release-notes review,
//! apply confirmation, progress/error/manual states, and Settings integration, switchable via
//! `--scene prototype-update*` and the floating bottom bar, mounted inside the real attached
//! Shaman desktop window.
//!
//! Settling ticket: jake-tucker/shaman#955 ("Prototype desktop app update surfacing and apply flow").
//! Grounded in settled decisions from #952, #953, and #954.
//!
//! No persistence, no production wiring, no raw colours (`kit.c.*` and `theme::role` only).

use std::time::Duration;

use rune::{El, Icon, Key as RuneKey, KeyEvent, Mods, Tx};
use rune_kit::Kit;
use shaman_protocol::Outlook;

use crate::theme;
use crate::window::Window;

pub(crate) mod shared;
pub(crate) mod switcher;
pub(crate) mod variant_a;
pub(crate) mod variant_b;
pub(crate) mod variant_c;

/// 1pt-stroke upward arrow inside a circle, matching Rune's shell icons.
pub(crate) static UPDATE_ICON: Icon = Icon {
    name: "proto-update-arrow",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6" stroke="currentColor" stroke-width="1.15" fill="none"/><path d="M8 10.75V5.25M5.5 7.5 8 5l2.5 2.5" stroke="currentColor" stroke-width="1.15" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// 1pt-stroke shield with check mark for Ed25519 / Apple Developer ID verification.
pub(crate) static SHIELD_CHECK_ICON: Icon = Icon {
    name: "proto-shield-check",
    view: 16.0,
    body: r#"<path d="M8 2.2 13 4.2v3.6c0 3-2.1 5.1-5 6-2.9-.9-5-3-5-6V4.2L8 2.2Z" stroke="currentColor" stroke-width="1.1" stroke-linejoin="round" fill="none"/><path d="M5.75 8.1 7.3 9.65 10.4 6.55" stroke="currentColor" stroke-width="1.15" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// 1pt-stroke refresh arrows for manual update checks.
pub(crate) static REFRESH_ICON: Icon = Icon {
    name: "proto-refresh",
    view: 16.0,
    body: r#"<path d="M12.75 6.5A5 5 0 0 0 3.9 4.9M3.25 9.5a5 5 0 0 0 8.85 1.6" stroke="currentColor" stroke-width="1.15" stroke-linecap="round" fill="none"/><path d="M12.9 3.5v3.1H9.8M3.1 12.5V9.4h3.1" stroke="currentColor" stroke-width="1.15" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// 1pt-stroke external link arrow.
pub(crate) static EXTERNAL_ICON: Icon = Icon {
    name: "proto-external",
    view: 16.0,
    body: r#"<path d="M9.5 3.25h3.25V6.5M12.5 3.5 7.5 8.5M11.75 9.25v2.5a1 1 0 0 1-1 1h-6.5a1 1 0 0 1-1-1v-6.5a1 1 0 0 1 1-1h2.5" stroke="currentColor" stroke-width="1.1" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// 1pt-stroke copy-to-clipboard icon.
pub(crate) static COPY_ICON: Icon = Icon {
    name: "proto-copy",
    view: 16.0,
    body: r#"<rect x="5.5" y="5.5" width="7.5" height="7.5" rx="1.25" stroke="currentColor" stroke-width="1.1" fill="none"/><path d="M3.75 10.5H3.5a1 1 0 0 1-1-1V3.5a1 1 0 0 1 1-1h6a1 1 0 0 1 1 1v.25" stroke="currentColor" stroke-width="1.1" stroke-linecap="round" fill="none"/>"#,
};

/// The three structurally distinct UI variants being evaluated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrototypeVariant {
    /// Notice strip under the band + unified centered release & confirmation modal + General settings group.
    A,
    /// Sidebar footer card (collapses to gear badge dot) + wide two-column Split Sheet + top General summary card.
    B,
    /// Quiet Band pill + scrim-free anchored popover + dedicated Restart-style confirmation modal + dedicated Settings tab.
    C,
}

impl PrototypeVariant {
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
        }
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::A => "Notice + Dialog",
            Self::B => "Sidebar + Split",
            Self::C => "Band + Popover",
        }
    }

    pub(crate) const fn next(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::C,
            Self::C => Self::A,
        }
    }

    pub(crate) const fn prev(self) -> Self {
        match self {
            Self::A => Self::C,
            Self::B => Self::A,
            Self::C => Self::B,
        }
    }
}

/// Settled `updates.mode` Setting choices from #953.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateMode {
    Auto,
    CheckOnly,
    Off,
}

impl UpdateMode {
    pub(crate) const ALL: [Self; 3] = [Self::Auto, Self::CheckOnly, Self::Off];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::CheckOnly => "Check only",
            Self::Off => "Off",
        }
    }

    pub(crate) const fn summary(self) -> &'static str {
        match self {
            Self::Auto => "Download & stage automatically",
            Self::CheckOnly => "Check & notify only",
            Self::Off => "Manual checks only",
        }
    }

    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Auto => 0,
            Self::CheckOnly => 1,
            Self::Off => 2,
        }
    }
}

/// Why an available release requires manual upgrade (per #952 / #953).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ManualReason {
    Homebrew,
    NotWritable,
    UpdaterTooOld,
}

impl ManualReason {
    pub(crate) const fn next(self) -> Self {
        match self {
            Self::Homebrew => Self::NotWritable,
            Self::NotWritable => Self::UpdaterTooOld,
            Self::UpdaterTooOld => Self::Homebrew,
        }
    }

    pub(crate) const fn short_label(self) -> &'static str {
        match self {
            Self::Homebrew => "Homebrew",
            Self::NotWritable => "Not writable",
            Self::UpdaterTooOld => "Too old",
        }
    }

    pub(crate) const fn badge_text(self) -> &'static str {
        match self {
            Self::Homebrew => "Managed by Homebrew",
            Self::NotWritable => "Install path not writable",
            Self::UpdaterTooOld => "Manual upgrade required",
        }
    }

    pub(crate) const fn explanation(self) -> &'static str {
        match self {
            Self::Homebrew => {
                "Shaman is installed via Homebrew. Update it with Homebrew so your package database stays in sync."
            }
            Self::NotWritable => {
                "Shaman doesn't have write permission to /Applications/Shaman.app. Shaman won't prompt for administrator elevation — run the installer or replace the app manually."
            }
            Self::UpdaterTooOld => {
                "Shaman 0.6.0 requires updater 0.5.5 or newer (this install is 0.5.3). Re-run the install script or download the latest release directly."
            }
        }
    }

    pub(crate) const fn command(self) -> &'static str {
        match self {
            Self::Homebrew => "brew upgrade --cask shaman",
            Self::NotWritable => "curl -fsSL https://shaman.ai/install.sh | sh",
            Self::UpdaterTooOld => "curl -fsSL https://shaman.ai/install.sh | sh",
        }
    }
}

/// Simulated live step of the apply/restart sequence from #954.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApplyStep {
    StoppingServer,
    SnapshottingDb,
    SwappingApp,
    VerifyingHealth,
    Relaunching,
    CompletedDemo,
}

impl ApplyStep {
    pub(crate) const fn ordinal(self) -> usize {
        match self {
            Self::StoppingServer => 0,
            Self::SnapshottingDb => 1,
            Self::SwappingApp => 2,
            Self::VerifyingHealth => 3,
            Self::Relaunching => 4,
            Self::CompletedDemo => 5,
        }
    }

    pub(crate) const fn headline(self) -> &'static str {
        match self {
            Self::StoppingServer => "Stopping local server…",
            Self::SnapshottingDb => "Snapshotting session database…",
            Self::SwappingApp => "Replacing Shaman.app…",
            Self::VerifyingHealth => "Starting v0.6.0 and verifying health…",
            Self::Relaunching => "Relaunching Shaman 0.6.0…",
            Self::CompletedDemo => "Shaman 0.6.0 is ready",
        }
    }
}

/// Simulated `UpdateState` matching #953's `UpdateSnapshot::state`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ProtoUpdateState {
    UpToDate {
        checked_label: &'static str,
    },
    Checking {
        animating: bool,
        started_at: Option<f64>,
    },
    Available {
        manual: Option<ManualReason>,
    },
    Downloading {
        percent: u8,
        animating: bool,
        started_at: Option<f64>,
    },
    Verifying {
        animating: bool,
        started_at: Option<f64>,
    },
    Ready {
        staged_label: &'static str,
    },
    Applying {
        step: ApplyStep,
        animating: bool,
        started_at: Option<f64>,
    },
    /// Fallback when the desktop window refused polite quit after `/health` passed (#954).
    RelaunchFallback,
    Error {
        phase: &'static str,
        message: &'static str,
    },
}

impl ProtoUpdateState {
    pub(crate) fn short_name(&self) -> &'static str {
        match self {
            Self::UpToDate { .. } => "up to date",
            Self::Checking { .. } => "checking",
            Self::Available { manual: None } => "available",
            Self::Available { manual: Some(m) } => m.short_label(),
            Self::Downloading { .. } => "downloading",
            Self::Verifying { .. } => "verifying",
            Self::Ready { .. } => "ready",
            Self::Applying { .. } => "applying",
            Self::RelaunchFallback => "quit to finish",
            Self::Error { .. } => "error",
        }
    }

    pub(crate) fn is_blocking_overlay(&self) -> bool {
        matches!(self, Self::Applying { .. } | Self::RelaunchFallback)
    }

    pub(crate) fn has_release_surface(&self) -> bool {
        !matches!(self, Self::UpToDate { .. } | Self::Checking { .. })
    }
}

/// Claim-once rollback notice persisted by `__apply-update` on `/health` rollback (#953 / #954).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RollbackNotice {
    pub(crate) attempted_version: &'static str,
    pub(crate) restored_version: &'static str,
    pub(crate) reason: &'static str,
}

/// Which review / confirmation surface is open in the prototype.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenSurface {
    None,
    /// Variant A: unified centered dialog; Variant B: split sheet; Variant C: anchored band popover.
    Review,
    /// Variant C's streamlined full-notes Split Sheet (from Variant B, without the "This machine" rail card).
    FullNotes,
    /// Variant C's dedicated Restart-style confirmation modal.
    ConfirmApply,
}

/// A simulated local session with an active Turn, used to preview warning wording and Variant B's named list.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WorkingSessionFixture {
    pub(crate) title: &'static str,
    pub(crate) duration: &'static str,
}

pub(crate) const WORKING_SESSIONS: [WorkingSessionFixture; 2] = [
    WorkingSessionFixture {
        title: "Refactor auth middleware",
        duration: "working 1m 42s",
    },
    WorkingSessionFixture {
        title: "Fix SQLite WAL checkpoint",
        duration: "working 18s",
    },
];

/// In-memory prototype state held on `Window` only in debug/test builds.
#[derive(Clone, Debug)]
pub(crate) struct UpdatePrototype {
    pub(crate) variant: PrototypeVariant,
    pub(crate) current_version: &'static str,
    pub(crate) target_version: &'static str,
    pub(crate) mode: UpdateMode,
    pub(crate) state: ProtoUpdateState,
    pub(crate) rollback_notice: Option<RollbackNotice>,
    pub(crate) surface: OpenSurface,
    /// Variant B's inline second-step confirmation in the right rail when local sessions are working.
    pub(crate) b_confirm_interrupt: bool,
    /// Whether the user dismissed/snoozed the passive surfacing (notice strip / sidebar card / band pill).
    pub(crate) dismissed: bool,
    /// Number of simulated local working sessions (`0` or `2`).
    pub(crate) local_working_count: usize,
    /// Whether Outlook is posed on a Remote (`studio`) so scope wording can be inspected live.
    pub(crate) remote_outlook: bool,
    /// Variant C's third Settings tab (`Updates`) selected inside the real Settings sheet.
    pub(crate) settings_updates_tab: bool,
    /// Temporary visual confirmation after clicking Copy on manual upgrade instructions.
    pub(crate) copied_command: bool,
    /// Remembered manual reason when switching back to Manual preset.
    pub(crate) manual_reason: ManualReason,
    /// Human-readable summary of the latest state transition (displayed in the prototype bar).
    pub(crate) last_action: String,
}

impl UpdatePrototype {
    pub(crate) fn initial(variant: PrototypeVariant) -> Self {
        Self {
            variant,
            current_version: "0.5.3",
            target_version: "0.6.0",
            mode: UpdateMode::Auto,
            state: ProtoUpdateState::Ready {
                staged_label: "Staged 12m ago · verified",
            },
            rollback_notice: None,
            surface: OpenSurface::None,
            b_confirm_interrupt: false,
            dismissed: false,
            local_working_count: 2,
            remote_outlook: false,
            settings_updates_tab: false,
            copied_command: false,
            manual_reason: ManualReason::Homebrew,
            last_action: format!("Variant {} loaded (update ready)", variant.key()),
        }
    }

    pub(crate) fn state_digest(&self) -> String {
        let outlook = if self.remote_outlook {
            "remote: studio"
        } else {
            "local"
        };
        let working = if self.local_working_count == 0 {
            "0 working"
        } else {
            "2 working"
        };
        format!(
            "v{} → v{} · {} · {} · {}",
            self.current_version,
            self.target_version,
            self.state.short_name(),
            working,
            outlook,
        )
    }

    pub(crate) fn outlook_for_copy(&self) -> Outlook {
        if self.remote_outlook {
            Outlook::Remote("studio".to_owned())
        } else {
            Outlook::Local
        }
    }
}

/// Drives smooth animated transitions (Checking → Downloading → Verifying → Ready; Applying steps)
/// only when an interactive user click initiated `animating: true`. Posed `--snap` scenes set
/// `animating: false` so snapshots are 100% deterministic.
pub(crate) fn poll(window: &mut Window, clock: f64, tx: &mut Tx) -> bool {
    let Some(proto) = window.update_prototype.as_mut() else {
        return false;
    };
    let mut changed = false;
    match &mut proto.state {
        ProtoUpdateState::Checking {
            animating: true,
            started_at,
        } => {
            let start = *started_at.get_or_insert(clock);
            if clock - start >= 0.9 {
                match proto.mode {
                    UpdateMode::Auto => {
                        proto.state = ProtoUpdateState::Downloading {
                            percent: 0,
                            animating: true,
                            started_at: Some(clock),
                        };
                        proto.last_action = "Found v0.6.0 — downloading in background".to_owned();
                    }
                    UpdateMode::CheckOnly | UpdateMode::Off => {
                        proto.state = ProtoUpdateState::Available { manual: None };
                        proto.dismissed = false;
                        proto.last_action = "Found v0.6.0 (available to download)".to_owned();
                    }
                }
                changed = true;
                tx.wake_after(Duration::from_millis(75));
            } else {
                tx.wake_after(Duration::from_millis(80));
            }
        }
        ProtoUpdateState::Downloading {
            percent,
            animating: true,
            started_at,
        } => {
            let start = *started_at.get_or_insert(clock);
            let next = (((clock - start) / 2.2) * 100.0).clamp(0.0, 100.0) as u8;
            if next != *percent {
                *percent = next;
                changed = true;
            }
            if next >= 100 {
                proto.state = ProtoUpdateState::Verifying {
                    animating: true,
                    started_at: Some(clock),
                };
                proto.last_action =
                    "Verifying Ed25519 signature, SHA-256 & Apple Developer ID".to_owned();
                changed = true;
            }
            tx.wake_after(Duration::from_millis(75));
        }
        ProtoUpdateState::Verifying {
            animating: true,
            started_at,
        } => {
            let start = *started_at.get_or_insert(clock);
            if clock - start >= 0.85 {
                proto.state = ProtoUpdateState::Ready {
                    staged_label: "Staged just now · verified",
                };
                proto.dismissed = false;
                proto.last_action = "v0.6.0 verified and ready to install".to_owned();
                changed = true;
            } else {
                tx.wake_after(Duration::from_millis(80));
            }
        }
        ProtoUpdateState::Applying {
            step,
            animating: true,
            started_at,
        } => {
            let start = *started_at.get_or_insert(clock);
            let elapsed = clock - start;
            let target_step = if elapsed < 0.7 {
                ApplyStep::StoppingServer
            } else if elapsed < 1.4 {
                ApplyStep::SnapshottingDb
            } else if elapsed < 2.2 {
                ApplyStep::SwappingApp
            } else if elapsed < 3.1 {
                ApplyStep::VerifyingHealth
            } else if elapsed < 3.8 {
                ApplyStep::Relaunching
            } else {
                ApplyStep::CompletedDemo
            };
            if *step != target_step {
                *step = target_step;
                proto.last_action = format!("Apply: {}", target_step.headline());
                changed = true;
            }
            if target_step != ApplyStep::CompletedDemo {
                tx.wake_after(Duration::from_millis(90));
            } else {
                proto.state = ProtoUpdateState::Applying {
                    step: ApplyStep::CompletedDemo,
                    animating: false,
                    started_at: None,
                };
            }
        }
        _ => {}
    }
    changed
}

/// Whether the prototype currently intercepts window keys (left/right variant switch or Esc to close surface).
pub(crate) fn handle_key(window: &mut Window, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    let Some(proto) = window.update_prototype.as_ref() else {
        return false;
    };
    let bare = ev.mods == Mods::default();
    if !bare {
        return false;
    }

    // Esc closes prototype review/confirm overlays (but never interrupts active Applying overlay).
    if ev.key == RuneKey::Escape {
        if proto.state.is_blocking_overlay() {
            return true;
        }
        if proto.surface != OpenSurface::None {
            window.proto_update_close_surface();
            return true;
        }
        return false;
    }

    // Enter confirms in Variant C's dedicated Restart-style confirmation modal.
    if ev.key == RuneKey::Enter && proto.surface == OpenSurface::ConfirmApply {
        window.proto_update_begin_apply();
        return true;
    }

    // Left/Right arrow keys switch prototype variants when no text field or Settings modal holds focus.
    let text_input_focused = window.composer.focused || window.sidebar.search.focused;
    if !text_input_focused
        && !window.settings.is_open()
        && proto.surface == OpenSurface::None
        && !proto.state.is_blocking_overlay()
    {
        match ev.key {
            RuneKey::Left => {
                window.proto_update_prev_variant();
                return true;
            }
            RuneKey::Right => {
                window.proto_update_next_variant();
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Renders the notice strip slot under the band when the prototype is active.
pub(crate) fn notice_strip_view(window: &Window, kit: &Kit) -> Option<El> {
    let proto = window.update_prototype.as_ref()?;
    // Rollback notice is an urgent post-failure Notice in ALL three variants.
    if let Some(rollback) = &proto.rollback_notice {
        return Some(shared::rollback_notice_strip(rollback, kit));
    }
    match proto.variant {
        PrototypeVariant::A => variant_a::notice_strip(proto, kit),
        PrototypeVariant::B | PrototypeVariant::C => None,
    }
}

/// Renders Variant B's sidebar footer update card above `sidebar-foot`, when active.
pub(crate) fn sidebar_card_view(window: &Window, kit: &Kit) -> Option<El> {
    let proto = window.update_prototype.as_ref()?;
    if proto.variant != PrototypeVariant::B {
        return None;
    }
    variant_b::sidebar_card(proto, kit)
}

/// Whether Variant B should show a subtle notification dot on the Sidebar Settings gear button.
pub(crate) fn sidebar_gear_badge(window: &Window) -> bool {
    let Some(proto) = window.update_prototype.as_ref() else {
        return false;
    };
    proto.variant == PrototypeVariant::B
        && proto.dismissed
        && proto.state.has_release_surface()
        && !proto.state.is_blocking_overlay()
}

/// Renders Variant C's trailing Band pill right beside the Command Palette button, when active.
pub(crate) fn band_pill_view(window: &Window, kit: &Kit) -> Option<El> {
    let proto = window.update_prototype.as_ref()?;
    if proto.variant != PrototypeVariant::C {
        return None;
    }
    variant_c::band_pill(proto, kit)
}

/// Whether Variant C's dedicated "Updates" tab is active inside the Settings modal.
pub(crate) fn uses_dedicated_settings_tab(window: &Window) -> bool {
    window
        .update_prototype
        .as_ref()
        .is_some_and(|p| p.variant == PrototypeVariant::C)
}

/// Whether Variant C's dedicated "Updates" tab is currently selected.
pub(crate) fn settings_updates_tab_selected(window: &Window) -> bool {
    window
        .update_prototype
        .as_ref()
        .is_some_and(|p| p.variant == PrototypeVariant::C && p.settings_updates_tab)
}

/// Renders the prototype's General-tab updates section (Variant A: schema-style Updates group; Variant B: summary card).
pub(crate) fn settings_general_top(window: &Window, stacked: bool, kit: &Kit) -> Option<El> {
    let proto = window.update_prototype.as_ref()?;
    match proto.variant {
        PrototypeVariant::A => Some(variant_a::settings_group(proto, stacked, kit)),
        PrototypeVariant::B => Some(variant_b::settings_top_card(proto, stacked, kit)),
        PrototypeVariant::C => None,
    }
}

/// Optional bottom General-tab section (unused now that Variant A sits at top for immediate visibility).
pub(crate) fn settings_general_bottom(_window: &Window, _stacked: bool, _kit: &Kit) -> Option<El> {
    None
}

/// Renders Variant C's dedicated Updates tab body inside the Settings sheet.
pub(crate) fn settings_updates_tab_body(window: &Window, stacked: bool, kit: &Kit) -> Option<El> {
    let proto = window.update_prototype.as_ref()?;
    if proto.variant != PrototypeVariant::C || !proto.settings_updates_tab {
        return None;
    }
    Some(variant_c::settings_updates_body(proto, stacked, kit))
}

/// Pushes all prototype overlays (review dialog / split sheet / band popover / apply confirmation /
/// applying overlay / floating prototype switcher bar) into `layer`.
pub(crate) fn overlay_views(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let Some(proto) = window.update_prototype.as_ref() else {
        return;
    };

    // 1. Review & confirmation surfaces per variant.
    if !proto.state.is_blocking_overlay() {
        match proto.variant {
            PrototypeVariant::A => variant_a::overlay(window, proto, kit, layer),
            PrototypeVariant::B => variant_b::overlay(window, proto, kit, layer),
            PrototypeVariant::C => variant_c::overlay(window, proto, kit, layer),
        }
    }

    // 2. Whole-window Applying / RelaunchFallback overlay (above everything except switcher bar).
    shared::applying_overlay(proto, kit, layer);

    // 3. Floating bottom-center prototype switcher bar (always topmost so the user can steer).
    switcher::view(window, proto, kit, layer);
}

impl Window {
    pub(crate) fn proto_update_prev_variant(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.variant = proto.variant.prev();
            proto.b_confirm_interrupt = false;
            proto.settings_updates_tab = false;
            if matches!(
                proto.surface,
                OpenSurface::ConfirmApply | OpenSurface::FullNotes
            ) {
                proto.surface = OpenSurface::Review;
            }
            proto.last_action = format!(
                "Switched to Variant {} ({})",
                proto.variant.key(),
                proto.variant.name()
            );
        }
    }

    pub(crate) fn proto_update_next_variant(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.variant = proto.variant.next();
            proto.b_confirm_interrupt = false;
            proto.settings_updates_tab = false;
            if matches!(
                proto.surface,
                OpenSurface::ConfirmApply | OpenSurface::FullNotes
            ) {
                proto.surface = OpenSurface::Review;
            }
            proto.last_action = format!(
                "Switched to Variant {} ({})",
                proto.variant.key(),
                proto.variant.name()
            );
        }
    }

    pub(crate) fn proto_update_toggle_theme(&mut self) {
        let currently_dark = theme::form(self.pinned(), || {
            self.services.appearance.system(rune::Env::default())
        })
        .is_dark();
        let next = if currently_dark {
            shaman_protocol::AppearanceMode::Light
        } else {
            shaman_protocol::AppearanceMode::Dark
        };
        crate::fixtures::settled(self, next);
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.last_action = format!("Theme: {}", if currently_dark { "Light" } else { "Dark" });
        }
    }

    pub(crate) fn proto_update_reset(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            let v = proto.variant;
            *proto = UpdatePrototype::initial(v);
            proto.last_action = format!("Reset Variant {} to initial Ready state", v.key());
        }
        self.sync_proto_outlook();
    }

    pub(crate) fn proto_update_open_review(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.surface = OpenSurface::Review;
            proto.b_confirm_interrupt = false;
            proto.copied_command = false;
            proto.last_action = "Opened update review".to_owned();
        }
    }

    pub(crate) fn proto_update_toggle_popover(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            if proto.surface == OpenSurface::Review {
                proto.surface = OpenSurface::None;
                proto.last_action = "Closed update popover".to_owned();
            } else {
                proto.surface = OpenSurface::Review;
                proto.copied_command = false;
                proto.last_action = "Opened band update popover".to_owned();
            }
        }
    }

    pub(crate) fn proto_update_open_full_notes(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.surface = OpenSurface::FullNotes;
            proto.copied_command = false;
            proto.last_action = "Opened full release notes sheet".to_owned();
        }
    }

    pub(crate) fn proto_update_open_confirm(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.surface = OpenSurface::ConfirmApply;
            proto.last_action = "Opened apply confirmation dialog".to_owned();
        }
    }

    pub(crate) fn proto_update_close_surface(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.surface = OpenSurface::None;
            proto.b_confirm_interrupt = false;
            proto.last_action = "Closed update surface".to_owned();
        }
    }

    pub(crate) fn proto_update_dismiss(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.dismissed = true;
            proto.surface = OpenSurface::None;
            proto.b_confirm_interrupt = false;
            proto.last_action = match proto.variant {
                PrototypeVariant::A => "Dismissed notice strip (still in Settings)".to_owned(),
                PrototypeVariant::B => {
                    "Snoozed sidebar card → collapsed to Settings gear badge".to_owned()
                }
                PrototypeVariant::C => "Hid band pill until next release".to_owned(),
            };
        }
    }

    pub(crate) fn proto_update_dismiss_rollback(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.rollback_notice = None;
            proto.last_action = "Dismissed claim-once rollback notice".to_owned();
        }
    }

    pub(crate) fn proto_update_show_log(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.last_action = "Revealed update.log in file manager (simulated)".to_owned();
        }
    }

    pub(crate) fn proto_update_open_github(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.last_action = "Opened GitHub Release v0.6.0 in browser (simulated)".to_owned();
        }
    }

    pub(crate) fn proto_update_copy_command(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.copied_command = true;
            let cmd = match proto.state {
                ProtoUpdateState::Available { manual: Some(m) } => m.command(),
                _ => proto.manual_reason.command(),
            };
            proto.last_action = format!("Copied: {cmd}");
        }
    }

    pub(crate) fn proto_update_set_mode(&mut self, mode: UpdateMode) {
        if let Some(proto) = self.update_prototype.as_mut() {
            let prev = proto.mode;
            proto.mode = mode;
            // Mirror #953's live updates.mode transitions.
            match (prev, mode) {
                (UpdateMode::CheckOnly, UpdateMode::Auto)
                    if matches!(proto.state, ProtoUpdateState::Available { manual: None }) =>
                {
                    proto.state = ProtoUpdateState::Downloading {
                        percent: 0,
                        animating: true,
                        started_at: None,
                    };
                    proto.last_action = "Mode → Auto: started staging v0.6.0".to_owned();
                }
                (UpdateMode::Auto, UpdateMode::CheckOnly)
                    if matches!(proto.state, ProtoUpdateState::Downloading { .. }) =>
                {
                    proto.state = ProtoUpdateState::Available { manual: None };
                    proto.last_action =
                        "Mode → Check only: cancelled background download".to_owned();
                }
                (_, UpdateMode::Off) => {
                    if matches!(
                        proto.state,
                        ProtoUpdateState::Checking { .. } | ProtoUpdateState::Downloading { .. }
                    ) {
                        proto.state = ProtoUpdateState::UpToDate {
                            checked_label: "Background checks paused",
                        };
                    }
                    proto.last_action = "Mode → Off: background checks disabled".to_owned();
                }
                (UpdateMode::Off, UpdateMode::Auto | UpdateMode::CheckOnly) => {
                    proto.state = ProtoUpdateState::Checking {
                        animating: true,
                        started_at: None,
                    };
                    proto.last_action = format!("Mode → {}: checking for updates…", mode.label());
                }
                _ => {
                    proto.last_action = format!("updates.mode = {}", mode.label());
                }
            }
        }
    }

    pub(crate) fn proto_update_check_now(&mut self, tx: &mut Tx) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.state = ProtoUpdateState::Checking {
                animating: true,
                started_at: None,
            };
            proto.rollback_notice = None;
            proto.last_action = "Checking GitHub Releases for updates…".to_owned();
            tx.wake_after(Duration::from_millis(80));
        }
    }

    pub(crate) fn proto_update_start_download(&mut self, tx: &mut Tx) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.state = ProtoUpdateState::Downloading {
                percent: 0,
                animating: true,
                started_at: None,
            };
            proto.dismissed = false;
            proto.last_action = "Downloading Shaman 0.6.0…".to_owned();
            tx.wake_after(Duration::from_millis(75));
        }
    }

    pub(crate) fn proto_update_cancel_download(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.state = ProtoUpdateState::Available { manual: None };
            proto.last_action = "Cancelled download".to_owned();
        }
    }

    pub(crate) fn proto_update_b_primary_click(&mut self, tx: &mut Tx) {
        let needs_inline_confirm = self
            .update_prototype
            .as_ref()
            .is_some_and(|p| p.local_working_count > 0 && !p.b_confirm_interrupt);
        if needs_inline_confirm {
            if let Some(proto) = self.update_prototype.as_mut() {
                proto.b_confirm_interrupt = true;
                proto.last_action = "Confirming interrupt of 2 working sessions".to_owned();
            }
        } else {
            self.proto_update_begin_apply_tx(tx);
        }
    }

    pub(crate) fn proto_update_b_cancel_interrupt(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.b_confirm_interrupt = false;
            proto.last_action = "Cancelled interrupt confirmation".to_owned();
        }
    }

    pub(crate) fn proto_update_begin_apply(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.surface = OpenSurface::None;
            proto.b_confirm_interrupt = false;
            proto.state = ProtoUpdateState::Applying {
                step: ApplyStep::StoppingServer,
                animating: true,
                started_at: None,
            };
            proto.last_action = "Apply started: stopping local server…".to_owned();
        }
    }

    pub(crate) fn proto_update_begin_apply_tx(&mut self, tx: &mut Tx) {
        self.proto_update_begin_apply();
        tx.wake_after(Duration::from_millis(90));
    }

    pub(crate) fn proto_update_simulate_rollback(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.surface = OpenSurface::None;
            proto.state = ProtoUpdateState::UpToDate {
                checked_label: "0.6.0 skipped after rollback",
            };
            proto.rollback_notice = Some(RollbackNotice {
                attempted_version: "0.6.0",
                restored_version: "0.5.3",
                reason: "New server failed /health check (exit code 1). Sessions and database were restored.",
            });
            proto.last_action = "Simulated /health failure → rolled back to v0.5.3".to_owned();
        }
    }

    pub(crate) fn proto_update_simulate_quit_refused(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.surface = OpenSurface::None;
            proto.state = ProtoUpdateState::RelaunchFallback;
            proto.last_action = "Simulated desktop quit-refused fallback".to_owned();
        }
    }

    pub(crate) fn proto_update_set_preset(&mut self, preset: StatePreset) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.dismissed = false;
            proto.b_confirm_interrupt = false;
            proto.copied_command = false;
            match preset {
                StatePreset::Ready => {
                    proto.rollback_notice = None;
                    proto.state = ProtoUpdateState::Ready {
                        staged_label: "Staged 12m ago · verified",
                    };
                    proto.last_action = "Preset: Ready to install (v0.6.0)".to_owned();
                }
                StatePreset::Available => {
                    proto.rollback_notice = None;
                    proto.mode = UpdateMode::CheckOnly;
                    proto.state = ProtoUpdateState::Available { manual: None };
                    proto.last_action = "Preset: Available (check_only mode)".to_owned();
                }
                StatePreset::Downloading => {
                    proto.rollback_notice = None;
                    proto.state = ProtoUpdateState::Downloading {
                        percent: 62,
                        animating: false,
                        started_at: None,
                    };
                    proto.last_action = "Preset: Downloading 62% (18.6 / 30.0 MB)".to_owned();
                }
                StatePreset::Applying => {
                    proto.rollback_notice = None;
                    proto.surface = OpenSurface::None;
                    proto.state = ProtoUpdateState::Applying {
                        step: ApplyStep::SwappingApp,
                        animating: false,
                        started_at: None,
                    };
                    proto.last_action = "Preset: Applying (swapping Shaman.app)".to_owned();
                }
                StatePreset::Manual => {
                    proto.rollback_notice = None;
                    if matches!(proto.state, ProtoUpdateState::Available { manual: Some(_) }) {
                        proto.manual_reason = proto.manual_reason.next();
                    }
                    let reason = proto.manual_reason;
                    proto.state = ProtoUpdateState::Available {
                        manual: Some(reason),
                    };
                    proto.last_action = format!("Preset: Manual ({})", reason.badge_text());
                }
                StatePreset::Error => {
                    proto.rollback_notice = None;
                    proto.state = ProtoUpdateState::Error {
                        phase: "download",
                        message: "Couldn't download Shaman 0.6.0: connection reset by peer.",
                    };
                    proto.last_action = "Preset: Download error".to_owned();
                }
                StatePreset::Rollback => {
                    proto.surface = OpenSurface::None;
                    proto.state = ProtoUpdateState::UpToDate {
                        checked_label: "0.6.0 skipped after rollback",
                    };
                    proto.rollback_notice = Some(RollbackNotice {
                        attempted_version: "0.6.0",
                        restored_version: "0.5.3",
                        reason: "New server failed /health check. Previous version and sessions were restored.",
                    });
                    proto.last_action = "Preset: Claim-once rollback notice".to_owned();
                }
                StatePreset::UpToDate => {
                    proto.rollback_notice = None;
                    proto.surface = OpenSurface::None;
                    proto.state = ProtoUpdateState::UpToDate {
                        checked_label: "Checked 4 minutes ago",
                    };
                    proto.last_action = "Preset: Up to date (v0.5.3)".to_owned();
                }
            }
        }
    }

    pub(crate) fn proto_update_toggle_working(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.local_working_count = if proto.local_working_count == 0 { 2 } else { 0 };
            proto.b_confirm_interrupt = false;
            proto.last_action = format!("Local working sessions: {}", proto.local_working_count);
        }
    }

    pub(crate) fn proto_update_toggle_outlook(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.remote_outlook = !proto.remote_outlook;
            proto.last_action = if proto.remote_outlook {
                "Outlook: Remote (studio)".to_owned()
            } else {
                "Outlook: Local machine".to_owned()
            };
        }
        self.sync_proto_outlook();
    }

    pub(crate) fn proto_update_open_settings(&mut self) {
        if self.settings.is_open() {
            self.settings.pose_close();
            if let Some(proto) = self.update_prototype.as_mut() {
                proto.last_action = "Closed Settings".to_owned();
            }
            return;
        }
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.surface = OpenSurface::None;
            proto.settings_updates_tab = proto.variant == PrototypeVariant::C;
            proto.last_action = if proto.variant == PrototypeVariant::C {
                "Opened Settings → Updates tab".to_owned()
            } else {
                "Opened Settings → General tab".to_owned()
            };
        }
        self.settings.pose_open();
    }

    pub(crate) fn proto_update_select_settings_updates_tab(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.settings_updates_tab = true;
            proto.last_action = "Settings tab: Updates".to_owned();
        }
    }

    pub(crate) fn proto_update_clear_settings_updates_tab(&mut self) {
        if let Some(proto) = self.update_prototype.as_mut() {
            proto.settings_updates_tab = false;
        }
    }

    fn sync_proto_outlook(&mut self) {
        let remote = self
            .update_prototype
            .as_ref()
            .is_some_and(|p| p.remote_outlook);
        if remote {
            crate::fixtures::remotes(
                self,
                vec![crate::fixtures::remote(
                    "studio",
                    "aa",
                    shaman_protocol::RemoteStatus::Available,
                )],
            );
            self.turn_outlook(Outlook::Remote("studio".to_owned()));
        } else {
            self.turn_outlook(Outlook::Local);
        }
    }
}

/// Quick scenario presets on the floating prototype bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatePreset {
    Ready,
    Available,
    Downloading,
    Applying,
    Manual,
    Error,
    Rollback,
    UpToDate,
}
