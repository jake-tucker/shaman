//! Throwaway prototype for #916 (Map #904): Three structurally distinct variants of Desktop Settings
//! with `General` and `Providers` tabs, two-column master-detail Native + ACP Provider management,
//! the ACP Registry browser, and the Manual ACP Provider form (including masked `acp.env` editing).
//!
//! Plan: three structural variants switchable via the floating bottom bar (or posed directly via
//! `proto-acp-*` scenes in `SCENES`), living inside the real `shaman-desktop` window:
//! - Variant A: Top segmented tabs (`General` / `Providers`, widening `680` -> `900×640`) + in-sheet drill-in.
//! - Variant B: Unified left navigation rail (`900×640`, no width jump) + inline workspace on the right.
//! - Variant C: Full-width underline tabs + top action strip + stacked modal dialogs for Registry & Manual form.
//!
//! Throwaway code — never merged to `main`; compiled in debug/test builds only.

use rune::{
    Cursor, El, Key as RuneKey, KeyEvent, LiveRegion, ScrollSpec, TextEdit, TextStyle, Tx, col, el,
    icon, row, text,
};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, ControlSize, Field, IconButton, IconButtonVariant,
    Kit, SegmentedMetrics, Spinner, Switch, TextInput, glyphs,
};
use shaman_client_model::chord::Key as ModelKey;

use crate::chords::{bare_chord, format_chord, tooltip_with_chord};
use crate::composer::bare;
use crate::icons;
use crate::settings::{SHEET_MARGIN, SHEET_MAX_WIDTH, STACK_THRESHOLD};
use crate::window::Window;

/// Nerd Fonts `cod-plug` (`U+EB2D`): the shared ACP Provider glyph decided in #908 / #914.
const ACP_PLUG_GLYPH: char = '\u{eb2d}';

/// Wide sheet dimensions matching the existing `Agent` picker's ergonomics (`900×640`, per #914).
const WIDE_SHEET_WIDTH: f32 = 900.0;
const WIDE_SHEET_HEIGHT: f32 = 640.0;

/// Width below which the two-column Providers layout collapses to a single stacked column.
const TWO_COLUMN_FLOOR: f32 = 640.0;

/// Left column width in two-column Providers & Registry views.
const LIST_PANE_WIDTH: f32 = 276.0;

/// Narrower left rail width in Variant B's unified navigation rail.
const RAIL_WIDTH: f32 = 248.0;

/// Focused stacked dialog width for Variant C's Manual ACP form.
const MANUAL_MODAL_WIDTH: f32 = 580.0;

/// Confirmation dialog width matching `dialogs/delete.rs`.
const CONFIRM_DIALOG_WIDTH: f32 = 440.0;

/// Narrowed Settings footer note covering only what remains TUI-only (per #914).
const NARROWED_FOOT_NOTE: &str =
    "Serving, workspace roots, and derivation settings are changed in the TUI.";

/// The three structurally distinct UI variants being evaluated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ProtoVariant {
    /// Header segmented tabs (`General` | `Providers`, widening `680` -> `900`) + in-sheet `← Providers` drill-in.
    #[default]
    A,
    /// Persistent left navigation rail (`900×640` steady frame) + inline Registry & Manual form in the right pane.
    B,
    /// Full-width underline tabs + top action toolbar + stacked modal dialogs for Registry and Manual ACP form.
    C,
}

