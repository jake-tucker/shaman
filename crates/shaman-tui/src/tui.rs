//! Ratatui view state and terminal lifecycle.

mod agent_selection_list;
mod approval;
mod approval_posture_picker;
mod aside;
mod attachment_check;
mod attachment_preview;
mod caret;
mod clipboard;
mod clipboard_paste;
mod commands;
mod completion;
mod completion_details;
mod composer;
mod composer_menu;
mod composer_top;
mod connect_overlay;
mod context_overlay;
mod destination;
mod directory_browser;
mod drawn_pane;
mod event_loop;
mod field_caret;
use shaman_client_model::discovery as found_machines;
mod fuzzy;
mod grant_editor;
mod hyperlink;
mod icon_picker;
mod identity_modal;
mod identity_step;
mod integrations;
mod interactive_pairing;
mod issues;
mod keymap;
mod list_editor;
mod list_window;
mod manual_form;
mod markdown;
mod metrics;
mod model_details;
mod model_options;
mod model_picker;
mod notice;
mod onboarding;
mod pair_back;
mod pointer_targets;
mod provider_icons;
mod provider_management;
mod pull_requests;
mod questionnaire;
mod registry_browser;
mod relay_overlay;
mod rename_dialog;
mod render;
mod selection;
mod serve_overlay;
mod session_picker;
mod setting_details;
mod settings_panel;
mod shimmer;
mod side_column;
mod sidebar;
mod slots;
mod spinner;
mod state;
mod subagent_picker;
mod subagent_place;
mod text_binding;
mod text_editor;
mod text_layout;
mod theme_picker;
mod transcript;
mod unreachable_reason;
mod update;
mod usage;
mod visual_preview;
mod workspace_picker;
mod worktree_picker;
mod wrapped_text;
mod wsl;

pub use crate::terminal::{
    CellSize, GraphicsProtocol, TerminalColor, TerminalColorProbe, TerminalFacts,
};
pub use attachment_check::AttachmentCheckId;
pub use attachment_preview::{Thumbnail, ThumbnailRequest};
pub use clipboard::{ClipboardContent, ClipboardRead, PasteId};
pub use commands::{NumericDigit, SemanticCommandId};
pub use completion::CompletionMode;
pub use connect_overlay::ConnectRequest;
pub use context_overlay::ContextBreakdownRefusal;
pub use directory_browser::DirectoryListingId;
pub use event_loop::{HeadlessRun, run};
pub use field_caret::TextEdit;
pub use identity_modal::{IdentityAct, IdentityRequest, IdentityUse};
pub use identity_step::{
    CANCELLED_IN_PLACE, FirstUseProbeResult, FirstUseTarget, HEADING as IDENTITY_STEP_HEADING,
    HybridOption, IdentityStep, IdentityStepAction, LONG_WAIT_AT, LONG_WAIT_NOTICE, ProbeRow,
    ProbeRowStatus, RequestingOverlay, SLOW_WAIT_AT, SLOW_WAIT_NOTICE, SOFTWARE_QUESTION,
    SoftwareOption, default_probe_checklist, probe_result_from_status,
};
pub use integrations::{
    ForgeAnswer, ForgeAsk, IntegrationsInputCommand, IntegrationsTarget, TypedText,
};
pub use issues::{IssuesAnswer, IssuesAsk, IssuesInputCommand, IssuesKey, IssuesTarget};
pub use keymap::command_for_terminal_event;
pub use metrics::{
    MetricsReadRefusal, MetricsTab, calendar::MetricsRange, chart::MetricsMeasure,
    insights::InsightsPanel,
};
pub use provider_management::{
    ProviderAsk, ProviderFailure, ProviderManaged, ProviderRequest, UpdatesChecked,
};
pub use pull_requests::{WorkAnswer, WorkAsk, WorkInputCommand, WorkTarget};
pub use relay_overlay::{RelayLoginFollow, RelayRequest};
pub use serve_overlay::ServeRequest;
pub use shaman_client_model::listing::{
    EverywhereListRequest, SessionListRequest, SessionListScope, SessionListSurface,
};
pub use shaman_client_model::{
    chord::Platform, session::AttachFailure, submission::PreparationFailure,
};
pub use state::{
    Application, ApplicationEvent, ApplicationTransition, CommandId, ModelListRequest,
    PaletteInput, ScrollDirection, SettingRequest, TerminalEventTaken, TuiState,
    WorkspaceListRequest, WorkspaceResolutionSurface,
};
pub use update::{RunEnd, UPDATED, UpdateAnswer, UpdateAsk, UpdateHandoff, hand_over};
pub use visual_preview::{VisualStill, VisualStillFailure, VisualStillRequest};
pub use wsl::{WslAnswer, WslAsk, WslInputCommand};
