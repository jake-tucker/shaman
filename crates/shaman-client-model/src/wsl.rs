//! Shared pure state machine and readings for Windows WSL2 discovery,
//! one-click bootstrap, ADR-0096 identity consent, lifecycle actions,
//! delegated updates, and post-setup handoff (Spec #1034 Sections 5, 7, 8;
//! ADR-0084; ADR-0096; ADR-0104).
//!
//! Both the TUI (`/wsl`) and the desktop app drive this model directly through
//! [`WslFlow`], issuing [`WslAsk`]s through `shaman-client-runtime` and
//! feeding back [`WslAnswer`]s and live [`WslSnapshot`] updates from the
//! local Windows Server.

use std::collections::HashSet;

use shaman_protocol::{
    SoftwareFallbackTier,
    wsl::{
        WslBrokenReason, WslDistroSnapshot, WslDistroState, WslHostState,
        WslIdentityConsentDecision, WslIdentityConsentKind, WslIdentityConsentPrompt,
        WslIdentityConsentTarget, WslPairBackRequest, WslPairBackResponse, WslPostSetupHandoff,
        WslSetupOutcome, WslSetupPhase, WslSetupRequest, WslSetupStartResponse, WslSnapshot,
        WslStoppedKind, WslUpdateOutcome, WslUpdateRequest, WslUpdateResponse,
    },
};

use crate::{
    identity_copy::{risk_for_tier, wsl_risk_for_tier},
    status::StatusRole,
};

#[cfg(test)]
mod tests;

/// Suggested Windows command when WSL is not installed yet.
pub const WSL_INSTALL_COMMAND: &str = "wsl --install";

/// Suggested Windows command when legacy inbox Windows 10 WSL is detected.
pub const WSL_UPDATE_COMMAND: &str = "wsl --update";

/// Suggested Windows command when modern WSL is installed with no distros yet.
pub const WSL_INSTALL_UBUNTU_COMMAND: &str = "wsl --install -d Ubuntu";

/// Default remote name created inside WSL2 for reverse pair-back.
pub const DEFAULT_WINDOWS_REMOTE_NAME: &str = "windows";

/// Quiet escape-hatch copy on Windows Onboarding Step 1 (`Providers`) when at
/// least one WSL2 distro is detected (Spec #1034 Section 8.3).
pub const WSL_ESCAPE_HATCH_COPY: &str =
    "Using providers in WSL2? Skip local onboarding and set up WSL2";

/// Compact shortcut copy inside TUI `/pair` on Windows (Spec #1034 Section 8.3).
pub const PAIR_WSL_SHORTCUT_COPY: &str = "Set up a WSL2 distro…";

/// What a Client asks of this machine's local Windows Server for WSL2
/// management, carried out by `shaman-client-runtime` and answered with a
/// [`WslAnswer`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WslAsk {
    /// `GET /v1/wsl` (with `?refresh=true` when `refresh` is set). Never wakes
    /// stopped distributions.
    Read { refresh: bool },
    /// `POST /v1/wsl/setup`.
    StartSetup(WslSetupRequest),
    /// `POST /v1/wsl/distros/{distro}/setup/cancel`.
    CancelSetup { distro: String },
    /// `POST /v1/wsl/distros/{distro}/setup/consent`.
    SubmitIdentityConsent {
        distro: String,
        decision: WslIdentityConsentDecision,
    },
    /// `POST /v1/wsl/distros/{distro}/start`.
    StartDistro { distro: String },
    /// `POST /v1/wsl/distros/{distro}/pair-back`.
    PairBack {
        distro: String,
        request: WslPairBackRequest,
    },
    /// `POST /v1/wsl/distros/{distro}/update`.
    UpdateDistro {
        distro: String,
        request: WslUpdateRequest,
    },
    /// `DELETE /v1/wsl/distros/{distro}`.
    RemoveDistro { distro: String },
}

/// What a [`WslAsk`] came to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WslAnswer {
    Snapshot {
        ask: WslAsk,
        snapshot: Box<WslSnapshot>,
    },
    SetupStarted {
        ask: WslAsk,
        response: Box<WslSetupStartResponse>,
    },
    PairedBack {
        ask: WslAsk,
        response: Box<WslPairBackResponse>,
    },
    Updated {
        ask: WslAsk,
        response: Box<WslUpdateResponse>,
    },
    Failed {
        ask: WslAsk,
        message: String,
    },
}

/// Host-level WSL availability reading (Spec #1034 Section 8.3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WslHostReading {
    /// Initial snapshot has not arrived yet.
    Loading,
    /// Non-Windows server where WSL management is unavailable.
    Unsupported,
    /// WSL is not installed on this Windows host.
    NotInstalled {
        detail: String,
        summary: &'static str,
        command: &'static str,
    },
    /// Legacy inbox Windows 10 WSL needs updating to Store/MSI WSL.
    LegacyInboxWsl {
        detail: String,
        summary: &'static str,
        command: &'static str,
    },
    /// Modern WSL is installed, but no Linux distros are installed yet.
    NoDistros {
        wsl_version: Option<String>,
        summary: &'static str,
        command: &'static str,
    },
    /// Modern WSL is ready with one or more distros.
    Ready { wsl_version: Option<String> },
}

impl WslHostReading {
    /// Suggested Windows command for remediating a non-ready host state.
    pub const fn guidance_command(&self) -> Option<&'static str> {
        match self {
            Self::NotInstalled { command, .. }
            | Self::LegacyInboxWsl { command, .. }
            | Self::NoDistros { command, .. } => Some(command),
            Self::Loading | Self::Unsupported | Self::Ready { .. } => None,
        }
    }
}

/// Actions offered on a WSL distribution row, primary first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WslDistroAction {
    SetUp,
    ToggleOptions,
    CancelSetup,
    SwitchOutlook,
    Start,
    PairBack,
    Update,
    SetUpAgain,
    Remove,
}

impl WslDistroAction {
    /// User-facing button label (sentence-cased, lowercase domain terms).
    pub const fn label(self) -> &'static str {
        match self {
            Self::SetUp => "Set up",
            Self::ToggleOptions => "Options",
            Self::CancelSetup => "Cancel",
            Self::SwitchOutlook => "Switch outlook",
            Self::Start => "Start",
            Self::PairBack => "Pair back",
            Self::Update => "Update",
            Self::SetUpAgain => "Set up again",
            Self::Remove => "Remove",
        }
    }
}

/// Pure presentation reading for one WSL distribution row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WslDistroReading {
    pub name: String,
    pub wsl_version: u32,
    pub is_default: bool,
    pub remote_name: Option<String>,
    pub paired_back: bool,
    pub disabled: bool,
    /// `true` while an active background operation (bootstrap phase other than
    /// waiting on user consent, or a delegated update) is running for this distro.
    pub busy: bool,
    pub status_label: String,
    pub status_tone: Option<StatusRole>,
    pub update_available: bool,
    pub update_badge: Option<String>,
    pub detail: Option<String>,
    /// Copyable remediation command when applicable (for example
    /// `wsl --set-version <distro> 2` for WSL1, or manual update guidance).
    pub copyable_command: Option<String>,
    pub actions: Vec<WslDistroAction>,
}

/// Which field inside the lightweight secondary setup options panel is focused.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WslSetupOptionField {
    #[default]
    RemoteName,
    PairBack,
    WindowsRemoteName,
}