impl ProtoVariant {
    pub(crate) fn label(self) -> &'static str {
        match self {
            ProtoVariant::A => "A · Segmented tabs + in-sheet",
            ProtoVariant::B => "B · Unified rail + inline",
            ProtoVariant::C => "C · Underline tabs + modals",
        }
    }

    pub(crate) fn prev(self) -> Self {
        match self {
            ProtoVariant::A => ProtoVariant::C,
            ProtoVariant::B => ProtoVariant::A,
            ProtoVariant::C => ProtoVariant::B,
        }
    }

    pub(crate) fn next(self) -> Self {
        match self {
            ProtoVariant::A => ProtoVariant::B,
            ProtoVariant::B => ProtoVariant::C,
            ProtoVariant::C => ProtoVariant::A,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SettingsTab {
    General,
    #[default]
    Providers,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ProvidersSubview {
    #[default]
    Detail,
    Registry,
    ManualForm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InstallChannel {
    Binary,
    Npx,
    Uvx,
}

impl InstallChannel {
    fn label(self) -> &'static str {
        match self {
            InstallChannel::Binary => "binary",
            InstallChannel::Npx => "npx",
            InstallChannel::Uvx => "uvx",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProviderSource {
    Native,
    Registry {
        version: String,
        channel: InstallChannel,
        available_channels: Vec<InstallChannel>,
        checksum_verified: bool,
        update_available: Option<String>,
    },
    Manual {
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        shadowed: Option<String>,
    },
    Detected {
        path: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Availability {
    Ready,
    Unavailable { reason: String, fix: String },
}

#[derive(Clone, Debug)]
pub(crate) struct PostureChoice {
    pub(crate) words: &'static str,
    pub(crate) meaning: &'static str,
    pub(crate) native: &'static str,
}

#[derive(Clone, Debug)]
pub(crate) struct PostureDimension {
    pub(crate) label: &'static str,
    pub(crate) choices: Vec<PostureChoice>,
    pub(crate) selected: usize,
    pub(crate) default_index: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct ProtoProvider {
    pub(crate) id: String,
    pub(crate) display_name: String,
    pub(crate) enabled: bool,
    pub(crate) source: ProviderSource,
    pub(crate) availability: Availability,
    pub(crate) posture: Vec<PostureDimension>,
    /// Codex-only extra setting to prove full `SettingGroup::Providers` parity.
    pub(crate) reasoning_summary: Option<(usize, usize)>,
}

impl ProtoProvider {
    fn is_native(&self) -> bool {
        matches!(self.source, ProviderSource::Native)
    }

    fn is_detected_unenabled(&self) -> bool {
        matches!(self.source, ProviderSource::Detected { .. }) && !self.enabled
    }

    fn source_summary(&self) -> String {
        match &self.source {
            ProviderSource::Native => "Native".to_owned(),
            ProviderSource::Registry {
                version, channel, ..
            } => format!("Registry v{version} · {}", channel.label()),
            ProviderSource::Manual { .. } => "Manual".to_owned(),
            ProviderSource::Detected { .. } => "Detected on PATH".to_owned(),
        }
    }

    fn glyph_char(&self) -> char {
        shaman_icons::provider_glyph(&self.id).unwrap_or(ACP_PLUG_GLYPH)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ProtoRegistryEntry {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) description: String,
    pub(crate) author: String,
    pub(crate) available_channels: Vec<InstallChannel>,
    pub(crate) selected_channel: InstallChannel,
    pub(crate) installed_version: Option<String>,
    pub(crate) binary_has_sha256: bool,
    pub(crate) quarantine_reason: Option<String>,
    pub(crate) platform_supported: bool,
    pub(crate) platform_note: Option<String>,
    pub(crate) installing: bool,
}

impl ProtoRegistryEntry {
    fn has_update(&self) -> bool {
        self.installed_version
            .as_deref()
            .is_some_and(|v| v != self.version)
    }

    fn unverified_selected_channel(&self) -> bool {
        self.selected_channel == InstallChannel::Binary && !self.binary_has_sha256
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ProtoRegistryState {
    pub(crate) search: TextEdit,
    pub(crate) stale_offline: bool,
    pub(crate) cache_age: String,
    pub(crate) entries: Vec<ProtoRegistryEntry>,
    pub(crate) selected_id: String,
    pub(crate) quarantine_confirming: bool,
    pub(crate) install_error: Option<String>,
}

impl Default for ProtoRegistryState {
    fn default() -> Self {
        Self {
            search: TextEdit::default(),
            stale_offline: false,
            cache_age: "2 hours ago".to_owned(),
            entries: sample_registry_entries(),
            selected_id: "augment".to_owned(),
            quarantine_confirming: false,
            install_error: None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ProtoEnvRow {
    pub(crate) key: TextEdit,
    pub(crate) value: TextEdit,
    pub(crate) revealed: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ProtoManualFormState {
    pub(crate) editing_existing: bool,
    pub(crate) id: TextEdit,
    pub(crate) display_name: TextEdit,
    pub(crate) command: TextEdit,
    pub(crate) args: Vec<TextEdit>,
    pub(crate) env: Vec<ProtoEnvRow>,
    pub(crate) reveal_all: bool,
    pub(crate) validation_shown: bool,
    pub(crate) conflict_error: Option<String>,
}

impl Default for ProtoManualFormState {
    fn default() -> Self {
        Self::for_create()
    }
}

impl ProtoManualFormState {
    pub(crate) fn for_create() -> Self {
        Self {
            editing_existing: false,
            id: TextEdit::new(""),
            display_name: TextEdit::new(""),
            command: TextEdit::new(""),
            args: vec![TextEdit::new("acp")],
            env: vec![ProtoEnvRow {
                key: TextEdit::new("MY_AGENT_API_KEY"),
                value: TextEdit::new(""),
                revealed: false,
            }],
            reveal_all: false,
            validation_shown: false,
            conflict_error: None,
        }
    }

    pub(crate) fn for_provider(provider: &ProtoProvider) -> Self {
        let (command, args, env) = match &provider.source {
            ProviderSource::Manual {
                command, args, env, ..
            } => (command.clone(), args.clone(), env.clone()),
            _ => (String::new(), Vec::new(), Vec::new()),
        };
        let mut id = TextEdit::new(&provider.id);
        id.focused = false;
        Self {
            editing_existing: true,
            id,
            display_name: TextEdit::new(&provider.display_name),
            command: TextEdit::new(&command),
            args: args.iter().map(|a| TextEdit::new(a)).collect(),
            env: env
                .iter()
                .map(|(k, v)| ProtoEnvRow {
                    key: TextEdit::new(k),
                    value: TextEdit::new(v),
                    revealed: false,
                })
                .collect(),
            reveal_all: false,
            validation_shown: false,
            conflict_error: None,
        }
    }

    fn id_error(&self) -> Option<&'static str> {
        if self.editing_existing {
            return None;
        }
        let id = self.id.text.trim();
        if id.is_empty() {
            return Some("ID is required.");
        }
        if matches!(id, "codex" | "claude" | "copilot") {
            return Some("Reserved for a built-in native provider.");
        }
        if id.len() > 64 {
            return Some("ID must be 64 characters or fewer.");
        }
        let mut chars = id.chars();
        let first_ok = chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
        let rest_ok =
            chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        if !first_ok || !rest_ok {
            return Some(
                "Use lowercase letters, digits, '-' or '_', starting with a letter or digit.",
            );
        }
        None
    }

    fn command_error(&self) -> Option<&'static str> {
        let cmd = self.command.text.trim();
        if cmd.is_empty() {
            return Some("Command is required.");
        }
        if (cmd.contains('/') || cmd.contains('\\'))
            && !(cmd.starts_with('/') || cmd.starts_with("\\\\") || cmd.get(1..2) == Some(":"))
        {
            return Some(
                "Use an absolute path or a bare command name on PATH (no relative paths).",
            );
        }
        None
    }

    fn env_key_error(&self, idx: usize) -> Option<&'static str> {
        let row = self.env.get(idx)?;
        let key = row.key.text.trim();
        if key.is_empty() && row.value.text.is_empty() {
            return None;
        }
        if key.is_empty() {
            return Some("Variable name is required.");
        }
        let upper = key.to_ascii_uppercase();
        if matches!(
            upper.as_str(),
            "PATH" | "LD_PRELOAD" | "DYLD_INSERT_LIBRARIES" | "SHAMAN_TOKEN"
        ) {
            return Some("This environment variable is blocked for safety.");
        }
        if key.contains('=') || key.contains(char::is_whitespace) {
            return Some("Variable name cannot contain '=' or spaces.");
        }
        None
    }

    fn has_any_error(&self) -> bool {
        self.id_error().is_some()
            || self.command_error().is_some()
            || (0..self.env.len()).any(|i| self.env_key_error(i).is_some())
    }

    fn any_field_focused(&self) -> bool {
        self.id.focused
            || self.display_name.focused
            || self.command.focused
            || self.args.iter().any(|a| a.focused)
            || self.env.iter().any(|e| e.key.focused || e.value.focused)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ProtoConfirmDialog {
    pub(crate) provider_id: String,
    pub(crate) provider_name: String,
    pub(crate) is_uninstall: bool,
    pub(crate) reverts_to: Option<String>,
    pub(crate) conflict_409: Option<String>,
}

/// Complete in-memory state for the throwaway desktop ACP Providers prototype.
#[derive(Clone, Debug)]
pub(crate) struct ProtoAcpState {
    pub(crate) open: bool,
    pub(crate) variant: ProtoVariant,
    pub(crate) tab: SettingsTab,
    pub(crate) subview: ProvidersSubview,
    pub(crate) narrow_preview: bool,
    pub(crate) providers: Vec<ProtoProvider>,
    pub(crate) selected_provider_id: String,
    pub(crate) checking_updates: bool,
    pub(crate) checking_availability: bool,
    pub(crate) drain_notice: Option<String>,
    pub(crate) registry: ProtoRegistryState,
    pub(crate) manual_form: ProtoManualFormState,
    pub(crate) confirm_dialog: Option<ProtoConfirmDialog>,
    pub(crate) show_switcher: bool,
}

impl Default for ProtoAcpState {
    fn default() -> Self {
        Self {
            open: false,
            variant: ProtoVariant::A,
            tab: SettingsTab::Providers,
            subview: ProvidersSubview::Detail,
            narrow_preview: false,
            providers: sample_providers(),
            selected_provider_id: "opencode".to_owned(),
            checking_updates: false,
            checking_availability: false,
            drain_notice: None,
            registry: ProtoRegistryState::default(),
            manual_form: ProtoManualFormState::default(),
            confirm_dialog: None,
            show_switcher: true,
        }
    }
}

impl ProtoAcpState {
    pub(crate) fn pose(variant: ProtoVariant) -> Self {
        Self {
            open: true,
            variant,
            ..Self::default()
        }
    }

    fn selected_provider(&self) -> Option<&ProtoProvider> {
        self.providers
            .iter()
            .find(|p| p.id == self.selected_provider_id)
            .or_else(|| self.providers.first())
    }

    fn any_text_focused(&self) -> bool {
        self.registry.search.focused || self.manual_form.any_field_focused()
    }
}

fn acp_posture_dimension(selected: usize) -> PostureDimension {
    PostureDimension {
        label: "Permissions",
        choices: vec![
            PostureChoice {
                words: "Ask before acting",
                meaning: "Prompt before running commands or editing files",
                native: "ask",
            },
            PostureChoice {
                words: "Decline without asking",
                meaning: "Auto-decline permission requests instead of prompting",
                native: "dontAsk",
            },
            PostureChoice {
                words: "Allow everything",
                meaning: "Approve every tool request without asking",
                native: "allowAll",
            },
        ],
        selected,
        default_index: 0,
    }
}

fn sample_providers() -> Vec<ProtoProvider> {
    vec![
        ProtoProvider {
            id: "codex".to_owned(),
            display_name: "Codex".to_owned(),
            enabled: true,
            source: ProviderSource::Native,
            availability: Availability::Ready,
            posture: vec![
                PostureDimension {
                    label: "Approval policy",
                    choices: vec![
                        PostureChoice {
                            words: "Ask on untrusted commands",
                            meaning: "Prompt before commands outside the trusted set",
                            native: "untrusted",
                        },
                        PostureChoice {
                            words: "Ask only on failure",
                            meaning: "Run inside the sandbox; ask if escalation is needed",
                            native: "on-failure",
                        },
                        PostureChoice {
                            words: "Ask when requested",
                            meaning: "Let the agent decide when to ask for approval",
                            native: "on-request",
                        },
                        PostureChoice {
                            words: "Never ask",
                            meaning: "Never pause for confirmation",
                            native: "never",
                        },
                    ],
                    selected: 2,
                    default_index: 2,
                },
                PostureDimension {
                    label: "Sandbox",
                    choices: vec![
                        PostureChoice {
                            words: "Read-only",
                            meaning: "Can inspect files but cannot modify the workspace",
                            native: "read-only",
                        },
                        PostureChoice {
                            words: "Workspace write",
                            meaning: "Can edit files in the workspace; network blocked",
                            native: "workspace-write",
                        },
                        PostureChoice {
                            words: "Full access",
                            meaning: "No filesystem or network sandbox",
                            native: "danger-full-access",
                        },
                    ],
                    selected: 1,
                    default_index: 1,
                },
            ],
            reasoning_summary: Some((1, 0)),
        },
        ProtoProvider {
            id: "copilot".to_owned(),
            display_name: "Copilot".to_owned(),
            enabled: true,
            source: ProviderSource::Native,
            availability: Availability::Unavailable {
                reason: "Not signed in to GitHub Copilot".to_owned(),
                fix: "Run copilot auth login in a terminal, then re-check.".to_owned(),
            },
            posture: vec![PostureDimension {
                label: "Permissions",
                choices: vec![
                    PostureChoice {
                        words: "Ask before acting",
                        meaning: "Prompt before running commands or editing files",
                        native: "ask",
                    },
                    PostureChoice {
                        words: "Allow everything",
                        meaning: "Approve all tool calls automatically",
                        native: "allowAll",
                    },
                ],
                selected: 0,
                default_index: 0,
            }],
            reasoning_summary: None,
        },
        ProtoProvider {
            id: "claude".to_owned(),
            display_name: "Claude".to_owned(),
            enabled: false,
            source: ProviderSource::Native,
            availability: Availability::Ready,
            posture: vec![PostureDimension {
                label: "Permission mode",
                choices: vec![
                    PostureChoice {
                        words: "Ask before acting",
                        meaning: "Prompt before commands and file edits",
                        native: "default",
                    },
                    PostureChoice {
                        words: "Accept file edits",
                        meaning: "Auto-approve edits; still ask before commands",
                        native: "acceptEdits",
                    },
                    PostureChoice {
                        words: "Decline without asking",
                        meaning: "Reject actions that would require approval",
                        native: "dontAsk",
                    },
                    PostureChoice {
                        words: "Bypass permissions",
                        meaning: "Run all tools without confirmation",
                        native: "bypassPermissions",
                    },
                ],
                selected: 0,
                default_index: 0,
            }],
            reasoning_summary: None,
        },
        ProtoProvider {
            id: "opencode".to_owned(),
            display_name: "OpenCode".to_owned(),
            enabled: true,
            source: ProviderSource::Registry {
                version: "1.4.2".to_owned(),
                channel: InstallChannel::Binary,
                available_channels: vec![InstallChannel::Binary, InstallChannel::Npx],
                checksum_verified: true,
                update_available: Some("1.5.0".to_owned()),
            },
            availability: Availability::Ready,
            posture: vec![acp_posture_dimension(0)],
            reasoning_summary: None,
        },
        ProtoProvider {
            id: "goose".to_owned(),
            display_name: "Goose".to_owned(),
            enabled: true,
            source: ProviderSource::Manual {
                command: "/usr/local/bin/goose".to_owned(),
                args: vec!["acp".to_owned(), "--profile".to_owned(), "work".to_owned()],
                env: vec![
                    ("GOOSE_PROVIDER".to_owned(), "openai".to_owned()),
                    (
                        "OPENAI_API_KEY".to_owned(),
                        "sk-proj-demo-9f8e7d6c5b4a3210".to_owned(),
                    ),
                ],
                shadowed: Some("Registry v1.1.0 · binary".to_owned()),
            },
            availability: Availability::Ready,
            posture: vec![acp_posture_dimension(1)],
            reasoning_summary: None,
        },
        ProtoProvider {
            id: "qwen-code".to_owned(),
            display_name: "Qwen Code".to_owned(),
            enabled: true,
            source: ProviderSource::Registry {
                version: "0.4.0".to_owned(),
                channel: InstallChannel::Binary,
                available_channels: vec![InstallChannel::Binary, InstallChannel::Npx],
                checksum_verified: false,
                update_available: None,
            },
            availability: Availability::Ready,
            posture: vec![acp_posture_dimension(0)],
            reasoning_summary: None,
        },
        ProtoProvider {
            id: "gemini".to_owned(),
            display_name: "Gemini CLI".to_owned(),
            enabled: true,
            source: ProviderSource::Registry {
                version: "0.9.1".to_owned(),
                channel: InstallChannel::Npx,
                available_channels: vec![InstallChannel::Npx],
                checksum_verified: true,
                update_available: None,
            },
            availability: Availability::Unavailable {
                reason: "Missing toolchain: npx was not found on PATH".to_owned(),
                fix: "Install Node.js 20 or newer so npx is on PATH, then re-check.".to_owned(),
            },
            posture: vec![acp_posture_dimension(0)],
            reasoning_summary: None,
        },
        ProtoProvider {
            id: "antigravity-cli".to_owned(),
            display_name: "Antigravity CLI".to_owned(),
            enabled: false,
            source: ProviderSource::Detected {
                path: "/Users/jake/.local/bin/agy".to_owned(),
            },
            availability: Availability::Ready,
            posture: vec![acp_posture_dimension(0)],
            reasoning_summary: None,
        },
        ProtoProvider {
            id: "fast-agent".to_owned(),
            display_name: "Fast Agent".to_owned(),
            enabled: false,
            source: ProviderSource::Detected {
                path: "/opt/homebrew/bin/fast-agent".to_owned(),
            },
            availability: Availability::Ready,
            posture: vec![acp_posture_dimension(0)],
            reasoning_summary: None,
        },
    ]
}

fn sample_registry_entries() -> Vec<ProtoRegistryEntry> {
    vec![
        ProtoRegistryEntry {
            id: "opencode".to_owned(),
            name: "OpenCode".to_owned(),
            version: "1.5.0".to_owned(),
            description: "Open-source terminal coding agent with multi-provider models and full ACP config options.".to_owned(),
            author: "Anomaly".to_owned(),
            available_channels: vec![InstallChannel::Binary, InstallChannel::Npx],
            selected_channel: InstallChannel::Binary,
            installed_version: Some("1.4.2".to_owned()),
            binary_has_sha256: true,
            quarantine_reason: None,
            platform_supported: true,
            platform_note: None,
            installing: false,
        },
        ProtoRegistryEntry {
            id: "augment".to_owned(),
            name: "Augment Agent".to_owned(),
            version: "0.12.3".to_owned(),
            description: "Context-engine coding agent over local stdio ACP with fast codebase indexing.".to_owned(),
            author: "Augment Code".to_owned(),
            available_channels: vec![InstallChannel::Binary, InstallChannel::Npx, InstallChannel::Uvx],
            selected_channel: InstallChannel::Binary,
            installed_version: None,
            binary_has_sha256: true,
            quarantine_reason: None,
            platform_supported: true,
            platform_note: None,
            installing: false,
        },
        ProtoRegistryEntry {
            id: "qwen-code".to_owned(),
            name: "Qwen Code".to_owned(),
            version: "0.4.0".to_owned(),
            description: "Qwen coding agent for local repositories over ACP stdio.".to_owned(),
            author: "QwenLM".to_owned(),
            available_channels: vec![InstallChannel::Binary, InstallChannel::Npx],
            selected_channel: InstallChannel::Binary,
            installed_version: Some("0.4.0".to_owned()),
            binary_has_sha256: false,
            quarantine_reason: None,
            platform_supported: true,
            platform_note: None,
            installing: false,
        },
        ProtoRegistryEntry {
            id: "gemini".to_owned(),
            name: "Gemini CLI".to_owned(),
            version: "0.9.1".to_owned(),
            description: "Google Gemini CLI agent running over local ACP stdio.".to_owned(),
            author: "Google".to_owned(),
            available_channels: vec![InstallChannel::Npx],
            selected_channel: InstallChannel::Npx,
            installed_version: Some("0.9.1".to_owned()),
            binary_has_sha256: true,
            quarantine_reason: None,
            platform_supported: true,
            platform_note: None,
            installing: false,
        },
        ProtoRegistryEntry {
            id: "sketchy-acp".to_owned(),
            name: "Sketchy Agent".to_owned(),
            version: "0.2.1".to_owned(),
            description: "Community ACP wrapper under registry quarantine review.".to_owned(),
            author: "Unknown".to_owned(),
            available_channels: vec![InstallChannel::Binary],
            selected_channel: InstallChannel::Binary,
            installed_version: None,
            binary_has_sha256: false,
            quarantine_reason: Some(
                "Upstream repository transferred ownership; binary checksums are pending re-verification by the ACP Registry maintainers.".to_owned(),
            ),
            platform_supported: true,
            platform_note: None,
            installing: false,
        },
        ProtoRegistryEntry {
            id: "linux-runner".to_owned(),
            name: "Linux-Only Runner".to_owned(),
            version: "1.0.0".to_owned(),
            description: "Sandbox-native Linux container coding agent over ACP.".to_owned(),
            author: "Example Labs".to_owned(),
            available_channels: vec![InstallChannel::Binary],
            selected_channel: InstallChannel::Binary,
            installed_version: None,
            binary_has_sha256: true,
            quarantine_reason: None,
            platform_supported: false,
            platform_note: Some(
                "Not supported on macOS (arm64) — Linux x86_64 glibc binary only.".to_owned(),
            ),
            installing: false,
        },
    ]
}

fn proto_key_preview(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !window.prototype_acp.open {
        return false;
    }
    if ev.key == RuneKey::Escape && bare(ev.mods) {
        if !tx.key_repeat() {
            if window.prototype_acp.confirm_dialog.is_some() {
                window.prototype_acp.confirm_dialog = None;
            } else if window.prototype_acp.subview != ProvidersSubview::Detail {
                window.prototype_acp.subview = ProvidersSubview::Detail;
                window.prototype_acp.registry.quarantine_confirming = false;
            } else {
                window.prototype_acp.open = false;
            }
        }
        return true;
    }
    if !window.prototype_acp.any_text_focused() && bare(ev.mods) {
        match ev.key {
            RuneKey::Left => {
                window.prototype_acp.variant = window.prototype_acp.variant.prev();
                return true;
            }
            RuneKey::Right => {
                window.prototype_acp.variant = window.prototype_acp.variant.next();
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Renders the throwaway desktop ACP Providers Settings prototype into `layer` when open.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let state = &window.prototype_acp;
    if !state.open {
        return;
    }
    let c = &kit.c;
    let available_w = (window.layout_width - 2.0 * SHEET_MARGIN).max(0.0);
    let available_h = (window.viewport[1] - 2.0 * SHEET_MARGIN).max(0.0);

    let effective_w = if state.narrow_preview {
        (STACK_THRESHOLD - 40.0).min(available_w)
    } else {
        available_w
    };
    let narrow = state.narrow_preview || effective_w < TWO_COLUMN_FLOOR;

    let sheet_max_w = match state.variant {
        ProtoVariant::A | ProtoVariant::C => {
            if state.tab == SettingsTab::General {
                SHEET_MAX_WIDTH.min(effective_w)
            } else {
                WIDE_SHEET_WIDTH.min(effective_w)
            }
        }
        ProtoVariant::B => WIDE_SHEET_WIDTH.min(effective_w),
    };
    let sheet_h = match state.variant {
        ProtoVariant::A | ProtoVariant::C if state.tab == SettingsTab::General => {
            available_h.min(680.0)
        }
        _ => available_h.min(WIDE_SHEET_HEIGHT),
    };

    let main_sheet = match state.variant {
        ProtoVariant::A => build_variant_a(window, kit, sheet_max_w, sheet_h, narrow),
        ProtoVariant::B => build_variant_b(window, kit, sheet_max_w, sheet_h, narrow),
        ProtoVariant::C => build_variant_c(window, kit, sheet_max_w, sheet_h, narrow),
    };

    let main_sheet = kit
        .elevate(main_sheet, &kit.elevation.overlay)
        .on_key_preview(proto_key_preview);

    layer.push(
        el().key("proto-acp-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("proto-acp-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(SHEET_MARGIN)
            .center()
            .child(main_sheet),
    );

    // Variant C renders Registry and Manual ACP form as stacked modal dialogs over Settings.
    if state.variant == ProtoVariant::C && state.tab == SettingsTab::Providers {
        match state.subview {
            ProvidersSubview::Registry => {
                let modal = build_stacked_registry_modal(
                    window,
                    kit,
                    WIDE_SHEET_WIDTH.min(effective_w),
                    available_h.min(WIDE_SHEET_HEIGHT),
                    narrow,
                );
                layer.push(
                    el().key("proto-acp-modal-scrim")
                        .absolute(0.0, 0.0)
                        .w_full()
                        .h_full()
                        .fill(c.scrim)
                        .a11y_hidden(),
                );
                layer.push(
                    col()
                        .key("proto-acp-modal-layer")
                        .absolute(0.0, 0.0)
                        .w_full()
                        .h_full()
                        .padding(SHEET_MARGIN)
                        .center()
                        .child(kit.elevate(modal, &kit.elevation.overlay)),
                );
            }
            ProvidersSubview::ManualForm => {
                let modal = build_stacked_manual_modal(
                    window,
                    kit,
                    MANUAL_MODAL_WIDTH.min(effective_w),
                    available_h.min(620.0),
                );
                layer.push(
                    el().key("proto-acp-modal-scrim")
                        .absolute(0.0, 0.0)
                        .w_full()
                        .h_full()
                        .fill(c.scrim)
                        .a11y_hidden(),
                );
                layer.push(
                    col()
                        .key("proto-acp-modal-layer")
                        .absolute(0.0, 0.0)
                        .w_full()
                        .h_full()
                        .padding(SHEET_MARGIN)
                        .center()
                        .child(kit.elevate(modal, &kit.elevation.overlay)),
                );
            }
            ProvidersSubview::Detail => {}
        }
    }

    // Destructive Uninstall / Remove confirmation dialog (all variants).
    if let Some(confirm) = &state.confirm_dialog {
        let dialog = build_confirm_dialog(window, confirm, kit);
        layer.push(
            el().key("proto-acp-confirm-scrim")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(c.scrim)
                .a11y_hidden(),
        );
        layer.push(
            col()
                .key("proto-acp-confirm-layer")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .padding(16.0)
                .center()
                .child(kit.elevate(dialog, &kit.elevation.overlay)),
        );
    }

    // Floating prototype switcher bar at bottom-center (per prototype/UI.md).
    if state.show_switcher {
        layer.push(build_switcher_bar(state, kit));
    }
}

// ---------------------------------------------------------------------------
// Variant A: Top segmented tabs (`General` | `Providers`) + in-sheet drill-in
// ---------------------------------------------------------------------------

fn build_variant_a(window: &Window, kit: &Kit, max_w: f32, max_h: f32, narrow: bool) -> El {
    let c = &kit.c;
    let state = &window.prototype_acp;
    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
    let title_font = TextStyle { ..kit.ty.ui_medium }.lh(18.0);

    let close_btn = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close")
        .on_press(|w: &mut Window| w.prototype_acp.open = false)
        .build(kit)
        .key("proto-a-close")
        .size(22.0, 22.0)
        .help(tooltip_with_chord("Close", &esc_hint));

    let header = if state.tab == SettingsTab::Providers && state.subview != ProvidersSubview::Detail
    {
        let sub_title = match state.subview {
            ProvidersSubview::Registry => "ACP registry",
            ProvidersSubview::ManualForm => {
                if state.manual_form.editing_existing {
                    "Edit manual ACP provider"
                } else {
                    "Add manual ACP provider"
                }
            }
            ProvidersSubview::Detail => "",
        };
        row()
            .key("proto-a-header")
            .w_full()
            .px(16.0)
            .py(12.0)
            .center_y()
            .gap(8.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
            .child(
                Button::new("← Providers")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(|w: &mut Window| {
                        w.prototype_acp.subview = ProvidersSubview::Detail;
                        w.prototype_acp.registry.quarantine_confirming = false;
                    })
                    .build(kit)
                    .key("proto-a-back"),
            )
            .child(text("/").font(kit.ty.small).color(c.text_faint))
            .child(
                text(sub_title)
                    .font(title_font)
                    .color(c.text_base)
                    .truncate()
                    .min_w(0.0),
            )
            .child(el().grow(1.0))
            .child(close_btn)
    } else {
        let tabs = build_segmented_tabs(state.tab, kit);
        row()
            .key("proto-a-header")
            .w_full()
            .px(20.0)
            .py(12.0)
            .center_y()
            .gap(12.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
            .child(text("Settings").font(title_font).color(c.text_base))
            .child(el().grow(1.0))
            .child(tabs)
            .child(el().grow(1.0))
            .child(close_btn)
    };

    let body = match state.tab {
        SettingsTab::General => col()
            .key("proto-a-general-body")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(crate::settings::general_rows_el(window, narrow, kit)),
        SettingsTab::Providers => match state.subview {
            ProvidersSubview::Detail => build_providers_master_detail(window, kit, narrow, true),
            ProvidersSubview::Registry => build_registry_split(window, kit, narrow),
            ProvidersSubview::ManualForm => build_manual_form_body(window, kit, true),
        },
    };

    let footer = if state.tab == SettingsTab::Providers && state.subview == ProvidersSubview::Detail
    {
        build_providers_footer(window, kit)
    } else if state.tab == SettingsTab::General {
        build_general_footer(kit)
    } else {
        el()
    };

    let mut panel = col()
        .key("proto-acp-sheet-a")
        .role("dialog")
        .label("Settings")
        .w_full()
        .max_w(max_w)
        .h(max_h)
        .max_h(max_h)
        .shrink()
        .min_h(0.0)
        .radius(12.0)
        .clip_rounded(12.0)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header)
        .child(body);
    if state.tab == SettingsTab::General || state.subview == ProvidersSubview::Detail {
        panel = panel.child(footer);
    }
    panel
}

fn build_segmented_tabs(active: SettingsTab, kit: &Kit) -> El {
    let c = &kit.c;
    let m = kit
        .metrics
        .segmented
        .unwrap_or_else(|| SegmentedMetrics::kit(kit));
    let inner_h = m.height - 2.0 * m.inset;
    let inner_r = (m.radius - m.inset).max(0.0);
    let font = TextStyle {
        line_height: 13.0,
        ..kit.ty.ui_medium
    };
    let sel = if active == SettingsTab::General { 0 } else { 1 };
    let labels = [
        ("General", SettingsTab::General),
        ("Providers", SettingsTab::Providers),
    ];

    let mut track = row()
        .key("proto-tab-segmented")
        .equal_columns(2)
        .w(210.0)
        .h(m.height)
        .center_y()
        .radius(m.radius)
        .fill(c.bg_base)
        .padding(m.inset)
        .gap(m.gap)
        .border(1.0, c.border_base)
        .child(
            el().key("proto-tab-indicator")
                .grid_cell(sel)
                .h(inner_h)
                .radius(inner_r)
                .fill(c.layer_02)
                .border(0.5, c.border_strong),
        );

    for (idx, (label, tab)) in labels.into_iter().enumerate() {
        let on = active == tab;
        let seg = row()
            .key(format!("proto-tab-seg-{idx}"))
            .grid_cell(idx)
            .grow(1.0)
            .h(inner_h)
            .px(10.0)
            .center()
            .radius(inner_r)
            .cursor(Cursor::Pointer)
            .on_press(move |w: &mut Window| {
                w.prototype_acp.tab = tab;
                w.prototype_acp.subview = ProvidersSubview::Detail;
            })
            .child(
                text(label)
                    .font(font)
                    .color(if on { c.text_base } else { c.text_muted }),
            );
        track = track.child(if on { seg } else { kit.interactive(seg) });
    }
    track
}

// ---------------------------------------------------------------------------
// Variant B: Unified Left Navigation Rail (steady 900×640, inline workspace)
// ---------------------------------------------------------------------------

fn build_variant_b(window: &Window, kit: &Kit, max_w: f32, max_h: f32, narrow: bool) -> El {
    let c = &kit.c;
    let state = &window.prototype_acp;
    let title_font = TextStyle { ..kit.ty.ui_medium }.lh(18.0);

    let close_btn = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close")
        .on_press(|w: &mut Window| w.prototype_acp.open = false)
        .build(kit)
        .key("proto-b-close")
        .size(22.0, 22.0);

    let header = row()
        .key("proto-b-header")
        .w_full()
        .px(18.0)
        .py(12.0)
        .center_y()
        .gap(10.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(text("Settings").font(title_font).color(c.text_base))
        .child(el().grow(1.0))
        .child(
            Button::new(if state.checking_updates {
                "Checking updates…"
            } else {
                "Check for updates"
            })
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(|w: &mut Window| {
                w.prototype_acp.checking_updates = !w.prototype_acp.checking_updates;
            })
            .build(kit)
            .key("proto-b-check-updates"),
        )
        .child(
            Button::new("Re-check")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.prototype_acp.checking_availability = !w.prototype_acp.checking_availability;
                })
                .build(kit)
                .key("proto-b-recheck"),
        )
        .child(close_btn);

    let rail = build_unified_rail(window, kit, narrow);

    let right_pane = match state.tab {
        SettingsTab::General => col()
            .key("proto-b-general")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .child(
                col()
                    .w_full()
                    .grow(1.0)
                    .shrink()
                    .min_h(0.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(crate::settings::general_rows_el(window, narrow, kit)),
            )
            .child(build_general_footer(kit)),
        SettingsTab::Providers => match state.subview {
            ProvidersSubview::Detail => build_provider_detail_pane(window, kit, narrow),
            ProvidersSubview::Registry => build_registry_inline_pane(window, kit),
            ProvidersSubview::ManualForm => build_manual_form_body(window, kit, false),
        },
    };

    let body = if narrow {
        col()
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .child(rail)
            .child(right_pane)
    } else {
        row()
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .min_w(0.0)
            .child(rail)
            .child(right_pane)
    };

    col()
        .key("proto-acp-sheet-b")
        .role("dialog")
        .label("Settings")
        .w_full()
        .max_w(max_w)
        .h(max_h)
        .max_h(max_h)
        .shrink()
        .min_h(0.0)
        .radius(12.0)
        .clip_rounded(12.0)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(header)
        .child(body)
}

fn build_unified_rail(window: &Window, kit: &Kit, narrow: bool) -> El {
    let c = &kit.c;
    let state = &window.prototype_acp;
    let general_on = state.tab == SettingsTab::General;

    let mut list = col().w_full().px(8.0).py(8.0).gap(2.0);
    let general_row = row()
        .key("proto-b-rail-general")
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.md)
        .cursor(Cursor::Pointer)
        .on_press(|w: &mut Window| {
            w.prototype_acp.tab = SettingsTab::General;
        })
        .child(text("General").font(kit.ty.ui_medium).color(if general_on {
            c.text_base
        } else {
            c.text_muted
        }));
    let general_row = if general_on {
        general_row.fill(c.layer_03)
    } else {
        kit.interactive(general_row)
    };
    list = list.child(general_row);

    list = list.child(el().w_full().h(1.0).my(6.0).fill(c.border_muted));

    list = list.child(
        text("Providers")
            .font(kit.ty.small_medium)
            .color(c.text_faint)
            .px(10.0)
            .py(3.0),
    );
    for provider in state
        .providers
        .iter()
        .filter(|p| !p.is_detected_unenabled())
    {
        let selected = state.tab == SettingsTab::Providers
            && state.subview == ProvidersSubview::Detail
            && state.selected_provider_id == provider.id;
        list = list.child(provider_list_row(provider, selected, kit, "proto-b-prov"));
    }

    let detected: Vec<&ProtoProvider> = state
        .providers
        .iter()
        .filter(|p| p.is_detected_unenabled())
        .collect();
    if !detected.is_empty() {
        list = list.child(
            text("Detected on this machine")
                .font(kit.ty.small_medium)
                .color(c.text_faint)
                .px(10.0)
                .pt(10.0)
                .pb(3.0),
        );
        for provider in detected {
            let selected = state.tab == SettingsTab::Providers
                && state.subview == ProvidersSubview::Detail
                && state.selected_provider_id == provider.id;
            list = list.child(provider_list_row(provider, selected, kit, "proto-b-det"));
        }
    }

    let reg_on = state.tab == SettingsTab::Providers && state.subview == ProvidersSubview::Registry;
    let manual_on =
        state.tab == SettingsTab::Providers && state.subview == ProvidersSubview::ManualForm;

    let rail_actions = col()
        .w_full()
        .px(8.0)
        .py(8.0)
        .gap(4.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
        .child(
            Button::new("Browse ACP registry…")
                .variant(if reg_on {
                    ButtonVariant::Contrast
                } else {
                    ButtonVariant::Outline
                })
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.prototype_acp.tab = SettingsTab::Providers;
                    w.prototype_acp.subview = ProvidersSubview::Registry;
                })
                .build(kit)
                .key("proto-b-open-registry")
                .w_full(),
        )
        .child(
            Button::new("Add manual ACP…")
                .variant(if manual_on {
                    ButtonVariant::Contrast
                } else {
                    ButtonVariant::Ghost
                })
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.prototype_acp.tab = SettingsTab::Providers;
                    w.prototype_acp.manual_form = ProtoManualFormState::for_create();
                    w.prototype_acp.subview = ProvidersSubview::ManualForm;
                })
                .build(kit)
                .key("proto-b-open-manual")
                .w_full(),
        );

    let mut rail = col()
        .key("proto-b-rail")
        .fill(c.layer_01)
        .min_h(0.0)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
        )
        .child(rail_actions);

    if narrow {
        rail = rail
            .w_full()
            .h(190.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base);
    } else {
        rail = rail
            .w(RAIL_WIDTH)
            .h_full()
            .border_sides([0.0, 1.0, 0.0, 0.0], c.border_base);
    }
    rail
}

// ---------------------------------------------------------------------------
// Variant C: Full-width underline tabs + top action strip + stacked modals
// ---------------------------------------------------------------------------

fn build_variant_c(window: &Window, kit: &Kit, max_w: f32, max_h: f32, narrow: bool) -> El {
    let c = &kit.c;
    let state = &window.prototype_acp;
    let title_font = TextStyle { ..kit.ty.ui_medium }.lh(18.0);

    let close_btn = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close")
        .on_press(|w: &mut Window| w.prototype_acp.open = false)
        .build(kit)
        .key("proto-c-close")
        .size(22.0, 22.0);

    let header = row()
        .key("proto-c-header")
        .w_full()
        .px(20.0)
        .pt(14.0)
        .pb(10.0)
        .center_y()
        .gap(8.0)
        .child(text("Settings").font(title_font).color(c.text_base))
        .child(el().grow(1.0))
        .child(close_btn);

    let tab_bar = row()
        .key("proto-c-tabs")
        .w_full()
        .px(20.0)
        .gap(16.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(underline_tab(
            "General",
            state.tab == SettingsTab::General,
            SettingsTab::General,
            kit,
        ))
        .child(underline_tab(
            "Providers",
            state.tab == SettingsTab::Providers,
            SettingsTab::Providers,
            kit,
        ));

    let body = match state.tab {
        SettingsTab::General => col()
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(crate::settings::general_rows_el(window, narrow, kit)),
        SettingsTab::Providers => {
            let action_strip = row()
                .key("proto-c-action-strip")
                .w_full()
                .px(16.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .fill(c.layer_02)
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
                .child(
                    Button::new("Browse ACP registry…")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            w.prototype_acp.subview = ProvidersSubview::Registry;
                        })
                        .build(kit)
                        .key("proto-c-browse-registry"),
                )
                .child(
                    Button::new("Add manual ACP…")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            w.prototype_acp.manual_form = ProtoManualFormState::for_create();
                            w.prototype_acp.subview = ProvidersSubview::ManualForm;
                        })
                        .build(kit)
                        .key("proto-c-add-manual"),
                )
                .child(el().grow(1.0))
                .child(
                    Button::new(if state.checking_updates {
                        "Checking…"
                    } else {
                        "Check for updates"
                    })
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(|w: &mut Window| {
                        w.prototype_acp.checking_updates = !w.prototype_acp.checking_updates;
                    })
                    .build(kit)
                    .key("proto-c-check-updates"),
                )
                .child(
                    Button::new("Re-check")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            w.prototype_acp.checking_availability =
                                !w.prototype_acp.checking_availability;
                        })
                        .build(kit)
                        .key("proto-c-recheck"),
                );

            col()
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .child(action_strip)
                .child(build_providers_master_detail(window, kit, narrow, false))
        }
    };

    col()
        .key("proto-acp-sheet-c")
        .role("dialog")
        .label("Settings")
        .w_full()
        .max_w(max_w)
        .h(max_h)
        .max_h(max_h)
        .shrink()
        .min_h(0.0)
        .radius(12.0)
        .clip_rounded(12.0)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header)
        .child(tab_bar)
        .child(body)
        .child(build_general_footer(kit))
}

fn underline_tab(label: &'static str, active: bool, tab: SettingsTab, kit: &Kit) -> El {
    let c = &kit.c;
    let border_col = if active {
        c.text_base
    } else {
        c.layer_01.alpha(0.0)
    };
    let item = row()
        .key(format!("proto-c-tab-{label}"))
        .pb(8.0)
        .pt(2.0)
        .px(2.0)
        .cursor(Cursor::Pointer)
        .border_sides([0.0, 0.0, 2.0, 0.0], border_col)
        .on_press(move |w: &mut Window| {
            w.prototype_acp.tab = tab;
            w.prototype_acp.subview = ProvidersSubview::Detail;
        })
        .child(
            text(label)
                .font(if active { kit.ty.ui_medium } else { kit.ty.ui })
                .color(if active { c.text_base } else { c.text_muted }),
        );
    if active { item } else { kit.interactive(item) }
}

fn build_stacked_registry_modal(
    window: &Window,
    kit: &Kit,
    max_w: f32,
    max_h: f32,
    narrow: bool,
) -> El {
    let c = &kit.c;
    let header = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .center_y()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            text("ACP registry")
                .font(kit.ty.body_medium)
                .color(c.text_base),
        )
        .child(el().grow(1.0))
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .label("Close")
                .on_press(|w: &mut Window| {
                    w.prototype_acp.subview = ProvidersSubview::Detail;
                    w.prototype_acp.registry.quarantine_confirming = false;
                })
                .build(kit)
                .key("proto-c-reg-close")
                .size(22.0, 22.0),
        );

    col()
        .key("proto-c-registry-modal")
        .role("dialog")
        .label("ACP registry")
        .w_full()
        .max_w(max_w)
        .h(max_h)
        .max_h(max_h)
        .shrink()
        .min_h(0.0)
        .radius(kit.radius.xl)
        .clip_rounded(kit.radius.xl)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(header)
        .child(build_registry_split(window, kit, narrow))
}

fn build_stacked_manual_modal(window: &Window, kit: &Kit, max_w: f32, max_h: f32) -> El {
    let c = &kit.c;
    let title = if window.prototype_acp.manual_form.editing_existing {
        "Edit manual ACP provider"
    } else {
        "Add manual ACP provider"
    };
    let header = row()
        .w_full()
        .px(18.0)
        .py(12.0)
        .center_y()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(text(title).font(kit.ty.body_medium).color(c.text_base))
        .child(el().grow(1.0))
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .label("Close")
                .on_press(|w: &mut Window| {
                    w.prototype_acp.subview = ProvidersSubview::Detail;
                })
                .build(kit)
                .key("proto-c-manual-close")
                .size(22.0, 22.0),
        );

    col()
        .key("proto-c-manual-modal")
        .role("dialog")
        .label(title)
        .w_full()
        .max_w(max_w)
        .h(max_h)
        .max_h(max_h)
        .shrink()
        .min_h(0.0)
        .radius(kit.radius.xl)
        .clip_rounded(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header)
        .child(build_manual_form_body(window, kit, false))
}

// ---------------------------------------------------------------------------
// Shared Providers Master-Detail (Variants A & C) + Provider Detail Pane (all)
// ---------------------------------------------------------------------------

fn build_providers_master_detail(
    window: &Window,
    kit: &Kit,
    narrow: bool,
    show_list_actions: bool,
) -> El {
    let c = &kit.c;
    let state = &window.prototype_acp;

    let mut list_content = col().w_full().px(8.0).py(8.0).gap(2.0);
    list_content = list_content.child(
        text("Configured providers")
            .font(kit.ty.small_medium)
            .color(c.text_faint)
            .px(8.0)
            .py(3.0),
    );
    for provider in state
        .providers
        .iter()
        .filter(|p| !p.is_detected_unenabled())
    {
        let selected = state.selected_provider_id == provider.id;
        list_content = list_content.child(provider_list_row(provider, selected, kit, "proto-prov"));
    }

    let detected: Vec<&ProtoProvider> = state
        .providers
        .iter()
        .filter(|p| p.is_detected_unenabled())
        .collect();
    if !detected.is_empty() {
        list_content = list_content.child(
            text("Detected on this machine")
                .font(kit.ty.small_medium)
                .color(c.text_faint)
                .px(8.0)
                .pt(12.0)
                .pb(3.0),
        );
        for provider in detected {
            let selected = state.selected_provider_id == provider.id;
            list_content =
                list_content.child(provider_list_row(provider, selected, kit, "proto-det"));
        }
    }

    let mut left_pane = col()
        .key("proto-providers-list-pane")
        .fill(c.layer_01)
        .min_h(0.0)
        .min_w(0.0)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list_content),
        );

    if show_list_actions {
        let actions = col()
            .w_full()
            .px(8.0)
            .py(8.0)
            .gap(4.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
            .child(
                Button::new("Browse ACP registry…")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(|w: &mut Window| {
                        w.prototype_acp.subview = ProvidersSubview::Registry;
                    })
                    .build(kit)
                    .key("proto-a-browse-registry")
                    .w_full(),
            )
            .child(
                Button::new("Add manual ACP provider…")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(|w: &mut Window| {
                        w.prototype_acp.manual_form = ProtoManualFormState::for_create();
                        w.prototype_acp.subview = ProvidersSubview::ManualForm;
                    })
                    .build(kit)
                    .key("proto-a-add-manual")
                    .w_full(),
            );
        left_pane = left_pane.child(actions);
    }

    if narrow {
        left_pane = left_pane
            .w_full()
            .h(200.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base);
    } else {
        left_pane = left_pane
            .w(LIST_PANE_WIDTH)
            .h_full()
            .border_sides([0.0, 1.0, 0.0, 0.0], c.border_base);
    }

    let right_pane = build_provider_detail_pane(window, kit, narrow);

    if narrow {
        col()
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .child(left_pane)
            .child(right_pane)
    } else {
        row()
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .min_w(0.0)
            .child(left_pane)
            .child(right_pane)
    }
}

fn provider_list_row(provider: &ProtoProvider, selected: bool, kit: &Kit, prefix: &str) -> El {
    let c = &kit.c;
    let id = provider.id.clone();

    let status_dot_color = if !provider.enabled {
        c.text_faint
    } else {
        match provider.availability {
            Availability::Ready => c.success.icon,
            Availability::Unavailable { .. } => c.warning.icon,
        }
    };

    let mut trailing = row().gap(5.0).center_y();
    if let ProviderSource::Registry {
        update_available: Some(_),
        ..
    } = &provider.source
    {
        trailing = trailing.child(
            Badge::new("Update")
                .variant(BadgeVariant::Accent)
                .build(kit),
        );
    } else if matches!(
        &provider.source,
        ProviderSource::Manual {
            shadowed: Some(_),
            ..
        }
    ) {
        trailing = trailing.child(
            Badge::new("Manual")
                .variant(BadgeVariant::Subtle)
                .build(kit),
        );
    } else if !provider.enabled {
        let label = if provider.is_detected_unenabled() {
            "Detected"
        } else {
            "Off"
        };
        trailing = trailing.child(text(label).font(kit.ty.small).color(c.text_faint));
    }
    trailing = trailing.child(el().size(6.0, 6.0).radius(3.0).fill(status_dot_color));

    let item = row()
        .key(format!("{prefix}-{}", provider.id))
        .w_full()
        .h(32.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.md)
        .cursor(Cursor::Pointer)
        .on_press(move |w: &mut Window| {
            w.prototype_acp.tab = SettingsTab::Providers;
            w.prototype_acp.subview = ProvidersSubview::Detail;
            w.prototype_acp.selected_provider_id = id.clone();
        })
        .child(icons::glyph(
            provider.glyph_char(),
            13.0,
            if provider.enabled {
                c.icon_base
            } else {
                c.icon_faint
            },
        ))
        .child(
            text(provider.display_name.clone())
                .font(if selected {
                    kit.ty.ui_medium
                } else {
                    kit.ty.ui
                })
                .color(if provider.enabled {
                    c.text_base
                } else {
                    c.text_muted
                })
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(trailing);

    if selected {
        item.fill(c.layer_03)
    } else {
        kit.interactive(item)
    }
}

fn build_provider_detail_pane(window: &Window, kit: &Kit, narrow: bool) -> El {
    let c = &kit.c;
    let state = &window.prototype_acp;
    let Some(provider) = state.selected_provider() else {
        return col().grow(1.0).h_full().center().child(
            text("Select a provider")
                .font(kit.ty.ui)
                .color(c.text_muted),
        );
    };

    let pid = provider.id.clone();
    let mut content = col().w_full().px(20.0).py(16.0).gap(14.0).min_w(0.0);

    // Header: glyph, name, id, source badges, and Enable switch.
    let mut title_meta = row().gap(8.0).center_y().min_w(0.0);
    title_meta = title_meta
        .child(icons::glyph(provider.glyph_char(), 16.0, c.icon_base))
        .child(
            text(provider.display_name.clone())
                .font(kit.ty.body_medium)
                .color(c.text_base),
        )
        .child(
            text(provider.id.clone())
                .font(kit.ty.mono)
                .color(c.text_faint),
        );

    let mut source_row = row().gap(6.0).center_y();
    source_row = source_row.child(
        Badge::new(provider.source_summary())
            .variant(BadgeVariant::Neutral)
            .build(kit),
    );
    if let ProviderSource::Registry {
        checksum_verified: false,
        ..
    } = &provider.source
    {
        source_row = source_row.child(
            Badge::new("Unverified checksum")
                .variant(BadgeVariant::Subtle)
                .build(kit),
        );
    }

    let toggle_id = pid.clone();
    let enable_control = row()
        .gap(8.0)
        .center_y()
        .child(
            text(if provider.enabled {
                "Enabled"
            } else {
                "Disabled"
            })
            .font(kit.ty.small)
            .color(c.text_muted),
        )
        .child(
            Switch::new(provider.enabled)
                .label(format!("Enable {}", provider.display_name))
                .hide_label()
                .on_toggle(move |w: &mut Window| {
                    if let Some(p) = w
                        .prototype_acp
                        .providers
                        .iter_mut()
                        .find(|p| p.id == toggle_id)
                    {
                        p.enabled = !p.enabled;
                    }
                })
                .build(kit)
                .key(format!("proto-enable-{}", provider.id)),
        );

    let top_row = row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(title_meta)
                .child(source_row),
        )
        .child(enable_control);
    content = content.child(top_row);

    // Non-blocking live-drain notice if present.
    if let Some(note) = &state.drain_notice {
        content = content.child(
            row()
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .radius(kit.radius.md)
                .fill(c.info.bg)
                .border(1.0, c.info.border)
                .child(
                    text(note.clone())
                        .font(kit.ty.small)
                        .color(c.info.fg)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    Button::new("Dismiss")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Mini)
                        .on_press(|w: &mut Window| w.prototype_acp.drain_notice = None)
                        .build(kit),
                ),
        );
    }

    // Shadowing callout (Manual overriding Registry or Detected).
    if let ProviderSource::Manual {
        shadowed: Some(underlying),
        ..
    } = &provider.source
    {
        content = content.child(
            row()
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .radius(kit.radius.md)
                .fill(c.layer_02)
                .border(1.0, c.border_base)
                .child(
                    text(format!(
                        "Overrides {underlying}. Removing this manual entry reverts to it."
                    ))
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
                ),
        );
    }

    // Update available callout (Registry provider with newer cached version).
    if let ProviderSource::Registry {
        version,
        channel,
        available_channels,
        update_available: Some(next_ver),
        ..
    } = &provider.source
    {
        let upd_id = pid.clone();
        let next_v = next_ver.clone();
        let mut update_row = row()
            .w_full()
            .px(12.0)
            .py(9.0)
            .gap(10.0)
            .center_y()
            .radius(kit.radius.md)
            .fill(c.info.bg)
            .border(1.0, c.info.border)
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(format!("Update available: v{next_ver}"))
                            .font(kit.ty.ui_medium)
                            .color(c.text_base),
                    )
                    .child(
                        text(format!(
                            "Installed v{version} via {}. Active turns drain on the current build.",
                            channel.label()
                        ))
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                    ),
            );
        if available_channels.len() > 1 {
            let switch_id = pid.clone();
            let alt = available_channels
                .iter()
                .copied()
                .find(|ch| ch != channel)
                .unwrap_or(*channel);
            update_row = update_row.child(
                Button::new(format!("Switch to {}", alt.label()))
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |w: &mut Window| {
                        if let Some(p) = w
                            .prototype_acp
                            .providers
                            .iter_mut()
                            .find(|p| p.id == switch_id)
                            && let ProviderSource::Registry { channel: ch, .. } = &mut p.source
                        {
                            *ch = alt;
                        }
                    })
                    .build(kit),
            );
        }
        update_row = update_row.child(
            Button::new(format!("Update to v{next_ver}"))
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(move |w: &mut Window| {
                    if let Some(p) = w
                        .prototype_acp
                        .providers
                        .iter_mut()
                        .find(|p| p.id == upd_id)
                        && let ProviderSource::Registry {
                            version: v,
                            update_available,
                            ..
                        } = &mut p.source
                    {
                        *v = next_v.clone();
                        *update_available = None;
                    }
                    w.prototype_acp.drain_notice =
                        Some("Updated to v1.5.0. 1 active turn is draining on v1.4.2.".to_owned());
                })
                .build(kit)
                .key(format!("proto-update-{}", provider.id)),
        );
        content = content.child(update_row);
    }

    // Availability diagnostics card.
    content = content.child(build_availability_card(
        provider,
        state.checking_availability,
        kit,
    ));

    // Detected binary quick-enable callout.
    if let ProviderSource::Detected { path } = &provider.source {
        let enable_id = pid.clone();
        content = content.child(
            col()
                .w_full()
                .px(12.0)
                .py(10.0)
                .gap(6.0)
                .radius(kit.radius.md)
                .fill(c.layer_02)
                .border(1.0, c.border_base)
                .child(
                    text("Detected on this machine")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(format!("Found at {path}. Shaman leaves auto-detected agents untouched until enabled."))
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                )
                .child(
                    row().gap(8.0).child(
                        Button::new("Enable provider")
                            .variant(ButtonVariant::Contrast)
                            .control_size(ControlSize::Small)
                            .on_press(move |w: &mut Window| {
                                if let Some(p) = w.prototype_acp.providers.iter_mut().find(|p| p.id == enable_id) {
                                    p.enabled = true;
                                }
                            })
                            .build(kit),
                    ),
                ),
        );
    }

    // Read-only Manual / Registry execution summary (env KEY NAMES ONLY — never values!).
    match &provider.source {
        ProviderSource::Manual {
            command, args, env, ..
        } => {
            let env_keys = if env.is_empty() {
                "None".to_owned()
            } else {
                env.iter()
                    .map(|(k, _)| k.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let args_display = if args.is_empty() {
                "None".to_owned()
            } else {
                args.join(" ")
            };
            content = content.child(
                col()
                    .w_full()
                    .px(12.0)
                    .py(10.0)
                    .gap(5.0)
                    .radius(kit.radius.md)
                    .fill(c.layer_02)
                    .border(1.0, c.border_muted)
                    .child(
                        text("Command configuration")
                            .font(kit.ty.small_medium)
                            .color(c.text_muted),
                    )
                    .child(kv_fact("Command", command, kit))
                    .child(kv_fact("Arguments", &args_display, kit))
                    .child(kv_fact("Environment keys", &env_keys, kit)),
            );
        }
        ProviderSource::Registry {
            version,
            channel,
            checksum_verified,
            ..
        } => {
            let checksum_text = if *channel != InstallChannel::Binary {
                "Managed by toolchain"
            } else if *checksum_verified {
                "SHA-256 verified"
            } else {
                "Unverified checksum (registry entry omitted sha256)"
            };
            content = content.child(
                col()
                    .w_full()
                    .px(12.0)
                    .py(10.0)
                    .gap(5.0)
                    .radius(kit.radius.md)
                    .fill(c.layer_02)
                    .border(1.0, c.border_muted)
                    .child(
                        text("Installation")
                            .font(kit.ty.small_medium)
                            .color(c.text_muted),
                    )
                    .child(kv_fact("Channel", channel.label(), kit))
                    .child(kv_fact("Version", &format!("v{version}"), kit))
                    .child(kv_fact("Integrity", checksum_text, kit)),
            );
        }
        _ => {}
    }

    // Approval Posture section (`PlainWords` label + one-line meaning + mono native spelling + Reset).
    content = content.child(build_posture_editor(provider, narrow, kit));

    // Codex-specific Reasoning Summary setting (proves SettingGroup::Providers parity).
    if let Some((current, default_idx)) = provider.reasoning_summary {
        let modified = current != default_idx;
        let choices = ["Auto", "Concise", "Detailed", "None"];
        let cid = pid.clone();
        let mut segs = row().gap(4.0).center_y();
        for (idx, label) in choices.iter().enumerate() {
            let on = idx == current;
            let cid2 = cid.clone();
            segs = segs.child(
                Button::new(*label)
                    .variant(if on {
                        ButtonVariant::Contrast
                    } else {
                        ButtonVariant::Outline
                    })
                    .control_size(ControlSize::Mini)
                    .on_press(move |w: &mut Window| {
                        if let Some(p) = w.prototype_acp.providers.iter_mut().find(|p| p.id == cid2)
                        {
                            p.reasoning_summary = Some((idx, default_idx));
                        }
                    })
                    .build(kit),
            );
        }
        let mut label_row = row().gap(6.0).center_y();
        if modified {
            label_row = label_row.child(el().size(6.0, 6.0).radius(3.0).fill(c.bg_accent));
        }
        label_row = label_row.child(
            text("Reasoning summary")
                .font(kit.ty.small_medium)
                .color(c.text_muted),
        );
        if modified {
            let reset_id = pid.clone();
            label_row = label_row.child(el().grow(1.0)).child(
                Button::new("Reset")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Mini)
                    .on_press(move |w: &mut Window| {
                        if let Some(p) = w
                            .prototype_acp
                            .providers
                            .iter_mut()
                            .find(|p| p.id == reset_id)
                        {
                            p.reasoning_summary = Some((default_idx, default_idx));
                        }
                    })
                    .build(kit),
            );
        }
        content = content.child(
            col()
                .w_full()
                .gap(6.0)
                .pt(4.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
                .child(label_row)
                .child(segs),
        );
    }

    // Lifecycle actions (Edit / Uninstall / Remove) for non-Native providers.
    if !provider.is_native() && !provider.is_detected_unenabled() {
        let mut actions = row()
            .w_full()
            .pt(10.0)
            .gap(8.0)
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted);
        if matches!(provider.source, ProviderSource::Manual { .. }) {
            let edit_id = pid.clone();
            actions = actions.child(
                Button::new("Edit configuration…")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(move |w: &mut Window| {
                        if let Some(p) = w
                            .prototype_acp
                            .providers
                            .iter()
                            .find(|p| p.id == edit_id)
                            .cloned()
                        {
                            w.prototype_acp.manual_form = ProtoManualFormState::for_provider(&p);
                            w.prototype_acp.subview = ProvidersSubview::ManualForm;
                        }
                    })
                    .build(kit)
                    .key(format!("proto-edit-{}", provider.id)),
            );
        }
        actions = actions.child(el().grow(1.0));
        let (danger_label, is_uninstall, reverts_to) = match &provider.source {
            ProviderSource::Registry { .. } => ("Uninstall…", true, None),
            ProviderSource::Manual { shadowed, .. } => ("Remove…", false, shadowed.clone()),
            _ => ("Remove…", false, None),
        };
        let del_id = pid.clone();
        let del_name = provider.display_name.clone();
        actions = actions.child(
            Button::new(danger_label)
                .variant(ButtonVariant::Danger)
                .control_size(ControlSize::Small)
                .on_press(move |w: &mut Window| {
                    w.prototype_acp.confirm_dialog = Some(ProtoConfirmDialog {
                        provider_id: del_id.clone(),
                        provider_name: del_name.clone(),
                        is_uninstall,
                        reverts_to: reverts_to.clone(),
                        conflict_409: None,
                    });
                })
                .build(kit)
                .key(format!("proto-remove-{}", provider.id)),
        );
        content = content.child(actions);
    }

    col()
        .key("proto-provider-detail-pane")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .fill(c.bg_base)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content)
}

fn build_availability_card(provider: &ProtoProvider, probing_global: bool, kit: &Kit) -> El {
    let c = &kit.c;
    if !provider.enabled {
        return row()
            .w_full()
            .px(12.0)
            .py(8.0)
            .gap(8.0)
            .center_y()
            .radius(kit.radius.md)
            .fill(c.layer_02)
            .child(el().size(7.0, 7.0).radius(3.5).fill(c.text_faint))
            .child(
                text("Disabled — Shaman skips probing until enabled.")
                    .font(kit.ty.small)
                    .color(c.text_muted),
            );
    }

    if probing_global {
        return row()
            .w_full()
            .px(12.0)
            .py(8.0)
            .gap(8.0)
            .center_y()
            .radius(kit.radius.md)
            .fill(c.layer_02)
            .child(Spinner::new().size(12.0).color(c.text_muted).build(kit))
            .child(
                text("Checking availability…")
                    .font(kit.ty.small)
                    .color(c.text_muted),
            );
    }

    match &provider.availability {
        Availability::Ready => row()
            .w_full()
            .px(12.0)
            .py(8.0)
            .gap(8.0)
            .center_y()
            .radius(kit.radius.md)
            .fill(c.success.bg)
            .border(1.0, c.success.border)
            .child(el().size(7.0, 7.0).radius(3.5).fill(c.success.icon))
            .child(
                text("Ready — available for new sessions")
                    .font(kit.ty.small_medium)
                    .color(c.success.fg)
                    .grow(1.0),
            )
            .child(
                Button::new("Re-check")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Mini)
                    .on_press(|w: &mut Window| {
                        w.prototype_acp.checking_availability = true;
                    })
                    .build(kit),
            ),
        Availability::Unavailable { reason, fix } => col()
            .w_full()
            .px(12.0)
            .py(9.0)
            .gap(4.0)
            .radius(kit.radius.md)
            .fill(c.warning.bg)
            .border(1.0, c.warning.border)
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(text("!").font(kit.ty.ui_medium).color(c.warning.icon))
                    .child(
                        text(reason.clone())
                            .font(kit.ty.ui_medium)
                            .color(c.warning.fg)
                            .wrap()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        Button::new("Re-check")
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Mini)
                            .on_press(|w: &mut Window| {
                                w.prototype_acp.checking_availability = true;
                            })
                            .build(kit),
                    ),
            )
            .child(
                text(fix.clone())
                    .font(kit.ty.small)
                    .color(c.text_base)
                    .wrap()
                    .pl(14.0),
            ),
    }
}

