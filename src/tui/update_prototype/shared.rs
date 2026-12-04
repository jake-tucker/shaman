//! THROWAWAY PROTOTYPE for issue #956: TUI update surfacing and apply flow.
//!
//! Plan: Three radically different TUI update variants (A: Transient Notice + Compact Modal + Inline
//! Arming, B: Persistent Footer Indicator + SplitBox Inspector + Stacked Confirm, C: Sidebar Footer
//! Badge + Docked Drawer) embedded in realistic Shaman TUI chrome, switchable via `←`/`→` or `1`/`2`/`3`
//! and a floating bottom switcher bar.
//!
//! Run with: `cargo run -- prototype-update` (optional `--variant A|B|C`).
//! All state is strictly in-memory — no Server connection and no persistence.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};
use unicode_width::UnicodeWidthStr;

use crate::{
    protocol::AppearanceMode,
    terminal::TerminalFacts,
    theme::Theme,
};

pub(super) const CURRENT_VERSION: &str = "0.5.3";
pub(super) const TARGET_VERSION: &str = "0.6.0";
pub(super) const RELEASE_URL: &str = "https://github.com/jake-tucker/shaman/releases/tag/v0.6.0";

const LANDING_LOGO: [&str; 7] = [
    "▄▖  ▗█▖  ▗▄",
    "█▙  ▐█▌  ▟█",
    "▐█▖ ▐█▌ ▗█▌    ▄▀▀ █ █ ▄▀▄ █▄ ▄█ ▄▀▄ █▄ █",
    " ▀█▙▟█▙▟█▀      ▀▄ █▀█ █▀█ █ ▀ █ █▀█ █ ▀█",
    "   ▀▜█▛▀       ▀▀  ▀ ▀ ▀ ▀ ▀   ▀ ▀ ▀ ▀  ▀",
    "    ▐█▌",
    "    ▝█▘",
];

const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub(super) fn spinner_glyph(frame: usize) -> &'static str {
    SPINNER_FRAMES[frame % SPINNER_FRAMES.len()]
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Variant {
    A,
    B,
    C,
}