/// Lightweight secondary options toggle for `ReadyToSetup` distros.
///
/// One-click setup never requires expanding these options; they default to the
/// distro name on Windows and automatic pair-back as `windows`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WslSetupOptionsDraft {
    pub expanded: bool,
    pub remote_name: String,
    pub pair_back: bool,
    pub windows_remote_name: String,
    pub focused: WslSetupOptionField,
}

impl Default for WslSetupOptionsDraft {
    fn default() -> Self {
        Self {
            expanded: false,
            remote_name: String::new(),
            pair_back: true,
            windows_remote_name: String::new(),
            focused: WslSetupOptionField::RemoteName,
        }
    }
}

impl WslSetupOptionsDraft {
    pub fn toggle_expanded(&mut self) {
        self.expanded = !self.expanded;
        if self.expanded {
            self.focused = WslSetupOptionField::RemoteName;
        }
    }

    pub fn collapse(&mut self) {
        self.expanded = false;
    }

    pub fn reset_values(&mut self) {
        self.expanded = false;
        self.remote_name.clear();
        self.pair_back = true;
        self.windows_remote_name.clear();
        self.focused = WslSetupOptionField::RemoteName;
    }

    pub fn toggle_pair_back(&mut self) {
        self.pair_back = !self.pair_back;
        if !self.pair_back && self.focused == WslSetupOptionField::WindowsRemoteName {
            self.focused = WslSetupOptionField::PairBack;
        }
    }

    pub fn set_remote_name(&mut self, value: impl Into<String>) {
        self.remote_name = value.into();
    }

    pub fn set_windows_remote_name(&mut self, value: impl Into<String>) {
        self.windows_remote_name = value.into();
    }

    pub fn next_field(&mut self) {
        self.focused = match self.focused {
            WslSetupOptionField::RemoteName => WslSetupOptionField::PairBack,
            WslSetupOptionField::PairBack if self.pair_back => {
                WslSetupOptionField::WindowsRemoteName
            }
            WslSetupOptionField::PairBack | WslSetupOptionField::WindowsRemoteName => {
                WslSetupOptionField::RemoteName
            }
        };
    }

    pub fn previous_field(&mut self) {
        self.focused = match self.focused {
            WslSetupOptionField::RemoteName if self.pair_back => {
                WslSetupOptionField::WindowsRemoteName
            }
            WslSetupOptionField::RemoteName => WslSetupOptionField::PairBack,
            WslSetupOptionField::PairBack => WslSetupOptionField::RemoteName,
            WslSetupOptionField::WindowsRemoteName => WslSetupOptionField::PairBack,
        };
    }

    /// Inserts typed or pasted text into the focused text field (no-op when
    /// `PairBack` checkbox is focused).
    pub fn insert_text(&mut self, text: &str) -> bool {
        let cleaned: String = text
            .chars()
            .filter(|ch| !ch.is_control() && *ch != '\n' && *ch != '\r')
            .collect();
        if cleaned.is_empty() {
            return false;
        }
        match self.focused {
            WslSetupOptionField::RemoteName => {
                self.remote_name.push_str(&cleaned);
                true
            }
            WslSetupOptionField::WindowsRemoteName if self.pair_back => {
                self.windows_remote_name.push_str(&cleaned);
                true
            }
            WslSetupOptionField::PairBack | WslSetupOptionField::WindowsRemoteName => false,
        }
    }

    /// Deletes one character from the focused text field.
    pub fn backspace(&mut self) -> bool {
        match self.focused {
            WslSetupOptionField::RemoteName => self.remote_name.pop().is_some(),
            WslSetupOptionField::WindowsRemoteName if self.pair_back => {
                self.windows_remote_name.pop().is_some()
            }
            WslSetupOptionField::PairBack | WslSetupOptionField::WindowsRemoteName => false,
        }
    }

    /// Builds a [`WslSetupRequest`] for `distro` using the current options.
    pub fn to_request(&self, distro: &str) -> WslSetupRequest {
        let remote_name = trimmed_non_empty(&self.remote_name);
        let windows_remote_name = if self.pair_back {
            trimmed_non_empty(&self.windows_remote_name)
        } else {
            None
        };
        WslSetupRequest {
            distro: Some(distro.to_owned()),
            remote_name,
            pair_back: self.pair_back,
            windows_remote_name,
            ..WslSetupRequest::default()
        }
    }
}

/// Guarded ADR-0096 identity-consent reading (always defaults focus to Cancel).
///
/// Strictly separates WSL2 distro consent (naming the distro and virtual disk
/// for `file`) from Windows host consent (naming `"this Windows server"`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WslIdentityConsentView {
    pub distro: String,
    pub target: WslIdentityConsentTarget,
    pub kind: WslIdentityConsentKind,
    pub tier: SoftwareFallbackTier,
    pub heading: String,
    pub scope_note: String,
    pub cause: String,
    pub remediation: Option<String>,
    pub risk: &'static str,
    pub allow_label: &'static str,
    pub cancel_label: &'static str,
    /// `false` means Cancel is focused (the required default); `true` means
    /// Allow is focused.
    pub focus_allow: bool,
    pub submitting: bool,
}

/// Which guarded action confirmation is currently open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WslConfirmationKind {
    Remove {
        distro: String,
        remote_name: Option<String>,
    },
    Update {
        distro: String,
        remote_name: Option<String>,
        running: bool,
        active_sessions: usize,
    },
    SetUpAgain {
        distro: String,
        reason: WslBrokenReason,
    },
}

/// Guarded confirmation modal reading (always defaults focus to Cancel).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WslConfirmationView {
    pub kind: WslConfirmationKind,
    pub heading: String,
    pub body: String,
    pub confirm_label: &'static str,
    pub cancel_label: &'static str,
    /// `false` means Cancel is focused (the required default); `true` means
    /// the confirm action is focused.
    pub focus_confirm: bool,
}

/// Actions offered on the post-setup handoff screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WslHandoffAction {
    SwitchOutlook,
    CopyCommand,
    Done,
}

/// Post-setup handoff reading built from [`WslPostSetupHandoff`]
/// (Spec #1034 Section 8.3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WslHandoffReading {
    pub distro: String,
    pub remote_name: String,
    pub ready: bool,
    pub heading: String,
    pub summary: String,
    pub wsl_command: String,
    pub on_login_path: bool,
    pub show_command: bool,
    pub path_hint: Option<String>,
    pub pair_back_warning: Option<String>,
    pub switch_outlook_label: String,
    pub actions: Vec<WslHandoffAction>,
}

/// Severity tone for an inline feedback banner inside the WSL surface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WslNoticeTone {
    Info,
    Success,
    Warning,
    Error,
}

/// Inline status or feedback message inside the WSL surface.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WslNotice {
    pub message: String,
    pub tone: WslNoticeTone,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PendingConfirmation {
    kind: WslConfirmationKind,
    focus_confirm: bool,
}

/// Identifies one pending ADR-0096 identity consent prompt so focus always
/// resets to Cancel when a new prompt appears (including when WSL2 consent
/// finishes and Windows host consent begins as a separate step).
#[derive(Clone, Debug, Eq, PartialEq)]
struct ConsentIdentity {
    distro: String,
    target: WslIdentityConsentTarget,
    kind: WslIdentityConsentKind,
    tier: SoftwareFallbackTier,
}

impl ConsentIdentity {
    fn of(prompt: &WslIdentityConsentPrompt) -> Self {
        Self {
            distro: prompt.distro.clone(),
            target: prompt.target,
            kind: prompt.kind,
            tier: prompt.tier,
        }
    }
}