fn build_posture_editor(provider: &ProtoProvider, narrow: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let pid = provider.id.clone();
    let any_modified = provider
        .posture
        .iter()
        .any(|d| d.selected != d.default_index);

    let mut head = row().w_full().gap(6.0).center_y();
    if any_modified {
        head = head.child(el().size(6.0, 6.0).radius(3.0).fill(c.bg_accent));
    }
    head = head
        .child(
            text("Approval posture")
                .font(kit.ty.small_medium)
                .color(c.text_muted),
        )
        .child(
            text("default for new sessions")
                .font(kit.ty.small)
                .color(c.text_faint),
        );
    if any_modified {
        let reset_id = pid.clone();
        head = head.child(el().grow(1.0)).child(
            Button::new("Reset")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Mini)
                .on_press(move |w: &mut Window| {
                    if let Some(p) = w
                        .prototype_acp
                        .providers
                        .iter_mut()
                        .find(|p| p.id == reset_id)
                    {
                        for d in &mut p.posture {
                            d.selected = d.default_index;
                        }
                    }
                })
                .build(kit)
                .key(format!("proto-posture-reset-{}", provider.id)),
        );
    }

    let mut container = col().w_full().gap(4.0).min_w(0.0).child(head);
    let show_dim_labels = provider.posture.len() > 1;

    for (dim_idx, dim) in provider.posture.iter().enumerate() {
        if show_dim_labels {
            container = container.child(
                text(dim.label)
                    .font(kit.ty.small)
                    .color(c.text_faint)
                    .px(8.0)
                    .pt(if dim_idx == 0 { 2.0 } else { 6.0 }),
            );
        }
        for (choice_idx, choice) in dim.choices.iter().enumerate() {
            let on = dim.selected == choice_idx;
            let cid = pid.clone();
            let mark = row().w(16.0).justify_center().child(if on {
                icon(kit.glyph.check_small, 12.0).color(c.icon_base)
            } else {
                el()
            });
            let mut choice_el = if narrow {
                col()
                    .key(format!(
                        "proto-posture-{}-{dim_idx}-{choice_idx}",
                        provider.id
                    ))
                    .role("radio")
                    .checked(on)
                    .w_full()
                    .px(8.0)
                    .py(5.0)
                    .gap(2.0)
                    .radius(kit.radius.sm)
                    .cursor(Cursor::Pointer)
                    .on_press(move |w: &mut Window| {
                        if let Some(p) = w.prototype_acp.providers.iter_mut().find(|p| p.id == cid)
                            && let Some(d) = p.posture.get_mut(dim_idx)
                        {
                            d.selected = choice_idx;
                        }
                    })
                    .child(
                        row()
                            .w_full()
                            .gap(8.0)
                            .center_y()
                            .child(mark)
                            .child(
                                text(choice.words)
                                    .font(kit.ty.ui)
                                    .color(c.text_base)
                                    .grow(1.0)
                                    .min_w(0.0),
                            )
                            .child(text(choice.native).font(kit.ty.mono).color(c.text_faint)),
                    )
                    .child(
                        text(choice.meaning)
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .wrap()
                            .pl(24.0),
                    )
            } else {
                row()
                    .key(format!(
                        "proto-posture-{}-{dim_idx}-{choice_idx}",
                        provider.id
                    ))
                    .role("radio")
                    .checked(on)
                    .w_full()
                    .min_h(28.0)
                    .px(8.0)
                    .py(4.0)
                    .gap(8.0)
                    .center_y()
                    .radius(kit.radius.sm)
                    .cursor(Cursor::Pointer)
                    .on_press(move |w: &mut Window| {
                        if let Some(p) = w.prototype_acp.providers.iter_mut().find(|p| p.id == cid)
                            && let Some(d) = p.posture.get_mut(dim_idx)
                        {
                            d.selected = choice_idx;
                        }
                    })
                    .child(mark)
                    .child(
                        row().w(148.0).child(
                            text(choice.words)
                                .font(kit.ty.ui)
                                .color(c.text_base)
                                .truncate()
                                .min_w(0.0),
                        ),
                    )
                    .child(
                        row().grow(1.0).min_w(0.0).child(
                            text(choice.meaning)
                                .font(kit.ty.small)
                                .color(c.text_muted)
                                .truncate()
                                .min_w(0.0),
                        ),
                    )
                    .child(text(choice.native).font(kit.ty.mono).color(c.text_faint))
            };
            if on {
                choice_el = choice_el.fill(c.layer_02);
            } else {
                choice_el = kit.interactive(choice_el);
            }
            container = container.child(choice_el);
        }
    }
    container
}