impl Variant {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::A => "A (Notice + Compact Modal)",
            Self::B => "B (Footer + SplitBox)",
            Self::C => "C (Sidebar + Docked Drawer)",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::C,
            Self::C => Self::A,
        }
    }

    pub(super) fn prev(self) -> Self {
        match self {
            Self::A => Self::C,
            Self::B => Self::A,
            Self::C => Self::B,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MainView {
    Session,
    Landing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProtoOutlook {
    Local,
    Remote(&'static str),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum OsTarget {
    MacOsApp,
    LinuxBare,
    WindowsDesktop,
}

impl OsTarget {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::MacOsApp => "macOS (Shaman.app)",
            Self::LinuxBare => "Linux (bare shaman)",
            Self::WindowsDesktop => "Windows (desktop+shaman)",
        }
    }

    pub(super) fn install_target(self) -> &'static str {
        match self {
            Self::MacOsApp => "/Applications/Shaman.app",
            Self::LinuxBare => "~/.local/bin/shaman",
            Self::WindowsDesktop => r"%LOCALAPPDATA%\Shaman\",
        }
    }

    pub(super) fn install_kind_short(self) -> &'static str {
        match self {
            Self::MacOsApp => "Shaman.app (desktop + shaman)",
            Self::LinuxBare => "bare shaman binary",
            Self::WindowsDesktop => "Shaman desktop + shaman.exe",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::MacOsApp => Self::LinuxBare,
            Self::LinuxBare => Self::WindowsDesktop,
            Self::WindowsDesktop => Self::MacOsApp,
        }
    }

    pub(super) fn supports_unix_reexec(self) -> bool {
        matches!(self, Self::MacOsApp | Self::LinuxBare)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum UpdateMode {
    Auto,
    CheckOnly,
    Off,
}

impl UpdateMode {
    pub(super) fn key_value(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::CheckOnly => "check_only",
            Self::Off => "off",
        }
    }

    pub(super) fn summary(self) -> &'static str {
        match self {
            Self::Auto => "Check, download, verify, and stage updates in the background; apply only when confirmed.",
            Self::CheckOnly => "Check in the background and inform; download and stage only when asked.",
            Self::Off => "Disable background checks; manual /update and `shaman update` still work.",
        }
    }

    pub(super) fn cycle(self) -> Self {
        match self {
            Self::Auto => Self::CheckOnly,
            Self::CheckOnly => Self::Off,
            Self::Off => Self::Auto,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ManualReason {
    Homebrew,
    NotWritable,
    UpdaterTooOld,
}

impl ManualReason {
    pub(super) fn badge(self) -> &'static str {
        match self {
            Self::Homebrew => "Managed by Homebrew",
            Self::NotWritable => "Install path not writable",
            Self::UpdaterTooOld => "Manual upgrade required",
        }
    }

    pub(super) fn explanation(self, os: OsTarget) -> &'static str {
        match self {
            Self::Homebrew => {
                "Shaman is managed by Homebrew, so in-app self-updates are disabled (no elevation prompts)."
            }
            Self::NotWritable => match os {
                OsTarget::MacOsApp => {
                    "/Applications/Shaman.app isn't writable by this user (or macOS App Management blocked this terminal). Update from the Shaman app or re-run the installer."
                }
                OsTarget::LinuxBare => {
                    "/usr/local/bin/shaman isn't writable by this user. Shaman never elevates privileges."
                }
                OsTarget::WindowsDesktop => {
                    r"C:\Program Files\Shaman isn't writable by this user. Shaman never triggers UAC."
                }
            },
            Self::UpdaterTooOld => {
                "v0.6.0 requires a newer updater (minimum_updater_version: 0.5.5). Re-run the installer to upgrade."
            }
        }
    }

    pub(super) fn command(self, os: OsTarget) -> &'static str {
        match self {
            Self::Homebrew => "brew upgrade --cask shaman",
            Self::NotWritable | Self::UpdaterTooOld => match os {
                OsTarget::WindowsDesktop => {
                    "irm https://github.com/jake-tucker/shaman/releases/latest/download/install.ps1 | iex"
                }
                OsTarget::MacOsApp | OsTarget::LinuxBare => {
                    "curl -fsSL https://github.com/jake-tucker/shaman/releases/latest/download/install.sh | sh"
                }
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Scenario {
    Ready,
    AvailableCheckOnly,
    ManualHomebrew,
    ManualNotWritable,
    ManualUpdaterTooOld,
    Downloading,
    Verifying,
    ErrorNetwork,
    ErrorSignature,
    UpToDate,
    RollbackNotice,
    ApplyingUnixReexec,
    ApplyingCleanExit,
    ApplyingRollback,
}

impl Scenario {
    pub(super) const ALL: &'static [Self] = &[
        Self::Ready,
        Self::AvailableCheckOnly,
        Self::ManualHomebrew,
        Self::ManualNotWritable,
        Self::ManualUpdaterTooOld,
        Self::Downloading,
        Self::Verifying,
        Self::ErrorNetwork,
        Self::ErrorSignature,
        Self::UpToDate,
        Self::RollbackNotice,
        Self::ApplyingUnixReexec,
        Self::ApplyingCleanExit,
        Self::ApplyingRollback,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready (v0.6.0 staged)",
            Self::AvailableCheckOnly => "Available (check_only)",
            Self::ManualHomebrew => "Manual (Homebrew)",
            Self::ManualNotWritable => "Manual (not writable)",
            Self::ManualUpdaterTooOld => "Manual (updater too old)",
            Self::Downloading => "Downloading (animated)",
            Self::Verifying => "Verifying (animated)",
            Self::ErrorNetwork => "Error (network)",
            Self::ErrorSignature => "Error (Ed25519 signature)",
            Self::UpToDate => "Up to date (v0.5.3)",
            Self::RollbackNotice => "Post-rollback Notice",
            Self::ApplyingUnixReexec => "Apply → Unix re-exec",
            Self::ApplyingCleanExit => "Apply → Clean exit",
            Self::ApplyingRollback => "Apply → Rollback",
        }
    }

    pub(super) fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&s| s == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub(super) fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|&s| s == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum UpdateState {
    UpToDate,
    Checking,
    Available { manual: Option<ManualReason> },
    Downloading { pct: u8 },
    Verifying,
    Ready,
    Applying { step: usize, outcome: ApplyOutcome },
    Error { signature: bool },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ApplyOutcome {
    UnixReexec,
    CleanExit,
    Rollback,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ActiveSurface {
    None,
    UpdateOverlay,
    ConfirmModal,
    SettingsPanel,
    ComposerSlash,
    PostApplyTerminal(ApplyOutcome),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ThemePreset {
    Dark,
    Light,
    System,
}

impl ThemePreset {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::System => "System",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::System,
            Self::System => Self::Dark,
        }
    }

    pub(super) fn resolve(self) -> Theme {
        let mut facts = TerminalFacts::default();
        facts.truecolor = true;
        match self {
            Self::Dark => Theme::resolve("tokyonight", AppearanceMode::Dark, &facts)
                .unwrap_or_else(|_| Theme::system()),
            Self::Light => Theme::resolve("catppuccin", AppearanceMode::Light, &facts)
                .unwrap_or_else(|_| Theme::system()),
            Self::System => Theme::system(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DrawerTab {
    Overview,
    ReleaseNotes,
    Confirm,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ClickAction {
    VariantPrev,
    VariantNext,
    ScenarioNext,
    ToggleView,
    ToggleOutlook,
    CycleWorking,
    CycleOs,
    CycleTheme,
    OpenUpdate,
    OpenSettings,
    DismissNotice,
    SettingsTab(usize),
    SettingsRow(usize),
    OverlayPrimary,
    OverlaySecondary,
    OverlayCheck,
    OverlaySnooze,
    OverlayClose,
    ConfirmAccept,
    ConfirmCancel,
    DrawerTab(DrawerTab),
}

#[derive(Clone, Debug)]
pub(super) struct HitTarget {
    pub(super) rect: Rect,
    pub(super) action: ClickAction,
}

pub(super) struct ReleaseNoteEntry {
    pub(super) version: &'static str,
    pub(super) date: &'static str,
    pub(super) highlights: &'static [(&'static str, &'static str)],
}

pub(super) const RELEASE_NOTES: &[ReleaseNoteEntry] = &[
    ReleaseNoteEntry {
        version: "0.6.0",
        date: "Dec 3, 2026",
        highlights: &[
            (
                "Added",
                "Automated cross-platform updates with Ed25519 manifest verification and automatic rollback on startup failure.",
            ),
            (
                "Added",
                "Usage metrics view with spending trends, activity cadence heatmap, and per-model token breakdowns.",
            ),
            (
                "Added",
                "Split-guide onboarding flow for configuring providers and workspace roots on first launch.",
            ),
            (
                "Fixed",
                "Ignore stationary pointer hover when selecting composer command completions.",
            ),
            (
                "Fixed",
                "Keep aside context breakdown steady and segmented across streaming updates.",
            ),
        ],
    },
    ReleaseNoteEntry {
        version: "0.5.4",
        date: "Nov 28, 2026",
        highlights: &[
            (
                "Fixed",
                "Preserve resolved login shell environment across macOS server restarts.",
            ),
            (
                "Fixed",
                "Resolve race condition while loading ACP provider skills at session startup.",
            ),
        ],
    },
];

pub(super) const WORKING_SESSION_NAMES: &[&str] = &[
    "Refactor SQLite migration lock",
    "Fix Windows rename-aside retries",
];

pub(super) const APPLY_PHASES: &[&str] = &[
    "Stopping local server (replacement handover)…",
    "Snapshotting session database (WAL checkpoint)…",
    "Replacing installed binaries atomically…",
    "Starting v0.6.0 and verifying /health…",
    "Finishing TUI handoff…",
];

pub(super) struct SlashEntry {
    pub(super) name: &'static str,
    pub(super) description: &'static str,
}

pub(super) const SLASH_ENTRIES: &[SlashEntry] = &[
    SlashEntry {
        name: "/update",
        description: "Check, review release notes, and install Shaman updates",
    },
    SlashEntry {
        name: "/settings",
        description: "Open settings panel (General, Providers, Appearance…)",
    },
    SlashEntry {
        name: "/serve",
        description: "Share this server and issue pairing invites",
    },
    SlashEntry {
        name: "/relay",
        description: "Manage relays and relay logins",
    },
    SlashEntry {
        name: "/connect",
        description: "Switch outlook or pair with a remote server",
    },
    SlashEntry {
        name: "/context",
        description: "Inspect the open session's context breakdown",
    },
    SlashEntry {
        name: "/metrics",
        description: "Open usage metrics and insights view",
    },
];

pub(super) struct ProtoState {
    pub(super) variant: Variant,
    pub(super) view: MainView,
    pub(super) outlook: ProtoOutlook,
    pub(super) os_target: OsTarget,
    pub(super) working_sessions: usize,
    pub(super) scenario: Scenario,
    pub(super) update_state: UpdateState,
    pub(super) updates_mode: UpdateMode,
    pub(super) surface: ActiveSurface,
    pub(super) snoozed_version: Option<&'static str>,
    pub(super) notice_dismissed: bool,
    pub(super) rollback_notice: Option<(&'static str, &'static str, &'static str)>,
    pub(super) sidebar_open: bool,
    pub(super) theme_preset: ThemePreset,
    pub(super) spinner_frame: usize,
    pub(super) tick: u64,
    // Interactive overlay sub-states
    pub(super) notes_scroll: usize,
    pub(super) variant_a_armed: bool,
    pub(super) variant_b_action: usize,
    pub(super) confirm_focus_accept: bool,
    pub(super) drawer_tab: DrawerTab,
    // Settings panel state
    pub(super) settings_tab: usize,
    pub(super) settings_row: usize,
    // Composer / slash completion state
    pub(super) composer_draft: String,
    pub(super) slash_selected: usize,
    // Transient toast feedback inside prototype (e.g. "Copied command")
    pub(super) status_flash: Option<(String, u64)>,
    // Clickable targets recorded during each frame
    pub(super) hits: Vec<HitTarget>,
}

impl ProtoState {
    pub(super) fn new(variant: Variant) -> Self {
        let mut s = Self {
            variant,
            view: MainView::Session,
            outlook: ProtoOutlook::Local,
            os_target: OsTarget::MacOsApp,
            working_sessions: 2,
            scenario: Scenario::Ready,
            update_state: UpdateState::Ready,
            updates_mode: UpdateMode::Auto,
            surface: ActiveSurface::None,
            snoozed_version: None,
            notice_dismissed: false,
            rollback_notice: None,
            sidebar_open: true,
            theme_preset: ThemePreset::Dark,
            spinner_frame: 0,
            tick: 0,
            notes_scroll: 0,
            variant_a_armed: false,
            variant_b_action: 0,
            confirm_focus_accept: true,
            drawer_tab: DrawerTab::Overview,
            settings_tab: 0,
            settings_row: 0,
            composer_draft: String::new(),
            slash_selected: 0,
            status_flash: None,
            hits: Vec::new(),
        };
        s.apply_scenario(Scenario::Ready);
        s
    }

    pub(super) fn flash(&mut self, msg: impl Into<String>) {
        self.status_flash = Some((msg.into(), self.tick + 25));
    }

    pub(super) fn active_flash(&self) -> Option<&str> {
        self.status_flash
            .as_ref()
            .filter(|(_, until)| self.tick <= *until)
            .map(|(msg, _)| msg.as_str())
    }

    pub(super) fn apply_scenario(&mut self, scenario: Scenario) {
        self.scenario = scenario;
        self.snoozed_version = None;
        self.notice_dismissed = false;
        self.rollback_notice = None;
        self.variant_a_armed = false;
        self.notes_scroll = 0;
        self.variant_b_action = 0;
        self.drawer_tab = DrawerTab::Overview;
        if matches!(self.surface, ActiveSurface::PostApplyTerminal(_)) {
            self.surface = ActiveSurface::None;
        }
        match scenario {
            Scenario::Ready => {
                self.updates_mode = UpdateMode::Auto;
                self.update_state = UpdateState::Ready;
            }
            Scenario::AvailableCheckOnly => {
                self.updates_mode = UpdateMode::CheckOnly;
                self.update_state = UpdateState::Available { manual: None };
            }
            Scenario::ManualHomebrew => {
                self.updates_mode = UpdateMode::Auto;
                self.update_state = UpdateState::Available {
                    manual: Some(ManualReason::Homebrew),
                };
            }
            Scenario::ManualNotWritable => {
                self.updates_mode = UpdateMode::Auto;
                self.update_state = UpdateState::Available {
                    manual: Some(ManualReason::NotWritable),
                };
            }
            Scenario::ManualUpdaterTooOld => {
                self.updates_mode = UpdateMode::Auto;
                self.update_state = UpdateState::Available {
                    manual: Some(ManualReason::UpdaterTooOld),
                };
            }
            Scenario::Downloading => {
                self.updates_mode = UpdateMode::Auto;
                self.update_state = UpdateState::Downloading { pct: 18 };
            }
            Scenario::Verifying => {
                self.updates_mode = UpdateMode::Auto;
                self.update_state = UpdateState::Verifying;
            }
            Scenario::ErrorNetwork => {
                self.update_state = UpdateState::Error { signature: false };
            }
            Scenario::ErrorSignature => {
                self.update_state = UpdateState::Error { signature: true };
            }
            Scenario::UpToDate => {
                self.update_state = UpdateState::UpToDate;
            }
            Scenario::RollbackNotice => {
                self.update_state = UpdateState::UpToDate;
                self.rollback_notice = Some((
                    TARGET_VERSION,
                    CURRENT_VERSION,
                    "new server exited during /health check",
                ));
            }
            Scenario::ApplyingUnixReexec => {
                self.os_target = OsTarget::MacOsApp;
                self.surface = ActiveSurface::None;
                self.update_state = UpdateState::Applying {
                    step: 0,
                    outcome: ApplyOutcome::UnixReexec,
                };
            }
            Scenario::ApplyingCleanExit => {
                self.os_target = OsTarget::WindowsDesktop;
                self.surface = ActiveSurface::None;
                self.update_state = UpdateState::Applying {
                    step: 0,
                    outcome: ApplyOutcome::CleanExit,
                };
            }
            Scenario::ApplyingRollback => {
                self.surface = ActiveSurface::None;
                self.update_state = UpdateState::Applying {
                    step: 0,
                    outcome: ApplyOutcome::Rollback,
                };
            }
        }
    }

    pub(super) fn on_tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        self.spinner_frame = self.spinner_frame.wrapping_add(1);

        match self.update_state {
            UpdateState::Checking => {
                if self.tick.is_multiple_of(12) {
                    self.update_state = match self.updates_mode {
                        UpdateMode::Auto => UpdateState::Downloading { pct: 10 },
                        UpdateMode::CheckOnly | UpdateMode::Off => {
                            UpdateState::Available { manual: None }
                        }
                    };
                }
            }
            UpdateState::Downloading { pct } => {
                if self.tick.is_multiple_of(2) {
                    let next = pct.saturating_add(7);
                    if next >= 100 {
                        self.update_state = UpdateState::Verifying;
                    } else {
                        self.update_state = UpdateState::Downloading { pct: next };
                    }
                }
            }
            UpdateState::Verifying => {
                if self.tick.is_multiple_of(14) {
                    self.update_state = UpdateState::Ready;
                    self.notice_dismissed = false;
                    self.flash("Verified & staged Shaman v0.6.0");
                }
            }
            UpdateState::Applying { step, outcome } => {
                if self.tick.is_multiple_of(10) {
                    if outcome == ApplyOutcome::Rollback && step == 3 {
                        // Rollback at /health gate -> restore old Server + claim-once Notice
                        self.update_state = UpdateState::UpToDate;
                        self.rollback_notice = Some((
                            TARGET_VERSION,
                            CURRENT_VERSION,
                            "v0.6.0 failed /health check; restored binaries and shaman.db",
                        ));
                        self.notice_dismissed = false;
                        self.surface = ActiveSurface::None;
                        self.flash("Rolled back to v0.5.3 and reconnected");
                    } else if step + 1 >= APPLY_PHASES.len() {
                        self.update_state = UpdateState::UpToDate;
                        self.surface = ActiveSurface::PostApplyTerminal(outcome);
                    } else {
                        self.update_state = UpdateState::Applying {
                            step: step + 1,
                            outcome,
                        };
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn is_snoozed(&self) -> bool {
        self.snoozed_version == Some(TARGET_VERSION)
    }

    pub(super) fn trigger_check(&mut self) {
        self.snoozed_version = None;
        self.update_state = UpdateState::Checking;
        self.flash("Checking GitHub Releases (HEAD /releases/latest)…");
    }

    pub(super) fn trigger_download(&mut self) {
        self.update_state = UpdateState::Downloading { pct: 5 };
        self.flash("Downloading Shaman v0.6.0…");
    }

    pub(super) fn trigger_apply_now(&mut self) {
        let outcome = if self.scenario == Scenario::ApplyingRollback {
            ApplyOutcome::Rollback
        } else if self.os_target.supports_unix_reexec() {
            ApplyOutcome::UnixReexec
        } else {
            ApplyOutcome::CleanExit
        };
        self.variant_a_armed = false;
        self.surface = ActiveSurface::None;
        self.update_state = UpdateState::Applying { step: 0, outcome };
    }

    pub(super) fn snooze(&mut self) {
        self.snoozed_version = Some(TARGET_VERSION);
        self.variant_a_armed = false;
        self.surface = ActiveSurface::None;
        self.flash("Snoozed v0.6.0 until a newer release arrives");
    }

    pub(super) fn record_hit(&mut self, rect: Rect, action: ClickAction) {
        self.hits.push(HitTarget { rect, action });
    }

    pub(super) fn hit_at(&self, col: u16, row: u16) -> Option<ClickAction> {
        let pos = Position::new(col, row);
        // Last drawn wins (overlays sit above base chrome).
        self.hits
            .iter()
            .rev()
            .find(|hit| hit.rect.contains(pos))
            .map(|hit| hit.action)
    }

    pub(super) fn filtered_slash_entries(&self) -> Vec<&'static SlashEntry> {
        let q = self.composer_draft.trim().trim_start_matches('/').to_lowercase();
        SLASH_ENTRIES
            .iter()
            .filter(|entry| {
                q.is_empty()
                    || entry.name.trim_start_matches('/').contains(&q)
                    || entry.description.to_lowercase().contains(&q)
            })
            .collect()
    }
}

pub(super) fn scope_sentence(outlook: ProtoOutlook) -> String {
    match outlook {
        ProtoOutlook::Local => {
            "This updates and restarts Shaman on this machine. Every session is kept.".to_owned()
        }
        ProtoOutlook::Remote(remote) => format!(
            "This updates and restarts Shaman on this machine. Sessions on {remote} aren't affected."
        ),
    }
}

pub(super) fn working_sentence(count: usize) -> String {
    match count {
        0 => "No sessions on this machine are working right now.".to_owned(),
        1 => "1 session on this machine has a working turn and will be interrupted.".to_owned(),
        n => format!("{n} sessions on this machine have a working turn and will be interrupted."),
    }
}

pub(super) fn centered_rect(area: Rect, max_width: u16, max_height: u16) -> Rect {
    let w = max_width.min(area.width);
    let h = max_height.min(area.height);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

pub(super) fn titled_overlay_block<'a>(title: impl Into<Line<'a>>, theme: &Theme) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .title(title)
        .title_style(theme.border.title)
        .border_style(theme.border.default)
        .style(theme.surface.overlay)
}

pub(super) fn truncate(s: &str, max_cols: usize) -> String {
    if s.width() <= max_cols {
        return s.to_owned();
    }
    if max_cols <= 1 {
        return "…".to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw + 1 > max_cols {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

pub(super) fn wrap_text(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![String::new()];
    }
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let mut current = String::new();
        for word in raw_line.split_whitespace() {
            if current.is_empty() {
                current.push_str(word);
            } else if current.width() + 1 + word.width() <= width {
                current.push(' ');
                current.push_str(word);
            } else {
                out.push(current);
                current = word.to_owned();
            }
        }
        out.push(current);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// Builds formatted release-notes lines ready for scrolling in any variant.
pub(super) fn build_release_note_lines(
    width: usize,
    compact: bool,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (idx, entry) in RELEASE_NOTES.iter().enumerate() {
        if compact && idx > 0 {
            lines.push(Line::styled(
                "+ 2 fixes in v0.5.4 (press n for full release notes)",
                theme.text.subdued,
            ));
            break;
        }
        if idx > 0 {
            lines.push(Line::default());
        }
        lines.push(Line::from(vec![
            Span::styled(
                format!("v{}", entry.version),
                theme.text.primary.add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {}", entry.date), theme.text.subdued),
        ]));
        let limit = if compact { 3 } else { entry.highlights.len() };
        for &(kind, summary) in entry.highlights.iter().take(limit) {
            let tag_style = if kind == "Added" {
                theme.feedback.info
            } else {
                theme.text.subdued
            };
            let prefix = format!("  [{kind}] ");
            let body_w = width.saturating_sub(prefix.width()).max(12);
            let wrapped = wrap_text(summary, body_w);
            for (li, chunk) in wrapped.into_iter().enumerate() {
                if li == 0 {
                    lines.push(Line::from(vec![
                        Span::styled(format!("  [{kind}] "), tag_style),
                        Span::styled(chunk, theme.text.primary),
                    ]));
                } else {
                    lines.push(Line::from(vec![
                        Span::raw(" ".repeat(prefix.width())),
                        Span::styled(chunk, theme.text.primary),
                    ]));
                }
            }
        }
    }
    if !compact {
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::styled("GitHub Release: ", theme.text.subdued),
            Span::styled(RELEASE_URL, theme.accent.primary),
        ]));
    }
    lines
}

/// Renders the shared Shaman TUI host chrome (Sidebar + Main View: Notice slot + Session/Landing +
/// Composer + `/` Slash Command completion). Each variant hooks into the exact chrome slot it owns!
pub(super) fn render_host_chrome(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    app_area: Rect,
    theme: &Theme,
    top_notice: Option<(String, Style, Option<ClickAction>)>,
    footer_right_pill: Option<(String, Style, ClickAction)>,
    sidebar_footer_pill: Option<(String, Style, ClickAction)>,
) -> (Rect, Rect) {
    // Base fill
    frame.render_widget(
        Block::default().style(theme.surface.base.patch(theme.text.primary)),
        app_area,
    );

    let (sidebar_area, main_area) = if state.sidebar_open && app_area.width >= 76 {
        let side_w = 28_u16.min(app_area.width / 3);
        let [side, main] =
            Layout::horizontal([Constraint::Length(side_w), Constraint::Min(40)]).areas(app_area);
        (Some(side), main)
    } else {
        (None, app_area)
    };

    if let Some(side) = sidebar_area {
        render_sidebar(frame, state, side, theme, sidebar_footer_pill);
    }

    // ApplicationNotice row at top of `main`
    let main = if let Some((text, style, click)) = top_notice {
        let [notice_row, rest] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(main_area);
        let inset = Rect::new(
            notice_row.x + 2,
            notice_row.y,
            notice_row.width.saturating_sub(4),
            1,
        );
        frame.render_widget(
            Paragraph::new(Line::styled(truncate(&text, usize::from(inset.width)), style)),
            inset,
        );
        if let Some(action) = click {
            state.record_hit(inset, action);
        }
        rest
    } else {
        main_area
    };

    let composer_area = match state.view {
        MainView::Session => render_session_view(frame, state, main, theme, footer_right_pill),
        MainView::Landing => render_landing_view(frame, state, main, theme, footer_right_pill),
    };

    // `/` Slash Command completion popup above composer when active
    if state.surface == ActiveSurface::ComposerSlash {
        render_slash_completion(frame, state, composer_area, theme);
    }

    (main, composer_area)
}

fn render_sidebar(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
    footer_pill: Option<(String, Style, ClickAction)>,
) {
    let block = Block::default()
        .borders(Borders::RIGHT)
        .border_style(theme.border.subdued)
        .style(theme.surface.elevated);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let footer_h = u16::from(footer_pill.is_some());
    let [list_area, pill_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(footer_h)]).areas(inner);

    let w = usize::from(list_area.width.saturating_sub(2));
    let mut lines = vec![
        Line::from(vec![
            Span::styled("  Sessions", theme.text.primary.add_modifier(Modifier::BOLD)),
            Span::styled(
                match state.outlook {
                    ProtoOutlook::Local => " · local",
                    ProtoOutlook::Remote(r) => r,
                },
                theme.text.subdued,
            ),
        ]),
        Line::default(),
    ];

    let sessions: &[(&str, &str, bool, bool)] = &[
        ("Refactor SQLite migration lock", "shaman · 2m", true, true),
        ("Fix Windows rename-aside retries", "shaman · 6m", false, true),
        ("Draft TUI update prototype", "shaman · now", false, false),
        ("Audit release manifest Ed25519", "shaman · 1h", false, false),
    ];

    for (idx, &(title, meta, selected, can_work)) in sessions.iter().enumerate() {
        let is_working = can_work && idx < state.working_sessions;
        let rail = if is_working {
            Span::styled("▎ ", theme.feedback.info)
        } else if selected {
            Span::styled("  ", theme.selection.focused)
        } else {
            Span::raw("  ")
        };
        let title_style = if selected {
            theme.selection.focused
        } else {
            theme.text.primary
        };
        lines.push(Line::from(vec![
            rail,
            Span::styled(truncate(title, w), title_style),
        ]));
        let meta_line = if is_working {
            format!("  {} Working · {meta}", spinner_glyph(state.spinner_frame))
        } else {
            format!("  {meta}")
        };
        lines.push(Line::styled(
            truncate(&meta_line, w + 2),
            if is_working {
                theme.feedback.info
            } else {
                theme.text.subdued
            },
        ));
    }

    frame.render_widget(
        Paragraph::new(lines).style(theme.surface.elevated),
        list_area,
    );

    if let Some((label, style, action)) = footer_pill {
        let padded = format!(" {}", truncate(&label, usize::from(pill_area.width.saturating_sub(2))));
        frame.render_widget(
            Paragraph::new(Line::styled(padded, style)).style(theme.surface.overlay),
            pill_area,
        );
        state.record_hit(pill_area, action);
    }
}

fn render_session_view(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
    footer_right_pill: Option<(String, Style, ClickAction)>,
) -> Rect {
    let inset = Rect::new(
        area.x + 2,
        area.y,
        area.width.saturating_sub(4),
        area.height,
    );
    let [header_area, body_area, composer_area, footer_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(4),
        Constraint::Length(3),
        Constraint::Length(1),
    ])
    .areas(inset);

    // Header
    let left = match state.outlook {
        ProtoOutlook::Local => "shaman".to_owned(),
        ProtoOutlook::Remote(remote) => format!("{remote} · shaman"),
    };
    let title = "Refactor SQLite migration lock";
    let right = "main";
    let w = usize::from(header_area.width);
    let pad_l = w.saturating_sub(title.width()) / 2;
    let gap1 = pad_l.saturating_sub(left.width()).max(1);
    let used = left.width() + gap1 + title.width();
    let gap2 = w.saturating_sub(used + right.width()).max(1);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(left, theme.text.subdued),
            Span::raw(" ".repeat(gap1)),
            Span::styled(
                truncate(title, w.saturating_sub(20)),
                theme.text.primary.add_modifier(Modifier::BOLD),
            ),
            Span::raw(" ".repeat(gap2)),
            Span::styled(right, theme.text.subdued),
        ])),
        header_area,
    );

    // Transcript body
    let mut transcript = vec![
        Line::default(),
        Line::from(vec![
            Span::styled("› ", theme.accent.primary.add_modifier(Modifier::BOLD)),
            Span::styled(
                "Make sure pre-update SQLite checkpointing runs under server.lock before binary swap.",
                theme.text.primary,
            ),
        ]),
        Line::default(),
        Line::styled(
            "  ▸ worked 14s · 3 tools · 2 edits",
            theme.text.subdued,
        ),
        Line::default(),
        Line::styled(
            "  I've updated the handover plan so `PRAGMA wal_checkpoint(TRUNCATE)` runs after the",
            theme.text.primary,
        ),
        Line::styled(
            "  old Server stops and while `__apply-update` holds `server.lock`. If snapshotting",
            theme.text.primary,
        ),
        Line::styled(
            "  fails on ENOSPC, binaries stay untouched and the old Server restarts cleanly.",
            theme.text.primary,
        ),
    ];

    if state.working_sessions > 0 {
        transcript.push(Line::default());
        transcript.push(Line::from(vec![
            Span::styled(
                format!("  {} Working ", spinner_glyph(state.spinner_frame)),
                theme.feedback.info,
            ),
            Span::styled(
                "· Claude Sonnet 4.5 (12s • Esc twice to interrupt)",
                theme.text.subdued,
            ),
        ]));
    }
    if let Some(flash) = state.active_flash() {
        transcript.push(Line::default());
        transcript.push(Line::styled(format!("  [prototype] {flash}"), theme.feedback.success));
    }

    frame.render_widget(Paragraph::new(transcript), body_area);

    // Composer
    render_composer_box(frame, state, composer_area, theme);

    // Prompt footer
    let left_text = "Claude · Sonnet 4.5 · auto";
    let right_default = "$0.14 · 38.2k / 200k";
    render_footer_row(
        frame,
        state,
        footer_area,
        left_text,
        right_default,
        footer_right_pill,
        theme,
    );

    composer_area
}

fn render_landing_view(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
    footer_right_pill: Option<(String, Style, ClickAction)>,
) -> Rect {
    let inset = Rect::new(
        area.x + 2,
        area.y,
        area.width.saturating_sub(4),
        area.height,
    );
    let [body_area, footer_area] =
        Layout::vertical([Constraint::Min(6), Constraint::Length(1)]).areas(inset);

    let show_logo = body_area.height >= 14 && body_area.width >= 56;
    let panel_h = if show_logo { 12 } else { 4 };
    let panel = centered_rect(body_area, 72, panel_h);
    let mut y = panel.y;

    if show_logo {
        let logo_w = LANDING_LOGO.iter().map(|l| l.width()).max().unwrap_or(0) as u16;
        let lx = panel.x + panel.width.saturating_sub(logo_w) / 2;
        frame.render_widget(
            Paragraph::new(LANDING_LOGO.join("\n"))
                .style(theme.accent.primary.add_modifier(Modifier::BOLD)),
            Rect::new(lx, y, logo_w, 7),
        );
        y += 8;
    }

    let composer_area = Rect::new(panel.x, y, panel.width, 3);
    render_composer_box(frame, state, composer_area, theme);

    let exec_line = match state.outlook {
        ProtoOutlook::Local => "~/Projects/shaman · main",
        ProtoOutlook::Remote(r) => {
            if r == "workstation" {
                "workstation · ~/Projects/shaman · main"
            } else {
                "~/Projects/shaman · main"
            }
        }
    };
    frame.render_widget(
        Paragraph::new(Line::styled(exec_line, theme.text.subdued)),
        Rect::new(panel.x, composer_area.bottom(), panel.width, 1),
    );

    let left_text = "Claude · Sonnet 4.5 · auto";
    let right_default = "Connected";
    render_footer_row(
        frame,
        state,
        footer_area,
        left_text,
        right_default,
        footer_right_pill,
        theme,
    );

    composer_area
}

fn render_composer_box(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    area: Rect,
    theme: &Theme,
) {
    let focused = state.surface == ActiveSurface::ComposerSlash;
    let border = if focused {
        theme.accent.primary
    } else {
        theme.form_field.border
    };
    let text = if state.composer_draft.is_empty() {
        Line::styled(
            "Ask Shaman anything… (press / for commands including /update)",
            theme.form_field.placeholder,
        )
    } else {
        Line::from(vec![
            Span::styled(state.composer_draft.clone(), theme.form_field.text),
            Span::styled("▎", theme.accent.primary),
        ])
    };
    frame.render_widget(
        Paragraph::new(text).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(border)
                .style(theme.surface.base),
        ),
        area,
    );
}

fn render_footer_row(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    left_text: &str,
    right_default: &str,
    right_pill: Option<(String, Style, ClickAction)>,
    theme: &Theme,
) {
    let w = usize::from(area.width);
    if let Some((pill, pill_style, action)) = right_pill {
        let sep = " · ";
        let right_total = right_default.width() + sep.width() + pill.width();
        if left_text.width() + 2 + right_total <= w {
            let gap = w.saturating_sub(left_text.width() + right_total);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(left_text.to_owned(), theme.text.subdued),
                    Span::raw(" ".repeat(gap)),
                    Span::styled(right_default.to_owned(), theme.text.subdued),
                    Span::styled(sep, theme.text.subdued),
                    Span::styled(pill.clone(), pill_style),
                ])),
                area,
            );
            let pill_x = area.right().saturating_sub(pill.width() as u16);
            state.record_hit(Rect::new(pill_x, area.y, pill.width() as u16, 1), action);
            return;
        }
        // Narrow fallback: drop usage/connected so the update indicator stays readable
        let gap = w.saturating_sub(left_text.width() + pill.width()).max(1);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    truncate(left_text, w.saturating_sub(pill.width() + 1)),
                    theme.text.subdued,
                ),
                Span::raw(" ".repeat(gap)),
                Span::styled(pill.clone(), pill_style),
            ])),
            area,
        );
        let pill_x = area.right().saturating_sub(pill.width() as u16);
        state.record_hit(Rect::new(pill_x, area.y, pill.width() as u16, 1), action);
        return;
    }

    let gap = w.saturating_sub(left_text.width() + right_default.width()).max(1);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                truncate(left_text, w.saturating_sub(right_default.width() + 1)),
                theme.text.subdued,
            ),
            Span::raw(" ".repeat(gap)),
            Span::styled(right_default.to_owned(), theme.text.subdued),
        ])),
        area,
    );
}