/// Pure WSL management & bootstrap flow state machine held by [`crate::client::ClientModel`].
#[derive(Clone, Debug, Default)]
pub struct WslFlow {
    snapshot: Option<WslSnapshot>,
    open: bool,
    loading: bool,
    refreshing: bool,
    selected_distro: Option<String>,
    options: WslSetupOptionsDraft,
    confirmation: Option<PendingConfirmation>,
    /// Tracks which consent prompt currently owns focus, and whether Allow
    /// (rather than Cancel) is focused. Always starts `false` (Cancel).
    consent_focus: Option<(ConsentIdentity, bool)>,
    submitting_consent: Option<ConsentIdentity>,
    /// Distros we observed in `SettingUp` or started setting up while open,
    /// so transitioning to `Completed` surfaces the post-setup handoff once.
    watching_setup: HashSet<String>,
    handoff: Option<WslPostSetupHandoff>,
    notice: Option<WslNotice>,
    asks: Vec<WslAsk>,
}

impl WslFlow {
    /// Live WSL snapshot as last heard from this machine's Server.
    pub fn snapshot(&self) -> Option<&WslSnapshot> {
        self.snapshot.as_ref()
    }

    /// Whether the WSL management surface is open.
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Whether an initial snapshot read is still in flight with no data yet.
    pub const fn is_loading(&self) -> bool {
        self.loading && self.snapshot.is_none()
    }

    /// Whether a manual refresh is currently in flight.
    pub const fn is_refreshing(&self) -> bool {
        self.refreshing
    }

    /// Inline feedback banner, if any.
    pub fn notice(&self) -> Option<&WslNotice> {
        self.notice.as_ref()
    }

    /// Clears the inline feedback banner.
    pub fn clear_notice(&mut self) {
        self.notice = None;
    }

    /// Notes that a command was copied to the clipboard.
    pub fn note_copied(&mut self, description: impl Into<String>) {
        self.notice = Some(WslNotice {
            message: format!("Copied {} to clipboard.", description.into()),
            tone: WslNoticeTone::Info,
        });
    }

    /// Drains queued Server asks to carry out through `shaman-client-runtime`.
    pub fn take_asks(&mut self) -> Vec<WslAsk> {
        std::mem::take(&mut self.asks)
    }

    fn ask(&mut self, ask: WslAsk) {
        if !self.asks.contains(&ask) {
            self.asks.push(ask);
        }
    }

    /// This Windows machine's local Server answered: read cached non-waking
    /// WSL host/distro state so Onboarding Step 1 and menus know immediately
    /// whether WSL2 distros are present.
    pub fn server_answered(&mut self) {
        if self.snapshot.is_none() {
            self.loading = true;
        }
        self.ask(WslAsk::Read { refresh: false });
    }

    /// Opens the WSL management surface and asks the Server for a fresh
    /// non-waking discovery snapshot.
    pub fn open(&mut self) {
        self.open = true;
        self.notice = None;
        self.confirmation = None;
        self.handoff = None;
        if self.snapshot.is_none() {
            self.loading = true;
        }
        self.refreshing = true;
        self.ask(WslAsk::Read { refresh: true });
        self.reconcile_selection();
        self.reconcile_consent_focus();
    }

    /// Closes the WSL management surface, clearing transient UI state while
    /// keeping the cached snapshot.
    pub fn close(&mut self) {
        self.open = false;
        self.confirmation = None;
        self.handoff = None;
        self.notice = None;
        self.options.collapse();
        self.consent_focus = None;
    }

    /// Requests a fresh non-waking discovery and running-distro update probe.
    pub fn refresh(&mut self) {
        self.refreshing = true;
        self.notice = None;
        self.ask(WslAsk::Read { refresh: true });
    }

    /// Whether modern WSL2 is ready with at least one WSL2 distribution
    /// detected (gating the Windows Onboarding Step 1 escape hatch).
    pub fn has_wsl2_distros(&self) -> bool {
        let Some(snapshot) = &self.snapshot else {
            return false;
        };
        snapshot.supported
            && matches!(snapshot.host, WslHostState::Ready { .. })
            && snapshot
                .distros
                .iter()
                .any(|distro| distro.wsl_version == 2)
    }

    /// A WSL way also exists on the Linux side of a reverse pairing.
    /// Only the supervising host has the distribution association.
    pub fn distro_for_remote(&self, name: &str) -> Option<&str> {
        self.snapshot()?
            .distros
            .iter()
            .find(|d| d.remote_name.as_deref() == Some(name))
            .map(|d| d.name.as_str())
    }