fn kv_fact(label: &str, value: &str, kit: &Kit) -> El {
    row()
        .w_full()
        .gap(10.0)
        .center_y()
        .min_w(0.0)
        .child(
            row().w(118.0).child(
                text(label.to_owned())
                    .font(kit.ty.small)
                    .color(kit.c.text_faint),
            ),
        )
        .child(
            text(value.to_owned())
                .font(kit.ty.mono)
                .color(kit.c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
}

fn build_general_footer(kit: &Kit) -> El {
    let c = &kit.c;
    row()
        .w_full()
        .px(20.0)
        .py(10.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(
            text(NARROWED_FOOT_NOTE)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
}

fn build_providers_footer(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let state = &window.prototype_acp;
    row()
        .w_full()
        .px(16.0)
        .py(9.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(
            text(NARROWED_FOOT_NOTE)
                .font(kit.ty.small)
                .color(c.text_muted)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            Button::new(if state.checking_updates {
                "Checking updates…"
            } else {
                "Check for updates"
            })
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(|w: &mut Window| {
                w.prototype_acp.checking_updates = !w.prototype_acp.checking_updates;
            })
            .build(kit)
            .key("proto-foot-check-updates"),
        )
        .child(
            Button::new("Re-check availability")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.prototype_acp.checking_availability = !w.prototype_acp.checking_availability;
                })
                .build(kit)
                .key("proto-foot-recheck"),
        )
}

// ---------------------------------------------------------------------------
// ACP Registry Browser (Split view for Variants A & C, Inline for Variant B)
// ---------------------------------------------------------------------------

fn filtered_registry_entries(reg: &ProtoRegistryState) -> Vec<&ProtoRegistryEntry> {
    let q = reg.search.text.trim().to_ascii_lowercase();
    let mut supported = Vec::new();
    let mut unsupported = Vec::new();
    for entry in &reg.entries {
        if !q.is_empty()
            && !entry.name.to_ascii_lowercase().contains(&q)
            && !entry.id.to_ascii_lowercase().contains(&q)
            && !entry.description.to_ascii_lowercase().contains(&q)
        {
            continue;
        }
        if entry.platform_supported {
            supported.push(entry);
        } else {
            unsupported.push(entry);
        }
    }
    supported.extend(unsupported);
    supported
}

fn build_offline_banner(reg: &ProtoRegistryState, kit: &Kit) -> Option<El> {
    if !reg.stale_offline {
        return None;
    }
    let c = &kit.c;
    Some(
        row()
            .key("proto-reg-offline-banner")
            .w_full()
            .px(14.0)
            .py(7.0)
            .gap(8.0)
            .center_y()
            .fill(c.warning.bg)
            .border_sides([0.0, 0.0, 1.0, 0.0], c.warning.border)
            .child(
                text(format!(
                    "Offline — showing cached registry (updated {}).",
                    reg.cache_age
                ))
                .font(kit.ty.small)
                .color(c.warning.fg)
                .grow(1.0)
                .min_w(0.0),
            )
            .child(
                Button::new("Refresh")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Mini)
                    .on_press(|w: &mut Window| {
                        w.prototype_acp.registry.stale_offline = false;
                    })
                    .build(kit)
                    .key("proto-reg-refresh"),
            ),
    )
}

fn build_registry_split(window: &Window, kit: &Kit, narrow: bool) -> El {
    let c = &kit.c;
    let reg = &window.prototype_acp.registry;
    let entries = filtered_registry_entries(reg);
    let selected = entries
        .iter()
        .copied()
        .find(|e| e.id == reg.selected_id)
        .or_else(|| entries.first().copied());

    let mut search_input = TextInput::new(&reg.search)
        .label("Search ACP registry")
        .placeholder("Search agents by name or ID…")
        .leading_icon(kit.glyph.search)
        .width(None)
        .on_edit(|w: &mut Window| &mut w.prototype_acp.registry.search);
    if !reg.search.text.is_empty() {
        search_input = search_input.clear_button();
    }
    let search_bar = row()
        .w_full()
        .padding(8.0)
        .gap(6.0)
        .center_y()
        .child(search_input.build(kit).key("proto-reg-search").grow(1.0));

    let mut rows = col().w_full().px(8.0).pb(8.0).gap(2.0);
    for entry in &entries {
        let is_sel = selected.is_some_and(|s| s.id == entry.id);
        rows = rows.child(registry_list_row(entry, is_sel, kit));
    }

    let mut left = col()
        .fill(c.layer_01)
        .min_h(0.0)
        .min_w(0.0)
        .child(search_bar)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(rows),
        );
    if narrow {
        left = left
            .w_full()
            .h(210.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base);
    } else {
        left = left
            .w(292.0)
            .h_full()
            .border_sides([0.0, 1.0, 0.0, 0.0], c.border_base);
    }

    let right = build_registry_detail_pane(selected, reg, kit);
    let split = if narrow {
        col()
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .child(left)
            .child(right)
    } else {
        row()
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .min_w(0.0)
            .child(left)
            .child(right)
    };

    col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .children(build_offline_banner(reg, kit))
        .child(split)
}

/// Variant B's inline Registry browser inside the right workspace pane (compact list + bottom detail).
fn build_registry_inline_pane(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let reg = &window.prototype_acp.registry;
    let entries = filtered_registry_entries(reg);
    let selected = entries
        .iter()
        .copied()
        .find(|e| e.id == reg.selected_id)
        .or_else(|| entries.first().copied());

    let top_bar = row()
        .w_full()
        .px(16.0)
        .py(10.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(
            TextInput::new(&reg.search)
                .label("Search ACP registry")
                .placeholder("Search ACP registry…")
                .leading_icon(kit.glyph.search)
                .width(None)
                .on_edit(|w: &mut Window| &mut w.prototype_acp.registry.search)
                .build(kit)
                .key("proto-b-reg-search")
                .grow(1.0),
        )
        .child(
            Button::new(if reg.stale_offline {
                "Offline demo: on"
            } else {
                "Refresh"
            })
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .on_press(|w: &mut Window| {
                w.prototype_acp.registry.stale_offline = !w.prototype_acp.registry.stale_offline;
            })
            .build(kit),
        );

    let mut list_col = col().w_full().px(12.0).py(8.0).gap(2.0);
    for entry in &entries {
        let is_sel = selected.is_some_and(|s| s.id == entry.id);
        list_col = list_col.child(registry_list_row(entry, is_sel, kit));
    }

    col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .fill(c.bg_base)
        .children(build_offline_banner(reg, kit))
        .child(top_bar)
        .child(
            col()
                .w_full()
                .h(220.0)
                .min_h(0.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list_col),
        )
        .child(build_registry_detail_pane(selected, reg, kit))
}

fn registry_list_row(entry: &ProtoRegistryEntry, selected: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let id = entry.id.clone();

    let mut badges = row().gap(4.0).center_y();
    if entry.installing {
        badges = badges.child(Spinner::new().size(12.0).color(c.text_accent).build(kit));
    } else if !entry.platform_supported {
        badges = badges.child(text("Unsupported").font(kit.ty.small).color(c.text_faint));
    } else if entry.quarantine_reason.is_some() {
        badges = badges.child(
            row()
                .px(5.0)
                .h(16.0)
                .center()
                .radius(3.0)
                .fill(c.warning.bg)
                .border(0.5, c.warning.border)
                .child(
                    text("Quarantined")
                        .font(kit.ty.small_medium)
                        .color(c.warning.fg),
                ),
        );
    } else if entry.has_update() {
        badges = badges.child(
            Badge::new("Update")
                .variant(BadgeVariant::Accent)
                .build(kit),
        );
    } else if entry.installed_version.is_some() {
        badges = badges.child(
            Badge::new("Installed")
                .variant(BadgeVariant::Subtle)
                .build(kit),
        );
    }

    let name_color = if !entry.platform_supported {
        c.text_faint
    } else {
        c.text_base
    };

    let item = row()
        .key(format!("proto-reg-row-{}", entry.id))
        .w_full()
        .px(8.0)
        .py(7.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.md)
        .cursor(Cursor::Pointer)
        .on_press(move |w: &mut Window| {
            w.prototype_acp.registry.selected_id = id.clone();
            w.prototype_acp.registry.quarantine_confirming = false;
            w.prototype_acp.registry.install_error = None;
        })
        .child(icons::glyph(
            ACP_PLUG_GLYPH,
            13.0,
            if entry.platform_supported {
                c.icon_base
            } else {
                c.icon_faint
            },
        ))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(entry.name.clone())
                        .font(if selected {
                            kit.ty.ui_medium
                        } else {
                            kit.ty.ui
                        })
                        .color(name_color)
                        .truncate(),
                )
                .child(
                    text(format!("{} · v{}", entry.id, entry.version))
                        .font(kit.ty.small)
                        .color(c.text_faint)
                        .truncate(),
                ),
        )
        .child(badges);

    let item = if !entry.platform_supported {
        item.opacity(0.65)
    } else {
        item
    };
    if selected {
        item.fill(c.layer_03)
    } else {
        kit.interactive(item)
    }
}