fn render_slash_completion(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    composer_area: Rect,
    theme: &Theme,
) {
    let entries = state.filtered_slash_entries();
    let row_count = entries.len().max(1).min(7) as u16;
    let h = row_count + 2;
    let w = composer_area.width.min(72);
    let y = composer_area.y.saturating_sub(h);
    let area = Rect::new(composer_area.x, y, w, h);
    frame.render_widget(Clear, area);

    let mut lines = Vec::new();
    if entries.is_empty() {
        lines.push(Line::styled("  No matching commands", theme.text.subdued));
    } else {
        let sel = state.slash_selected.min(entries.len() - 1);
        for (idx, entry) in entries.iter().take(7).enumerate() {
            let focused = idx == sel;
            let marker = if focused { "› " } else { "  " };
            let name_style = if focused {
                theme.selection.focused
            } else {
                theme.accent.primary
            };
            let desc = if entry.name == "/update" {
                match state.update_state {
                    UpdateState::Ready => "Review & install Shaman v0.6.0 (ready)",
                    UpdateState::Available { manual: Some(_) } => {
                        "Shaman v0.6.0 available (manual upgrade)"
                    }
                    UpdateState::Available { manual: None } => "Download & install Shaman v0.6.0",
                    UpdateState::Downloading { .. } | UpdateState::Verifying => {
                        "View Shaman v0.6.0 download progress"
                    }
                    UpdateState::Error { .. } => "Update failed — view details or retry",
                    _ => entry.description,
                }
            } else {
                entry.description
            };
            let line_text = format!("{marker}{:<12} {desc}", entry.name);
            lines.push(Line::styled(
                truncate(&line_text, usize::from(w.saturating_sub(2))),
                if focused {
                    name_style
                } else {
                    theme.text.primary
                },
            ));
        }
    }

    frame.render_widget(
        Paragraph::new(lines).block(titled_overlay_block(" Commands (Enter to run · Esc to close) ", theme)),
        area,
    );
}