    /// Shared entry point in Look into and Remote access.
    pub fn entry_label(&self) -> &'static str {
        if self.paired_wsl_remote_count() == 0 {
            "Set up WSL…"
        } else {
            "WSL distros…"
        }
    }

    pub fn paired_wsl_remote_count(&self) -> usize {
        let Some(snapshot) = &self.snapshot else {
            return 0;
        };
        snapshot
            .distros
            .iter()
            .filter(|distro| {
                matches!(
                    distro.state,
                    WslDistroState::PairedRunning
                        | WslDistroState::PairedStopped { .. }
                        | WslDistroState::Updating { .. }
                        | WslDistroState::Broken { .. }
                )
            })
            .count()
    }

    /// Whether any paired WSL2 distro currently reports an available update.
    pub fn has_update_available(&self) -> bool {
        self.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.distros.iter().any(|distro| {
                distro
                    .update
                    .as_ref()
                    .is_some_and(|info| info.update_available)
            })
        })
    }

    /// Takes a live [`WslSnapshot`] pushed over SSE or returned by an ask.
    pub fn hear(&mut self, snapshot: WslSnapshot) {
        self.loading = false;

        // Track active setup jobs and detect transitions into Completed / Cancelled / Failed.
        for distro in &snapshot.distros {
            match &distro.state {
                WslDistroState::SettingUp { .. } => {
                    self.watching_setup.insert(distro.name.clone());
                }
                _ => {
                    if self.watching_setup.remove(&distro.name) && self.open {
                        match &distro.last_setup {
                            Some(WslSetupOutcome::Completed { handoff }) => {
                                self.handoff = Some(handoff.clone());
                                self.notice = None;
                                self.selected_distro = Some(distro.name.clone());
                                self.options.reset_values();
                            }
                            Some(WslSetupOutcome::Cancelled) => {
                                self.notice = Some(WslNotice {
                                    message: format!("Setup for {} was cancelled.", distro.name),
                                    tone: WslNoticeTone::Info,
                                });
                            }
                            Some(WslSetupOutcome::Failed { message, .. }) => {
                                self.notice = Some(WslNotice {
                                    message: format!("Setup for {} failed: {message}", distro.name),
                                    tone: WslNoticeTone::Error,
                                });
                            }
                            None => {}
                        }
                    }
                }
            }
        }

        self.snapshot = Some(snapshot);
        self.reconcile_selection();
        if self.options.expanded
            && !self
                .selected_distro()
                .is_some_and(|distro| matches!(distro.state, WslDistroState::ReadyToSetup))
        {
            self.options.collapse();
        }
        self.reconcile_consent_focus();
    }

    /// Takes the answer to a [`WslAsk`] carried out by the runtime.
    pub fn take_answer(&mut self, answer: WslAnswer) {
        match answer {
            WslAnswer::Snapshot { ask, snapshot } => {
                if matches!(ask, WslAsk::Read { .. }) {
                    self.refreshing = false;
                    self.loading = false;
                }
                if matches!(ask, WslAsk::SubmitIdentityConsent { .. }) {
                    self.submitting_consent = None;
                }
                if let WslAsk::RemoveDistro { ref distro } = ask {
                    self.notice = Some(WslNotice {
                        message: format!("Disconnected {distro} on Windows."),
                        tone: WslNoticeTone::Info,
                    });
                }
                if let WslAsk::StartDistro { ref distro } = ask {
                    self.notice = Some(WslNotice {
                        message: format!("Started {distro}."),
                        tone: WslNoticeTone::Success,
                    });
                }
                self.hear(*snapshot);
            }
            WslAnswer::SetupStarted { response, .. } => {
                self.watching_setup.insert(response.distro.clone());
                self.selected_distro = Some(response.distro.clone());
                self.options.collapse();
                self.notice = response.attached.then(|| WslNotice {
                    message: format!(
                        "Attached to setup already in progress for {}.",
                        response.distro
                    ),
                    tone: WslNoticeTone::Info,
                });
                self.hear(response.snapshot);
            }
            WslAnswer::PairedBack { response, .. } => {
                self.notice = Some(WslNotice {
                    message: format!(
                        "Paired {} back to this Windows server as {}.",
                        response.distro, response.windows_remote_name
                    ),
                    tone: WslNoticeTone::Success,
                });
                self.hear(response.snapshot);
            }
            WslAnswer::Updated { response, .. } => {
                let notice = match &response.outcome {
                    WslUpdateOutcome::Updated { to_version, .. } => {
                        let suffix = to_version
                            .as_deref()
                            .map(|version| format!(" to v{version}"))
                            .unwrap_or_default();
                        WslNotice {
                            message: format!("Updated Shaman in {}{suffix}.", response.distro),
                            tone: WslNoticeTone::Success,
                        }
                    }
                    WslUpdateOutcome::UpToDate { version } => {
                        let suffix = version
                            .as_deref()
                            .map(|v| format!(" (v{v})"))
                            .unwrap_or_default();
                        WslNotice {
                            message: format!(
                                "Shaman in {} is already up to date{suffix}.",
                                response.distro
                            ),
                            tone: WslNoticeTone::Info,
                        }
                    }
                    WslUpdateOutcome::ManualOnly { guidance } => WslNotice {
                        message: format!(
                            "{} must be updated manually: {}",
                            response.distro, guidance.message
                        ),
                        tone: WslNoticeTone::Warning,
                    },
                    WslUpdateOutcome::RolledBack { message } => WslNotice {
                        message: format!("Update in {} rolled back: {message}", response.distro),
                        tone: WslNoticeTone::Warning,
                    },
                    WslUpdateOutcome::Failed { message, .. } => WslNotice {
                        message: format!("Update in {} failed: {message}", response.distro),
                        tone: WslNoticeTone::Error,
                    },
                };
                self.notice = Some(notice);
                self.hear(response.snapshot);
            }
            WslAnswer::Failed { ask, message } => {
                if matches!(ask, WslAsk::Read { .. }) {
                    self.refreshing = false;
                    self.loading = false;
                }
                if matches!(ask, WslAsk::SubmitIdentityConsent { .. }) {
                    self.submitting_consent = None;
                }
                if let WslAsk::StartSetup(request) = &ask
                    && let Some(distro) = &request.distro
                {
                    self.watching_setup.remove(distro);
                }
                self.notice = Some(WslNotice {
                    message,
                    tone: WslNoticeTone::Error,
                });
            }
        }
    }

    /// Host-level availability reading.
    pub fn host_reading(&self) -> WslHostReading {
        let Some(snapshot) = &self.snapshot else {
            return WslHostReading::Loading;
        };
        if !snapshot.supported {
            return WslHostReading::Unsupported;
        }
        match &snapshot.host {
            WslHostState::Unsupported => WslHostReading::Unsupported,
            WslHostState::NotInstalled { detail } => WslHostReading::NotInstalled {
                detail: detail.clone(),
                summary: "WSL is not installed on this Windows machine. Install it from an elevated terminal, then restart if prompted.",
                command: WSL_INSTALL_COMMAND,
            },
            WslHostState::LegacyInboxWsl { detail } => WslHostReading::LegacyInboxWsl {
                detail: detail.clone(),
                summary: "This Windows machine is using legacy inbox WSL. Update to modern Store/MSI WSL before connecting a distro.",
                command: WSL_UPDATE_COMMAND,
            },
            WslHostState::NoDistros { wsl_version } => WslHostReading::NoDistros {
                wsl_version: wsl_version.clone(),
                summary: "WSL is installed, but no Linux distributions are installed yet. Install one, then refresh here.",
                command: WSL_INSTALL_UBUNTU_COMMAND,
            },
            WslHostState::Ready { wsl_version } => WslHostReading::Ready {
                wsl_version: wsl_version.clone(),
            },
        }
    }

    /// Presentation readings for every discovered WSL distribution.
    pub fn distros(&self) -> Vec<WslDistroReading> {
        let Some(snapshot) = &self.snapshot else {
            return Vec::new();
        };
        snapshot.distros.iter().map(distro_reading).collect()
    }

    /// Currently selected distro name, if any distros exist.
    pub fn selected_distro_name(&self) -> Option<&str> {
        self.selected_distro.as_deref()
    }

    /// Raw snapshot of the selected distro.
    pub fn selected_distro(&self) -> Option<&WslDistroSnapshot> {
        let name = self.selected_distro.as_deref()?;
        self.snapshot.as_ref()?.distro(name)
    }

    /// Presentation reading of the selected distro.
    pub fn selected_distro_reading(&self) -> Option<WslDistroReading> {
        self.selected_distro().map(distro_reading)
    }

    /// Selects a distro by name if present in the snapshot.
    pub fn select_distro(&mut self, name: &str) -> bool {
        let exists = self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.distro(name).is_some());
        if !exists {
            return false;
        }
        if self.selected_distro.as_deref() != Some(name) {
            self.selected_distro = Some(name.to_owned());
            self.options.reset_values();
            self.reconcile_consent_focus();
        }
        true
    }

    /// Moves selection to the previous distro, wrapping past the first.
    pub fn select_previous(&mut self) -> bool {
        self.move_selection(-1)
    }

    /// Moves selection to the next distro, wrapping past the last.
    pub fn select_next(&mut self) -> bool {
        self.move_selection(1)
    }

    fn move_selection(&mut self, delta: isize) -> bool {
        let Some(snapshot) = &self.snapshot else {
            return false;
        };
        if snapshot.distros.is_empty() {
            self.selected_distro = None;
            return false;
        }
        let current = self
            .selected_distro
            .as_deref()
            .and_then(|name| snapshot.distros.iter().position(|d| d.name == name))
            .unwrap_or(0);
        let len = snapshot.distros.len() as isize;
        let next = (current as isize + delta).rem_euclid(len) as usize;
        let next_name = snapshot.distros[next].name.clone();
        let changed = self.selected_distro.as_deref() != Some(next_name.as_str());
        self.selected_distro = Some(next_name);
        if changed {
            self.options.reset_values();
            self.reconcile_consent_focus();
        }
        changed
    }

    /// Lightweight secondary setup options draft.
    pub fn options(&self) -> &WslSetupOptionsDraft {
        &self.options
    }

    /// Mutable access to the lightweight secondary setup options draft.
    pub fn options_mut(&mut self) -> &mut WslSetupOptionsDraft {
        &mut self.options
    }

    /// Toggles the lightweight secondary setup options panel when the selected
    /// distro is `ReadyToSetup`.
    pub fn toggle_options(&mut self) -> bool {
        let is_ready = self
            .selected_distro()
            .is_some_and(|distro| matches!(distro.state, WslDistroState::ReadyToSetup));
        if !is_ready {
            return false;
        }
        self.options.toggle_expanded();
        true
    }

    /// Starts one-click setup for `distro` immediately using the current
    /// secondary options draft (defaulting to distro name and pair-back on).
    pub fn start_setup(&mut self, distro: &str) -> bool {
        let can_start = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.distro(distro))
            .is_some_and(|entry| matches!(entry.state, WslDistroState::ReadyToSetup));
        if !can_start {
            return false;
        }
        self.notice = None;
        self.handoff = None;
        self.confirmation = None;
        self.watching_setup.insert(distro.to_owned());
        let request = self.options.to_request(distro);
        self.options.collapse();
        self.ask(WslAsk::StartSetup(request));
        true
    }

    /// Cancels an in-flight setup job for `distro`.
    pub fn cancel_setup(&mut self, distro: &str) -> bool {
        let setting_up = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.distro(distro))
            .is_some_and(|entry| matches!(entry.state, WslDistroState::SettingUp { .. }));
        if !setting_up {
            return false;
        }
        self.notice = None;
        self.ask(WslAsk::CancelSetup {
            distro: distro.to_owned(),
        });
        true
    }

    /// Explicitly starts/wakes a stopped paired WSL2 distro.
    pub fn start_distro(&mut self, distro: &str) -> bool {
        let stopped = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.distro(distro))
            .is_some_and(|entry| matches!(entry.state, WslDistroState::PairedStopped { .. }));
        if !stopped {
            return false;
        }
        self.notice = None;
        self.ask(WslAsk::StartDistro {
            distro: distro.to_owned(),
        });
        true
    }

    /// Completes or retries reverse `WSL2 -> Windows` pair-back for a paired
    /// running distro.
    pub fn pair_back(&mut self, distro: &str, windows_remote_name: Option<String>) -> bool {
        let can_pair_back = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.distro(distro))
            .is_some_and(|entry| {
                matches!(entry.state, WslDistroState::PairedRunning) && !entry.paired_back
            });
        if !can_pair_back {
            return false;
        }
        self.notice = None;
        self.ask(WslAsk::PairBack {
            distro: distro.to_owned(),
            request: WslPairBackRequest {
                windows_remote_name: windows_remote_name.as_deref().and_then(trimmed_non_empty),
            },
        });
        true
    }

    /// Opens the guarded `Remove` confirmation (focus defaulting to Cancel)
    /// explaining the non-destructive Windows-side disconnect.
    pub fn request_remove(&mut self, distro: &str) -> bool {
        let Some(entry) = self.snapshot.as_ref().and_then(|s| s.distro(distro)) else {
            return false;
        };
        if !matches!(
            entry.state,
            WslDistroState::PairedRunning
                | WslDistroState::PairedStopped { .. }
                | WslDistroState::Broken { .. }
        ) {
            return false;
        }
        self.confirmation = Some(PendingConfirmation {
            kind: WslConfirmationKind::Remove {
                distro: entry.name.clone(),
                remote_name: entry.remote_name.clone(),
            },
            focus_confirm: false,
        });
        true
    }

    /// Requests a Windows-delegated update for `distro`.
    ///
    /// Opens a guarded confirmation (focus defaulting to Cancel) whenever the
    /// distro is currently running or has `active_sessions > 0`. When stopped
    /// with zero active sessions, dispatches the update immediately.
    pub fn request_update(&mut self, distro: &str, active_sessions: usize) -> bool {
        let Some(entry) = self.snapshot.as_ref().and_then(|s| s.distro(distro)) else {
            return false;
        };
        let running = match entry.state {
            WslDistroState::PairedRunning => true,
            WslDistroState::PairedStopped { .. } => false,
            _ => return false,
        };
        if running || active_sessions > 0 {
            self.confirmation = Some(PendingConfirmation {
                kind: WslConfirmationKind::Update {
                    distro: entry.name.clone(),
                    remote_name: entry.remote_name.clone(),
                    running,
                    active_sessions,
                },
                focus_confirm: false,
            });
        } else {
            self.notice = None;
            self.ask(WslAsk::UpdateDistro {
                distro: entry.name.clone(),
                request: WslUpdateRequest { yes: true },
            });
        }
        true
    }

    /// Opens the guarded `Set up again` confirmation (focus defaulting to
    /// Cancel) for a broken pairing whose distro still exists.
    pub fn request_set_up_again(&mut self, distro: &str) -> bool {
        let Some(entry) = self.snapshot.as_ref().and_then(|s| s.distro(distro)) else {
            return false;
        };
        let WslDistroState::Broken { reason } = &entry.state else {
            return false;
        };
        if matches!(reason, WslBrokenReason::DistroMissing) {
            return false;
        }
        self.confirmation = Some(PendingConfirmation {
            kind: WslConfirmationKind::SetUpAgain {
                distro: entry.name.clone(),
                reason: reason.clone(),
            },
            focus_confirm: false,
        });
        true
    }

    /// Active guarded confirmation, if one is open.
    pub fn confirmation(&self) -> Option<WslConfirmationView> {
        let pending = self.confirmation.as_ref()?;
        Some(confirmation_view(pending))
    }

    /// Toggles focus between Cancel and the confirm action.
    pub fn confirmation_toggle_focus(&mut self) -> bool {
        let Some(pending) = self.confirmation.as_mut() else {
            return false;
        };
        pending.focus_confirm = !pending.focus_confirm;
        true
    }

    /// Sets focus explicitly on the confirm button (`true`) or Cancel (`false`).
    pub fn confirmation_set_focus_confirm(&mut self, confirm: bool) -> bool {
        let Some(pending) = self.confirmation.as_mut() else {
            return false;
        };
        pending.focus_confirm = confirm;
        true
    }

    /// Dismisses the active confirmation without mutating anything.
    pub fn confirmation_cancel(&mut self) -> bool {
        self.confirmation.take().is_some()
    }

    /// Activates whichever button is currently focused in the confirmation:
    /// cancels when focus is on Cancel (default), or executes when focus has
    /// been moved onto the confirm action.
    pub fn confirmation_choose(&mut self) -> bool {
        let Some(pending) = self.confirmation.take() else {
            return false;
        };
        if !pending.focus_confirm {
            return true;
        }
        self.execute_confirmation(pending.kind);
        true
    }

    /// Directly executes the active confirmation (for explicit pointer click
    /// on the confirm button).
    pub fn confirmation_accept(&mut self) -> bool {
        let Some(pending) = self.confirmation.take() else {
            return false;
        };
        self.execute_confirmation(pending.kind);
        true
    }

    fn execute_confirmation(&mut self, kind: WslConfirmationKind) {
        self.notice = None;
        match kind {
            WslConfirmationKind::Remove { distro, .. } => {
                self.ask(WslAsk::RemoveDistro { distro });
            }
            WslConfirmationKind::Update { distro, .. } => {
                self.ask(WslAsk::UpdateDistro {
                    distro,
                    request: WslUpdateRequest { yes: true },
                });
            }
            WslConfirmationKind::SetUpAgain { distro, .. } => {
                self.watching_setup.insert(distro.clone());
                self.ask(WslAsk::StartSetup(WslSetupRequest {
                    distro: Some(distro),
                    reset_broken_pairing: true,
                    ..WslSetupRequest::default()
                }));
            }
        }
    }

    /// Returns the active guarded ADR-0096 identity-consent prompt if the
    /// selected distro (or any distro actively awaiting consent) is paused in
    /// [`WslSetupPhase::AwaitingIdentityConsent`].
    pub fn active_identity_consent(&self) -> Option<WslIdentityConsentView> {
        let prompt = self.pending_consent_prompt()?;
        let identity = ConsentIdentity::of(prompt);
        let focus_allow = self
            .consent_focus
            .as_ref()
            .filter(|(held, _)| *held == identity)
            .is_some_and(|(_, allow)| *allow);
        let submitting = self.submitting_consent.as_ref() == Some(&identity);
        Some(identity_consent_view(prompt, focus_allow, submitting))
    }

    /// Switches keyboard focus between Cancel and Allow on the active
    /// identity-consent prompt.
    pub fn consent_toggle_focus(&mut self) -> bool {
        let Some(prompt) = self.pending_consent_prompt().cloned() else {
            return false;
        };
        let identity = ConsentIdentity::of(&prompt);
        if self.submitting_consent.as_ref() == Some(&identity) {
            return false;
        }
        let next = match &self.consent_focus {
            Some((held, allow)) if *held == identity => !*allow,
            _ => true,
        };
        self.consent_focus = Some((identity, next));
        true
    }

    /// Explicitly sets identity-consent focus to Allow (`true`) or Cancel (`false`).
    pub fn consent_set_focus_allow(&mut self, allow: bool) -> bool {
        let Some(prompt) = self.pending_consent_prompt().cloned() else {
            return false;
        };
        let identity = ConsentIdentity::of(&prompt);
        if self.submitting_consent.as_ref() == Some(&identity) {
            return false;
        }
        self.consent_focus = Some((identity, allow));
        true
    }

    /// Activates the focused button on the active identity-consent prompt:
    /// cancels when focus is on Cancel (default), or approves `prompt.tier`
    /// for `prompt.target` when focus has been moved to Allow.
    pub fn consent_choose(&mut self) -> bool {
        let Some(prompt) = self.pending_consent_prompt().cloned() else {
            return false;
        };
        let identity = ConsentIdentity::of(&prompt);
        if self.submitting_consent.as_ref() == Some(&identity) {
            return false;
        }
        let allow = self
            .consent_focus
            .as_ref()
            .filter(|(held, _)| *held == identity)
            .is_some_and(|(_, allow)| *allow);
        self.submit_consent(&prompt, allow)
    }

    /// Cancels the active identity-consent prompt (`allow_tier: None`).
    pub fn consent_cancel(&mut self) -> bool {
        let Some(prompt) = self.pending_consent_prompt().cloned() else {
            return false;
        };
        self.submit_consent(&prompt, false)
    }

    /// Approves the active identity-consent prompt (`allow_tier: Some(tier)`),
    /// for an explicit pointer click on the Allow button.
    pub fn consent_approve(&mut self) -> bool {
        let Some(prompt) = self.pending_consent_prompt().cloned() else {
            return false;
        };
        self.submit_consent(&prompt, true)
    }

    fn submit_consent(&mut self, prompt: &WslIdentityConsentPrompt, allow: bool) -> bool {
        let identity = ConsentIdentity::of(prompt);
        if self.submitting_consent.as_ref() == Some(&identity) {
            return false;
        }
        self.submitting_consent = Some(identity);
        self.notice = None;
        self.ask(WslAsk::SubmitIdentityConsent {
            distro: prompt.distro.clone(),
            decision: WslIdentityConsentDecision {
                target: prompt.target,
                allow_tier: allow.then_some(prompt.tier),
            },
        });
        true
    }

    /// Post-setup handoff reading when a watched setup job just completed.
    pub fn handoff(&self) -> Option<WslHandoffReading> {
        self.handoff.as_ref().map(handoff_reading)
    }

    /// Dismisses the post-setup handoff screen (`Done`).
    pub fn dismiss_handoff(&mut self) -> bool {
        self.handoff.take().is_some()
    }

    fn pending_consent_prompt(&self) -> Option<&WslIdentityConsentPrompt> {
        let snapshot = self.snapshot.as_ref()?;
        if let Some(selected) = self.selected_distro()
            && let WslDistroState::SettingUp {
                phase: WslSetupPhase::AwaitingIdentityConsent { prompt },
            } = &selected.state
        {
            return Some(prompt);
        }
        snapshot
            .distros
            .iter()
            .find_map(|distro| match &distro.state {
                WslDistroState::SettingUp {
                    phase: WslSetupPhase::AwaitingIdentityConsent { prompt },
                } => Some(prompt),
                _ => None,
            })
    }

    fn reconcile_selection(&mut self) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        if let Some(selected) = &self.selected_distro
            && snapshot.distro(selected).is_some()
        {
            return;
        }
        // Prefer WSL's default (*) distro, otherwise first distro.
        self.selected_distro = snapshot
            .distros
            .iter()
            .find(|distro| distro.is_default)
            .or_else(|| snapshot.distros.first())
            .map(|distro| distro.name.clone());
    }

    fn reconcile_consent_focus(&mut self) {
        let Some(prompt) = self.pending_consent_prompt() else {
            self.consent_focus = None;
            self.submitting_consent = None;
            return;
        };
        let identity = ConsentIdentity::of(prompt);
        if self
            .consent_focus
            .as_ref()
            .is_none_or(|(held, _)| *held != identity)
        {
            // Every distinct consent prompt (including a second prompt for
            // WindowsHost after WslDistro) ALWAYS opens focused on Cancel.
            self.consent_focus = Some((identity.clone(), false));
        }
        if self
            .submitting_consent
            .as_ref()
            .is_some_and(|submitting| *submitting != identity)
        {
            self.submitting_consent = None;
        }
    }
}