fn build_registry_detail_pane(
    selected: Option<&ProtoRegistryEntry>,
    reg: &ProtoRegistryState,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let Some(entry) = selected else {
        return col().grow(1.0).h_full().center().child(
            text("No matching agents")
                .font(kit.ty.ui)
                .color(c.text_muted),
        );
    };

    let eid = entry.id.clone();
    let mut content = col().w_full().px(20.0).py(16.0).gap(12.0).min_w(0.0);

    // Title & version header.
    let title_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(icons::glyph(ACP_PLUG_GLYPH, 16.0, c.icon_base))
        .child(
            text(entry.name.clone())
                .font(kit.ty.body_medium)
                .color(c.text_base),
        )
        .child(
            text(format!("v{}", entry.version))
                .font(kit.ty.mono)
                .color(c.text_faint),
        )
        .child(el().grow(1.0))
        .child(
            text(format!("by {}", entry.author))
                .font(kit.ty.small)
                .color(c.text_faint),
        );
    content = content.child(title_row).child(
        text(entry.description.clone())
            .font(kit.ty.ui)
            .color(c.text_muted)
            .wrap(),
    );

    // Platform unsupported callout.
    if !entry.platform_supported {
        let note = entry
            .platform_note
            .as_deref()
            .unwrap_or("This agent does not publish a target for this platform.");
        content = content.child(
            row()
                .w_full()
                .px(12.0)
                .py(9.0)
                .gap(8.0)
                .radius(kit.radius.md)
                .fill(c.layer_02)
                .border(1.0, c.border_base)
                .child(
                    text(note.to_owned())
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap()
                        .grow(1.0),
                ),
        );
    }

    // Quarantine warning callout.
    if let Some(reason) = &entry.quarantine_reason {
        content = content.child(
            col()
                .w_full()
                .px(12.0)
                .py(10.0)
                .gap(4.0)
                .radius(kit.radius.md)
                .fill(c.warning.bg)
                .border(1.0, c.warning.border)
                .child(
                    text("Quarantined in ACP registry")
                        .font(kit.ty.ui_medium)
                        .color(c.warning.fg),
                )
                .child(
                    text(reason.clone())
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .wrap(),
                ),
        );
    }

    // Channel selector when multiple channels exist.
    if entry.platform_supported {
        let mut ch_row = row().w_full().gap(10.0).center_y();
        ch_row = ch_row.child(
            text("Install channel")
                .font(kit.ty.small_medium)
                .color(c.text_muted),
        );
        if entry.available_channels.len() > 1 {
            let mut segs = row().gap(4.0).center_y();
            for &ch in &entry.available_channels {
                let on = entry.selected_channel == ch;
                let eid2 = eid.clone();
                segs = segs.child(
                    Button::new(ch.label())
                        .variant(if on {
                            ButtonVariant::Contrast
                        } else {
                            ButtonVariant::Outline
                        })
                        .control_size(ControlSize::Small)
                        .on_press(move |w: &mut Window| {
                            if let Some(e) = w
                                .prototype_acp
                                .registry
                                .entries
                                .iter_mut()
                                .find(|e| e.id == eid2)
                            {
                                e.selected_channel = ch;
                            }
                        })
                        .build(kit),
                );
            }
            ch_row = ch_row.child(segs);
        } else {
            ch_row = ch_row.child(
                Badge::new(entry.selected_channel.label())
                    .variant(BadgeVariant::Neutral)
                    .build(kit),
            );
        }
        if entry.unverified_selected_channel() {
            ch_row = ch_row.child(
                Badge::new("Unverified checksum")
                    .variant(BadgeVariant::Subtle)
                    .build(kit),
            );
        }
        content = content.child(ch_row);
    }

    if entry.unverified_selected_channel() && entry.platform_supported {
        content = content.child(
            text("This binary target omits a SHA-256 checksum in the registry manifest. Installation is still allowed.")
                .font(kit.ty.small)
                .color(c.text_faint)
                .wrap(),
        );
    }

    if let Some(err) = &reg.install_error {
        content = content.child(
            row()
                .w_full()
                .px(12.0)
                .py(8.0)
                .radius(kit.radius.md)
                .fill(c.danger.bg)
                .border(1.0, c.danger.border)
                .child(
                    text(err.clone())
                        .font(kit.ty.small)
                        .color(c.danger.fg)
                        .wrap(),
                ),
        );
    }

    // Explicit quarantine confirmation box when armed.
    if reg.quarantine_confirming && entry.quarantine_reason.is_some() {
        let confirm_id = eid.clone();
        content = content.child(
            col()
                .key("proto-reg-quarantine-confirm")
                .w_full()
                .px(12.0)
                .py(10.0)
                .gap(8.0)
                .radius(kit.radius.md)
                .fill(c.danger.bg)
                .border(1.0, c.danger.border)
                .child(
                    text("Install quarantined agent anyway?")
                        .font(kit.ty.ui_medium)
                        .color(c.danger.fg),
                )
                .child(
                    text("Only proceed if you trust this release and understand the quarantine notice above.")
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .wrap(),
                )
                .child(
                    row()
                        .gap(8.0)
                        .child(
                            Button::new("Cancel")
                                .variant(ButtonVariant::Outline)
                                .control_size(ControlSize::Small)
                                .on_press(|w: &mut Window| {
                                    w.prototype_acp.registry.quarantine_confirming = false;
                                })
                                .build(kit),
                        )
                        .child(
                            Button::new("Install anyway")
                                .variant(ButtonVariant::Danger)
                                .control_size(ControlSize::Small)
                                .on_press(move |w: &mut Window| {
                                    w.prototype_acp.registry.quarantine_confirming = false;
                                    if let Some(e) = w
                                        .prototype_acp
                                        .registry
                                        .entries
                                        .iter_mut()
                                        .find(|e| e.id == confirm_id)
                                    {
                                        e.installing = true;
                                    }
                                })
                                .build(kit),
                        ),
                ),
        );
    }

    // Primary install/update action row (hidden while inline quarantine confirmation is open).
    if entry.platform_supported && !(reg.quarantine_confirming && entry.quarantine_reason.is_some())
    {
        let mut act_row = row().w_full().pt(6.0).gap(8.0).center_y();
        if entry.installing {
            let spinner = Spinner::new().size(12.0).color(c.text_base).build(kit);
            let stop_id = eid.clone();
            act_row = act_row
                .child(
                    Button::new("Installing…")
                        .variant(ButtonVariant::Loading)
                        .control_size(ControlSize::Regular)
                        .label_with(move |font, ink| {
                            row()
                                .gap(6.0)
                                .center_y()
                                .child(spinner)
                                .child(text("Installing…").font(font).color(ink))
                        })
                        .build(kit)
                        .busy(true),
                )
                .child(
                    text("You can close this view; installation finishes in the background.")
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    Button::new("Finish (demo)")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Mini)
                        .on_press(move |w: &mut Window| {
                            if let Some(e) = w
                                .prototype_acp
                                .registry
                                .entries
                                .iter_mut()
                                .find(|e| e.id == stop_id)
                            {
                                e.installing = false;
                                e.installed_version = Some(e.version.clone());
                            }
                        })
                        .build(kit),
                );
        } else if entry.installed_version.is_some() && !entry.has_update() {
            act_row = act_row.child(
                Button::new("Installed")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Regular)
                    .disabled(true)
                    .build(kit),
            );
        } else {
            let label = if entry.has_update() {
                format!("Update to v{}", entry.version)
            } else {
                format!("Install ({})", entry.selected_channel.label())
            };
            let inst_id = eid.clone();
            let quarantined = entry.quarantine_reason.is_some();
            act_row = act_row.child(
                Button::new(label)
                    .variant(if quarantined {
                        ButtonVariant::Warning
                    } else {
                        ButtonVariant::Contrast
                    })
                    .control_size(ControlSize::Regular)
                    .on_press(move |w: &mut Window| {
                        if quarantined {
                            w.prototype_acp.registry.quarantine_confirming = true;
                        } else if let Some(e) = w
                            .prototype_acp
                            .registry
                            .entries
                            .iter_mut()
                            .find(|e| e.id == inst_id)
                        {
                            e.installing = true;
                        }
                    })
                    .build(kit)
                    .key(format!("proto-reg-install-{}", entry.id)),
            );
        }
        content = content.child(act_row);
    }

    col()
        .key("proto-registry-detail-pane")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .fill(c.bg_base)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content)
}