/// Renders the shared post-rollback claim-once `ApplicationNotice` line (all variants use `Notice`
/// for post-rollback recovery per #953 and CONTEXT.md).
pub(super) fn rollback_notice_line(
    state: &ProtoState,
    theme: &Theme,
) -> Option<(String, Style, Option<ClickAction>)> {
    if state.notice_dismissed {
        return None;
    }
    let (attempted, restored, _) = state.rollback_notice?;
    Some((
        format!(
            "× Update to v{attempted} failed and was rolled back to v{restored} · see the log (update.log)"
        ),
        theme.feedback.error,
        Some(ClickAction::DismissNotice),
    ))
}

/// Renders the simulated terminal state AFTER the TUI process transitions at the end of Apply
/// (showing Unix `exec` auto-relaunch vs Windows / peer-TUI clean exit message per #954).
pub(super) fn render_post_apply_terminal(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    app_area: Rect,
    outcome: ApplyOutcome,
    theme: &Theme,
) {
    frame.render_widget(
        Block::default().style(theme.surface.base.patch(theme.text.primary)),
        app_area,
    );
    let area = centered_rect(app_area, 76, 15);
    frame.render_widget(Clear, area);

    let lines = match outcome {
        ApplyOutcome::UnixReexec => vec![
            Line::styled(
                "Initiating TUI on Unix (macOS / Linux) — seamless exec()",
                theme.feedback.success.add_modifier(Modifier::BOLD),
            ),
            Line::default(),
            Line::styled(
                "1. New Server passed GET /health with v0.6.0 build_identity.",
                theme.text.primary,
            ),
            Line::styled(
                "2. Initiating TUI restored terminal state and called exec() on the",
                theme.text.primary,
            ),
            Line::styled(
                format!("   canonical installed binary ({}).", state.os_target.install_target()),
                theme.text.primary,
            ),
            Line::styled(
                "3. The new Shaman v0.6.0 TUI opens directly in the same working directory",
                theme.text.primary,
            ),
            Line::styled(
                "   attached to the already-running v0.6.0 Server (zero manual relaunch).",
                theme.text.primary,
            ),
            Line::default(),
            Line::styled(
                "Fallback if exec() fails: clean exit with \"Shaman was updated. Run `shaman` again.\"",
                theme.text.subdued,
            ),
            Line::default(),
            Line::styled(
                "Press Enter / Esc to return to the prototype · r to replay apply",
                theme.accent.primary,
            ),
        ],
        ApplyOutcome::CleanExit => vec![
            Line::styled(
                "Windows TUI or secondary open TUI — clean terminal exit (ADR-0083)",
                theme.feedback.info.add_modifier(Modifier::BOLD),
            ),
            Line::default(),
            Line::styled(
                "$ shaman",
                theme.text.subdued,
            ),
            Line::styled(
                "Shaman was updated. Run `shaman` again.",
                theme.text.primary.add_modifier(Modifier::BOLD),
            ),
            Line::styled(
                "$ _",
                theme.text.subdued,
            ),
            Line::default(),
            Line::styled(
                "Terminal state was cleanly restored and the stale binary exited (code 0)",
                theme.text.subdued,
            ),
            Line::styled(
                "as soon as the new Server answered with a changed build_identity.",
                theme.text.subdued,
            ),
            Line::default(),
            Line::styled(
                "Press Enter / Esc to return to the prototype · r to replay apply",
                theme.accent.primary,
            ),
        ],
        ApplyOutcome::Rollback => vec![Line::styled("Rolled back.", theme.feedback.error)],
    };

    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .wrap(Wrap { trim: false })
            .block(titled_overlay_block(" Simulated Terminal Handoff (#954) ", theme)),
        area,
    );
    state.record_hit(area, ClickAction::OverlayClose);
}