fn trimmed_non_empty(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn distro_reading(distro: &WslDistroSnapshot) -> WslDistroReading {
    let is_paired = matches!(
        distro.state,
        WslDistroState::PairedRunning | WslDistroState::PairedStopped { .. }
    );
    let update_available = is_paired
        && distro
            .update
            .as_ref()
            .is_some_and(|info| info.update_available);
    let update_badge = if update_available {
        Some(
            distro
                .update
                .as_ref()
                .and_then(|info| info.target_version.as_deref())
                .map_or_else(
                    || "update available".to_owned(),
                    |version| format!("update available (v{version})"),
                ),
        )
    } else {
        None
    };

    let (status_label, status_tone, disabled, detail, copyable_command, actions) = match &distro
        .state
    {
        WslDistroState::ReadyToSetup => {
            let (detail, copyable_command) = match &distro.last_setup {
                Some(WslSetupOutcome::Failed {
                    message,
                    manual_guidance,
                    identity_problem,
                    ..
                }) => {
                    let mut text = format!("Last setup failed: {message}");
                    if let Some(problem) = identity_problem
                        && !problem.remediation.is_empty()
                    {
                        text.push_str(&format!(" ({})", problem.remediation));
                    } else if let Some(guidance) = manual_guidance {
                        text.push_str(&format!(" ({})", guidance.message));
                    }
                    let cmd = manual_guidance
                        .as_ref()
                        .and_then(|g| g.suggested_command.clone());
                    (Some(text), cmd)
                }
                Some(WslSetupOutcome::Cancelled) => {
                    (Some("Last setup was cancelled.".to_owned()), None)
                }
                _ => (None, None),
            };
            (
                "Ready to set up".to_owned(),
                None,
                false,
                detail,
                copyable_command,
                vec![WslDistroAction::SetUp, WslDistroAction::ToggleOptions],
            )
        }
        WslDistroState::SettingUp { phase } => {
            let (label, tone) = setup_phase_status(phase);
            (
                label,
                Some(tone),
                false,
                setup_phase_detail(phase),
                None,
                vec![WslDistroAction::CancelSetup],
            )
        }
        WslDistroState::PairedRunning => {
            let mut actions = Vec::new();
            if distro.remote_name.is_some() {
                actions.push(WslDistroAction::SwitchOutlook);
            }
            actions.push(WslDistroAction::Update);
            if !distro.paired_back {
                actions.push(WslDistroAction::PairBack);
            }
            actions.push(WslDistroAction::Remove);

            let (detail, copyable_command) = paired_detail(distro);
            (
                "Running".to_owned(),
                Some(StatusRole::Success),
                false,
                detail,
                copyable_command,
                actions,
            )
        }
        WslDistroState::PairedStopped { reason } => {
            let (label, tone) = match reason {
                WslStoppedKind::Dormant => ("Stopped · wakes on demand", None),
                WslStoppedKind::ExternallyStopped => {
                    ("Stopped · WSL shut down", Some(StatusRole::Warning))
                }
                WslStoppedKind::ManuallyStopped => ("Stopped manually", Some(StatusRole::Warning)),
            };
            let (detail, copyable_command) = paired_detail(distro);
            (
                label.to_owned(),
                tone,
                false,
                detail,
                copyable_command,
                vec![
                    WslDistroAction::Start,
                    WslDistroAction::Update,
                    WslDistroAction::Remove,
                ],
            )
        }
        WslDistroState::Updating { phase, detail } => {
            let label = match phase.as_deref().filter(|p| !p.trim().is_empty()) {
                Some(phase) => format!("Updating · {phase}"),
                None => "Updating…".to_owned(),
            };
            (
                label,
                Some(StatusRole::Info),
                false,
                detail.clone(),
                None,
                Vec::new(),
            )
        }
        WslDistroState::Broken { reason } => {
            let (label, detail, can_re_setup) = match reason {
                WslBrokenReason::DistroMissing => (
                    "Broken · distro missing".to_owned(),
                    format!(
                        "WSL distro {} is no longer registered on this machine. Remove this remote to clean up.",
                        distro.name
                    ),
                    false,
                ),
                WslBrokenReason::BinaryMissing { executable, detail } => (
                    "Broken · binary missing".to_owned(),
                    format!(
                        "Recorded binary {executable} is missing ({detail}). Set up again or remove this remote."
                    ),
                    true,
                ),
                WslBrokenReason::KeyMismatch { detail } => (
                    "Broken · identity key changed".to_owned(),
                    format!(
                        "The distro's server identity key does not match this pairing ({detail}). Set up again to re-pair against the current key, or remove this remote."
                    ),
                    true,
                ),
                WslBrokenReason::Revoked { detail } => (
                    "Broken · pairing revoked".to_owned(),
                    format!(
                        "The pairing was revoked by {} ({detail}). Set up again to re-pair, or remove this remote.",
                        distro.name
                    ),
                    true,
                ),
            };
            let mut actions = Vec::new();
            if can_re_setup {
                actions.push(WslDistroAction::SetUpAgain);
            }
            actions.push(WslDistroAction::Remove);
            (
                label,
                Some(StatusRole::Error),
                false,
                Some(detail),
                None,
                actions,
            )
        }
        WslDistroState::UnsupportedWsl1 => {
            let command = format!("wsl --set-version {} 2", distro.name);
            (
                "WSL1 (unsupported)".to_owned(),
                Some(StatusRole::Warning),
                true,
                Some(format!("Convert to WSL2 first: {command}")),
                Some(command),
                Vec::new(),
            )
        }
    };

    let busy = matches!(
        distro.state,
        WslDistroState::Updating { .. }
            | WslDistroState::SettingUp {
                phase: WslSetupPhase::Preflight
                    | WslSetupPhase::InstallingBinary { .. }
                    | WslSetupPhase::StartingServer
                    | WslSetupPhase::PairingToWsl
                    | WslSetupPhase::PairingBack
            }
    );

    WslDistroReading {
        name: distro.name.clone(),
        wsl_version: distro.wsl_version,
        is_default: distro.is_default,
        remote_name: distro.remote_name.clone(),
        paired_back: distro.paired_back,
        disabled,
        busy,
        status_label,
        status_tone,
        update_available,
        update_badge,
        detail,
        copyable_command,
        actions,
    }
}

fn paired_detail(distro: &WslDistroSnapshot) -> (Option<String>, Option<String>) {
    if let Some(outcome) = &distro.last_update {
        match outcome {
            WslUpdateOutcome::ManualOnly { guidance } => {
                return (
                    Some(guidance.message.clone()),
                    guidance.suggested_command.clone(),
                );
            }
            WslUpdateOutcome::RolledBack { message } => {
                return (Some(format!("Last update rolled back: {message}")), None);
            }
            WslUpdateOutcome::Failed {
                message,
                manual_guidance,
            } => {
                return (
                    Some(format!("Last update failed: {message}")),
                    manual_guidance
                        .as_ref()
                        .and_then(|g| g.suggested_command.clone()),
                );
            }
            WslUpdateOutcome::Updated { .. } | WslUpdateOutcome::UpToDate { .. } => {}
        }
    }
    if let Some(update) = &distro.update
        && let Some(guidance) = &update.manual_guidance
    {
        return (
            Some(guidance.message.clone()),
            guidance.suggested_command.clone(),
        );
    }
    if !distro.paired_back {
        if let Some(WslSetupOutcome::Completed { handoff }) = &distro.last_setup
            && let Some(error) = &handoff.pair_back_error
        {
            return (
                Some(format!(
                    "Windows can reach {}, but reverse pair-back failed: {error}",
                    distro.name
                )),
                None,
            );
        }
        return (
            Some("One-way pairing; pair back to let WSL2 reach Windows workspaces.".to_owned()),
            None,
        );
    }
    (None, None)
}

fn setup_phase_status(phase: &WslSetupPhase) -> (String, StatusRole) {
    match phase {
        WslSetupPhase::Preflight => ("Checking distro…".to_owned(), StatusRole::Info),
        WslSetupPhase::InstallingBinary {
            bytes_downloaded,
            total_bytes,
            ..
        } => {
            let progress = match (bytes_downloaded, total_bytes) {
                (Some(done), Some(total)) if *total > 0 => {
                    let pct = ((*done as u128 * 100) / (*total as u128)).min(100);
                    format!("Installing Shaman… {pct}%")
                }
                _ => "Installing Shaman…".to_owned(),
            };
            (progress, StatusRole::Info)
        }
        WslSetupPhase::AwaitingIdentityConsent { .. } => (
            "Waiting for identity consent".to_owned(),
            StatusRole::Warning,
        ),
        WslSetupPhase::StartingServer => ("Starting server…".to_owned(), StatusRole::Info),
        WslSetupPhase::PairingToWsl => ("Pairing to WSL2…".to_owned(), StatusRole::Info),
        WslSetupPhase::PairingBack => ("Pairing back to Windows…".to_owned(), StatusRole::Info),
    }
}

fn setup_phase_detail(phase: &WslSetupPhase) -> Option<String> {
    match phase {
        WslSetupPhase::InstallingBinary { detail, .. } => detail.clone(),
        _ => None,
    }
}

fn identity_consent_view(
    prompt: &WslIdentityConsentPrompt,
    focus_allow: bool,
    submitting: bool,
) -> WslIdentityConsentView {
    let (heading, scope_note, risk) = match prompt.target {
        WslIdentityConsentTarget::WslDistro => (
            format!("Identity key for WSL2 distro {}", prompt.distro),
            format!(
                "Applies only to the Shaman server inside WSL2 distro {}. Windows host settings are not changed.",
                prompt.distro
            ),
            wsl_risk_for_tier(prompt.tier),
        ),
        WslIdentityConsentTarget::WindowsHost => (
            "Identity key for this Windows server".to_owned(),
            "Applies only to this Windows server (separate from any WSL2 distro).".to_owned(),
            risk_for_tier(prompt.tier),
        ),
    };

    let remediation = match prompt.kind {
        WslIdentityConsentKind::FallbackEligible => prompt.remediation.clone(),
        WslIdentityConsentKind::LinuxTpmPermissionDenied => {
            let tss_note = prompt.remediation.clone().unwrap_or_else(|| {
                "Add your Linux user to the tss group to access /dev/tpmrm0, or allow a software-backed key below.".to_owned()
            });
            Some(tss_note)
        }
        WslIdentityConsentKind::StoreRefusedFallback => {
            let store_note = prompt.remediation.clone().unwrap_or_else(|| {
                match prompt.target {
                    WslIdentityConsentTarget::WslDistro => format!(
                        "The platform credential store in {} did not answer. Shaman will not silently downgrade; confirm below if you want to store the key in an owner-only file in this distro's virtual disk instead.",
                        prompt.distro
                    ),
                    WslIdentityConsentTarget::WindowsHost => {
                        "The Windows credential store did not answer. Shaman will not silently downgrade; confirm below if you want to store the key in an owner-only file on this Windows server instead.".to_owned()
                    }
                }
            });
            Some(store_note)
        }
    };

    let allow_label = match prompt.tier {
        SoftwareFallbackTier::System => "Use platform credential store",
        SoftwareFallbackTier::File | SoftwareFallbackTier::Unknown => "Use owner-only file",
    };

    WslIdentityConsentView {
        distro: prompt.distro.clone(),
        target: prompt.target,
        kind: prompt.kind,
        tier: prompt.tier,
        heading,
        scope_note,
        cause: prompt.cause.clone(),
        remediation,
        risk,
        allow_label,
        cancel_label: "Cancel",
        focus_allow,
        submitting,
    }
}

pub(crate) fn removal_effects(distro: &str) -> String {
    format!(
        "Windows stops supervising {distro} and forgets the association without waking the distribution. The Linux installation, sessions, database, identity key, listener and any reverse pairing are left untouched."
    )
}

fn confirmation_view(pending: &PendingConfirmation) -> WslConfirmationView {
    match &pending.kind {
        WslConfirmationKind::Remove {
            distro,
            remote_name,
        } => {
            let target = remote_name.as_deref().unwrap_or(distro.as_str());
            WslConfirmationView {
                kind: pending.kind.clone(),
                heading: format!("Remove WSL2 remote {target}?"),
                body: format!(
                    "This ends the pairing with {target} on Windows. {}",
                    removal_effects(distro)
                ),
                confirm_label: "Remove",
                cancel_label: "Cancel",
                focus_confirm: pending.focus_confirm,
            }
        }
        WslConfirmationKind::Update {
            distro,
            running,
            active_sessions,
            ..
        } => {
            let body = if *active_sessions > 0 {
                let word = if *active_sessions == 1 {
                    "active session"
                } else {
                    "active sessions"
                };
                format!(
                    "Updating restarts the Shaman server inside {distro} and will interrupt {active_sessions} {word}."
                )
            } else if *running {
                format!("Updating restarts the running Shaman server inside {distro}.")
            } else {
                format!("Update the Shaman binary inside {distro}?")
            };
            WslConfirmationView {
                kind: pending.kind.clone(),
                heading: format!("Update Shaman in {distro}?"),
                body,
                confirm_label: "Update",
                cancel_label: "Cancel",
                focus_confirm: pending.focus_confirm,
            }
        }
        WslConfirmationKind::SetUpAgain { distro, reason } => {
            let cause = match reason {
                WslBrokenReason::BinaryMissing { .. } => "the recorded Linux binary is missing",
                WslBrokenReason::KeyMismatch { .. } => "the distro's identity key changed",
                WslBrokenReason::Revoked { .. } => "the previous pairing was revoked",
                WslBrokenReason::DistroMissing => "the distro was missing",
            };
            WslConfirmationView {
                kind: pending.kind.clone(),
                heading: format!("Set up {distro} again?"),
                body: format!(
                    "This removes the broken pairing on Windows ({cause}) and re-pairs against {distro}'s current identity key."
                ),
                confirm_label: "Set up again",
                cancel_label: "Cancel",
                focus_confirm: pending.focus_confirm,
            }
        }
    }
}

fn handoff_reading(handoff: &WslPostSetupHandoff) -> WslHandoffReading {
    let path_hint = (!handoff.on_login_path).then(|| {
        format!(
            "~/.local/bin is not on {}'s login PATH yet. Add `export PATH=\"$HOME/.local/bin:$PATH\"` to your shell profile to run `shaman` directly.",
            handoff.distro
        )
    });
    let pair_back_warning = handoff.pair_back_error.as_ref().map(|error| {
        format!(
            "Windows can reach {}, but reverse pair-back failed: {error}. You can retry pair back from the distro list.",
            handoff.remote_name
        )
    });

    let (heading, summary, show_command, actions) = if handoff.has_ready_provider {
        let count_phrase = match handoff.enabled_available_providers {
            Some(1) => "1 enabled provider is ready".to_owned(),
            Some(count) => format!("{count} enabled providers are ready"),
            None => "Providers are ready".to_owned(),
        };
        let mut actions = vec![WslHandoffAction::SwitchOutlook];
        if !handoff.on_login_path {
            actions.push(WslHandoffAction::CopyCommand);
        }
        actions.push(WslHandoffAction::Done);
        (
            format!("{} is ready", handoff.remote_name),
            format!(
                "{count_phrase} in {}. Switch outlook to {} to start working there.",
                handoff.distro, handoff.remote_name
            ),
            !handoff.on_login_path,
            actions,
        )
    } else {
        let intro = if handoff.provider_probe_error.is_some() {
            format!(
                "Could not verify providers in {} yet. Run the command below to complete onboarding, enable providers, and configure workspace roots inside WSL2.",
                handoff.distro
            )
        } else {
            format!(
                "No enabled available providers were found in {} yet. Run the command below to complete onboarding, enable providers, and configure workspace roots inside WSL2.",
                handoff.distro
            )
        };
        (
            format!("{} is paired", handoff.remote_name),
            intro,
            true,
            vec![
                WslHandoffAction::SwitchOutlook,
                WslHandoffAction::CopyCommand,
                WslHandoffAction::Done,
            ],
        )
    };

    WslHandoffReading {
        distro: handoff.distro.clone(),
        remote_name: handoff.remote_name.clone(),
        ready: handoff.has_ready_provider,
        heading,
        summary,
        wsl_command: handoff.wsl_command.clone(),
        on_login_path: handoff.on_login_path,
        show_command,
        path_hint,
        pair_back_warning,
        switch_outlook_label: format!("Switch outlook to {}", handoff.remote_name),
        actions,
    }
}