// ---------------------------------------------------------------------------
// Manual ACP Provider Form (Create & Edit, masked acp.env + Reveal toggle)
// ---------------------------------------------------------------------------

fn build_manual_form_body(window: &Window, kit: &Kit, centered: bool) -> El {
    let c = &kit.c;
    let form = &window.prototype_acp.manual_form;

    let mut fields = col()
        .w_full()
        .max_w(if centered { 620.0 } else { 900.0 })
        .px(20.0)
        .py(16.0)
        .gap(14.0)
        .min_w(0.0);

    if let Some(conflict) = &form.conflict_error {
        fields = fields.child(
            row()
                .key("proto-manual-409")
                .w_full()
                .px(12.0)
                .py(9.0)
                .gap(8.0)
                .center_y()
                .radius(kit.radius.md)
                .fill(c.danger.bg)
                .border(1.0, c.danger.border)
                .child(
                    text(conflict.clone())
                        .role("status")
                        .live_region(LiveRegion::Polite)
                        .font(kit.ty.small)
                        .color(c.danger.fg)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }

    // ID & Display name side-by-side.
    let id_err = form.validation_shown.then(|| form.id_error()).flatten();
    let mut id_input = TextInput::new(&form.id)
        .label("Provider ID")
        .placeholder("e.g. my-agent")
        .text_style(kit.ty.mono)
        .width(None)
        .read_only(form.editing_existing)
        .invalid(id_err.is_some())
        .on_edit(|w: &mut Window| &mut w.prototype_acp.manual_form.id);
    if form.editing_existing {
        id_input = id_input.trailing(icon(kit.glyph.lock, 13.0).color(c.icon_faint).a11y_hidden());
    }
    let mut id_field_builder = Field::new()
        .label("ID")
        .control(id_input.build(kit).key("proto-manual-id"));
    if id_err.is_none() {
        id_field_builder = id_field_builder.suffix(if form.editing_existing {
            "Locked while editing an existing provider."
        } else {
            "Lowercase slug: a-z, 0-9, -, _."
        });
    }
    let mut id_col = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(4.0)
        .child(id_field_builder.build(kit));
    if let Some(err) = id_err {
        id_col = id_col.child(text(err).font(kit.ty.small).color(c.danger.fg).wrap());
    }

    let name_field = Field::new()
        .label("Display name")
        .control(
            TextInput::new(&form.display_name)
                .label("Display name")
                .placeholder("Optional (defaults to ID)")
                .width(None)
                .on_edit(|w: &mut Window| &mut w.prototype_acp.manual_form.display_name)
                .build(kit)
                .key("proto-manual-name"),
        )
        .suffix("Shown in Settings and the Agent picker.")
        .build(kit);

    fields = fields.child(
        row()
            .w_full()
            .gap(12.0)
            .child(id_col)
            .child(col().grow(1.0).min_w(0.0).child(name_field)),
    );

    // Command field.
    let cmd_err = form
        .validation_shown
        .then(|| form.command_error())
        .flatten();
    let mut cmd_field_builder = Field::new().label("Command").control(
        TextInput::new(&form.command)
            .label("Command")
            .placeholder("/usr/local/bin/my-agent or bare binary on PATH")
            .text_style(kit.ty.mono)
            .width(None)
            .invalid(cmd_err.is_some())
            .on_edit(|w: &mut Window| &mut w.prototype_acp.manual_form.command)
            .build(kit)
            .key("proto-manual-command"),
    );
    if cmd_err.is_none() {
        cmd_field_builder = cmd_field_builder
            .suffix("Absolute path or bare command name. Relative paths are rejected.");
    }
    let mut cmd_col = col().w_full().gap(4.0).child(cmd_field_builder.build(kit));
    if let Some(err) = cmd_err {
        cmd_col = cmd_col.child(text(err).font(kit.ty.small).color(c.danger.fg).wrap());
    }
    fields = fields.child(cmd_col);

    // Arguments list (one arg per row, matching TUI ListEditor semantics).
    let mut args_sec = col().w_full().gap(6.0).child(
        row()
            .w_full()
            .center_y()
            .child(text("Arguments").font(kit.ty.ui_medium).color(c.text_base))
            .child(el().grow(1.0))
            .child(
                Button::new("+ Add argument")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(|w: &mut Window| {
                        w.prototype_acp.manual_form.args.push(TextEdit::default());
                    })
                    .build(kit)
                    .key("proto-manual-add-arg"),
            ),
    );
    if form.args.is_empty() {
        args_sec = args_sec.child(
            text("No arguments. Click “+ Add argument” to pass flags without shell quoting.")
                .font(kit.ty.small)
                .color(c.text_faint),
        );
    } else {
        for (idx, arg_edit) in form.args.iter().enumerate() {
            args_sec = args_sec.child(
                row()
                    .key(format!("proto-manual-arg-row-{idx}"))
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(
                        text(format!("{}.", idx + 1))
                            .font(kit.ty.mono)
                            .color(c.text_faint)
                            .w(20.0),
                    )
                    .child(
                        TextInput::new(arg_edit)
                            .label(format!("Argument {}", idx + 1))
                            .placeholder("e.g. --stdio")
                            .text_style(kit.ty.mono)
                            .width(None)
                            .on_edit(move |w: &mut Window| {
                                &mut w.prototype_acp.manual_form.args[idx]
                            })
                            .build(kit)
                            .key(format!("proto-manual-arg-{idx}"))
                            .grow(1.0),
                    )
                    .child(
                        IconButton::new(kit.glyph.close)
                            .variant(IconButtonVariant::GhostMuted)
                            .control_size(ControlSize::Small)
                            .label("Remove argument")
                            .on_press(move |w: &mut Window| {
                                if idx < w.prototype_acp.manual_form.args.len() {
                                    w.prototype_acp.manual_form.args.remove(idx);
                                }
                            })
                            .build(kit)
                            .key(format!("proto-manual-arg-del-{idx}")),
                    ),
            );
        }
    }
    fields = fields.child(args_sec);

    // Environment key-value list with masked values (`TextInput::secure`) + per-row & global Reveal toggle.
    let mut env_sec = col().w_full().gap(6.0).child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                text("Environment")
                    .font(kit.ty.ui_medium)
                    .color(c.text_base),
            )
            .child(
                text("values masked by default")
                    .font(kit.ty.small)
                    .color(c.text_faint),
            )
            .child(el().grow(1.0))
            .child(
                Button::new(if form.reveal_all {
                    "Hide all"
                } else {
                    "Reveal all"
                })
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.prototype_acp.manual_form.reveal_all =
                        !w.prototype_acp.manual_form.reveal_all;
                })
                .build(kit)
                .key("proto-manual-reveal-all"),
            )
            .child(
                Button::new("+ Add variable")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(|w: &mut Window| {
                        w.prototype_acp.manual_form.env.push(ProtoEnvRow {
                            key: TextEdit::default(),
                            value: TextEdit::default(),
                            revealed: false,
                        });
                    })
                    .build(kit)
                    .key("proto-manual-add-env"),
            ),
    );
    if form.env.is_empty() {
        env_sec = env_sec.child(
            text("No extra environment variables. Values are stored in local config and hidden from Sidekick.")
                .font(kit.ty.small)
                .color(c.text_faint),
        );
    } else {
        for (idx, env_row) in form.env.iter().enumerate() {
            let key_err = form
                .validation_shown
                .then(|| form.env_key_error(idx))
                .flatten();
            let is_revealed = env_row.revealed || form.reveal_all;
            let eye_glyph = if is_revealed {
                kit.glyph.eye_off
            } else {
                kit.glyph.eye
            };
            let eye_btn = IconButton::new(eye_glyph)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(if is_revealed {
                    "Mask value"
                } else {
                    "Reveal value"
                })
                .on_press(move |w: &mut Window| {
                    if let Some(row) = w.prototype_acp.manual_form.env.get_mut(idx) {
                        row.revealed = !row.revealed;
                    }
                })
                .build(kit)
                .key(format!("proto-manual-env-eye-{idx}"));

            let mut row_block = col().w_full().gap(3.0).child(
                row()
                    .key(format!("proto-manual-env-row-{idx}"))
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(
                        TextInput::new(&env_row.key)
                            .label(format!("Environment variable name {}", idx + 1))
                            .placeholder("KEY")
                            .text_style(kit.ty.mono)
                            .width(Some(176.0))
                            .invalid(key_err.is_some())
                            .on_edit(move |w: &mut Window| {
                                &mut w.prototype_acp.manual_form.env[idx].key
                            })
                            .build(kit)
                            .key(format!("proto-manual-env-key-{idx}")),
                    )
                    .child(text("=").font(kit.ty.mono).color(c.text_faint))
                    .child(
                        TextInput::new(&env_row.value)
                            .label(format!("Environment variable value {}", idx + 1))
                            .placeholder("Value")
                            .text_style(kit.ty.mono)
                            .width(None)
                            .secure()
                            .revealed(is_revealed)
                            .trailing(eye_btn)
                            .on_edit(move |w: &mut Window| {
                                &mut w.prototype_acp.manual_form.env[idx].value
                            })
                            .build(kit)
                            .key(format!("proto-manual-env-val-{idx}"))
                            .grow(1.0),
                    )
                    .child(
                        IconButton::new(kit.glyph.close)
                            .variant(IconButtonVariant::GhostMuted)
                            .control_size(ControlSize::Small)
                            .label("Remove variable")
                            .on_press(move |w: &mut Window| {
                                if idx < w.prototype_acp.manual_form.env.len() {
                                    w.prototype_acp.manual_form.env.remove(idx);
                                }
                            })
                            .build(kit)
                            .key(format!("proto-manual-env-del-{idx}")),
                    ),
            );
            if let Some(err) = key_err {
                row_block =
                    row_block.child(text(err).font(kit.ty.small).color(c.danger.fg).pl(2.0));
            }
            env_sec = env_sec.child(row_block);
        }
    }
    fields = fields.child(env_sec);

    let scroll_body = col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .items_center()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(fields);

    let form_footer = row()
        .w_full()
        .px(20.0)
        .py(11.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(
            Button::new("Simulate 409")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.prototype_acp.manual_form.conflict_error =
                        if w.prototype_acp.manual_form.conflict_error.is_some() {
                            None
                        } else {
                            Some(
                                "409 Conflict — an install or update is already in progress for this provider ID. Try again when it finishes.".to_owned(),
                            )
                        };
                })
                .build(kit)
                .key("proto-manual-sim-409"),
        )
        .child(el().grow(1.0))
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .on_press(|w: &mut Window| {
                    w.prototype_acp.subview = ProvidersSubview::Detail;
                })
                .build(kit)
                .key("proto-manual-cancel"),
        )
        .child(
            Button::new(if form.editing_existing {
                "Save changes"
            } else {
                "Add provider"
            })
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Regular)
            .on_press(|w: &mut Window| {
                w.prototype_acp.manual_form.validation_shown = true;
                if w.prototype_acp.manual_form.has_any_error() {
                    return;
                }
                let id = w.prototype_acp.manual_form.id.text.trim().to_owned();
                let display = {
                    let t = w.prototype_acp.manual_form.display_name.text.trim();
                    if t.is_empty() { id.clone() } else { t.to_owned() }
                };
                let command = w.prototype_acp.manual_form.command.text.trim().to_owned();
                let args: Vec<String> = w
                    .prototype_acp
                    .manual_form
                    .args
                    .iter()
                    .map(|a| a.text.clone())
                    .filter(|a| !a.is_empty())
                    .collect();
                let env: Vec<(String, String)> = w
                    .prototype_acp
                    .manual_form
                    .env
                    .iter()
                    .filter(|r| !r.key.text.trim().is_empty())
                    .map(|r| (r.key.text.trim().to_owned(), r.value.text.clone()))
                    .collect();
                if let Some(existing) = w.prototype_acp.providers.iter_mut().find(|p| p.id == id) {
                    let shadowed = match &existing.source {
                        ProviderSource::Manual { shadowed, .. } => shadowed.clone(),
                        ProviderSource::Registry { version, channel, .. } => {
                            Some(format!("Registry v{version} · {}", channel.label()))
                        }
                        ProviderSource::Detected { .. } => Some("Detected binary".to_owned()),
                        ProviderSource::Native => None,
                    };
                    existing.display_name = display;
                    existing.source = ProviderSource::Manual {
                        command,
                        args,
                        env,
                        shadowed,
                    };
                    w.prototype_acp.drain_notice = Some(
                        "Saved. 1 active turn is draining on the previous configuration."
                            .to_owned(),
                    );
                } else {
                    w.prototype_acp.providers.push(ProtoProvider {
                        id: id.clone(),
                        display_name: display,
                        enabled: true,
                        source: ProviderSource::Manual {
                            command,
                            args,
                            env,
                            shadowed: None,
                        },
                        availability: Availability::Ready,
                        posture: vec![acp_posture_dimension(0)],
                        reasoning_summary: None,
                    });
                }
                w.prototype_acp.selected_provider_id = id;
                w.prototype_acp.subview = ProvidersSubview::Detail;
            })
            .build(kit)
            .key("proto-manual-save"),
        );

    col()
        .key("proto-manual-form")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .fill(c.bg_base)
        .child(scroll_body)
        .child(form_footer)
}

// ---------------------------------------------------------------------------
// Destructive Uninstall / Remove Confirmation Dialog (matching dialogs/delete.rs)
// ---------------------------------------------------------------------------

fn build_confirm_dialog(window: &Window, confirm: &ProtoConfirmDialog, kit: &Kit) -> El {
    let c = &kit.c;
    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
    let title = if confirm.is_uninstall {
        "Uninstall provider"
    } else {
        "Remove manual provider"
    };
    let action_label = if confirm.is_uninstall {
        "Uninstall"
    } else {
        "Remove"
    };

    let header = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .center_y()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(text(title).font(kit.ty.ui_medium).color(c.text_base))
        .child(el().grow(1.0))
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .label("Close")
                .on_press(|w: &mut Window| w.prototype_acp.confirm_dialog = None)
                .build(kit)
                .size(22.0, 22.0),
        );

    let mut body = col()
        .w_full()
        .px(16.0)
        .py(14.0)
        .gap(8.0)
        .child(
            text(format!("{action_label} “{}”?", confirm.provider_name))
                .font(kit.ty.body_medium)
                .color(c.text_base)
                .wrap(),
        )
        .child(
            text("Historical sessions using this provider will stay readable.")
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    if let Some(reverts) = &confirm.reverts_to {
        body = body.child(
            text(format!(
                "Removing this manual override will revert to {reverts}."
            ))
            .font(kit.ty.small)
            .color(c.text_muted)
            .wrap(),
        );
    }
    if let Some(err) = &confirm.conflict_409 {
        body = body.child(
            text(err.clone())
                .key("proto-confirm-409")
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap(),
        );
    }

    let del_id = confirm.provider_id.clone();
    let footer = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(
            Button::new("Sim 409")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Mini)
                .on_press(|w: &mut Window| {
                    if let Some(d) = &mut w.prototype_acp.confirm_dialog {
                        d.conflict_409 = if d.conflict_409.is_some() {
                            None
                        } else {
                            Some(format!(
                                "409 Conflict — stop the working session using {} before removing it.",
                                d.provider_name
                            ))
                        };
                    }
                })
                .build(kit),
        )
        .child(el().grow(1.0))
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .on_press(|w: &mut Window| w.prototype_acp.confirm_dialog = None)
                .build(kit)
                .help(tooltip_with_chord("Cancel", &esc_hint)),
        )
        .child(
            Button::new(action_label)
                .variant(ButtonVariant::Danger)
                .control_size(ControlSize::Regular)
                .disabled(confirm.conflict_409.is_some())
                .on_press(move |w: &mut Window| {
                    w.prototype_acp.providers.retain(|p| p.id != del_id);
                    if let Some(first) = w.prototype_acp.providers.first() {
                        w.prototype_acp.selected_provider_id = first.id.clone();
                    }
                    w.prototype_acp.confirm_dialog = None;
                })
                .build(kit),
        );

    col()
        .key("proto-acp-confirm-dialog")
        .role("dialog")
        .label(title)
        .w_full()
        .max_w(CONFIRM_DIALOG_WIDTH)
        .radius(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header)
        .child(body)
        .child(footer)
}

// ---------------------------------------------------------------------------
// Floating Prototype Variant Switcher Bar (per prototype/UI.md)
// ---------------------------------------------------------------------------

fn build_switcher_bar(state: &ProtoAcpState, kit: &Kit) -> El {
    let c = &kit.c;
    let pill = row()
        .key("proto-switcher-pill")
        .px(10.0)
        .py(5.0)
        .gap(8.0)
        .center_y()
        .radius(999.0)
        .fill(c.layer_03)
        .border(1.0, c.border_strong)
        .child(
            Button::new("←")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Mini)
                .on_press(|w: &mut Window| {
                    w.prototype_acp.variant = w.prototype_acp.variant.prev();
                })
                .build(kit)
                .key("proto-switch-prev"),
        )
        .child(
            text(state.variant.label())
                .font(kit.ty.small_medium)
                .color(c.text_base),
        )
        .child(
            Button::new("→")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Mini)
                .on_press(|w: &mut Window| {
                    w.prototype_acp.variant = w.prototype_acp.variant.next();
                })
                .build(kit)
                .key("proto-switch-next"),
        )
        .child(el().w(1.0).h(14.0).fill(c.border_base))
        .child(switcher_jump_chip(
            "General",
            state.tab == SettingsTab::General,
            |w: &mut Window| {
                w.prototype_acp.tab = SettingsTab::General;
                w.prototype_acp.confirm_dialog = None;
            },
            kit,
        ))
        .child(switcher_jump_chip(
            "Providers",
            state.tab == SettingsTab::Providers
                && state.subview == ProvidersSubview::Detail
                && state.confirm_dialog.is_none(),
            |w: &mut Window| {
                w.prototype_acp.tab = SettingsTab::Providers;
                w.prototype_acp.subview = ProvidersSubview::Detail;
                w.prototype_acp.confirm_dialog = None;
            },
            kit,
        ))
        .child(switcher_jump_chip(
            "Registry",
            state.tab == SettingsTab::Providers && state.subview == ProvidersSubview::Registry,
            |w: &mut Window| {
                w.prototype_acp.tab = SettingsTab::Providers;
                w.prototype_acp.subview = ProvidersSubview::Registry;
                w.prototype_acp.confirm_dialog = None;
            },
            kit,
        ))
        .child(switcher_jump_chip(
            "Manual",
            state.tab == SettingsTab::Providers && state.subview == ProvidersSubview::ManualForm,
            |w: &mut Window| {
                w.prototype_acp.tab = SettingsTab::Providers;
                if let Some(goose) = w
                    .prototype_acp
                    .providers
                    .iter()
                    .find(|p| p.id == "goose")
                    .cloned()
                {
                    w.prototype_acp.manual_form = ProtoManualFormState::for_provider(&goose);
                }
                w.prototype_acp.subview = ProvidersSubview::ManualForm;
                w.prototype_acp.confirm_dialog = None;
            },
            kit,
        ))
        .child(
            icon(&glyphs::ARROW_RIGHT, 10.0)
                .color(c.text_faint)
                .a11y_hidden(),
        )
        .child(switcher_jump_chip(
            if state.narrow_preview {
                "Wide"
            } else {
                "Narrow"
            },
            state.narrow_preview,
            |w: &mut Window| {
                w.prototype_acp.narrow_preview = !w.prototype_acp.narrow_preview;
            },
            kit,
        ));

    row()
        .key("proto-switcher-bar")
        .pin(Some(0.0), None, Some(0.0), Some(10.0))
        .justify_center()
        .child(kit.elevate(pill, &kit.elevation.floating))
}

fn switcher_jump_chip(
    label: &'static str,
    active: bool,
    on_press: fn(&mut Window),
    kit: &Kit,
) -> El {
    let c = &kit.c;
    row()
        .px(7.0)
        .h(20.0)
        .center()
        .radius(999.0)
        .fill(if active { c.bg_accent } else { c.layer_03 })
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(text(label).font(kit.ty.small_medium).color(if active {
            c.text_contrast
        } else {
            c.text_base
        }))
}
