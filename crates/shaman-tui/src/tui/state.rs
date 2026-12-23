//! Application and view state: the Session projection the TUI renders, the
//! events it accepts, and the transitions it asks the runtime to perform.

use shaman_client_model::access::{PeerAnswer, PeerAsk, RemovalTarget};
mod palette;
pub use palette::PaletteInput;

use crate::tui::commands::InvokeOn as _;
use crate::tui::metrics::MetricsTabView as _;
use crate::tui::metrics::calendar::MetricsRangeView as _;
use crate::tui::metrics::chart::MetricsMeasureView as _;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};
use crossterm::event::{
    Event as InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::{Frame, layout::Position, style::Style};

use shaman_client_model::{
    client::{AvailabilityContext, ClientModel, CommandAvailability, operates_sessions},
    connection::Lifecycle,
    draft::LeftBehind,
    entrance::{
        Applied, ClientEvent, ClientTransition, CommandContext, CommandSubject, ReaderAct,
        SemanticSessionCommand, SubmissionOutcome,
    },
    events::{ManagedEvent, RecoveryStatus, SessionEvent, SubagentTreeEvent},
    keys::{InterruptTarget, QueuedPromptStep},
    model_picker::PostureCycle,
    remote_access::AccessMoved,
    session::{AttachFailure, Hydrated, SessionEventTaken, SessionProjection},
    sidebar::SidebarListing,
    subagent_picker::SubagentPickerRow,
    submission::{CreationTaken, LandingPlace, PreparationAttempt, PreparationFailure},
    view::{PressedUnit, SessionView, UnitPress},
};

use crate::{
    protocol::{
        Activity, AdmitPromptRequest, AgentSelection, AgentSelectionOperationId, ApprovalId,
        AttachmentId, ComposerReference, CreateSessionRequest, EffectiveSettings, MAX_TITLE_CHARS,
        MessageId, ModelCatalog, Outlook, PromptDelivery, PromptId, QuestionnaireId,
        ResolveWorkspaceRequest, SessionErrorCode, SessionId, SessionListItem, SessionReference,
        SessionSnapshot, SettingMutation, SettingsDiagnostic, SkillCatalog, SkillCatalogRequest,
        TextSelectionCopy, UnreachableReason, UpdateAgentSelectionRequest, UsageMetricsBreakdown,
        UsageMetricsModelView, Workspace, WorkspaceId, one_line_title,
        settings::SettingChoiceSurface,
    },
    terminal::{CellSize, GraphicsProtocol, TerminalFacts},
    theme::{Theme, ThemeCatalog},
};

use super::{
    EverywhereListRequest, SessionListRequest, SessionListSurface,
    agent_selection_list::AgentSelectionAction,
    approval_posture_picker::{ApprovalPosturePicker, PostureBounds},
    aside::{Aside, AsidePresentation, AsidePress},
    attachment_check::{AttachmentCheckId, AttachmentChecks},
    attachment_preview::{
        AttachmentPreviews, PreviewMode, PreviewScope, Thumbnail, ThumbnailRequest,
    },
    clipboard::{ClipboardRead, PasteId},
    clipboard_paste::ClipboardPastes,
    commands::{DiagramTarget, SemanticCommandId, SemanticInvocation, SemanticSubject},
    completion::{CompletionConfirmation, CompletionMode, ComposerCompletion},
    composer::{ComposerCarets, Composers, ComposersMut, DraftKey, SelectionMotion},
    composer_menu::{ComposerMenu, ComposerMenuItem},
    connect_overlay::{ConnectOverlay, ConnectRequest},
    context_overlay::{ContextBreakdownRefusal, ContextOverlay},
    destination::{Destination, DestinationPurpose},
    directory_browser::{
        DirectoryBrowserProvenance, DirectoryBrowserView, DirectoryListingAsk, DirectoryListingId,
    },
    icon_picker::{IconPicker, IconPickerTarget},
    identity_modal::{
        IdentityAct, IdentityActed, IdentityChoice, IdentityModal, IdentityPress, IdentityRequest,
        IdentityUse,
    },
    identity_step::{FirstUseTarget, IdentityStepAction, RequestingOverlay},
    keymap::{
        MetricsKeys, command_for_approval_posture_picker_event, command_for_aside_event,
        command_for_completion_event, command_for_composer_menu_event,
        command_for_connect_overlay_event, command_for_context_overlay_event,
        command_for_directory_browser_event, command_for_icon_picker_event,
        command_for_identity_modal_event, command_for_identity_step_event,
        command_for_interrupt_confirmation_event, command_for_leader_event,
        command_for_list_editor_event, command_for_manual_form_event,
        command_for_metrics_view_event, command_for_model_options_event,
        command_for_model_picker_event, command_for_monitoring_subagent_view_event,
        command_for_numeric_editor_event, command_for_queued_prompt_event,
        command_for_registry_browser_event, command_for_relay_overlay_event,
        command_for_rename_dialog_event, command_for_serve_overlay_event,
        command_for_session_picker_event, command_for_settings_panel_event,
        command_for_sidebar_event, command_for_sidebar_menu_event,
        command_for_subagent_picker_event, command_for_subagent_view_event,
        command_for_subagent_view_leader_event, command_for_terminal_event,
        command_for_text_editor_event, command_for_theme_picker_event,
        command_for_workspace_description_editor_event, command_for_workspace_picker_event,
        command_for_workspace_picker_menu_event,
    },
    manual_form::ManualForm,
    metrics::{
        BucketMove, FocusMove, MetricsReadRefusal, MetricsTab, MetricsView, Offered,
        Receipt as MetricsReceipt,
        calendar::MetricsRange,
        chart::MetricsMeasure,
        insights::{InsightsPanel, InsightsView, ItemMove, PanelMove, RowScroll},
    },
    model_options::{ModelOptions, ModelOptionsOwner, ReasoningCycle, cycle_reasoning_effort},
    model_picker::{ModelPicker, ModelPickerPurpose},
    notice::{ApplicationNotice, AttachmentDemotion, Notice, PasteFailure},
    onboarding::{Advance, DerivationMove, Heard, Onboarding, Opening, OwnServer, RootsEdit},
    pair_back::{OfferFix, PairBackOption},
    provider_management::{
        InventoryHold, ProviderAsk, ProviderFailure, ProviderManaged, ProviderRequest,
    },
    registry_browser::{BrowserOpening, InstallAsked, RegistryBrowser},
    relay_overlay::{
        ListingLanded, RelayLoginAct, RelayLoginFollow, RelayLoginLead, RelayOverlay, RelayRequest,
        RelaySurface,
    },
    rename_dialog::{RenameDialog, RenamePress},
    render::render_with_slots,
    selection::{
        SelectionCell, SelectionFrame, SelectionGranularity, SelectionSurface, TextSelection,
    },
    serve_overlay::{
        DirectExtraKind, ServeIdentityKeys, ServeInputMode, ServeOverlay, ServeRequest, ServeWays,
        WayAction,
    },
    session_picker::{SessionPicker, SessionPickerListing},
    settings_panel::{AvailabilityRead, ProvidersAction, RowOpened, SettingsPanel},
    sidebar::{Sidebar, SidebarActivation, SidebarPress},
    slots::RenderSlots,
    subagent_picker::SubagentPicker,
    subagent_place::SpawnPlaces,
    text_binding::{BoundAttachment, attachment_name},
    text_editor::CaretMove,
    theme_picker::ThemePicker,
    transcript::{
        DiagramToggleRow, Grouping, InterventionRows, MessageStart, PendingPrompt, TranscriptCache,
        TranscriptDiagramId, TranscriptDiagrams, TranscriptDisclosure, TranscriptFolds,
        TranscriptGroups, TranscriptModelNames, TranscriptTurnFolds, TranscriptView,
        TranscriptVisibility, UnitKey, UnitStart,
    },
    visual_preview::{
        ExportVisualPlan, VisualDecodeTarget, VisualExportRequest, VisualExports, VisualPreviews,
        VisualStill, VisualStillFailure, VisualStillRequest, plan_visual_export_command,
    },
    workspace_picker::{WorkspacePickerChoice, WorkspacePickerView},
    worktree_picker::{
        CheckoutRemovalId, WorktreeChoice, WorktreePickerRow, WorktreePickerView,
        WorktreeRemovalAsk,
    },
};

#[cfg(test)]
mod live_output_tests;

/// Rows scrolled per mouse wheel tick, matching common terminal conventions.
pub(super) const WHEEL_SCROLL_ROWS: usize = 3;
/// [`WHEEL_SCROLL_ROWS`] as the rows the Insights panels scroll through
/// their body.
const METRICS_WHEEL_ROWS: u16 = WHEEL_SCROLL_ROWS as u16;
/// How long after one left press a second one at the same place continues
/// the click count rather than starting it over. Fixed presentation
/// behavior, not a Setting; injectable for tests.
const CLICK_INTERVAL: Duration = Duration::from_millis(500);
/// How far, in cells on either axis, a press may land from the previous one
/// and still continue the click count.
const CLICK_SLOP: u16 = 1;
/// Click counts stop growing here, so a fourth rapid click reads as a third.
const CLICK_COUNT_LIMIT: u8 = 3;

#[derive(Clone)]
struct PresentationClock(Arc<dyn Fn() -> Instant + Send + Sync>);

impl PresentationClock {
    fn now(&self) -> Instant {
        (self.0)()
    }
}

impl Default for PresentationClock {
    fn default() -> Self {
        Self(Arc::new(Instant::now))
    }
}

impl std::fmt::Debug for PresentationClock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PresentationClock(..)")
    }
}

/// The wall clock a Session's own timestamps are read against, for a surface
/// ticking how long work has been running from when the Server said it began.
#[derive(Clone)]
struct SessionClock(Arc<dyn Fn() -> crate::protocol::SessionTimestamp + Send + Sync>);

impl SessionClock {
    fn now(&self) -> crate::protocol::SessionTimestamp {
        (self.0)()
    }
}

impl Default for SessionClock {
    fn default() -> Self {
        Self(Arc::new(crate::protocol::SessionTimestamp::now))
    }
}

/// The time zone the reader's calendar is cut in, read each time it is
/// asked so a zone the host moves to is followed.
#[derive(Clone)]
struct LocalZone(Arc<dyn Fn() -> jiff::tz::TimeZone + Send + Sync>);

impl LocalZone {
    fn now(&self) -> jiff::tz::TimeZone {
        (self.0)()
    }
}

impl std::fmt::Debug for LocalZone {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("LocalZone(..)")
    }
}

impl Default for LocalZone {
    fn default() -> Self {
        Self(Arc::new(jiff::tz::TimeZone::system))
    }
}

impl std::fmt::Debug for SessionClock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SessionClock(..)")
    }
}

/// How long a self-presented Intervention panel ignores every key, so a
/// reader already mid-keystroke cannot answer something they have not read.
const INTERVENTION_ARMING_DELAY: Duration = Duration::from_millis(250);

/// One Intervention of the open Session: a pending Approval awaiting a
/// Decision or a pending Questionnaire awaiting an Answer. The two are one
/// thing to the reader — something the Session owes them — so presentation
/// and dismissal name them together and in one Transcript order.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum InterventionId {
    Approval(ApprovalId),
    Questionnaire(QuestionnaireId),
}

/// An Intervention ready to present, carrying what its panel needs to open
/// on it, so the presentation step never looks the same thing up twice.
#[derive(Clone, Debug)]
enum PresentableIntervention {
    Approval(ApprovalId),
    Questionnaire(crate::protocol::Questionnaire),
}

/// Which surface above the Intervention panels owns the keys. One reading
/// serves both the key routing, which asks it what to dispatch to, and
/// self-presentation, which asks it whether anything stands in the way.
#[derive(Clone, Copy, Debug)]
enum SurfaceAboveInterventions {
    ApprovalPosture,
    Selection(SelectionSurface),
    Sidebar,
    Aside,
    /// Not a surface at all, but the same answer: the Session's own Origin has
    /// stopped answering, or does not let this side operate its Sessions, so a
    /// Decision taken now would go nowhere, and its Interventions present
    /// themselves as soon as one would not.
    UnanswerableOrigin,
}

/// A list standing over the screen that follows the pointer: moving it onto
/// an entry moves Row Focus there. Each is the list that also has the keys,
/// so the pointer and the keys always drive the same focus.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PointerList {
    Themes,
    Models,
    Sessions,
    ApprovalPosture,
    Worktrees,
    ModelOptions,
    SidebarMenu,
    WorkspacePickerMenu,
    Workspaces,
    Subagents,
    Icons,
    DirectoryBrowser,
    Settings,
    /// The list editor, whose rows are where typing lands: a press moves
    /// that place and saves nothing, which is what Enter does there.
    ListEditor,
    /// A Questionnaire's choices, where a press selects as Space does and
    /// never moves on or submits as Enter would.
    Questionnaire,
    /// The completion list over the composer, which stands beside what it
    /// covers rather than holding the pointer to itself: a press elsewhere
    /// reaches whatever is drawn there.
    Completions,
}

impl PointerList {
    /// The list `surface` is, where it follows the pointer at all. The Usage
    /// Metrics view is a whole view rather than a list, and the other
    /// overlays offer no list to walk.
    fn over(surface: SelectionSurface) -> Option<Self> {
        Some(match surface {
            SelectionSurface::Themes => Self::Themes,
            SelectionSurface::Models => Self::Models,
            SelectionSurface::Sessions => Self::Sessions,
            SelectionSurface::Worktrees => Self::Worktrees,
            SelectionSurface::ModelOptions => Self::ModelOptions,
            SelectionSurface::SidebarMenu => Self::SidebarMenu,
            SelectionSurface::WorkspacePickerMenu => Self::WorkspacePickerMenu,
            SelectionSurface::Workspaces => Self::Workspaces,
            SelectionSurface::Subagents => Self::Subagents,
            SelectionSurface::Icons => Self::Icons,
            SelectionSurface::DirectoryBrowser => Self::DirectoryBrowser,
            SelectionSurface::Settings => Self::Settings,
            SelectionSurface::ListEditor => Self::ListEditor,
            _ => return None,
        })
    }

    /// Whether a press on the list is answered here. Lists that answered
    /// presses before they followed the pointer go on answering them where
    /// they always have, each in its own way.
    fn answers_presses(self) -> bool {
        !matches!(
            self,
            Self::SidebarMenu
                | Self::WorkspacePickerMenu
                | Self::Workspaces
                | Self::Subagents
                | Self::Icons
                | Self::DirectoryBrowser
                | Self::Settings
        )
    }

    /// Whether the list holds the pointer to its box, as a picker the keys
    /// are held by does: a press inside it on no entry moves nothing.
    fn is_modal(self) -> bool {
        !matches!(self, Self::Completions | Self::Questionnaire)
    }
}

/// A run of cells on one row that a press can land on, as the frame that drew
/// it recorded them. A frame that did not draw the affordance records nothing,
/// so a stale reading can never answer a press.
#[derive(Clone, Debug)]
pub(super) struct PointableSpan {
    row: u16,
    columns: std::ops::Range<u16>,
}

impl PointableSpan {
    pub(super) fn new(row: u16, columns: std::ops::Range<u16>) -> Self {
        Self { row, columns }
    }

    fn contains(&self, position: Position) -> bool {
        self.row == position.y && self.columns.contains(&position.x)
    }
}

pub use shaman_client_model::workspaces::{WorkspaceListRequest, WorkspaceResolutionSurface};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelListRequest {
    sequence: u64,
    outlook: Outlook,
}

impl ModelListRequest {
    pub(super) const fn new(sequence: u64, outlook: Outlook) -> Self {
        Self { sequence, outlook }
    }

    pub fn outlook(&self) -> &Outlook {
        &self.outlook
    }

    pub(super) fn rename_origins(&mut self, renames: &shaman_client_model::remotes::RemoteRenames) {
        renames.apply_origin(&mut self.outlook);
    }

    pub(super) fn with_outlook(mut self, outlook: Outlook) -> Self {
        self.outlook = outlook;
        self
    }
}

/// The terminal's half of one Session view: where the reader is scrolled to
/// and what the last frame drew of the Transcript. Its other half, the
/// reader's disclosure of that Transcript, is the model's
/// ([`shaman_client_model::view::SessionView`]), held under the same Session;
/// the two are made and let go of together.
#[derive(Clone, Debug)]
pub(super) struct SessionInteraction {
    pub(super) follow_latest: Cell<bool>,
    pub(super) anchor: Cell<Option<TranscriptAnchor>>,
    /// Rendering records the latest terminal geometry so semantic page commands can use it.
    pub(super) viewport: RefCell<Option<TranscriptViewport>>,
    /// Per-diagram Mermaid source toggles for this Session's Transcript.
    pub(super) diagrams: TranscriptDiagrams,
}

impl SessionInteraction {
    /// A Session view the reader has not scrolled yet, which follows the
    /// latest of its Transcript.
    fn following_latest() -> Self {
        Self {
            follow_latest: Cell::new(true),
            anchor: Cell::new(None),
            viewport: RefCell::new(None),
            diagrams: TranscriptDiagrams::default(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct TranscriptAnchor {
    pub(super) message_id: MessageId,
    pub(super) screen_row: isize,
}

#[derive(Clone, Debug)]
pub(super) struct TranscriptViewport {
    pub(super) height: usize,
    pub(super) scroll_position: usize,
    pub(super) maximum_scroll: usize,
    pub(super) message_starts: Vec<MessageStart>,
    pub(super) unit_starts: Vec<UnitStart>,
    pub(super) diagram_toggles: Vec<DiagramToggleRow>,
    /// Terminal row the first projected transcript row was drawn on, with the
    /// count of rows below it and the horizontal Session Content Column, so a
    /// pointer position maps back to a transcript row without re-deriving the
    /// frame's layout and clicks in centered gutters reach nothing.
    pub(super) content_top: u16,
    pub(super) content_rows: u16,
    pub(super) content_left: u16,
    pub(super) content_width: u16,
}

impl TranscriptViewport {
    /// The toggleable Mermaid diagram whose header covers `position`, if any.
    fn diagram_toggle_at(&self, position: Position) -> Option<TranscriptDiagramId> {
        let row = self.transcript_row(position)?;
        self.diagram_toggles
            .iter()
            .find(|toggle| toggle.contains_header(row))
            .map(|toggle| toggle.id)
    }

    /// The toggleable Mermaid diagram a keyboard toggle acts on: the last
    /// toggleable diagram whose header or body intersects the viewport, or
    /// `None` when no toggleable diagram is in view.
    fn active_diagram_toggle(&self) -> Option<TranscriptDiagramId> {
        let top = self.scroll_position;
        let bottom = top.saturating_add(self.height);
        self.diagram_toggles
            .iter()
            .rev()
            .find(|toggle| toggle.intersects_viewport(top, bottom))
            .map(|toggle| toggle.id)
    }
    /// The transcript row drawn at `screen_row`, or `None` when that terminal
    /// row belongs to another part of the frame.
    fn transcript_row(&self, position: Position) -> Option<usize> {
        let column = position.x.checked_sub(self.content_left)?;
        if column >= self.content_width {
            return None;
        }
        let offset = position.y.checked_sub(self.content_top)?;
        (offset < self.content_rows)
            .then(|| self.scroll_position.saturating_add(usize::from(offset)))
    }

    /// The projected unit drawn at `screen_row`, with the transcript row the
    /// pointer landed on. Units are recorded in row order, so this is a binary
    /// search rather than a scan of the transcript.
    fn unit_at(&self, position: Position) -> Option<(UnitStart, usize)> {
        let row = self.transcript_row(position)?;
        let index = self
            .unit_starts
            .partition_point(|start| start.row <= row)
            .checked_sub(1)?;
        let start = self.unit_starts[index];
        start.contains(row).then_some((start, row))
    }

    fn anchor_at(&self, scroll_position: usize) -> Option<TranscriptAnchor> {
        let message_start = self
            .message_starts
            .iter()
            .rev()
            .find(|start| start.row <= scroll_position)
            .or_else(|| self.message_starts.first())?;
        Some(TranscriptAnchor {
            message_id: message_start.message_id,
            screen_row: (message_start.row as isize).saturating_sub_unsigned(scroll_position),
        })
    }
}

/// A Session the reader asked to open from a Transcript entry leading into
/// it, and how a refusal to open it names it.
#[derive(Clone, Debug)]
struct LedOpening {
    session: SessionReference,
    named: &'static str,
}

#[derive(Clone, Debug)]
pub struct TuiState {
    /// What this Client holds of the Servers it reads, which it shares with
    /// every Client that draws from the model (ADR-0084): the Outlook, how
    /// each Server stands, the open Session as it lands, and the Sessions
    /// heard to be gone. What is left here is the TUI's own, until each
    /// surface moves down to the model as the desktop app reaches it.
    pub(super) model: ClientModel,
    hyperlinks: bool,
    left_press: Option<LeftPress>,
    last_click: Option<LastClick>,
    /// The cell the terminal last reported the pointer over, so motion that
    /// reports the cell it already stood on moves no focus.
    last_pointer: Option<Position>,
    /// Only references painted in the transcript open a page. The composer
    /// keeps a press for placing its cursor.
    pub(super) transcript_references:
        super::pointer_targets::PointerTargets<Arc<ComposerReference>>,
    click_interval: Duration,
    pub(super) text_selection: Cell<Option<TextSelection>>,
    pub(super) selection_frames: RefCell<Vec<SelectionFrame>>,
    pub(super) selection_overlay_area: Cell<Option<ratatui::layout::Rect>>,
    pub(super) worktree_picker: WorktreePickerView,
    initial_context_resolved: bool,
    workspace_resolution_sequence: u64,
    pending_workspace_resolutions: HashMap<WorkspaceResolutionSurface, u64>,
    /// The Workspace last chosen in the Workspace Picker, or the directory
    /// last chosen in the Directory Browser, with the resolution it was
    /// chosen as; see [`Self::resolving_workspace`].
    chosen_workspace: Option<(u64, Workspace)>,
    /// Where the open Session works since it Moved, for the Client's current
    /// Workspace to follow once its Server resolves it; taken by
    /// [`Application::take_move_follow`].
    move_follow: Option<ResolveWorkspaceRequest>,
    /// Whether the open Session has Moved since the Move picker last read it;
    /// taken by [`Application::take_move_picker_read`].
    move_picker_stale: bool,
    /// The TUI's caret in each draft the model keeps.
    pub(super) composer_carets: ComposerCarets,
    /// The pastes from the clipboard still waiting on a read or an upload,
    /// each bound for the draft it was asked for.
    clipboard_pastes: ClipboardPastes,
    /// The checks still waiting on whether the Attachments a history recall
    /// brought into a draft are stored, each bound for that draft.
    attachment_checks: AttachmentChecks,
    pub(super) approvals: super::approval::ApprovalPanel,
    pub(super) questionnaires: super::questionnaire::QuestionnairePanels,
    session_interactions: HashMap<SessionReference, SessionInteraction>,
    /// What the Landing has to say about the configuration problems startup
    /// found. It is a Notice, not state the run depends on: the reader's next
    /// interaction takes it away for good.
    pub(super) application_notice: ApplicationNotice,
    offer_notices: shaman_client_model::access::OfferNotices,
    pub(super) transcript_cache: TranscriptCache,
    /// Thumbnails of the open Session's Attachments, and what each frame
    /// wanted, reserved, and drew of them (ADR 0038).
    pub(super) attachment_previews: AttachmentPreviews,
    /// Stills of the open Session's published HTML visuals, and what each frame
    /// wanted, reserved, and drew of them.
    pub(super) visual_previews: VisualPreviews,
    /// In-flight standalone HTML exports initiated via `/export-visual`
    /// (`/export`), saving strictly on the viewing device.
    pub(super) visual_exports: VisualExports,
    /// Which Spinner frame is showing, advanced by the run loop's tick and
    /// read only at draw time — never by the transcript projection (ADR 0009).
    pub(super) spinner_frame: usize,
    pub(super) shimmer_clock: super::shimmer::Clock,
    pub(super) rail_origins:
        RefCell<HashMap<SessionReference, (crate::protocol::SessionTimestamp, usize)>>,
    /// Whether the last frame actually drew main-view animation: the current
    /// Session's, or the Landing's while its Workspace is still resolving. A
    /// Working Indicator that scrolled away cannot justify 32ms redraws.
    pub(super) session_animation_on_screen: Cell<bool>,
    /// The Session whose composer the last frame laid the line above out
    /// for, and None where it drew no Session surface: a fact about this
    /// frame, as [`Self::session_animation_on_screen`] is, so a line covered
    /// by Usage Metrics or a terminal too small for it wakes nothing.
    pub(super) composer_top_drawn: Cell<Option<SessionId>>,
    /// The composer's caret, which Shaman draws itself (ADR 0075).
    pub(super) caret: super::caret::Caret,
    presentation_clock: PresentationClock,
    session_clock: SessionClock,
    local_zone: LocalZone,
    /// How long a self-presented Intervention panel ignores keys.
    intervention_arming_delay: Duration,
    /// When a self-presented Intervention panel starts taking keys. `None`
    /// once the guard has been spent or the reader asked for the panel.
    intervention_armed_until: Option<Instant>,
    /// The Interventions the reader put away with Esc, per Session. This is
    /// the Client's own reading, kept only while it runs: a later arrival is
    /// an id this never saw, so it presents itself.
    dismissed_interventions: HashMap<SessionReference, HashSet<InterventionId>>,
    pub(super) composer_completion: ComposerCompletion,
    pub(super) composer_menu: ComposerMenu,
    skill_catalog: Option<(SkillCatalogRequest, SkillCatalog)>,
    pending_model_options: bool,
    pub(super) model_options: ModelOptions,
    pub(super) model_picker: ModelPicker,
    pub(super) approval_posture_picker: ApprovalPosturePicker,
    pub(super) palette: palette::TerminalPalette,
    pub(super) confirm_delete: Option<SessionReference>,
    pub(super) theme_picker: ThemePicker,
    pub(super) session_picker: SessionPicker,
    pub(super) workspace_picker: WorkspacePickerView,
    pub(super) directory_browser: DirectoryBrowserView,
    pub(super) subagent_picker: SubagentPicker,
    pub(super) icon_picker: IconPicker,
    pub(super) rename_dialog: RenameDialog,
    /// The guarded modal over this machine's own Server's identity key.
    pub(super) identity_modal: IdentityModal,
    /// Quiet completion notice or in-place cancellation explanation left in
    /// the requesting overlay after the identity step settles.
    pub(super) identity_step_notice: Option<(RequestingOverlay, String, bool)>,
    /// Whether `/serve` currently reveals this machine's complete 64-hex fingerprint.
    pub(super) serve_fingerprint_revealed: bool,
    /// Whether `/serve` currently expands the selected peer's saved identity details.
    pub(super) serve_peer_details_open: bool,
    /// Whether `/connect` currently expands the selected remote's saved identity details.
    pub(super) connect_remote_details_open: bool,
    /// Where the last frame drew the Session header's Title text, so a press
    /// there opens the rename dialog over the open Session.
    pub(super) header_title_area: RefCell<Option<PointableSpan>>,
    /// Where the last frame drew the Session header's Icon span, so a press
    /// there can be resolved without the header re-deriving it: `None`
    /// whenever nothing was drawn there, including with Icons turned off, so
    /// a press over that blank space reaches nothing (issue #360).
    pub(super) header_icon_area: RefCell<Option<PointableSpan>>,
    /// Where the Unreachable banner drew its offer to try again, so a press
    /// lands on the very command the Sidebar's `[unreachable]` row invokes.
    pub(super) unreachable_banner_area: RefCell<Option<PointableSpan>>,
    /// Where the last frame drew the Notice's pointer at logging in at a
    /// Relay, and the command a press there invokes.
    pub(super) relay_notice_area: RefCell<Option<(PointableSpan, SemanticInvocation)>>,
    /// Whether the last frame had room to draw a Notice, had one been raised:
    /// a Client claims a Notice only then.
    pub(super) notice_presentable: Cell<bool>,
    /// Where the last frame drew, among the queued Prompts, the name of each
    /// Sidekick that sent one and whose Session may still be opened, beside
    /// that Sidekick's Session, so a press on the name opens it.
    pub(super) queued_sidekick_names: RefCell<Vec<(PointableSpan, SessionId)>>,
    /// Where the last frame drew each reading that is a way in, beside the
    /// command a press there invokes. Beneath the Landing's composer, the
    /// Remote opens `/connect`, the Workspace the Workspace Picker, the
    /// Checkout State or a pending Worktree intent the Worktree Selector, and
    /// the subdirectory the Directory Browser rooted there. In a Session's
    /// header, the Remote's name opens `/connect` and its Icon, or the
    /// Workspace's, the Icon Picker over it. In either footer, the Provider
    /// and Model open `/models` and each Model Option `/options`. The parts
    /// of those lines that are not choices record nothing, so a press there
    /// reaches nothing.
    pub(super) pointable_readings: RefCell<Vec<(PointableSpan, SemanticInvocation)>>,
    /// The Icon Catalog name the Client's own Server keeps for each Remote it
    /// is paired with that has one chosen, by Remote name, as its last
    /// listing of them said, and as a choice made here has since changed it.
    remote_icons: HashMap<String, String>,
    /// A Session heading a tree of its own that the reader asked to open from
    /// a Transcript entry leading into it — a Sidekick's, from a Prompt it
    /// sent — until
    /// that Session is in hand or cannot be. The Transcript the reader asked
    /// from stays on show meanwhile, and stays if it cannot be opened.
    opening_led: Option<LedOpening>,
    /// What the Client's own Server answering asked again of what its loss
    /// cut off, and the Session the model stepped back to from a remote
    /// Subagent whose Pairing ended, waiting for the Client to take it beside
    /// the transition that event answered.
    pub(super) asked_again: Vec<ApplicationTransition>,
    /// What the surfaces presenting the Providers asked of the Client's own
    /// Server's Provider routes beside the transition an event answered —
    /// the inventory read afresh as one of them arrives or hears the Server
    /// change — waiting for the Client to take it.
    provider_asks: Vec<ApplicationTransition>,
    /// The Providers the Client's own Server hosts, as its inventory last
    /// told them.
    pub(super) provider_inventory: InventoryHold,
    /// The ACP Registry browser, over the settings panel or Onboarding.
    pub(super) registry_browser: RegistryBrowser,
    /// The manual ACP form, over the settings panel.
    pub(super) manual_form: ManualForm,
    pub(super) connect_overlay: ConnectOverlay,
    pub(super) serve_overlay: ServeOverlay,
    /// Injectable clock override for deterministic interactive pairing
    /// countdown tests (`None` uses `std::time::Instant::now()`).
    interactive_now_override: Option<std::time::Instant>,
    /// What the event being taken moved of what the Remotes allow, for the
    /// Application to follow once the event is taken.
    access_moved: AccessMoved,
    /// Whether where to work on the Outlook's Server is still to be resolved,
    /// that not having been asked, or having been refused, for want of its
    /// directories being allowed to be read.
    outlook_unresolved: bool,
    /// Actual local UDP listener bind status for direct HTTP/3 (passive local read).
    pub(super) serving_udp_listener: crate::protocol::UdpBindStatus,
    /// Active serving forwarding warnings (e.g. external port mismatch on rebind).
    pub(super) serving_forwarding_warnings: Vec<crate::protocol::ServingForwardingWarning>,
    /// Passive local connectivity snapshots keyed by remote name (ADR-0124, #1190).
    pub(super) remote_connectivity: HashMap<String, crate::protocol::RemoteConnectivitySnapshot>,
    pub(super) relay_overlay: RelayOverlay,
    pub(super) context_overlay: ContextOverlay,
    /// `/update`, the confirmation over it, and what they ask of this
    /// machine's Server's updater.
    pub(super) update: super::update::UpdateSurface,
    /// Windows-only `/wsl` overlay surface state (driven by `model.wsl()`).
    pub(super) wsl: super::wsl::WslSurface,
    /// Whether the settings panel showed Integrations when its Forge asks
    /// were last drained, so arriving on the tab and leaving it are each
    /// noticed once.
    pub(super) integrations_shown: bool,
    /// Whether `/serve` already triggered a passive `ServingStanding` read on
    /// its current opening.
    pub(super) serve_standing_synced: bool,
    /// The Issues browser's columns, scroll and drawn places.
    pub(super) issues: super::issues::IssuesSurface,
    /// The caret, scroll and drawn places of the work on pull requests.
    pub(super) work: super::pull_requests::WorkSurface,
    /// Whether the last frame drew the focused GitHub host's countdown, so
    /// the run loop wakes when it next reads differently.
    pub(super) integrations_countdown_drawn: Cell<bool>,
    /// What the last frame drew on the Integrations tab that a pointer may
    /// focus.
    pub(super) integrations_targets:
        super::pointer_targets::PointerTargets<super::integrations::IntegrationsTarget>,
    /// Value-based host platform for gating Windows-only WSL surfaces while
    /// remaining injectable in cross-platform tests.
    pub(super) platform: shaman_client_model::chord::Platform,
    /// Where Shaman was updated under this Client, which then leaves to hand
    /// over to the new build.
    pub(super) update_handoff: Option<shaman_client_model::update::UpdateHandoff>,
    /// The Usage Metrics view, drawn over the whole frame while it is open.
    pub(super) metrics_view: MetricsView,
    /// Onboarding, open over whatever is on screen while the reader takes it.
    pub(super) onboarding: Onboarding,
    /// Whether the Client's own Server has been onboarded, as it last said in
    /// its health or its broadcast, or as this Client marked it; `None` until
    /// it has said.
    local_onboarded: Option<bool>,
    /// Whether the reader finished or left Onboarding in this Client, which
    /// counts as taking it: the Client never offers it again unasked, whatever
    /// the Server later says — its mark may never have landed.
    onboarding_taken: bool,
    pub(super) sidebar: Sidebar,
    /// The column on the far side of the main view from the Sidebar,
    /// answering for the open Session through its Sections.
    pub(super) aside: Aside,
    pub(super) settings_panel: SettingsPanel,
}

/// How the Sidebar takes an Outlook turned toward, beside the listing it
/// draws: deliberately, or from a row another surface listed.
type AdoptOutlook = fn(&mut Sidebar, &mut SidebarListing, Outlook);

enum OutlookTurn {
    Deliberate,
    SessionRow {
        fallback_workspace: Workspace,
        fallback_execution_directory: Option<PathBuf>,
    },
}

pub(super) use shaman_client_model::{
    keys::ComposerMode,
    submission::{ClaimState, QueuedPrompt},
};

impl Default for TuiState {
    fn default() -> Self {
        Self::new(std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }
}

pub(super) use shaman_client_model::moves::MOVE_PENDING_SAID;

/// How many of the open Session's Interventions are only shown, by kind.
#[derive(Clone, Copy, Debug)]
pub(super) struct ReadOnlyInterventions {
    pub(super) approvals: usize,
    pub(super) questionnaires: usize,
}

impl TuiState {
    pub(super) fn new(workspace: impl AsRef<Path>) -> Self {
        // Taken as the one reading at launch, so a spelling reached through a
        // symlink — or Windows's own `current_dir`, which never matches the
        // canonical form — cannot narrow a current-Workspace scope to a
        // Workspace none of this client's Sessions match.
        let workspace = workspace_reading(workspace.as_ref());
        Self {
            model: ClientModel::new(workspace.clone()),
            hyperlinks: false,
            left_press: None,
            last_click: None,
            last_pointer: None,
            transcript_references: Default::default(),
            click_interval: CLICK_INTERVAL,
            text_selection: Cell::new(None),
            selection_frames: RefCell::new(Vec::new()),
            selection_overlay_area: Cell::new(None),
            worktree_picker: Default::default(),
            initial_context_resolved: false,
            workspace_resolution_sequence: 0,
            pending_workspace_resolutions: HashMap::new(),
            chosen_workspace: None,
            move_follow: None,
            move_picker_stale: false,
            composer_carets: ComposerCarets::default(),
            clipboard_pastes: ClipboardPastes::default(),
            attachment_checks: AttachmentChecks::default(),
            approvals: super::approval::ApprovalPanel::default(),
            questionnaires: super::questionnaire::QuestionnairePanels::default(),
            session_interactions: HashMap::new(),
            application_notice: ApplicationNotice::default(),
            offer_notices: Default::default(),
            transcript_cache: TranscriptCache::default(),
            attachment_previews: AttachmentPreviews::default(),
            visual_previews: VisualPreviews::default(),
            visual_exports: VisualExports::default(),
            spinner_frame: 0,
            shimmer_clock: super::shimmer::Clock::default(),
            rail_origins: RefCell::new(HashMap::new()),
            session_animation_on_screen: Cell::new(false),
            composer_top_drawn: Cell::new(None),
            caret: super::caret::Caret::new(Instant::now()),
            presentation_clock: PresentationClock::default(),
            session_clock: SessionClock::default(),
            local_zone: LocalZone::default(),
            intervention_arming_delay: INTERVENTION_ARMING_DELAY,
            intervention_armed_until: None,
            dismissed_interventions: HashMap::new(),
            composer_completion: ComposerCompletion::default(),
            composer_menu: ComposerMenu::default(),
            skill_catalog: None,
            pending_model_options: false,
            model_options: ModelOptions::default(),
            model_picker: ModelPicker::default(),
            approval_posture_picker: ApprovalPosturePicker::default(),
            palette: palette::TerminalPalette::default(),
            confirm_delete: None,
            theme_picker: ThemePicker::default(),
            session_picker: SessionPicker::new(workspace.clone()),
            workspace_picker: WorkspacePickerView::default(),
            directory_browser: DirectoryBrowserView::default(),
            subagent_picker: SubagentPicker::default(),
            icon_picker: IconPicker::default(),
            rename_dialog: RenameDialog::default(),
            identity_modal: IdentityModal::default(),
            identity_step_notice: None,
            serve_fingerprint_revealed: false,
            serve_peer_details_open: false,
            connect_remote_details_open: false,
            header_title_area: RefCell::new(None),
            header_icon_area: RefCell::new(None),
            unreachable_banner_area: RefCell::new(None),
            relay_notice_area: RefCell::new(None),
            notice_presentable: Cell::new(false),
            queued_sidekick_names: RefCell::new(Vec::new()),
            pointable_readings: RefCell::new(Vec::new()),
            remote_icons: HashMap::new(),
            opening_led: None,
            asked_again: Vec::new(),
            provider_asks: Vec::new(),
            provider_inventory: InventoryHold::default(),
            registry_browser: RegistryBrowser::default(),
            manual_form: ManualForm::default(),
            connect_overlay: ConnectOverlay::default(),
            serve_overlay: ServeOverlay::default(),
            interactive_now_override: None,
            access_moved: AccessMoved::default(),
            outlook_unresolved: false,
            serving_udp_listener: crate::protocol::UdpBindStatus::default(),
            serving_forwarding_warnings: Vec::new(),
            remote_connectivity: HashMap::new(),
            relay_overlay: RelayOverlay::default(),
            context_overlay: ContextOverlay::default(),
            update: super::update::UpdateSurface::default(),
            wsl: super::wsl::WslSurface::default(),
            integrations_shown: false,
            serve_standing_synced: false,
            issues: super::issues::IssuesSurface::default(),
            work: super::pull_requests::WorkSurface::default(),
            integrations_countdown_drawn: Cell::new(false),
            integrations_targets: super::pointer_targets::PointerTargets::default(),
            platform: shaman_client_model::chord::Platform::current(),
            update_handoff: None,
            metrics_view: MetricsView::default(),
            onboarding: Onboarding::default(),
            local_onboarded: None,
            onboarding_taken: false,
            sidebar: Sidebar::new(),
            aside: Aside::new(),
            settings_panel: SettingsPanel::default(),
        }
    }

    fn cancel_worktree_intent(&mut self) {
        if self.model.landing_mut().take_new_worktree().is_some() {
            self.apply_letting_go(ClientEvent::Reader(ReaderAct::LeaveWorktreeIntent));
        }
    }

    /// Stands the Landing back where it was before it moved into a Worktree
    /// prepared for a claim now let go, as the model says.
    fn return_landing(&mut self) {
        if self.model.return_landing() {
            self.sync_composer_completion();
        }
    }

    /// Takes the Workspace this client works in, which the reader moved by
    /// choosing one in the Workspace Picker.
    ///
    /// It is where the Sessions they make next are rooted, the Workspace the
    /// Skill Catalog answers for, and what current-Workspace scope comes to
    /// mean, so every surface holding a reading of it is given the new one
    /// here rather than being left to answer for a Workspace the reader has
    /// left.
    ///
    /// Adoption is all this is. The Sidebar's own scope is the reader's to
    /// choose, so nothing here rearranges a column they configured.
    fn adopt_context(&mut self, context: crate::protocol::ResolvedWorkspace) {
        let claim = self.model.provisional_reference();
        if self.model.adopt_landing(context).is_some() {
            self.forget_claim(claim);
        }
        self.landing_moved();
    }

    /// Takes `context` as where the Client works, as [`Self::adopt_context`]
    /// does, leaving any new-Worktree intent standing: following a Session
    /// that Moved is not the reader choosing anywhere to work.
    fn stand_in(&mut self, context: crate::protocol::ResolvedWorkspace) {
        self.model.stand_landing_in(context);
        self.landing_moved();
    }

    /// Gives every surface holding a reading of the Workspace the Landing
    /// stands in the one it stands in now.
    fn landing_moved(&mut self) {
        let workspace = self.model.landing().workspace().clone();
        self.session_picker.adopt_workspace(workspace.clone());
        self.model
            .workspace_picker_mut()
            .adopt_workspace(workspace.clone());
        self.model.sidebar_mut().adopt_workspace(workspace);
        self.sync_composer_completion();
    }

    fn abandon_pending_attach(&mut self) {
        self.sidebar.abandon_attach();
        self.session_picker.abandon_attach();
    }

    /// Carries the reader into `target` at once, before anything of it has
    /// loaded.
    ///
    /// Opening a Session is asynchronous, and waiting on it would leave the
    /// reader looking at the Session they have just left. So the route moves
    /// now: the main view is the target's from this frame, the Sidebar's
    /// highlight goes with it, and the composer the keys write into is the
    /// target's own — a draft typed into it is kept under that Session and no
    /// other.
    ///
    /// Everything a Session is read for goes with the route rather than
    /// standing in for the target. The projection the reader was reading is
    /// let go of rather than redrawn under a Session it is not, and no
    /// projection is invented from the listing summary that named the target:
    /// a summary says a Title and a timestamp, which is not a Session. The
    /// shell holds the target's composer and nothing else until the snapshot
    /// lands.
    ///
    /// The Session left behind keeps its own stream until then — the runtime
    /// holds it open so the target's arrival is the one moment the client
    /// swaps — and what it sends is taken and dropped rather than drawn,
    /// because a projection under this route would be the wrong Session.
    pub(super) fn open_session_route(&mut self, target: SessionReference) {
        self.leave_issues();
        self.forget_route_resolutions();
        self.opening_led = None;
        self.let_go_of_any_claim();
        self.text_selection.set(None);
        self.composers_mut().clear_selections();
        self.left_press = None;
        self.aside.note_opened(&target);
        // The model keeps when the shell, quiet until then, says Loading: a
        // reached quiet time stands until its wakeup wins selection, so
        // another ready event cannot silently cancel the redraw it is owed.
        let moment = self.moment();
        self.apply_reader(ReaderAct::OpenSession(target, moment));
        // The picker browses the Session that was open, and the reader has
        // left it; the Subagents it offered are not the target's. A Context
        // Breakdown describes that Session alone, so it goes too.
        self.subagent_picker.close();
        self.context_overlay.close();
        self.sync_composer_completion();
    }

    /// Whether a Session begun now would be asked the words of what is
    /// attached to the Landing, nothing but blanks being written, with any of
    /// them not drawn whole.
    fn landing_asks_unseen_words(&self) -> bool {
        let landing = self.model.landing();
        self.landing_begins_from_something()
            && self.composers().text(DraftKey::Landing).trim().is_empty()
            && (!landing.issues().is_empty() && !self.issues.landing_shown.get()
                || landing.pull_request().is_some() && !self.work.landing_shown.get())
    }

    /// Whether the Landing is in view with a pull request or an issue
    /// attached, for the next Session to begin from.
    fn landing_begins_from_something(&self) -> bool {
        self.composer_key() == DraftKey::Landing
            && self.model.provisional().is_none()
            && self.model.landing().has_beginning()
    }

    /// Takes the last thing attached to the Landing off it: the pull request
    /// where there is one, and otherwise the issue.
    fn detach_from_landing(&mut self) {
        let landing = self.model.landing_mut();
        if landing.pull_request().is_some() {
            landing.detach_pull_request();
        } else {
            landing.detach_issues();
        }
    }

    /// Whether the keys are the work on pull requests', nothing standing over
    /// its sheet.
    pub(super) fn work_holds_keys(&self) -> bool {
        !self.approval_posture_picker.is_open()
            && !self.reconnect_overlay_visible()
            && self.top_selection_overlay() == Some(SelectionSurface::Work)
    }

    /// Whether the keys are the Issues browser's, nothing standing over it.
    pub(super) fn issues_hold_keys(&self) -> bool {
        !self.approval_posture_picker.is_open()
            && !self.reconnect_overlay_visible()
            && self.top_selection_overlay() == Some(SelectionSurface::Issues)
    }

    /// Leaves the Issues browser for what it covered, where it is open.
    pub(super) fn leave_issues(&mut self) {
        if self.model.issues().is_open() {
            self.model.issues_mut().leave();
            self.text_selection.set(None);
        }
    }

    /// What the TUI's own surfaces give up as the main view leaves a Session,
    /// once the model has left it.
    fn leave_route_surfaces(&mut self) {
        self.close_palette();
        self.text_selection.set(None);
        self.composers_mut().clear_selections();
        self.left_press = None;
        self.context_overlay.close();
    }

    /// Keeps the optimistic route open while replacing its progress feedback
    /// with the client-local reason it could not hydrate, as `failure` says.
    /// Answers whether the model left the route instead, for a Session the
    /// Server now running does not hold, giving up what the TUI kept of it.
    fn fail_opening_session(&mut self, failure: AttachFailure) -> bool {
        let applied = self.apply_letting_go(ClientEvent::SessionAttachFailed(failure));
        let Some(reference) = &applied.ended else {
            return false;
        };
        self.session_ended(reference);
        true
    }

    ///
    /// One that does not let its directories be read is not asked where to
    /// work, which it would only refuse: the Landing stands where the Client
    /// last worked there, or nowhere until a Workspace is chosen.
    pub(super) fn turn_outlook(&mut self, outlook: Outlook) {
        let asks = self.model.why_browsing_not_allowed(&outlook).is_none();
        self.turn_outlook_with(outlook, OutlookTurn::Deliberate);
        if asks {
            self.begin_workspace_resolution(WorkspaceResolutionSurface::Outlook);
            return;
        }
        self.outlook_unresolved = true;
        self.cancel_workspace_resolution(WorkspaceResolutionSurface::Outlook);
        self.sidebar
            .refresh_after_outlook_workspace(self.model.sidebar_mut());
    }

    /// Turns toward `outlook` to land in a Workspace of its Server already
    /// chosen, which is what is resolved there.
    pub(super) fn turn_outlook_to_land(&mut self, outlook: Outlook) {
        self.turn_outlook_with(outlook, OutlookTurn::Deliberate);
    }

    /// Turns toward the Origin of a Session already present in a merged
    /// listing, then carries the reader into its optimistic route. The row's
    /// context — its Workspace, directory, and Worktree with the reading the
    /// listing carried — is authoritative when this Client has not visited
    /// that Outlook before; unlike a deliberate Connect turn, no resolution is
    /// needed because the listing already came from that Origin. The Worktree
    /// is remembered with the rest, or the Landing the reader returns to there
    /// would name no branch.
    fn turn_outlook_for_session(
        &mut self,
        target: SessionReference,
        context: crate::protocol::ResolvedWorkspace,
    ) {
        let remembers_workspace = self.model.landing().remembers(&target.origin);
        let checkout = shaman_client_model::landing::ResolvedCheckout::of(&context);
        self.turn_outlook_with(
            target.origin.clone(),
            OutlookTurn::SessionRow {
                fallback_workspace: context.workspace,
                fallback_execution_directory: context
                    .execution_directory
                    .map(|directory| directory.path),
            },
        );
        if !remembers_workspace {
            self.model
                .landing_mut()
                .remember_as(&target.origin, checkout);
        }
        self.open_session_route(target);
    }

    fn turn_outlook_with(&mut self, outlook: Outlook, turn: OutlookTurn) {
        if *self.model.outlook() != outlook {
            self.cancel_worktree_intent();
        }
        if *self.model.outlook() == outlook {
            return;
        }
        let (fallback_workspace, fallback_execution_directory, adopt_sidebar): (
            Workspace,
            Option<PathBuf>,
            AdoptOutlook,
        ) = match turn {
            // Its Server says where this is, or, not letting this side ask,
            // nowhere.
            OutlookTurn::Deliberate => (
                Workspace::directory(PathBuf::from(".")),
                self.model
                    .why_browsing_not_allowed(&outlook)
                    .is_none()
                    .then(|| PathBuf::from(".")),
                Sidebar::adopt_outlook,
            ),
            OutlookTurn::SessionRow {
                fallback_workspace,
                fallback_execution_directory,
            } => (
                fallback_workspace,
                fallback_execution_directory,
                Sidebar::adopt_outlook_from_row,
            ),
        };
        // The route is left as the Client turns, which may hand the Landing
        // back a Prompt written for the Server turned away from; the
        // Landing's Attachments, stored there, are left behind after that.
        self.forget_route_resolutions();
        self.opening_led = None;
        self.let_go_of_any_claim();
        let landing = DraftKey::Landing;
        self.clipboard_pastes.abandon_uploads_into(&landing);
        self.attachment_checks.forget(&landing);
        let turned = self.apply_reader(ReaderAct::TurnOutlook(outlook.clone()));
        self.finish_turning_outlook_surfaces(
            outlook,
            fallback_workspace,
            fallback_execution_directory,
            adopt_sidebar,
            turned.left_behind,
        );
    }

    /// Finishes turning every TUI surface back to this machine's Landing after
    /// `ClientModel::hear_remotes` already moved `model.outlook` to
    /// [`Outlook::Local`] because the current Remote was removed.
    fn finish_turning_to_local_after_removal(
        &mut self,
        left_behind: shaman_client_model::draft::LeftBehind,
    ) {
        self.cancel_worktree_intent();
        self.forget_route_resolutions();
        self.opening_led = None;
        self.let_go_of_any_claim();
        let landing = DraftKey::Landing;
        self.clipboard_pastes.abandon_uploads_into(&landing);
        self.attachment_checks.forget(&landing);
        self.finish_turning_outlook_surfaces(
            Outlook::Local,
            Workspace::directory(PathBuf::from(".")),
            Some(PathBuf::from(".")),
            Sidebar::adopt_outlook,
            left_behind,
        );
        self.begin_workspace_resolution(WorkspaceResolutionSurface::Outlook);
    }

    fn finish_turning_outlook_surfaces(
        &mut self,
        outlook: Outlook,
        fallback_workspace: Workspace,
        fallback_execution_directory: Option<PathBuf>,
        adopt_sidebar: AdoptOutlook,
        left_behind: shaman_client_model::draft::LeftBehind,
    ) {
        self.leave_route_surfaces();
        self.report_attachments_left_behind(left_behind);
        // The Usage Metrics view stays open over the turn, reading anew what
        // it showed of the Server turned from.
        self.metrics_view.turn_toward(&outlook);
        self.pending_workspace_resolutions.clear();
        self.model.worktree_picker_mut().close();
        self.model
            .landing_mut()
            .turn_to(&outlook, (fallback_workspace, fallback_execution_directory));
        let workspace = self.model.landing().workspace().clone();
        self.skill_catalog = None;
        self.model_picker.adopt_outlook(outlook.clone());
        self.model_options = ModelOptions::default();
        self.pending_model_options = false;
        self.session_picker.adopt_workspace(workspace.clone());
        self.model
            .workspace_picker_mut()
            .adopt_workspace(workspace.clone());
        self.model.sidebar_mut().adopt_workspace(workspace);
        self.session_picker.adopt_outlook(outlook.clone());
        self.workspace_picker.close_menu();
        self.model
            .workspace_picker_mut()
            .adopt_outlook(outlook.clone());
        // What it lists is another Server's, and nothing it awaits from the
        // one turned away from is an answer any longer.
        self.model.directory_browser_mut().close();
        self.directory_browser.clear_pressed();
        if let Some(paths) = self
            .model
            .checkouts_and_paths()
            .workspace_paths()
            .get(&outlook)
            .cloned()
        {
            self.model
                .workspace_picker_mut()
                .adopt_workspace_paths(paths);
        }
        adopt_sidebar(&mut self.sidebar, self.model.sidebar_mut(), outlook);
        self.sync_composer_completion();
        // Onboarding is the Client's own Server's, so what was offered is
        // withdrawn on turning to a Remote and offered again on turning back.
        if *self.model.outlook() == Outlook::Local {
            self.offer_onboarding();
        } else {
            self.withdraw_onboarding();
        }
    }

    /// Remote catalog streams required by the current Outlook and independently
    /// scoped Session surfaces. Narrowing a listing must not release the Model
    /// Catalog of the Session on screen or another surface's interest.
    pub(super) fn catalog_origins(&self) -> HashSet<Outlook> {
        let mut origins = self.model.sidebar().catalog_origins();
        origins.extend(self.session_picker.catalog_origins());
        if self.composer_completion.completing_model() {
            origins.extend(self.model.mention_remotes());
        }
        origins.extend(self.model.subagent_tree().catalog_origins());
        if matches!(*self.model.outlook(), Outlook::Remote(_)) {
            origins.insert(self.model.outlook().clone());
        }
        origins
    }

    fn begin_workspace_resolution(&mut self, surface: WorkspaceResolutionSurface) -> u64 {
        if surface == WorkspaceResolutionSurface::Outlook {
            self.outlook_unresolved = false;
        }
        self.workspace_resolution_sequence = self.workspace_resolution_sequence.wrapping_add(1);
        // Following a Move is the Client's own doing, so it displaces nothing
        // the reader asked for, and anything they ask for displaces it. Reading
        // where the open Session might Move is no asking to work anywhere, so
        // it displaces nothing, and a Move being followed stands.
        if matches!(
            surface,
            WorkspaceResolutionSurface::Move
                | WorkspaceResolutionSurface::MovePicker
                | WorkspaceResolutionSurface::MoveWorkspace
        ) {
            let id = self.workspace_resolution_sequence;
            self.pending_workspace_resolutions.insert(surface, id);
            return id;
        }
        self.pending_workspace_resolutions
            .remove(&WorkspaceResolutionSurface::Move);
        if !matches!(
            surface,
            WorkspaceResolutionSurface::Outlook | WorkspaceResolutionSurface::WorktreeList
        ) {
            self.pending_workspace_resolutions
                .remove(&WorkspaceResolutionSurface::Outlook);
        }
        // Anywhere else the reader asks to work is asked for later than the
        // Workspace the Landing is waiting on was chosen, so its answer is
        // the one adopted, whichever of the two the Server gives first.
        if surface != WorkspaceResolutionSurface::WorkspacePicker {
            self.pending_workspace_resolutions
                .remove(&WorkspaceResolutionSurface::WorkspacePicker);
        }
        let id = self.workspace_resolution_sequence;
        self.pending_workspace_resolutions.insert(surface, id);
        id
    }

    fn accept_workspace_resolution(
        &mut self,
        surface: WorkspaceResolutionSurface,
        id: u64,
    ) -> bool {
        if self.pending_workspace_resolutions.get(&surface) != Some(&id) {
            return false;
        }
        self.pending_workspace_resolutions.remove(&surface);
        true
    }

    /// Lets go of the resolutions a route is still waiting on: a `/sidekick`
    /// waiting on its Server's answer, a Workspace chosen in the Workspace
    /// Picker whose Landing is waiting on its own, and what the Move of the
    /// Session being left was waiting on. Going anywhere — another Session, the
    /// Landing, a Session begun from it — is the reader saying they are not
    /// going there after all, so an answer arriving later finds nothing to
    /// answer and leaves them, and the draft they have since begun, where they
    /// are. It is done with Moving the Session left as well, so nothing of the
    /// chain stands over the next screen.
    fn forget_route_resolutions(&mut self) {
        for surface in [
            WorkspaceResolutionSurface::Sidekick,
            WorkspaceResolutionSurface::WorkspacePicker,
        ] {
            self.pending_workspace_resolutions.remove(&surface);
        }
        self.close_move_pickers();
    }

    /// Closes every picker of a Move's chain, however far along it the reader
    /// stands, and lets go of what they were waiting on, leaving any opened
    /// for another purpose as it was.
    fn close_move_pickers(&mut self) {
        for surface in [
            WorkspaceResolutionSurface::MovePicker,
            WorkspaceResolutionSurface::MoveWorkspace,
        ] {
            self.pending_workspace_resolutions.remove(&surface);
        }
        let moving =
            |purpose: Option<&DestinationPurpose>| purpose.is_some_and(DestinationPurpose::is_move);
        if moving(self.model.worktree_picker().purpose()) {
            self.model.worktree_picker_mut().close();
        }
        if moving(self.model.workspace_picker().purpose()) {
            self.workspace_picker.close_menu();
            self.model.workspace_picker_mut().close();
        }
        if moving(self.model.directory_browser().purpose()) {
            self.model.directory_browser_mut().close();
            self.directory_browser.clear_pressed();
        }
    }

    /// Says why what was chosen for a Move was refused, in whichever picker
    /// chose it: the browser stands over the Workspace Picker it came from.
    fn refuse_move_choice(&mut self, refusal: String) {
        if self.model.directory_browser().is_open() {
            self.model.directory_browser_mut().refuse(refusal);
        } else {
            self.model.workspace_picker_mut().refuse(refusal);
        }
    }

    /// Whether what was chosen for a Move is still being read by its Server.
    pub(super) fn reading_move_workspace(&self) -> bool {
        self.pending_workspace_resolutions
            .contains_key(&WorkspaceResolutionSurface::MoveWorkspace)
    }

    /// Where the open Session works.
    fn open_session_directory(&self) -> Option<PathBuf> {
        self.model
            .open()
            .projection()
            .map(|session| session.snapshot().session.execution_directory.path.clone())
    }

    /// The copies of a Workspace the Landing may name: the client's current
    /// one, and the one chosen in the Workspace Picker while it is resolving.
    fn landing_workspaces_mut(&mut self) -> impl Iterator<Item = &mut Workspace> {
        std::iter::once(self.model.landing_mut().workspace_mut()).chain(
            self.chosen_workspace
                .as_mut()
                .map(|(_, workspace)| workspace),
        )
    }

    /// The Workspace the Landing stands in before its Server has answered for
    /// it: the one the reader chose in the Workspace Picker, or the directory
    /// they chose in the Directory Browser, for as long as that choice is the
    /// one still awaited.
    ///
    /// Only the Landing's naming of the Workspace moves at once, because its
    /// name is all the client knows of it. Everything else that reads where
    /// the client works — its Execution Directory and Worktree, the Skill
    /// Catalog, current-Workspace scope — stays with the context last resolved
    /// until the answer adopts
    /// the chosen one in full, and nothing acts on the chosen one before
    /// then: the Landing begins no Session and offers no Worktree in a place
    /// the Server has yet to say.
    pub(super) fn resolving_workspace(&self) -> Option<&Workspace> {
        let (request_id, workspace) = self.chosen_workspace.as_ref()?;
        (self
            .pending_workspace_resolutions
            .get(&WorkspaceResolutionSurface::WorkspacePicker)
            == Some(request_id))
        .then_some(workspace)
    }

    fn cancel_workspace_resolution(&mut self, surface: WorkspaceResolutionSurface) -> bool {
        self.pending_workspace_resolutions
            .remove(&surface)
            .is_some()
    }

    fn clear_submitted_draft(&mut self, submitted: Option<DraftKey>) {
        if let Some(key) = submitted {
            self.composers_mut().clear(key);
            self.sync_composer_completion();
        }
    }

    pub(super) fn sync_composer_completion(&mut self) {
        self.refresh_composer(true);
    }

    /// Paste and recall still need local bindings resolved, but the words
    /// they put at the cursor must not launch a remote search.
    fn refresh_composer(&mut self, search: bool) {
        let key = self.composer_key();
        if let DraftKey::Session(reference) = &key
            && let Some(directory) = self
                .model
                .open()
                .projection()
                .filter(|open| open.session_id() == reference.session_id)
                .map(|projection| {
                    projection
                        .snapshot()
                        .session
                        .execution_directory
                        .path
                        .clone()
                })
        {
            self.composers_mut()
                .note_session_directory(key.clone(), &directory);
        }
        let catalog = self.current_skill_catalog().cloned();
        let issue_said = self.composers().skill_issue(key.clone()).map(str::to_owned);
        self.composers_mut()
            .resolve_skills(key.clone(), catalog.as_ref());
        // A refusal to submit said of an issue goes as that issue does.
        if issue_said.is_some() && self.model.composer_line() == issue_said.as_deref() {
            self.model
                .set_composer_line(self.composers().skill_issue(key.clone()).map(str::to_owned));
        }
        if search {
            self.model.prepare_reference_scope();
        }
        if let Some((token, replacement)) = self.composers().reference_trigger(&key) {
            self.composer_completion
                .references(token, replacement, |token| {
                    if search {
                        self.model.reference_completions(token)
                    } else {
                        Vec::new()
                    }
                });
            return;
        }
        let bound_skills = self.composers().valid_skill_ids(key.clone());
        let composers = Composers {
            drafts: self.model.drafts(),
            carets: &self.composer_carets,
        };
        if self.composer_completion.sync_model(
            &self.model,
            composers.text(key.clone()),
            composers.cursor(key.clone()),
        ) {
            return;
        }
        self.composer_completion.sync(
            composers.text(key.clone()),
            composers.cursor(key.clone()),
            self.platform,
            catalog.as_ref(),
            &bound_skills,
            |offset| composers.label_ends_at(key.clone(), offset),
        );
    }

    fn current_skill_catalog(&self) -> Option<&SkillCatalog> {
        let request = self.skill_catalog_request()?;
        self.skill_catalog
            .as_ref()
            .filter(|(loaded, _)| *loaded == request)
            .map(|(_, catalog)| catalog)
    }

    fn skill_catalog_request(&self) -> Option<SkillCatalogRequest> {
        // A Session still loading says neither the Agent a Catalog is asked
        // for nor the Execution Directory it is asked about, and the Landing it has
        // already left answers for neither. Skill resolution waits with every
        // other act that needs the Session.
        if self.open_session_is_loading() {
            return None;
        }
        // Nor does a Landing still waiting on its Workspace say an Execution
        // Directory, and the one the client last resolved is not the chosen
        // Workspace's.
        if self.resolving_workspace().is_some() {
            return None;
        }
        let selection = self.agent_selection()?;
        let execution_directory = self
            .model
            .open()
            .projection()
            .map(|session| session.snapshot().session.execution_directory.path.clone())
            .or_else(|| {
                self.model
                    .landing()
                    .execution_directory()
                    .map(Path::to_path_buf)
            })?;
        let execution_directory = match *self.model.outlook() {
            Outlook::Local => workspace_reading(&execution_directory),
            Outlook::Remote(_) => execution_directory,
        };
        Some(SkillCatalogRequest {
            provider: selection.provider.clone(),
            execution_directory: crate::protocol::ExecutionDirectory {
                path: execution_directory,
            },
        })
    }

    fn load_skill_catalog(&mut self, request: SkillCatalogRequest, catalog: SkillCatalog) {
        if self.skill_catalog_request().as_ref() == Some(&request) {
            self.skill_catalog = Some((request, catalog));
            self.sync_composer_completion();
        }
    }

    fn skill_catalog_retry_request(&self) -> Option<SkillCatalogRequest> {
        if !self.composer_completion.is_skill_completion() {
            return None;
        }
        self.failed_skill_catalog_request()
    }

    /// What a blocked submission asks again, where a Skill the draft carried
    /// over a Move waits on a destination Catalog that could not be read:
    /// nothing else would ask, and a Server keeps answering with that failure.
    fn carried_skills_retry_request(&self) -> Option<SkillCatalogRequest> {
        if !self.composers().has_carried_skills(self.composer_key()) {
            return None;
        }
        self.failed_skill_catalog_request()
    }

    fn failed_skill_catalog_request(&self) -> Option<SkillCatalogRequest> {
        matches!(
            self.current_skill_catalog()?.status,
            crate::protocol::SkillCatalogStatus::Stale { .. }
                | crate::protocol::SkillCatalogStatus::Unavailable { .. }
        )
        .then(|| self.skill_catalog_request())
        .flatten()
    }

    /// Hands `event` to the model's one entrance. The Aside's tree reaches
    /// Sessions on other Servers through the model's Pairings, which it
    /// follows from here, and a Session the model stepped back to from a
    /// remote Subagent whose Pairing ended is attached after the event.
    fn apply_event(&mut self, event: ClientEvent) -> Applied {
        let refresh_models =
            self.composer_completion.completing_model() && event.changes_model_mentions();
        let applied = self
            .model
            .apply(event)
            .expect("only a Session's stream event can be refused, and none is handed here");
        if refresh_models {
            self.sync_composer_completion();
        }
        self.access_moved
            .remotes
            .extend(applied.access_moved.remotes.iter().cloned());
        if let Some(back) = &applied.stepped_back {
            self.asked_again.push(if back.subagent {
                ApplicationTransition::AttachSession(back.to.clone())
            } else {
                ApplicationTransition::ViewAndAttachSession(back.to.clone())
            });
        }
        applied
    }

    /// Hands what the reader did to the model's one entrance.
    fn apply_reader(&mut self, act: ReaderAct) -> Applied {
        self.apply_event(ClientEvent::Reader(act))
    }

    /// Gives the keys back to the composer's draft.
    pub(super) fn close_composer_mode(&mut self) {
        self.apply_reader(ReaderAct::CloseComposerMode);
    }

    /// Hands `event` to the model's one entrance, and lets go of what the TUI
    /// kept for a claim the event let go of.
    fn apply_letting_go(&mut self, event: ClientEvent) -> Applied {
        let claim = self.model.provisional_reference();
        let applied = self.apply_event(event);
        if applied.released.is_some() {
            self.let_go_of_claim(claim);
        }
        applied
    }

    /// Lets go of what the TUI kept for a claim standing, ahead of an act the
    /// model lets every standing claim go in, while the Landing is still the
    /// one in view.
    fn let_go_of_any_claim(&mut self) {
        let claim = self.model.provisional_reference();
        if claim.is_some() {
            self.let_go_of_claim(claim);
        }
    }

    /// The composers as the TUI reads them: the model's drafts beside the
    /// TUI's own caret in each.
    pub(super) fn composers(&self) -> Composers<'_> {
        Composers {
            drafts: self.model.drafts(),
            carets: &self.composer_carets,
        }
    }

    /// The composers as the TUI edits them, key by key.
    pub(super) fn composers_mut(&mut self) -> ComposersMut<'_> {
        ComposersMut {
            drafts: self.model.drafts_mut(),
            carets: &mut self.composer_carets,
        }
    }

    fn edit_composer(&mut self, edit: impl FnOnce(&mut ComposersMut<'_>, DraftKey)) {
        let key = self.composer_key();
        edit(&mut self.composers_mut(), key);
        self.model.clear_composer_line();
        self.sync_composer_completion();
    }

    fn navigate_composer(&mut self, navigate: impl FnOnce(&mut ComposersMut<'_>, DraftKey)) {
        let key = self.composer_key();
        navigate(&mut self.composers_mut(), key);
        self.sync_composer_completion();
    }

    fn show_invite(&mut self) {
        self.close_composer_mode();
        match self.model.invite_review() {
            Some(Review::Ready { .. }) => self.connect_overlay.reviewing(),
            Some(Review::Completion(_)) => (),
            Some(Review::Entry) => {
                self.model.discovery.end();
                self.connect_overlay.open_invite_entry();
            }
            Some(Review::Error(error)) => {
                let error = *error;
                self.model.discovery.end();
                self.connect_overlay.open_invite_entry();
                self.connect_overlay.fail_invite_entry(error.into());
                self.model.close_invite();
            }
            None => {}
        }
    }
    fn paste_into_composer(&mut self, text: &str) {
        self.paste_into_draft(self.composer_key(), text);
    }

    /// Pastes `text` into `draft` as a bracketed paste into it would.
    fn paste_into_draft(&mut self, draft: DraftKey, text: &str) {
        if self.model.review_paste(draft.clone(), text) {
            self.show_invite();
            return;
        }
        let collapse = self.model.settings().composer.collapse_pastes;
        let scope = self.model.reference_scope();
        self.edit_draft_without_completion(draft, |composers, key| {
            composers.paste(key, text, collapse, scope);
        });
    }

    /// Edits `draft` as the composer with the keys is edited, or, where the
    /// reader has since moved to another, quietly in its place.
    fn edit_draft_without_completion(
        &mut self,
        draft: DraftKey,
        edit: impl FnOnce(&mut ComposersMut<'_>, DraftKey),
    ) {
        if draft == self.composer_key() {
            self.edit_composer_without_completion(edit);
        } else {
            edit(&mut self.composers_mut(), draft);
        }
    }

    /// Walks composer history, and asks whether any Attachment a Prompt
    /// recalled from it binds is still stored on the Server the draft goes
    /// to. The recalled draft stands bound meanwhile.
    fn restore_composer_history(
        &mut self,
        restore: impl FnOnce(&mut ComposersMut<'_>, DraftKey) -> Vec<BoundAttachment>,
    ) -> ApplicationTransition {
        let draft = self.composer_key();
        let mut recalled = Vec::new();
        self.edit_composer_without_completion(|composers, key| {
            recalled = restore(composers, key);
        });
        if recalled.is_empty() {
            return ApplicationTransition::Continue;
        }
        let origin = self.draft_origin(&draft);
        let generation = self
            .composers()
            .generation(&draft)
            .expect("a recall leaves its draft kept");
        let (check, attachments) = self.attachment_checks.begin(draft, generation, recalled);
        ApplicationTransition::CheckAttachments {
            check,
            origin,
            attachments,
        }
    }

    /// The Server a draft's Prompt goes to, and so the one its Attachments
    /// are uploaded to: its Session's Origin, or the Outlook's for the
    /// Landing.
    fn draft_origin(&self, draft: &DraftKey) -> Outlook {
        draft.origin(self.model.outlook()).clone()
    }

    /// Says which of the Landing's Attachments turning the Outlook left
    /// behind as plain labels: a Prompt from the Landing begins a Session on
    /// the new Outlook, which never stored them. That goes for the draft, the
    /// draft set aside for a history walk, and every history entry; a Notice
    /// names those the draft shows, and the Log has the ids of all of them.
    fn report_attachments_left_behind(
        &mut self,
        LeftBehind {
            in_draft: demoted,
            elsewhere,
        }: LeftBehind,
    ) {
        if !elsewhere.is_empty() {
            let mut ids = elsewhere
                .iter()
                .map(|bound| bound.attachment_id().to_string())
                .collect::<Vec<_>>();
            ids.sort_unstable();
            ids.dedup();
            tracing::info!(
                attachment_ids = ?ids,
                "the landing's history no longer binds attachments on the server \
                 the outlook turned away from"
            );
        }
        self.report_demoted_attachments(&demoted, AttachmentDemotion::LeftBehind);
    }

    /// Says which Attachments a draft's labels no longer bind, and why: their
    /// ids to the Log, and their names in a Notice. A label is the reader's
    /// own words, so the Log never carries it.
    fn report_demoted_attachments(
        &mut self,
        demoted: &[BoundAttachment],
        demotion: AttachmentDemotion,
    ) {
        if demoted.is_empty() {
            return;
        }
        let ids = demoted
            .iter()
            .map(|bound| bound.attachment_id().to_string())
            .collect::<Vec<_>>();
        tracing::warn!(
            ?demotion,
            attachment_ids = ?ids,
            "a draft's attachment labels were demoted to plain text"
        );
        let names = demoted
            .iter()
            .map(|bound| attachment_name(bound.label()))
            .collect::<Vec<_>>();
        self.application_notice
            .receive_demoted_attachments(&names, demotion);
    }

    fn edit_composer_without_completion(
        &mut self,
        edit: impl FnOnce(&mut ComposersMut<'_>, DraftKey),
    ) {
        let key = self.composer_key();
        edit(&mut self.composers_mut(), key);
        self.model.clear_composer_line();
        self.refresh_composer(false);
        self.composer_completion.dismiss_active();
    }

    /// Hands the Workspace Picker the path facts a catalog's snapshot of the
    /// Outlook's carries, which the model has taken for every Origin.
    fn adopt_workspace_paths(&mut self, origin: &Outlook, event: &ManagedEvent) {
        if let ManagedEvent::SessionCatalogReconciled(snapshot) = event
            && origin == self.model.outlook()
        {
            self.model
                .workspace_picker_mut()
                .adopt_workspace_paths(snapshot.workspace_paths.clone());
        }
    }

    pub(super) fn known_workspaces(&self) -> Vec<Workspace> {
        let sidebar = self.model.sidebar().listing().listed_workspaces();
        let picker = self.model.workspace_picker().listed_workspaces();
        crate::protocol::distinct_workspaces(
            sidebar
                .iter()
                .chain(&picker)
                .chain(std::iter::once(self.model.landing().workspace())),
        )
    }

    /// The path facts a path of this Origin's is spelled by: the ones its own
    /// Server answered with, or — for the Client's own Server alone, which
    /// runs on this very machine — the ones this machine has. A Remote that
    /// has not yet answered has none, and its paths are left exactly as it
    /// spelled them rather than read with the Client's own syntax.
    pub(super) fn paths_for(&self, origin: &Outlook) -> Option<crate::protocol::WorkspacePaths> {
        self.model.checkouts_and_paths().paths_for(origin)
    }

    /// Where a Worktree stands, in the owning Server's own path syntax and as
    /// short as that Server's facts allow.
    pub(super) fn worktree_location(
        &self,
        origin: &Outlook,
        root: &Path,
        presented_root: Option<&Path>,
    ) -> String {
        self.paths_for(origin).map_or_else(
            || root.to_string_lossy().into_owned(),
            |paths| paths.worktree_location(root, presented_root),
        )
    }

    /// The glyph the Icon chosen for the Remote `name` draws as, and `None`
    /// for one with no Icon chosen, or one whose Icon the Catalog no longer
    /// carries.
    pub(super) fn remote_icon(&self, name: &str) -> Option<char> {
        self.remote_icons
            .get(name)
            .and_then(|icon| shaman_icons::glyph(icon))
    }

    /// What the client names where a Session works by: each Server's
    /// Workspace paths and the Icons chosen for the Remotes.
    pub(super) fn places(&self) -> super::subagent_place::Places<'_> {
        super::subagent_place::Places {
            paths: self.model.checkouts_and_paths(),
            remote_icons: &self.remote_icons,
        }
    }

    /// Takes the Icons a listing of the Remotes says they carry as the ones
    /// they now have. A listing names every Remote paired, so one it names
    /// with no Icon has none, and one it does not name is paired no longer.
    fn know_remote_icons(&mut self, remotes: &[crate::protocol::Remote]) {
        self.remote_icons = remotes
            .iter()
            .filter_map(|remote| remote.icon.clone().map(|icon| (remote.name.clone(), icon)))
            .collect();
    }

    pub(super) fn workspace_name(&self, origin: &Outlook, path: &Path) -> String {
        self.model
            .checkouts_and_paths()
            .workspace_name(origin, path)
    }

    pub(super) fn workspace_label(&self, origin: &Outlook, path: &Path) -> String {
        self.paths_for(origin).map_or_else(
            || path.to_string_lossy().into_owned(),
            |paths| paths.label(path),
        )
    }

    /// Applies an event of the Client's own Server's lifecycle stream, and
    /// answers what the model asks for it: a Worktree preparation asked
    /// again, and a route's attach, cut off with the Server before.
    pub fn apply(&mut self, event: ManagedEvent) -> Applied {
        let entries = &self.model.access_reading().entries;
        let reviewing = entries.review.is_some() || entries.serving_review.is_some();
        let waiting = entries.busy();
        let moment = self.moment();
        let applied = self.apply_letting_go(ClientEvent::Lifecycle {
            event: Box::new(event.clone()),
            moment,
        });

        let entries = &self.model.access_reading().entries;
        if matches!(event, ManagedEvent::Connecting | ManagedEvent::Connected(_)) {
            self.relay_overlay.interrupt_serving_change();
        }
        if matches!(event, ManagedEvent::Relays(_) | ManagedEvent::Remotes(_))
            && ((reviewing && entries.review.is_none() && entries.serving_review.is_none())
                || (waiting && !entries.busy()))
        {
            self.relay_overlay.changed_during_review();
        }
        if matches!(event, ManagedEvent::Peers(_)) {
            self.serve_overlay.hear_peers(self.model.peers());
            self.connect_overlay.observe_reverse(&self.model);
        }
        self.serve_overlay
            .reconcile_handoff(&self.model, self.invite_now());
        self.serve_overlay.reconcile_removal(&self.model);
        self.adopt_workspace_paths(&Outlook::Local, &event);
        self.reconcile_questionnaire_catalog(&Outlook::Local, &event);
        // The managed catalog stream belongs to the local Server. A Remote
        // Outlook has its own main view and pickers, but Everywhere still
        // keeps the local Origin's Sidebar rows live in the background, which
        // is what the model answers an event that is not the Outlook's news.
        if !applied.news_of_outlook {
            if event.moves_the_session_catalog() {
                if self.model.sidebar().includes_origin(&Outlook::Local) {
                    self.apply_sidebar_catalog_event(&Outlook::Local, &event);
                }
                if self.session_picker.includes_origin(&Outlook::Local) {
                    self.apply_session_picker_catalog_event(&Outlook::Local, &event);
                }
            }
            return applied;
        }
        self.apply_managed_event(event, &applied);
        applied
    }

    fn apply_origin_catalog(&mut self, outlook: &Outlook, event: ManagedEvent) {
        let moment = self.moment();
        let applied = self.apply_letting_go(ClientEvent::Catalog {
            origin: outlook.clone(),
            event: Box::new(event.clone()),
            moment,
        });
        if let Some(route) = applied.reattach.clone() {
            self.asked_again
                .push(ApplicationTransition::AttachSession(route));
        }
        // A change passed over is the Origin's own news, whichever Outlook
        // the reader is turned toward.
        if let Some(newer) = &applied.newer {
            self.note_newer_server(newer);
        }
        if matches!(event, ManagedEvent::ChangeSkipped) {
            return;
        }
        if let ManagedEvent::ModelCatalog(catalog) = event {
            self.model_picker.adopt_catalog(outlook.clone(), catalog);
            if *outlook == Outlook::Local {
                self.refresh_onboarding(Heard::Catalog);
            }
            return;
        }
        if let ManagedEvent::WorkspaceListing(_) = event {
            return;
        }
        self.adopt_workspace_paths(outlook, &event);
        self.reconcile_questionnaire_catalog(outlook, &event);
        // The events that say nothing but reachability, which the model
        // has taken, are answered here in full for the listings, so the local
        // Server's own recovery arm can never be reached by a Remote's loss.
        if let ManagedEvent::Recovering(_) = &event {
            self.model
                .sidebar_mut()
                .mark_origin_recovering(outlook.clone());
            self.session_picker.mark_origin_recovering(outlook.clone());
            return;
        }
        // A Remote refusing this side its Sessions answers, so what was read of
        // it stands by no loss.
        if matches!(
            &event,
            ManagedEvent::RemoteRemoved | ManagedEvent::RemoteForbidden(_)
        ) {
            self.sidebar
                .end_origin_recovery(self.model.sidebar_mut(), outlook);
            self.session_picker.end_origin_recovery(outlook);
            return;
        }
        // Answering again says nothing of what the Remote holds now, so its
        // rows are read afresh before anything carries them; a reconciled
        // catalog is that reading.
        if matches!(&event, ManagedEvent::RemoteRecovered) {
            self.sidebar
                .mark_origin_answering(self.model.sidebar_mut(), outlook);
            self.session_picker.mark_origin_answering(outlook);
        }
        if matches!(&event, ManagedEvent::SessionCatalogReconciled(_)) {
            self.sidebar
                .mark_origin_catalog_current(self.model.sidebar_mut(), outlook);
            self.session_picker.mark_origin_catalog_current(outlook);
        }
        // A bare recovery says nothing but reachability and is done with here;
        // a reconciled catalog says the rows too, and goes on below.
        if matches!(&event, ManagedEvent::RemoteRecovered) {
            return;
        }
        if applied.news_of_outlook {
            self.apply_managed_event(event, &applied);
        } else if event.moves_the_session_catalog() {
            if self.model.sidebar().includes_origin(outlook) {
                self.apply_sidebar_catalog_event(outlook, &event);
            }
            if self.session_picker.includes_origin(outlook) {
                self.apply_session_picker_catalog_event(outlook, &event);
            }
        }
    }

    /// Whether a Session a Transcript entry leads into — the Sidekick's that
    /// sent a Prompt or gave an Answer — may be offered as the way in: a
    /// Session not known to be gone.
    pub(super) fn led_session_reachable(&self, session_id: SessionId) -> bool {
        self.reference_in_current_origin(session_id)
            .is_some_and(|session| !self.model.has_departed(&session))
    }

    fn reconcile_questionnaire_catalog(&mut self, origin: &Outlook, event: &ManagedEvent) {
        match event {
            ManagedEvent::SessionStandingInputsChanged(changed) => {
                self.questionnaires.reconcile_subagents(
                    &SessionReference::new(origin.clone(), changed.session_id),
                    &changed.inputs.subagent_interventions,
                );
                self.questionnaires.reconcile_available(
                    &SessionReference::new(origin.clone(), changed.session_id),
                    changed.inputs.pending_questionnaires_revision,
                    &changed.inputs.pending_questionnaires,
                    &changed.inputs.submitting_questionnaires,
                )
            }
            ManagedEvent::SessionDeleted(deleted) => self
                .questionnaires
                .discard_session(&SessionReference::new(origin.clone(), deleted.session_id)),
            ManagedEvent::SessionCatalogReconciled(snapshot) => self
                .questionnaires
                .retain_origin(origin, &snapshot.session_ids),
            _ => {}
        }
    }

    /// Drops one Origin's rows from the listings that range over Everywhere,
    /// which both a Remote that stopped answering and one whose Pairing ended
    /// leave behind.
    fn drop_origin_rows(&mut self, outlook: &Outlook) {
        // A Remote this Client can no longer reach at all is past recovering:
        // leaving it in hand would go on refusing everything bound for it long
        // after a new Pairing had made it reachable again.
        self.apply_event(ClientEvent::OriginGone(outlook.clone()));
        self.sidebar.end_origin(self.model.sidebar_mut(), outlook);
        self.session_picker.end_origin(outlook);
    }

    /// Everything this Client held for a Remote it can no longer reach at all.
    /// Reaching it again takes a new Invite, so nothing remembered per Outlook
    /// survives its Pairing.
    fn end_pairing_memories(&mut self, outlook: &Outlook) {
        self.drop_origin_rows(outlook);
        self.model.landing_mut().forget(outlook);
        self.apply_event(ClientEvent::PairingEnded(outlook.clone()));
    }

    /// Drops TUI-only per-Origin memories for a removed Remote without
    /// touching `ClientModel` (which already purged removed Remotes BEFORE
    /// applying any coalesced renames), so a coalesced `remove(X) + rename(Y -> X)`
    /// never wipes live Y's state.
    fn purge_removed_tui_origin(&mut self, outlook: &Outlook) {
        self.sidebar.forget_tui_origin(outlook);
        self.session_picker.end_origin(outlook);
        self.model_picker.forget_origin(outlook);
        self.workspace_picker.forget_origin(outlook);
        self.approvals.forget_origin(outlook);
        self.questionnaires.forget_origin(outlook);
        self.session_interactions
            .retain(|reference, _| reference.origin != *outlook);
        self.rail_origins
            .borrow_mut()
            .retain(|reference, _| reference.origin != *outlook);
        self.dismissed_interventions
            .retain(|reference, _| reference.origin != *outlook);
    }

    /// Everything this Client's TUI half remembered for renamed Remotes, kept
    /// under their new names in one atomic pass: the Pairing stands, so every
    /// overlay, picker, and per-Session interaction stays intact under the new
    /// names without clobbering on coalesced chains or swaps.
    fn rename_outlook_memories(&mut self, renames: &shaman_client_model::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        self.clipboard_pastes.rename_origins(renames);
        self.attachment_checks.rename_origins(renames);
        self.approvals.rename_origins(renames);
        self.questionnaires.rename_origins(renames);
        renames.rekey_reference_map(&mut self.session_interactions);
        renames.rekey_reference_map(&mut self.rail_origins.borrow_mut());
        renames.rekey_reference_map(&mut self.dismissed_interventions);
        if let Some(opening) = &mut self.opening_led {
            renames.apply_reference(&mut opening.session);
        }
        self.sidebar.rename_origins(renames);
        self.session_picker.rename_origins(renames);
        self.workspace_picker.rename_origins(renames);
        self.model_picker.rename_origins(renames);
        self.icon_picker.rename_origins(renames);
        self.metrics_view.rename_origins(renames);
        self.rename_dialog.rename_origins(renames);
        self.subagent_picker.rename_origins(renames);
        self.aside.rename_origins(renames);
        self.visual_exports.rename_origins(renames);
    }

    fn settle_remote_failure(&mut self, message: String) {
        self.apply_event(ClientEvent::RemoteFailed(message));
    }

    /// Advances a recovering Remote past the 1-second threshold to subdued
    /// `"Reconnecting"`.
    pub(super) fn present_reconnecting(&mut self, outlook: &Outlook) {
        self.apply_event(ClientEvent::ReconnectingElapsed(outlook.clone()));
    }

    /// One Origin's loss has outlived its grace and becomes the reader's to
    /// see.
    pub(super) fn present_recovery(&mut self, outlook: &Outlook) {
        self.apply_event(ClientEvent::GraceElapsed(outlook.clone()));
    }

    /// Every Remote Origin whose loss is waiting out the 1-second silent
    /// handoff window.
    pub(super) fn origins_awaiting_reconnecting(&self) -> std::collections::BTreeSet<Outlook> {
        self.model.connection().origins_awaiting_reconnecting()
    }

    /// Every Origin whose loss is still waiting out its grace period.
    pub(super) fn origins_awaiting_grace(&self) -> std::collections::BTreeSet<Outlook> {
        self.model.connection().origins_awaiting_grace()
    }

    /// Whether this Origin is Unreachable; see
    /// [`shaman_client_model::connection::Connection::is_unreachable`].
    pub(super) fn is_unreachable(&self, outlook: &Outlook) -> bool {
        self.model.connection().is_unreachable(outlook)
    }

    /// Why an Origin cannot be reached, where its reader can do something
    /// about it: known from the Origin's latest attempt, whether or not its
    /// loss is drawn yet, and gone once it answers again. A login needed at a
    /// Relay the Client has since heard is logged in at again is no longer
    /// why: the Remote is tried again, and reads as plainly Unreachable until
    /// it answers or says otherwise.
    pub(super) fn unreachable_reason(&self, outlook: &Outlook) -> Option<&UnreachableReason> {
        self.model.recovery_reason(outlook)
    }

    pub(super) fn recovery_action(
        &self,
        origin: &Outlook,
    ) -> shaman_client_model::relays::RecoveryAction {
        let name = origin.remote_name().unwrap_or_default();
        self.model.recovery_action(
            origin,
            self.connect_overlay.checked_status(name),
            self.connect_overlay.is_wrong_pin(name),
            self.unreachable_reason(origin)
                .or_else(|| self.connect_overlay.checked_reason(name)),
        )
    }

    /// Tells the Sidebar which recovering Remotes wait on a login, read from
    /// state after every event — a Remote's recovery and how its Relay
    /// stands each move it — so its rows never say otherwise than the banner.
    fn mark_logins_needed(&mut self) {
        let waiting = self
            .model
            .connection()
            .recoveries()
            .map(|(outlook, _)| outlook)
            .filter(|outlook| {
                self.recovery_action(outlook) != shaman_client_model::relays::RecoveryAction::Retry
            })
            .cloned()
            .collect();
        self.sidebar.set_logins_needed(waiting);
    }

    /// Takes how the Server's latest short code stands, raising a Notice of an
    /// attempt that used it up, which its reader did not necessarily make and
    /// may be anywhere in this Client to hear of. The Server stops saying so
    /// once the Invite has ended, so a Client attaching later hears nothing of
    /// what can no longer be put right, and a Client hears of each code once.
    /// Takes the offers to pair back the Client's own Server holds and has
    /// made, as it told them. Each offer whose Notice the Server asks of a
    /// Client is claimed once, as a frame that could show it is drawn, and
    /// raised by the one Client the Server gives it, as a Relay coming to need
    /// a login is; one gone before that says nothing.
    fn receive_offers(&mut self, offers: crate::protocol::PairBackOffers) {
        self.offer_notices.observe(&offers.held);
        if self.offer_notices.next_claim().is_some() {
            self.notice_presentable.set(false);
        }
        let standing = |id: uuid::Uuid| {
            offers
                .held
                .iter()
                .any(|offer| shaman_client_model::access::pending_notice(offer, id))
        };
        self.application_notice
            .withdraw_unshown_pair_back_offered(|id| !standing(id));
        self.connect_overlay.take_offers(offers);
    }

    /// Takes the Client's own Server's Relays as it pushed them. The `/relay`
    /// list follows them, open or not, and each lapse of a Relay's Login the
    /// Server asks a Notice of — one that stood and has come to be refused —
    /// has its Notice claimed of the Server once, however often it is
    /// pushed, as a frame that could show it is drawn: the Server gives it
    /// the first Client to claim it, which raises it, and no other, so
    /// however late this Client hears of the lapse it raises nothing another
    /// was given. Relays pushed before what the list holds say nothing of a
    /// lapse now, and claim nothing. A later lapse is another, whether or not
    /// this Client heard the earlier one end.
    pub(super) fn receive_relays(&mut self, listing: crate::protocol::RelayListing) {
        if self
            .model
            .connection()
            .identity()
            .is_some_and(|run| run.instance_id != listing.instance)
        {
            return;
        }
        self.model.relay_listing(&listing);
        self.picture_relays(|overlay| overlay.receive_pushed(listing));
    }

    /// Lets go of what this Client holds of lapses the Relays it now pictures
    /// show have ended: a Notice not yet claimed of a lapse the Server no
    /// longer asks one of — another Client given it, or the lapse over — and
    /// one claimed, or given and not yet drawn, of a lapse over, its Relay
    /// logged in at again, gone, or come to another lapse.
    fn forget_ended_lapses(&mut self) {
        let relays = self.relay_overlay.held_relays();
        if self.model.observe_relay_recovery(relays) {
            self.notice_presentable.set(false);
        }
        self.application_notice
            .withdraw_unshown_relay_login_needed(|address, lapse| {
                !shaman_client_model::relays::lapse_lasts(relays, address, lapse)
            });
    }

    /// How Configure Remote's option to pair back stands, as things do now.
    pub(super) fn pair_back_option(&self) -> PairBackOption {
        let status = self.connect_overlay.details().map_or(
            shaman_client_model::invite::ReverseAccess::Existing,
            |d| {
                let existing = d.pair_back.reaches_here()
                    || d.prepared
                        .is_none_or(|p| self.model.has_reverse_access(&p.fingerprint));
                self.model.reverse_access_for(existing, d.ways)
            },
        );
        PairBackOption::of(status, self.serve_ways())
    }

    fn serve_ways_from<'a>(relays: &'a RelayOverlay, model: &'a ClientModel) -> ServeWays<'a> {
        ServeWays::with_hostnames(
            model.serving_listener(),
            relays,
            &model.settings().serving.hostnames,
            model.invite_sources(),
        )
        .selecting(
            model
                .invite_choices()
                .unwrap_or_else(|| shaman_client_model::invite_ways::Choices::empty()),
        )
    }

    /// What the ways `/serve` may offer stand on, as they stand now.
    pub(super) fn serve_ways(&self) -> ServeWays<'_> {
        Self::serve_ways_from(&self.relay_overlay, &self.model)
    }

    /// Has `/serve`'s overlay do `act` with the ways as they stand now.
    pub(super) fn interactive_now(&self) -> std::time::Instant {
        self.interactive_now_override
            .unwrap_or_else(std::time::Instant::now)
    }

    pub(super) fn with_serve_ways<T>(
        &mut self,
        act: impl FnOnce(&mut ServeOverlay, ServeWays<'_>) -> T,
    ) -> T {
        let ways = Self::serve_ways_from(&self.relay_overlay, &self.model);
        act(&mut self.serve_overlay, ways)
    }

    /// Begins an Invite in `/serve`'s overlay, answering the preparation it
    /// asks for, which turns Serving on where it is off.
    fn begin_invite(&mut self) -> ServeRequest {
        let turns_serving_on = !self.settings().serving.enabled;
        self.serve_overlay.begin_invite(turns_serving_on)
    }

    /// Moves the keys `step` rows on in `/serve`'s overlay.
    fn step_serve(&mut self, step: isize) {
        let ways = Self::serve_ways_from(&self.relay_overlay, &self.model);
        self.serve_overlay.step(ways, self.model.peers(), step);
    }

    /// Whether the composer in view takes no Prompt, its Server not letting this
    /// side read or operate its Sessions: a line saying so stands in its place,
    /// and what is typed there is a command and nothing else. A Subagent's
    /// Session has no composer for it to stand in for.
    pub(super) fn takes_commands_only(&self) -> bool {
        !self.model.is_subagent_session() && self.model.why_no_composer().is_some()
    }

    /// What stands in the composer's place, where a line does: none while a
    /// command is being typed there.
    pub(super) fn read_only_line(&self) -> Option<String> {
        self.model.why_no_composer().filter(|_| {
            !self.model.is_subagent_session() && self.composers().is_empty(self.composer_key())
        })
    }

    /// The Interventions of the open Session that are shown and not to be
    /// answered from here.
    pub(super) fn read_only_interventions(&self) -> Option<ReadOnlyInterventions> {
        let snapshot = self
            .model
            .open()
            .projection()
            .filter(|_| self.model.interventions_are_read_only() && !self.interventions_are_held())?
            .snapshot();
        Some(ReadOnlyInterventions {
            approvals: super::approval::pending(snapshot).count(),
            questionnaires: super::questionnaire::pending(snapshot).count(),
        })
    }

    /// What bounds the Approval Posture the open Session may be put under.
    pub(super) fn posture_bounds(&self) -> PostureBounds {
        PostureBounds {
            access: self.model.access_in_view().clone(),
            why_not_following: self.model.why_open_session_may_not_follow_its_setting(),
        }
    }

    fn visible_relay_login(&self) -> Option<&crate::protocol::RelayLogin> {
        self.relay_overlay
            .login_display()
            .map(|(_, login)| login)
            .or_else(|| self.model.invite_login_display().map(|d| &d.login))
    }

    /// Opens the identity modal over `problem`, where the refusal of
    /// `interrupted` carried one: why the Server's identity key could not be
    /// got, and what can be done about it.
    fn open_identity_problem(
        &mut self,
        problem: Option<Box<crate::protocol::IdentityKeyProblem>>,
        interrupted: IdentityUse,
    ) {
        let Some(problem) = problem else {
            return;
        };
        // A refusal can arrive after the original standing was read. Route
        // consent through serving review if it could now restart the listener.
        if matches!(
            problem.disposition,
            crate::protocol::IdentityProblemDisposition::FallbackEligible { .. }
        ) && self.settings().serving.enabled
            && !self.model.identity_step.is_open()
            && let Some(standing) = self.model.identity_standing()
            && standing.startup_serving_blocked.is_some()
        {
            let overlay = match &interrupted {
                IdentityUse::Redeem => RequestingOverlay::Connect,
                IdentityUse::PrepareInvite => RequestingOverlay::Pair,
                IdentityUse::RelayLogin(_) => RequestingOverlay::Relay,
                _ => RequestingOverlay::Serve,
            };
            self.identity_step_notice = None;
            let release = standing.release_build;
            self.model
                .identity_step
                .start(overlay, interrupted, true, release);
            return;
        }
        let blast_radius = self
            .model
            .identity_standing()
            .map(|standing| standing.blast_radius)
            .unwrap_or_default();
        self.review_identity();
        self.identity_modal
            .open_problem(*problem, blast_radius, interrupted);
    }

    fn review_identity(&mut self) {
        self.model.review_identity_replacement();
        self.identity_modal.current = self
            .model
            .identity_standing()
            .map(shaman_client_model::identity_copy::reviewed_protection);
    }

    pub(super) fn needs_first_use_identity(&self) -> bool {
        self.model.needs_first_use_identity()
    }

    /// How this machine's own Server's identity key stands where `/serve`
    /// is to say it is software-backed: on a release build, in the software
    /// tier it is kept in, and whether hardware could keep it instead.
    pub(super) fn software_identity(
        &self,
    ) -> Option<(crate::protocol::SoftwareFallbackTier, bool)> {
        let standing = self.model.identity_standing()?;
        match standing.backing {
            crate::protocol::IdentityBacking::Software {
                tier,
                hardware_available,
                ..
            } if standing.release_build => Some((tier, hardware_available)),
            _ => None,
        }
    }

    /// The keys `/serve` offers of the Client's own Server's identity:
    /// voluntary strongest upgrade (or legacy move to hardware) and persistent
    /// dismissal of the upgrade notice.
    pub(super) fn serve_identity_keys(&self) -> ServeIdentityKeys {
        let drawn = self.serve_overlay.says_the_identity_key();
        let Some(standing) = self.model.identity_standing().filter(|_| drawn) else {
            return ServeIdentityKeys::default();
        };
        if matches!(
            standing.record,
            Some(crate::protocol::LocalIdentityRecordState::Unusable { .. })
        ) {
            return ServeIdentityKeys {
                move_to_hardware: true,
                dismiss_notice: false,
            };
        }
        if let Some(offer) = &standing.upgrade_offer {
            return if standing.release_build {
                ServeIdentityKeys {
                    move_to_hardware: true,
                    dismiss_notice: !offer.dismissed,
                }
            } else {
                ServeIdentityKeys::default()
            };
        }
        match standing.backing {
            crate::protocol::IdentityBacking::Software {
                hardware_available,
                notice_dismissed,
                ..
            } if standing.release_build => ServeIdentityKeys {
                move_to_hardware: hardware_available,
                dismiss_notice: hardware_available && !notice_dismissed,
            },
            _ => ServeIdentityKeys::default(),
        }
    }

    /// The complete fingerprint of this machine's own identity, when known.
    pub(super) fn local_identity_fingerprint(&self) -> Option<&str> {
        let standing = self.model.identity_standing()?;
        standing
            .record
            .as_ref()
            .and_then(crate::protocol::LocalIdentityRecordState::fingerprint)
            .or_else(|| standing.backing.fingerprint())
    }

    /// The dismissal payload `/serve`'s key has the Server persist across
    /// restarts, keyed by `(fingerprint, best_available)` for voluntary upgrades
    /// or `fingerprint` alone for legacy software-backed notices.
    fn identity_notice_to_dismiss(&self) -> Option<crate::protocol::IdentityNoticeDismissal> {
        if !self.serve_identity_keys().dismiss_notice || !self.serve_overlay_has_the_keys() {
            return None;
        }
        let standing = self.model.identity_standing()?;
        if let Some(offer) = &standing.upgrade_offer {
            return Some(crate::protocol::IdentityNoticeDismissal {
                fingerprint: offer.current_fingerprint.clone(),
                best_available: Some(offer.best_available),
            });
        }
        standing
            .backing
            .fingerprint()
            .map(|fingerprint| crate::protocol::IdentityNoticeDismissal {
                fingerprint: fingerprint.to_owned(),
                best_available: None,
            })
    }

    /// What upgrading or moving this server's identity would end, plus an
    /// optional voluntary upgrade target label.
    fn move_to_hardware_offered(
        &self,
    ) -> Option<(Option<String>, crate::protocol::IdentityBlastRadius)> {
        if !self.serve_identity_keys().move_to_hardware || !self.serve_overlay_has_the_keys() {
            return None;
        }
        let standing = self.model.identity_standing()?;
        Some((
            shaman_client_model::identity_copy::replacement_target(standing),
            standing.blast_radius,
        ))
    }

    /// Whether `/serve`'s overlay has the keys, with nothing standing over it.
    pub(super) fn serve_overlay_has_the_keys(&self) -> bool {
        matches!(
            self.surface_above_interventions(),
            Some(SurfaceAboveInterventions::Selection(
                SelectionSurface::Serve
            ))
        )
    }

    /// Hands what the Relay list did for a surface to that surface.
    fn hand_on_relay_outcome(&mut self) {
        if let Some(outcome) = self.relay_overlay.take_outcome() {
            match outcome.surface {
                RelaySurface::Serve => self.serve_overlay.take_relay_outcome(outcome),
                RelaySurface::Connect => self.connect_overlay.take_relay_outcome(outcome),
            }
        }
    }

    /// Has the `/relay` list take a picture of the Relays as `take` does, and
    /// tries again at once every Remote out of reach for want of a login at a
    /// Relay the picture shows logged in at where it did not before: a login
    /// the offer led to, done, or one from any Server of the Account.
    pub(super) fn picture_relays<T>(&mut self, take: impl FnOnce(&mut RelayOverlay) -> T) -> T {
        let reviewed = self.relay_overlay.serving_review();

        let taken = take(&mut self.relay_overlay);
        if reviewed != self.relay_overlay.serving_review() {
            self.serve_overlay.forget_frame();
            self.connect_overlay.offers().forget_frame();
        }
        self.forget_ended_lapses();
        taken
    }

    /// The loss an Origin is presenting: one that has outlived its grace and
    /// so is the reader's to see.
    pub(super) fn presented_recovery(&self, outlook: &Outlook) -> Option<RecoveryStatus> {
        self.model.connection().presented_recovery(outlook).cloned()
    }

    /// The Remote the banner above the composer answers for while it is
    /// Unreachable, as the shared model says — where the open Session lives,
    /// else the Outlook — and the schedule its recovery is on.
    pub(super) fn unreachable_remote(&self) -> Option<(&str, RecoveryStatus)> {
        self.model
            .unreachable_remote()
            .map(|remote| (remote.name, remote.recovery.clone()))
    }

    /// Whether the whole-frame modal stands. Only this machine's own Server
    /// going away raises it; a Remote that stops answering is scoped to itself.
    pub(super) fn reconnect_overlay_visible(&self) -> bool {
        // An apply stops this machine's Server on purpose, and its own
        // overlay says what is happening instead.
        self.model.connection().local_loss_presented()
            && self.model.update().applying_overlay().is_none()
    }

    /// Applies an event of the catalog the Outlook is turned toward, or of
    /// the Client's own Server's lifecycle, heard from `origin`.
    fn invalidate_changed_ways(&mut self) {
        if let Some(ways) = self.model.reviewed_ways()
            && self
                .connect_overlay
                .details()
                .is_some_and(|draft| draft.ways != ways)
        {
            self.model.leave_verification();
            self.connect_overlay
                .expire_review("The order changed. Verify the machine again.".into());
        }
    }
    fn apply_managed_event(&mut self, event: ManagedEvent, applied: &Applied) {
        if matches!(
            event,
            ManagedEvent::ServerShutdown(_) | ManagedEvent::Fatal(_)
        ) {
            self.serve_overlay.server_replaced();
        }
        if matches!(
            event,
            ManagedEvent::Connecting
                | ManagedEvent::Connected(_)
                | ManagedEvent::Recovering(_)
                | ManagedEvent::ServerShutdown(_)
                | ManagedEvent::Fatal(_)
        ) {
            if self.connect_overlay.details().is_some()
                || self.connect_overlay.preparing().is_some()
            {
                self.connect_overlay.close(&mut self.model.discovery)
            }
        } else if let Some(error) = self.model.verification_error() {
            if let Some((request, _)) = self.connect_overlay.preparing() {
                self.connect_overlay.fail_prepare(request, error.into())
            } else {
                self.connect_overlay.expire_review(error.into())
            }
        }
        // Every change the session-catalog stream reports leaves the Sidebar
        // asking the server for its listing again. What the change says is
        // taken in place below, so the frame is right before the answer lands;
        // the ask is what carries everything the change does not say — a new
        // Session's Title and Workspace, and the last activity the server
        // moves as a Session is unsettled, most of all.
        let outlook = self.model.outlook().clone();
        self.apply_sidebar_catalog_event(&outlook, &event);
        self.session_picker.take_catalog_event(&outlook, &event);
        // Whichever event ended the open Session, the TUI gives up what it
        // kept of it: a Server's answer ends one its catalog reported
        // missing while it was away, as a deletion or a reconciled catalog
        // ends one at once.
        if let Some(reference) = &applied.ended {
            self.session_ended(reference);
        }
        // What the event says of this machine's own Server's life, and of the
        // open Session, the model took first.
        let lifecycle = applied.lifecycle.unwrap_or(Lifecycle::Unmoved);
        match event {
            ManagedEvent::Connecting => {
                self.skill_catalog = None;
            }
            ManagedEvent::Connected(health) => {
                // The Server tells of the offers it holds right after this,
                // and says nothing where none stand. Nothing in hand is given
                // up for that: one that has ended says so as it is answered.
                self.connect_overlay.forget_offers();
                if *self.model.outlook() == Outlook::Local {
                    self.model
                        .workspace_picker_mut()
                        .adopt_workspace_paths(health.workspace_paths.clone());
                }
                if let Lifecycle::Replaced { asked } = lifecycle {
                    if !asked {
                        self.application_notice
                            .receive_server_restarted(health.instance_id);
                    }
                    // What this machine's Server held for others is gone with
                    // it, and so is what the reader had begun to answer in
                    // its Sessions; a Remote's stands. Every request goes
                    // through this machine's Server, so the Workspace
                    // resolutions and Move pickers waiting on it are let go
                    // of. The reader stays where they were, with what they
                    // had selected and open.
                    self.serve_overlay.server_replaced();
                    self.questionnaires.discard_origin(&Outlook::Local);
                    self.forget_route_resolutions();
                    self.sync_composer_completion();
                }
                if applied.landing_selection_taken {
                    self.model_picker
                        .refocus(self.model.landing_agent_selection());
                }
                let onboarded = health.onboarded;
                // A re-check asked before the reconnect was asked of a
                // connection that is gone, and the Server pushes what it is now.
                self.onboarding.forget_recheck();
                self.learn_onboarded(onboarded);
                if self.platform == shaman_client_model::chord::Platform::Windows {
                    self.model.wsl_mut().server_answered();
                }
            }
            ManagedEvent::SettingsSnapshot(_) => {
                self.adopt_settings();
                // Only the owning stream can distinguish a disabled attempt
                // from a cancellation that raced delivery.
                self.offer_onboarding();
                // An Enablement or a definition by hand may have moved a
                // Provider between the groups it is listed in, or another
                // Client may have changed it.
                if self.presents_providers() {
                    self.read_providers();
                }
            }
            // Within a connection a Server only ever comes to be onboarded, so
            // the stream's opening word that it has not, read before this
            // Client heard it had been or took it itself, moves nothing; only
            // the health a reconnect reads may say otherwise.
            ManagedEvent::Onboarded(onboarded) => {
                if onboarded || self.local_onboarded != Some(true) {
                    self.learn_onboarded(onboarded);
                }
            }
            // The lifecycle stream is the local server's, so the catalog it
            // pushes is the Local Outlook's whichever Outlook is on screen.
            ManagedEvent::ModelCatalog(catalog) => {
                self.model_picker.adopt_catalog(Outlook::Local, catalog);
                self.refresh_onboarding(Heard::Catalog);
                // The Providers hosted changed, by another Client's install or
                // this one's: every surface presenting them reads them anew.
                if self.presents_providers() {
                    self.read_providers();
                }
            }
            ManagedEvent::SkillCatalogUpdated(catalog) => {
                let request = SkillCatalogRequest {
                    provider: catalog.provider.clone(),
                    execution_directory: catalog.execution_directory.clone(),
                };
                self.load_skill_catalog(request, catalog);
            }
            // The local Server refuses its own Clients nothing so; a Remote's
            // refusal is taken in `apply_origin_catalog`.
            ManagedEvent::Recovering(_) | ManagedEvent::ServerShutdown(_) => {
                self.model.identity_step = Default::default();
                self.identity_step_notice = None;
                self.serve_overlay.disconnect(self.interactive_now());
                self.model.close_invite();
                self.connect_overlay.close(&mut self.model.discovery);
                self.relay_overlay = Default::default();
                self.remote_connectivity.clear();
                self.offer_notices = Default::default();
                self.model.reset_login_recovery();
            }
            ManagedEvent::RemoteRecovered | ManagedEvent::RemoteForbidden(_) => {}
            // The local Server is never newer than this Client, whose wire to
            // it matches exactly, so its catalog has nothing to pass over.
            ManagedEvent::ChangeSkipped => {}
            // The managed catalog stream is the local Server's, so the
            // listing it pushes is the Local Outlook's whichever Outlook is
            // on screen; a Remote's is taken in `apply_origin_catalog`.
            ManagedEvent::WorkspaceListing(_) => {}
            ManagedEvent::Relays(listing) => self.receive_relays(listing),
            ManagedEvent::ServingListener(..)
            | ManagedEvent::ServingDirectAddresses(_)
            | ManagedEvent::InviteStanding(_) => {}
            // How the identity key stands is the model's to hold, and the
            // Notices it raised of it are said here.
            ManagedEvent::IdentityStanding(_) => self
                .application_notice
                .receive_identity_notices(self.model.notices().active()),
            ManagedEvent::PairBack(offers) => self.receive_offers(offers),
            ManagedEvent::RemoteFailed { message, .. } => self.settle_remote_failure(message),
            // The Application carries out what the Remotes listed changed,
            // whichever Outlook is turned to; and a Remote no longer held is
            // the listing's to say what became of.
            ManagedEvent::Remotes(_) | ManagedEvent::RemoteRemoved => {}
            // The model reaches Sessions another Server names on this one
            // by it, and the Aside follows the model's Pairings.
            ManagedEvent::OwnFingerprint(_) => {}
            // The Peers are the model's to hold, and `/serve` followed them
            // already, whichever Outlook is turned to.
            ManagedEvent::Peers(_) => {}
            // The model took how the updater stands; what `/update` wants of
            // it, and an apply it began, are asked for here.
            ManagedEvent::UpdateStatus(_) => self.after_update_standing(),
            // Live WSL snapshot updates from the local Windows Server.
            ManagedEvent::WslStatus(_) | ManagedEvent::InteractiveBusy(_) => {}
            // A creation says an id and nothing a row is drawn from, so there
            // is nothing to take in place: the catch-up above is the whole of
            // the Sidebar's answer to it.
            ManagedEvent::SessionCatalogInvalidated { .. }
            | ManagedEvent::CheckoutStateChanged(_)
            | ManagedEvent::SessionCreated(_) => {}
            ManagedEvent::SessionDeleted(deleted) => {
                self.questionnaires.discard_session(&SessionReference {
                    origin: self.model.outlook().clone(),
                    session_id: deleted.session_id,
                });
            }
            // Both listings took these above, pending Questionnaires among
            // them, without moving the picker's selection.
            ManagedEvent::SessionTitleChanged(_)
            | ManagedEvent::SessionTitlePendingChanged(_)
            | ManagedEvent::SessionLinkedIssuesChanged(_)
            | ManagedEvent::SessionSettlementChanged(_)
            | ManagedEvent::SessionStandingInputsChanged(_)
            | ManagedEvent::SessionWorkingChanged(_)
            | ManagedEvent::SessionMonitoringChanged(_) => {}
            // Neither listing surface states a Session's total yet — the
            // footer of the Session in view reads its own — so the roll-up
            // the catalog announces moves nothing this client draws.
            ManagedEvent::SessionUsageChanged(_) => {}
            // The model took which pull request a branch has, and both
            // listings what a Session links.
            ManagedEvent::BranchPullRequestChanged(_)
            | ManagedEvent::SessionLinkedPullRequestsChanged(_) => {}
            ManagedEvent::WorkspaceIconChanged(changed) => {
                // Both listings and the model's Workspace Picker already took this.
                for workspace in self.landing_workspaces_mut() {
                    if workspace.id == changed.workspace_id {
                        workspace.icon = changed.icon.clone();
                    }
                }
            }
            ManagedEvent::WorkspaceDescriptionChanged(changed) => {
                for workspace in self.landing_workspaces_mut() {
                    if workspace.id == changed.workspace_id {
                        workspace.description = changed.description.clone();
                    }
                }
            }
            ManagedEvent::SessionCatalogReconciled(_) => {}
            ManagedEvent::Fatal(_)
            | ManagedEvent::AnotherRelease(_)
            | ManagedEvent::RecoveryAttemptFailed(_) => {}
        }
    }

    /// Applies the part of a catalog event that belongs to the merged Sidebar.
    /// The Origin is explicit because Session ids are only unique within it.
    fn apply_sidebar_catalog_event(&mut self, outlook: &Outlook, event: &ManagedEvent) {
        match event {
            ManagedEvent::SessionDeleted(deleted) => {
                if self.rename_dialog.session()
                    == Some(&SessionReference::new(outlook.clone(), deleted.session_id))
                {
                    self.rename_dialog.close();
                }
            }
            ManagedEvent::SessionTitleChanged(retitled) => {
                self.rename_dialog.title_changed(
                    &SessionReference::new(outlook.clone(), retitled.session_id),
                    &retitled.title,
                );
            }
            _ => {}
        }
        self.sidebar
            .take_catalog_event(self.model.sidebar_mut(), outlook, event);
    }

    /// Applies the catalog facts a Session picker already on screen can take
    /// in place for one Origin, and the Workspace Picker's share of them.
    fn apply_session_picker_catalog_event(&mut self, outlook: &Outlook, event: &ManagedEvent) {
        self.session_picker.take_catalog_event(outlook, event);
    }

    /// Takes up a Settings snapshot the model has just taken as the whole
    /// truth about what every Setting is worth, which is what makes an edit's
    /// round trip — and not the keystroke that started it — move a settings
    /// row, and tells the reader of the problems the Server found in it.
    fn adopt_settings(&mut self) {
        // The Settings the Sidebar draws under are the ones that act on
        // arrival rather than on the next view opened, because the frames it
        // governs may be on screen already — and so do the picker's.
        let settings = self.model.settings().clone();
        self.sidebar
            .adopt_settings(self.model.sidebar_mut(), &settings);
        self.aside.adopt_settings(self.model.settings());
        self.application_notice
            .receive(self.model.settings_diagnostics());
        self.refresh_onboarding(Heard::Settings);
    }

    pub(super) fn settings(&self) -> &EffectiveSettings {
        self.model.settings()
    }

    pub(super) fn pinned_settings(&self) -> &[String] {
        self.model.pinned_settings()
    }

    pub(super) fn settings_diagnostics(&self) -> &[SettingsDiagnostic] {
        self.model.settings_diagnostics()
    }

    pub(super) fn application_notice(&self) -> Option<&Notice> {
        self.application_notice.showing()
    }

    /// Takes what the Client's own Server says of whether it has been
    /// onboarded, in its health or on its event stream. Once it has been — by
    /// another Client, perhaps while this one was away — what this Client
    /// offered is withdrawn; a retake the reader asked for stays theirs.
    fn learn_onboarded(&mut self, onboarded: bool) {
        self.local_onboarded = Some(onboarded);
        if onboarded {
            self.withdraw_onboarding();
        } else {
            self.offer_onboarding();
        }
    }

    /// Opens Onboarding once the Client holds both its own Server's word that
    /// it has not been onboarded and the effective-settings snapshot, and only
    /// while the Outlook is Local: a Remote's Onboarding is its own Server's
    /// affair, so a Client viewing one offers it on turning back. Once the
    /// reader has taken it here, it is never offered again unasked.
    fn offer_onboarding(&mut self) {
        if self.local_onboarded == Some(false)
            && !self.onboarding_taken
            && self.model.settings_received()
            && *self.model.outlook() == Outlook::Local
            && !self.onboarding.is_open()
        {
            self.open_onboarding(Opening::Offered);
        }
    }

    /// Whether the quiet Windows Onboarding Step 1 WSL2 escape hatch should be
    /// offered (Windows platform + at least one WSL2 distro detected).
    pub(super) fn wsl_escape_hatch(&self) -> bool {
        self.platform == shaman_client_model::chord::Platform::Windows
            && self.model.wsl().has_wsl2_distros()
    }

    /// Opens Onboarding at its first step with the values in force in place.
    /// Onboarding settles the Client's own Server whichever Outlook is on
    /// screen, so the Models it offers are that Server's too.
    fn open_onboarding(&mut self, opening: Opening) {
        let escape = self.wsl_escape_hatch();
        self.onboarding.open(
            opening,
            OwnServer::of(
                self.model.settings(),
                &self.model_picker,
                self.provider_inventory.latest(),
                escape,
            ),
        );
        self.read_providers();
    }

    /// Asks the Client's own Server afresh for every Provider it hosts, for
    /// the surfaces presenting them.
    /// Reads are coalesced, so asking while one is out owes one more rather
    /// than sending it.
    pub(super) fn read_providers(&mut self) {
        let request = self.provider_inventory.ask();
        self.send_inventory_read(request);
    }

    /// Sends the inventory read `request`, where one is to be sent.
    fn send_inventory_read(&mut self, request: Option<ProviderRequest>) {
        if let Some(request) = request {
            self.provider_asks
                .push(ApplicationTransition::ReadProviderInventory(request));
        }
    }

    /// Whether a surface presenting the Providers is on show, which follows
    /// the Server's inventory as the Server changes.
    fn presents_providers(&self) -> bool {
        self.settings_panel.lists_providers()
            || self.onboarding.shows_providers()
            || self.registry_browser.is_open()
    }

    /// Lets every surface presenting the Providers follow the inventory last
    /// told, which each reads from the one holder.
    fn share_inventory(&mut self) {
        self.settings_panel
            .forget_withdrawn_updates(&self.provider_inventory);
        self.refresh_onboarding(Heard::Settings);
    }

    /// Lets an open Onboarding follow what the Client has `heard` of its own
    /// Server's settings or Model Catalog. Model Options it opened over itself
    /// choose among what it offers, so a Model it no longer offers — its
    /// Provider turned off or found unavailable — refuses to apply until it
    /// is offered again.
    fn refresh_onboarding(&mut self, heard: Heard) {
        let escape = self.wsl_escape_hatch();
        self.onboarding.adopt(
            OwnServer::of(
                self.model.settings(),
                &self.model_picker,
                self.provider_inventory.latest(),
                escape,
            ),
            heard,
        );
        if self.model_options.owner() != ModelOptionsOwner::OnboardingDerivation {
            return;
        }
        let Some(model) = self.model_options.model() else {
            return;
        };
        match self.onboarding.offered_model(&model.provider, &model.id) {
            Some(offered) => {
                let offered = offered.clone();
                self.model_options.refresh(offered);
            }
            None => self.model_options.mark_model_unavailable(),
        }
    }

    /// Withdraws an Onboarding the Client offered, along with whatever it
    /// opened over itself.
    fn withdraw_onboarding(&mut self) {
        self.onboarding.withdraw();
        self.release_onboarding_options();
    }

    /// Closes the Model Options and the Directory Browser Onboarding opened
    /// over itself once it is no longer open to be answered, so nothing it
    /// offered can still be pinned or chosen.
    fn release_onboarding_options(&mut self) {
        if self.onboarding.is_open() {
            return;
        }
        if self.model_options.owner() == ModelOptionsOwner::OnboardingDerivation {
            self.model_options.close();
        }
        if self.model.directory_browser().opened_from_onboarding() {
            self.model.directory_browser_mut().close();
            self.directory_browser.clear_pressed();
        }
    }

    /// Closes Onboarding as taken, finished or left, so it is offered no
    /// more; the run loop asks the Server to mark itself onboarded.
    fn take_onboarding(&mut self) -> ApplicationTransition {
        self.onboarding.close();
        self.onboarding_taken = true;
        self.release_onboarding_options();
        self.local_onboarded = Some(true);
        ApplicationTransition::MarkOnboarded
    }

    /// What the TUI gives up as the model ends the open Session `reference`,
    /// deleted or not held by the Server now running: the Questionnaires and
    /// interaction kept for it, and what its own surfaces held of the route.
    fn session_ended(&mut self, reference: &SessionReference) {
        self.questionnaires.discard_session(reference);
        self.session_interactions.remove(reference);
        self.forget_route_resolutions();
        self.opening_led = None;
        self.leave_route_surfaces();
        self.model_picker
            .refocus(self.model.landing_agent_selection());
        self.sync_composer_completion();
    }

    /// Says, once for each Remote, that the Remote `origin` names is newer
    /// than this Client and some things may not show: one of its streams
    /// sent a change this Client does not know, which was passed over
    /// (ADR-0078). The local Server says nothing: the wire to it matches
    /// this Client's exactly, so it is never newer.
    pub(super) fn note_newer_server(&mut self, origin: &Outlook) {
        if let Outlook::Remote(name) = origin {
            self.application_notice.receive_newer_remote(name);
        }
    }

    /// Lands `event` on the open Session through the model's two steps of a
    /// landing, with the TUI's own work between them, and answers what it
    /// came to: an update the Session already holds, or any event while
    /// Session events are blocked, is passed over with all it would set off.
    fn apply_session(&mut self, event: SessionEvent) -> Result<SessionEventTaken> {
        // Any claim this client was drawing is answered by a Session arriving,
        // whether or not it is the one the claim was for; and it is let go of
        // before the model holds that Session, so the Landing it gives back is
        // taken while the Landing's own composer is the one in view.
        if self.model.session_event_releases_claim(&event) {
            self.let_go_of_any_claim();
        }
        let taken = self.model.take_landing(event)?;
        self.finish_landing(taken)
    }

    /// What the TUI does between the model's two steps of a landing, and the
    /// second step.
    fn finish_landing(&mut self, taken: SessionEventTaken) -> Result<SessionEventTaken> {
        // The update came from the Server the open Session lives on, which a
        // remote Subagent opened inside a tree spanning Servers keeps apart
        // from the Outlook; passing over a change says that Server is newer,
        // whether or not the rest of it lands.
        if taken.passed_over_a_change {
            let origin = self.model.open_origin().clone();
            self.note_newer_server(&origin);
        }
        if !taken.landed {
            return Ok(taken);
        }
        if let Some(hydrated) = &taken.hydrated {
            self.hydrate_session(hydrated);
            if let Some(left) = &taken.left_workspace {
                self.follow_move(left);
            }
        } else if let Some(left) = &taken.left_workspace {
            self.sync_composer_completion();
            self.follow_move(left);
        }
        let moment = self.moment();
        self.model.settle_landing(&taken, moment);
        if taken.agent_selection_changed {
            let current = self.agent_selection().cloned();
            self.model_picker.refocus(current.as_ref());
        }
        self.reconcile_subagent_picker();
        Ok(taken)
    }

    /// Takes the Client's current Workspace to where the open Session now
    /// works, after it Moved out of `left`, so the Session being viewed never
    /// vanishes from view: the next Landing opens there, and a Sidebar
    /// narrowed to the Workspace it left is narrowed to its new one. A
    /// Subagent's Session is grouped under its parent's, so its Move takes
    /// nothing with it.
    ///
    /// The Workspace and the reading of its Worktrees are the Server's to
    /// give, so the Client asks it to resolve the destination as the
    /// Workspace Picker would, remembering the directory the Session works
    /// in, and stands there once it answers.
    fn follow_move(&mut self, left: &crate::protocol::WorkspaceId) {
        // Any Session's Move leaves the picker open on it saying where it stood.
        self.move_picker_stale = true;
        if self.model.is_subagent_session() {
            return;
        }
        let Some(session) = self
            .model
            .open()
            .projection()
            .map(|projection| &projection.snapshot().session)
        else {
            return;
        };
        let workspace = session.workspace.clone();
        let execution_directory = session.execution_directory.clone();
        self.move_follow = Some(ResolveWorkspaceRequest {
            checkout_id: None,
            remembered_execution_directory: Some(execution_directory),
            workspace_id: Some(workspace.id.clone()),
            base: None,
            path: workspace.path.clone(),
        });
        self.sidebar
            .follow_move(self.model.sidebar_mut(), left, workspace);
    }

    /// Whether the open Session is a Sidekick's, standing in its Server's
    /// Sidekick Workspace.
    fn open_session_is_sidekicks(&self) -> bool {
        let (Some(reference), Some(projection)) = (
            self.model.open().reference(),
            self.model.open().projection(),
        ) else {
            return false;
        };
        self.paths_for(&reference.origin).is_some_and(|paths| {
            paths.is_sidekick_workspace(&projection.snapshot().session.workspace.path)
        })
    }

    /// Says why a command asked of the open Session was refused, asking
    /// nothing of its Server.
    fn refuse(&mut self, reason: &str) -> ApplicationTransition {
        self.model.say(reason.to_owned());
        ApplicationTransition::Continue
    }

    /// Whether an attach answered for `reference` lands here: a Session of
    /// the Server the Outlook faces, or the one the main view's route names
    /// on whichever Server it lives — a remote Subagent opened inside the
    /// tree the reader is in.
    fn attaches_here(&self, reference: &SessionReference) -> bool {
        reference.origin == *self.model.outlook() || self.model.open().route() == Some(reference)
    }

    fn apply_attached_session(&mut self, snapshot: SessionSnapshot) -> Result<SessionEventTaken> {
        // The route says where the Session lives, which is the Outlook's
        // Server unless it was opened inside a tree spanning Servers.
        let reference = self
            .model
            .open()
            .route()
            .filter(|route| route.session_id == snapshot.session.id)
            .cloned()
            .unwrap_or_else(|| self.model.in_outlook(snapshot.session.id));
        for questionnaire in super::questionnaire::pending(&snapshot) {
            self.questionnaires
                .reconcile_submission(&reference, questionnaire.id, &snapshot);
        }
        // Attaching takes the stream's events again, so a claim standing is
        // answered by the Session it lands.
        self.let_go_of_any_claim();
        let taken = self.model.take_attached(snapshot)?;
        self.finish_landing(taken)
    }

    /// What a Session landing as the main view's sets off in the TUI, once
    /// the model holds it as the open Session.
    fn hydrate_session(&mut self, hydrated: &Hydrated) {
        let reference = &hydrated.reference;
        if self
            .opening_led
            .as_ref()
            .is_some_and(|opening| opening.session.session_id == reference.session_id)
        {
            self.opening_led = None;
        }
        self.text_selection.set(None);
        self.composers_mut().clear_selections();
        self.left_press = None;
        // The picker browses the Session that was open, so a swap to another
        // one takes it away rather than leaving it standing over rows it
        // never offered.
        if hydrated.replaced_another {
            self.subagent_picker.close();
            self.context_overlay.close();
        }
        self.ensure_interaction(reference.clone());
        // The snapshot is the route as much as the projection: a Session
        // reached without an optimistic opening — one just created, or one
        // picked from an overlay — arrives as both at once, and asks again
        // for a tree whose subscription ended, as opening it would.
        self.aside.note_opened(reference);
        self.model.subagent_tree_mut().note_landed(reference);
        self.sync_composer_completion();
    }

    fn has_text_selection(&self) -> bool {
        self.text_selection.get().is_some()
            || self
                .composers()
                .selection_range(self.composer_key())
                .is_some()
    }

    /// The composer the keys write into, which is the one belonging to the
    /// Session the main view has open — loaded or not. A draft is the
    /// reader's, not the snapshot's, so it is taken and kept under the target
    /// from the first moment.
    ///
    /// Where the composer takes no Prompt, the keys write a line of commands
    /// apart from it, so the draft stays as the reader left it.
    pub(super) fn composer_key(&self) -> DraftKey {
        let draft = self.model.draft_in_view();
        if self.takes_commands_only() {
            draft.commands()
        } else {
            draft
        }
    }

    pub(super) fn reference_in_current_origin(
        &self,
        session_id: SessionId,
    ) -> Option<SessionReference> {
        self.model
            .open()
            .reference()
            .map(|current| SessionReference::new(current.origin.clone(), session_id))
    }

    /// The Sessions the Subagent Picker's selection walks: each row choosing
    /// opens, a row on a Server this Client holds no Pairing with standing
    /// among them unchosen.
    fn working_subagent_references(&self) -> Vec<SessionReference> {
        self.model
            .subagent_picker_rows()
            .into_iter()
            .filter(SubagentPickerRow::opens)
            .map(|row| row.session)
            .collect()
    }

    /// Opens the Subagent Picker over the open Session's working Subagents.
    /// With nothing to browse the ask leaves the view put, which is what
    /// keeps the key carrying it inert.
    pub(super) fn open_subagent_picker(&mut self) {
        let working = self.working_subagent_references();
        self.subagent_picker.open_over(&working);
    }

    fn move_subagent_selection(&mut self, distance: isize) {
        let working = self.working_subagent_references();
        self.subagent_picker.move_selection(&working, distance);
    }

    /// The Subagent the picker stands on, provided it is still working — the
    /// only kind of entry the picker offers to open.
    fn selected_working_subagent(&self) -> Option<SessionReference> {
        let selected = self.subagent_picker.selected()?;
        self.working_subagent_references()
            .contains(selected)
            .then(|| selected.clone())
    }

    pub(super) fn reconcile_subagent_picker(&mut self) {
        let working = self.working_subagent_references();
        self.subagent_picker.reconcile(&working);
    }

    /// Whether the working Subagent `subagent` may be stopped on its own from
    /// its Subagent Picker row right now, as the shared model's rule says
    /// (brokered, or its Provider stopping one alone as its Origin's catalog
    /// declares, on a Server this Client reaches and that answers).
    pub(super) fn subagent_stop_offered(&self, subagent: &SessionReference) -> bool {
        self.model
            .subagent_picker_rows()
            .iter()
            .any(|row| row.session == *subagent && row.stoppable())
    }

    fn composer_down_is_inert(&self) -> bool {
        self.composers().down_is_inert(self.composer_key())
    }

    pub(super) fn agent_selection(&self) -> Option<&AgentSelection> {
        self.model.agent_selection()
    }

    /// Captures presentation before and after every Application event. The
    /// first capture freezes an ID fallback before a catalog response can
    /// populate the picker; the second adopts friendly metadata only when the
    /// event genuinely changed the Agent Selection.
    fn remember_agent_selection_presentation(&mut self) {
        let selection = self.agent_selection().cloned();
        let origin = self.model.open_origin().clone();
        self.model_picker
            .remember_selection(&origin, selection.as_ref());
    }

    pub(super) fn session_interaction(
        &self,
        session: &SessionReference,
    ) -> Option<&SessionInteraction> {
        self.session_interactions.get(session)
    }

    /// One set of projection inputs serves both drawing and input-time
    /// validation of content coordinates.
    pub(super) fn transcript_view(
        &self,
        theme: &Theme,
        width: u16,
    ) -> Option<std::cell::Ref<'_, TranscriptView>> {
        let snapshot = self.model.open().projection()?.snapshot();
        let reference = self.model.open().reference()?;
        let view = self.model.view(reference)?;
        let provisional = self.pending_prompts(snapshot.session.id);
        let pairings = self.model.pairings();
        let default_diagrams = TranscriptDiagrams::default();
        let diagrams = self
            .session_interactions
            .get(reference)
            .map_or(&default_diagrams, |interaction| &interaction.diagrams);
        Some(view.read(|folds, groups, turns| {
            self.transcript_cache.view_with_model_names(
                self.model.transcript_plan(),
                self.model.transcript_generation(),
                snapshot,
                &provisional.iter().collect::<Vec<_>>(),
                TranscriptDisclosure {
                    folds,
                    groups,
                    turns,
                    visibility: TranscriptVisibility::of(&self.settings().transcript),
                    grouping: Grouping::of(&self.settings().transcript),
                },
                &self.attachment_previews,
                &self.visual_previews,
                diagrams,
                theme,
                width,
                self.hyperlinks,
                Some(TranscriptModelNames {
                    catalog: self.model_picker.catalog_names(),
                    outlook: &reference.origin,
                    revision: self.model_picker.catalog_revision(&reference.origin),
                }),
                Some(SpawnPlaces {
                    heading: &reference.origin,
                    pairings: &pairings,
                    paths: self.model.checkouts_and_paths(),
                }),
                InterventionRows::of(self.model.interventions_are_read_only()),
            )
        }))
    }

    /// Answers one step of the wheel where the pointer stood: the Directory
    /// Browser takes every step over its box, the Aside and the Sidebar every
    /// step over their own columns, and the Transcript every other.
    fn wheel_at(&mut self, position: Position, direction: ScrollDirection) {
        // While `/update` is open, the wheel scrolls its release notes and
        // never leaks to what stands behind it.
        if !self.metrics_view.is_open()
            && self.update.wheel_at(position, direction, WHEEL_SCROLL_ROWS)
        {
            return;
        }
        // Over the Directory Browser the wheel moves its tree, and never
        // what the browser stands over.
        if self.directory_browser.wheel_at(
            self.model.directory_browser(),
            position,
            direction,
            WHEEL_SCROLL_ROWS,
        ) {
            return;
        }
        // Over the completion list the wheel moves the list, and never the
        // Transcript it stands over.
        if self.pointer_list() == Some(PointerList::Completions)
            && self
                .composer_completion
                .wheel_at(position, direction, WHEEL_SCROLL_ROWS)
        {
            return;
        }
        // Over the Aside the wheel moves its Sections, and never the
        // Transcript beside them.
        if self.aside_is_present()
            && self.aside.wheel_at(
                position,
                direction == ScrollDirection::Down,
                WHEEL_SCROLL_ROWS,
            )
        {
            return;
        }
        if !self
            .sidebar
            .wheel_at(position, direction, WHEEL_SCROLL_ROWS)
        {
            self.navigate_transcript_lines(direction);
        }
    }

    fn navigate_transcript_page(&mut self, direction: ScrollDirection) {
        self.navigate_transcript(direction, None);
    }

    fn navigate_transcript_lines(&mut self, direction: ScrollDirection) {
        self.navigate_transcript(direction, Some(WHEEL_SCROLL_ROWS));
    }

    fn navigate_transcript(&mut self, direction: ScrollDirection, rows: Option<usize>) {
        let Some(session) = self.model.open().reference().cloned() else {
            return;
        };
        let Some(interaction) = self.session_interactions.get_mut(&session) else {
            return;
        };
        let Some(viewport) = interaction.viewport.get_mut().as_mut() else {
            return;
        };
        let step = rows.unwrap_or(viewport.height).max(1);
        let target = match direction {
            ScrollDirection::Up => viewport.scroll_position.saturating_sub(step),
            ScrollDirection::Down => viewport
                .scroll_position
                .saturating_add(step)
                .min(viewport.maximum_scroll),
        };
        // Record the target eagerly so a burst of scroll events handled between
        // two frames compounds instead of re-deriving from a stale viewport.
        viewport.scroll_position = target;
        if target >= viewport.maximum_scroll {
            interaction.follow_latest.set(true);
            interaction.anchor.set(None);
            return;
        }
        let anchor = viewport.anchor_at(target);
        interaction.follow_latest.set(false);
        interaction.anchor.set(anchor);
    }

    /// One Session's interaction state, opened at the posture the Settings ask
    /// for if this is the first thing to reach for it. Rendering reads it back
    /// expecting it to be there, so hydrating a Session view calls this before
    /// the first frame.
    fn ensure_interaction(&mut self, session: SessionReference) -> &mut SessionInteraction {
        self.model.hold_view(session.clone());
        self.session_interactions
            .entry(session)
            .or_insert_with(SessionInteraction::following_latest)
    }

    /// The attached Session's disclosure, the model's half of its view, held
    /// with its terminal half if this is the first thing to reach for it.
    fn current_view(&mut self) -> Option<&SessionView> {
        let session = self.model.open().reference().cloned()?;
        self.ensure_interaction(session.clone());
        self.model.view(&session)
    }

    /// The attached Session's interaction state, created if this is the first
    /// thing to reach for it.
    fn current_interaction(&mut self) -> Option<&SessionInteraction> {
        let session = self.model.open().reference().cloned()?;
        Some(self.ensure_interaction(session))
    }

    /// The toggleable Mermaid diagram header drawn at `position`, if any.
    fn diagram_toggle_at(&self, position: Position) -> Option<TranscriptDiagramId> {
        let session = self.model.open().reference()?;
        self.session_interactions
            .get(session)?
            .viewport
            .borrow()
            .as_ref()?
            .diagram_toggle_at(position)
    }

    /// Toggles the disclosure of the unit drawn at `screen_row`: the Fold of
    /// a unit projecting a single Activity, or the expansion of a Group,
    /// answering with the semantic command a unit driven by one asks for. A
    /// binary Fold and a Group speak one grammar: a unit holding content back
    /// expands wherever it is clicked; one already showing everything closes
    /// again only from its header line, so pointing at content never hides
    /// what is under the pointer. A settled command's staged Fold opens one
    /// step at a time instead: its folded row opens to the Peek, the Peek's
    /// fold marker opens the rest, and the header folds it back from either
    /// step. Clicks on revealed output do nothing, keeping that surface free
    /// for text selection. A unit with nothing to hide answers no click, so an
    /// idle click never records state that changes nothing. An expanded
    /// Group's members are their own units, which is why a member click
    /// toggles that member's Fold and never the Group.
    ///
    /// A Turn Fold's marker is not toggled here: the pointer resolves to the
    /// Turn it stands for and the caller invokes that Turn's semantic command,
    /// so a click, a keybinding, and a future plugin all reach one behavior.
    fn toggle_disclosure_at(&mut self, position: Position) -> Option<SemanticInvocation> {
        let interaction = self.current_interaction()?;
        let (start, row) = interaction
            .viewport
            .borrow()
            .as_ref()
            .and_then(|viewport| viewport.unit_at(position))?;
        if let UnitKey::Activity(activity_id) = start.key
            && let Some(id) = self.model.open().projection().and_then(|session| {
                session
                    .snapshot()
                    .activities
                    .iter()
                    .find_map(|activity| match activity {
                        crate::protocol::Activity::Approval { id, approval, .. }
                            if *id == activity_id
                                && self.pending_approvals().any(|pending| {
                                    matches!(pending, Activity::Approval { approval: candidate, .. } if candidate.id == approval.id)
                                }) =>
                        {
                            Some(approval.id)
                        }
                        _ => None,
                    })
            })
        {
            return Some(SemanticCommandId::ApprovalOpen.on_approval(id));
        }
        if let UnitKey::Activity(activity_id) = start.key
            && let Some(id) = self.model.open().projection().and_then(|session| {
                session
                    .snapshot()
                    .activities
                    .iter()
                    .find_map(|activity| match activity {
                        crate::protocol::Activity::Questionnaire {
                            id, questionnaire, ..
                        } if *id == activity_id
                            && self
                                .pending_questionnaires()
                                .any(|q| q.id == questionnaire.id) =>
                        {
                            Some(questionnaire.id)
                        }
                        _ => None,
                    })
            })
        {
            return Some(SemanticCommandId::QuestionnaireOpen.on_questionnaire(id));
        }
        self.current_view()?;
        let press = UnitPress {
            on_marker: start.marker_row == Some(row),
            on_header: start.is_header(row),
            hides_content: start.hides_content,
        };
        match start.key {
            // The row beneath a Questionnaire's own, naming the Sidekick that
            // answered it, is the way into the Sidekick's Session where that
            // Session is not known to be gone, and nothing else; the
            // Questionnaire's own row folds it as any Questionnaire's does.
            UnitKey::SidekickAnswer { sidekick, .. } if row == start.row + start.header_rows => {
                if self.led_session_reachable(sidekick) {
                    return self
                        .reference_in_current_origin(sidekick)
                        .map(|session| SemanticCommandId::SidekickOpen.on_session(session));
                }
            }
            UnitKey::Activity(activity_id)
            | UnitKey::SidekickAnswer {
                row: activity_id, ..
            } => {
                self.press(PressedUnit::Activity {
                    activity_id,
                    fold: start.fold,
                    press,
                });
            }
            UnitKey::Group(group_id) => {
                self.press(PressedUnit::Group { group_id, press });
            }
            UnitKey::TurnFold(turn_id) | UnitKey::TurnFoldAfterSteer(turn_id, _) => {
                return Some(SemanticCommandId::TranscriptTurnToggle.on_turn(turn_id));
            }
            // The whole row is the way into the child Session it names, on
            // whichever Server that lives as this Client reaches it, so any
            // press on it resolves to the open command rather than to a Fold.
            // One on a Server this Client holds no Pairing with opens nothing.
            UnitKey::Subagent { session_id, .. } => {
                let origin = self
                    .model
                    .transcript_subagent_reach(session_id)?
                    .origin()?
                    .clone();
                return Some(
                    SemanticCommandId::SubagentOpen
                        .on_session(SessionReference::new(origin, session_id)),
                );
            }
            // The heading naming the Sidekick is the way into its Session,
            // where that Session is not known to be gone; what the Sidekick
            // asked stays free for text selection, as a user Message's text is.
            UnitKey::SidekickMessage { sidekick, .. }
            | UnitKey::SidekickPrompt { sidekick, .. } => {
                if start.is_header(row) && self.led_session_reachable(sidekick) {
                    return self
                        .reference_in_current_origin(sidekick)
                        .map(|session| SemanticCommandId::SidekickOpen.on_session(session));
                }
            }
            UnitKey::Message(_) | UnitKey::Provisional(_) | UnitKey::UnplacedVisual(_) => {}
        }
        None
    }

    /// Hands the unit of the open Session's Transcript a press fell on to the
    /// model, with the TUI's half of the view held.
    fn press(&mut self, unit: PressedUnit) {
        if self.current_view().is_some() {
            self.apply_reader(ReaderAct::Press(unit));
        }
    }

    /// Holds the TUI's half of the open Session's view beside the model's,
    /// ahead of an act on how far its Transcript is opened.
    fn hold_open_view(&mut self) {
        if let Some(session) = self.model.open().reference().cloned() {
            self.ensure_interaction(session);
        }
    }

    fn follow_latest(&mut self) {
        let Some(session) = self.model.open().reference().cloned() else {
            return;
        };
        let interaction = self.ensure_interaction(session);
        interaction.follow_latest.set(true);
        interaction.anchor.set(None);
    }

    /// Whether the composer has the keys. The Sidebar and the Aside are the
    /// surfaces that take them without opening over the composer, so a
    /// composer that has them is simply one neither column is driving.
    pub(super) fn composer_focused(&self) -> bool {
        !self.sidebar.has_focus() && !self.aside.has_focus()
    }

    /// The Session the main view has open, and `None` on the Landing. It is
    /// the route the reader is looking at rather than a question about what
    /// has loaded, which is why the Sidebar's open highlight is derived from
    /// it and from nothing else.
    pub(super) fn open_session(&self) -> Option<SessionId> {
        self.model.open().route().map(|route| route.session_id)
    }

    /// The moment now on the clock a Session's timestamps are read against.
    pub(super) fn invite_now(&self) -> std::time::SystemTime {
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(self.session_now().0)
    }
    pub(super) fn session_now(&self) -> crate::protocol::SessionTimestamp {
        self.session_clock.now()
    }

    pub(super) fn open_session_reference(&self) -> Option<&SessionReference> {
        self.model.open().route()
    }

    /// The Session the Sidebar's open-Session highlight and its starting row
    /// focus answer for: the open Session, or — while a Subagent's Session is
    /// open, at any depth — the top-level Session heading its tree, since that
    /// tree is still what the main view is for. The top-level Session is read
    /// off the per-tree subscription's snapshot, so until that arrives a
    /// Subagent's Session answers for itself and no row is highlighted.
    /// `None` on the Landing.
    ///
    /// Opening a row is not answered from here: from a Subagent's Session the
    /// top-level row is another Session, and choosing it opens it.
    pub(super) fn sidebar_highlight(&self) -> Option<SessionReference> {
        let open = self.model.open().route()?;
        Some(
            self.model
                .subagent_tree()
                .top_level_of(open)
                .unwrap_or_else(|| open.clone()),
        )
    }

    /// The Session already open, where opening it again would only uncover
    /// it rather than retry a failed attach: what every list that opens a
    /// Session leaves be.
    fn settled_open_session(&self) -> Option<&SessionReference> {
        self.model.open().settled_route()
    }

    /// Whether the Session the main view has open is still on its way: the
    /// reader has been carried into it and its snapshot has not landed. This
    /// is what every act needing a Session — delivering a Prompt, choosing an
    /// Agent for it — waits on, because there is no Session to act on yet.
    pub(super) fn open_session_is_loading(&self) -> bool {
        self.model.open().is_loading()
    }

    /// Whether the optimistic shell has waited long enough to draw its
    /// loading feedback. Time is read only at presentation boundaries, so the
    /// run loop stays idle until the one-shot threshold wakeup.
    /// The presentation clock's reading of now.
    pub(super) fn presentation_now(&self) -> Instant {
        self.presentation_clock.now()
    }

    pub(super) fn opening_loading_is_visible(&self) -> bool {
        self.model
            .open()
            .says_loading_at(self.presentation_clock.now())
    }

    /// Whether the Sidebar is the surface the keys actually reach, which is
    /// what its row focus says: a reader driving the Sidebar sees which row
    /// Enter would act on, and one who has opened something over it does not,
    /// because Enter no longer means that row.
    ///
    /// This is the Sidebar's own claim on the keys narrowed by every surface
    /// that outranks it. The Sidebar's context menu is not one of them: it is
    /// part of the column, opened on a row of it, and the row it stands on
    /// goes on saying so.
    pub(super) fn sidebar_owns_input(&self) -> bool {
        self.sidebar.has_focus() && !self.overlay_owns_input()
    }

    /// Whether the Aside is the surface the keys actually reach: its own
    /// claim, drawn, and outranked by nothing opened over the main view. It
    /// ranks beside the Sidebar, and the two never claim the keys at once.
    pub(super) fn aside_owns_input(&self) -> bool {
        self.aside.has_focus() && !self.overlay_owns_input()
    }

    /// Whether the Aside stands in this frame at all: only beside an open
    /// Session, so it is absent on the Landing.
    pub(super) fn aside_is_present(&self) -> bool {
        self.aside_subject().is_some()
    }

    /// The Session the Aside answers for: the open Session, or the
    /// Provisional Session from the moment the Landing's first Prompt is
    /// submitted, so the layout changes once, at submission. `None` on the
    /// Landing.
    pub(super) fn aside_subject(&self) -> Option<SessionReference> {
        self.model
            .open()
            .route()
            .cloned()
            .or_else(|| self.provisional_reference())
    }

    fn active_selection_overlay_area(&self) -> Option<ratatui::layout::Rect> {
        self.selection_overlay_area.get().filter(|_| {
            self.selection_frames.borrow().last().is_some_and(|frame| {
                frame.surface.is_overlay() && self.selection_surface_visible(frame.surface)
            })
        })
    }

    /// Where the Directory Browser is rooted as it opens on `outlook`'s
    /// Server: the directory the Landing would begin a Session in there.
    fn browse_root(&self, outlook: &Outlook) -> PathBuf {
        self.model
            .landing()
            .browse_root(self.model.outlook(), outlook)
    }

    /// Whether choosing in the Directory Browser lands the reader in the
    /// directory chosen, as it does from everywhere but the list editor and
    /// Onboarding's Workspace Roots step, whose choice is an entry of a
    /// draft.
    fn browser_choice_lands(&self) -> bool {
        !self.model.directory_browser().opened_from_list_editor()
            && !self.model.directory_browser().opened_from_onboarding()
    }

    /// The Title and Icon `session` goes by here: the open Session's own, or
    /// the ones the Sidebar lists it by.
    pub(super) fn titled(&self, session: &SessionReference) -> (String, Option<String>) {
        if self.model.open().reference() == Some(session)
            && let Some(open) = self.model.open().projection()
        {
            let snapshot = open.snapshot();
            return (snapshot.title.clone(), snapshot.icon.clone());
        }
        self.model
            .sidebar()
            .listing()
            .readable(session)
            .map(|summary| (summary.title.clone(), summary.icon.clone()))
            .unwrap_or_default()
    }

    /// The top painted overlay owns selection and pointer/key dispatch alike.
    fn top_selection_overlay(&self) -> Option<SelectionSurface> {
        // The Usage Metrics view covers the whole frame, whatever it was
        // opened over, so it stands above every other surface.
        if self.metrics_view.is_open() {
            Some(SelectionSurface::Metrics)
        } else if self.identity_modal.is_open() {
            Some(SelectionSurface::IdentityModal)
        } else if self.update.is_open() {
            Some(SelectionSurface::Update)
        } else if self.wsl_is_open() {
            Some(SelectionSurface::Wsl)
        } else if self.rename_dialog.is_open() {
            Some(SelectionSurface::RenameDialog)
        } else if self.icon_picker.is_open() {
            Some(SelectionSurface::Icons)
        } else if self.relay_overlay.is_open() {
            Some(SelectionSurface::Relay)
        } else if self.connect_overlay.is_open() {
            Some(SelectionSurface::Connect)
        } else if self.serve_overlay.is_open() {
            Some(SelectionSurface::Serve)
        } else if self.context_overlay.is_open() {
            Some(SelectionSurface::Context)
        } else if self.theme_picker.is_open() {
            Some(SelectionSurface::Themes)
        } else if self.model_picker.is_open() {
            Some(SelectionSurface::Models)
        } else if self.model_options.is_open() {
            Some(SelectionSurface::ModelOptions)
        } else if self.model.directory_browser().opened_from_onboarding() {
            Some(SelectionSurface::DirectoryBrowser)
        } else if self.registry_browser.is_open() {
            Some(SelectionSurface::RegistryBrowser)
        } else if self.onboarding.is_open() {
            Some(SelectionSurface::Onboarding)
        } else if self.model.directory_browser().opened_from_list_editor() {
            Some(SelectionSurface::DirectoryBrowser)
        } else if self.settings_panel.numeric_editor_is_open() {
            Some(SelectionSurface::NumericEditor)
        } else if self.settings_panel.list_editor_is_open() {
            Some(SelectionSurface::ListEditor)
        } else if self.settings_panel.text_editor().is_some() {
            Some(SelectionSurface::TextEditor)
        } else if self.manual_form.is_open() {
            Some(SelectionSurface::ManualForm)
        } else if self.settings_panel.is_open() {
            Some(SelectionSurface::Settings)
        } else if self.model.worktree_picker().open {
            Some(SelectionSurface::Worktrees)
        } else if self.model.directory_browser().is_open() {
            Some(SelectionSurface::DirectoryBrowser)
        } else if self.model.workspace_picker().description_editor_is_open() {
            Some(SelectionSurface::WorkspaceDescriptionEditor)
        } else if self.workspace_picker.menu_is_open() {
            Some(SelectionSurface::WorkspacePickerMenu)
        } else if self.model.workspace_picker().is_open() {
            Some(SelectionSurface::Workspaces)
        } else if self.session_picker.is_open() {
            Some(SelectionSurface::Sessions)
        } else if self.sidebar.menu_is_open() {
            Some(SelectionSurface::SidebarMenu)
        } else if self.subagent_picker.is_open() {
            Some(SelectionSurface::Subagents)
        } else if self.composer_menu.is_open() {
            Some(SelectionSurface::ComposerMenu)
        } else if self.model.work().is_open() {
            Some(SelectionSurface::Work)
        } else if self.model.issues().is_open() {
            Some(SelectionSurface::Issues)
        } else if self.composer_completion.is_visible() {
            Some(SelectionSurface::Completions)
        } else {
            None
        }
    }

    fn selection_surface_visible(&self, surface: SelectionSurface) -> bool {
        if self.reconnect_overlay_visible() {
            return false;
        }
        if let Some(overlay) = self.top_selection_overlay() {
            return surface == overlay;
        }
        !surface.is_overlay() && !self.overlay_owns_input()
    }

    fn can_hover_references(&self) -> bool {
        (!self.transcript_references.is_empty()
            || self
                .composers()
                .references(&self.composer_key())
                .next()
                .is_some())
            && !self.overlay_owns_input()
            && !self.reconnect_overlay_visible()
            && self.top_selection_overlay().is_none()
    }

    fn reference_at(&self, position: Position) -> Option<Arc<ComposerReference>> {
        if let Some(reference) = self.transcript_references.at(position) {
            return Some(reference);
        }
        let key = self.composer_key();
        let offset = self.composers().hit(key.clone(), position)?.offset;
        self.composers()
            .references(&key)
            .find(|(span, _)| span.contains(&offset))
            .map(|(_, target)| Arc::new(target.clone()))
    }

    pub(super) fn hovered_reference(&self) -> Option<(Position, Arc<ComposerReference>)> {
        let position = self.last_pointer?;
        if !self.can_hover_references() {
            return None;
        }
        Some((position, self.reference_at(position)?))
    }

    /// Whether a surface opened over the main view holds the keys. These are
    /// the surfaces [`Application::command_for_terminal_input`] asks before it
    /// asks the Sidebar, so the two readings must agree — which is why that
    /// routing asks through [`Self::sidebar_owns_input`] rather than repeating
    /// the question.
    ///
    /// The Sidebar's own context menu is asked before the Sidebar too, and is
    /// deliberately not here: it is part of the column rather than something
    /// opened over it, and the row it stands on goes on saying which row it
    /// acts upon.
    pub(super) fn overlay_owns_input(&self) -> bool {
        self.palette_visible()
            || self.metrics_view.is_open()
            || self.identity_modal.is_open()
            || self.update.is_open()
            || self.wsl_is_open()
            || self.rename_dialog.is_open()
            || self.icon_picker.is_open()
            || self.theme_picker.is_open()
            || self.model_picker.is_open()
            || self.connect_overlay.is_open()
            || self.serve_overlay.is_open()
            || self.relay_overlay.is_open()
            || self.context_overlay.is_open()
            || self.settings_panel.is_open()
            || self.registry_browser.is_open()
            || self.manual_form.is_open()
            || self.model_options.is_open()
            || self.onboarding.is_open()
            || self.session_picker.is_open()
            || self.model.workspace_picker().is_open()
            || self.model.directory_browser().is_open()
            || self.model.worktree_picker().open
            || self.subagent_picker.is_open()
            || self.model.work().is_open()
            || self.model.issues().is_open()
            || self.approvals.is_open(self.model.open().reference())
            || self.questionnaires.is_open(self.model.open().reference())
    }

    pub(super) fn composer_border_style(&self, theme: &Theme) -> Style {
        if self.composers().skill_issue(self.composer_key()).is_some() {
            theme.form_field.invalid
        } else {
            theme.accent.primary
        }
    }

    /// What the TUI does as the model takes the Server's refusal of a Session
    /// it claimed: the claim is no longer Working as far as this client can
    /// say, so its Aside entry gives up the Working Marker.
    fn note_claim_refused(&mut self) {
        let Some(claim) = self.model.provisional().filter(|claim| claim.refused()) else {
            return;
        };
        let title = claim.prompt().text.trim().to_owned();
        if let Some(reference) = self.model.provisional_reference() {
            self.aside.stand_in_for(reference, title, false, false);
        }
    }

    /// The Prompts this Session draws in the Transcript's position as the user
    /// Messages they will become, as the model reads them.
    pub(super) fn pending_prompts(&self, session_id: SessionId) -> Vec<PendingPrompt> {
        self.model.pending_prompts(session_id)
    }

    /// What the TUI does as the reader is carried into their own claim on the
    /// Session they have just asked for: the view state the Session view's
    /// own body reads gets an interaction under the claim's local identity,
    /// given up with the claim so nothing outlives what it was for, and the
    /// Aside answers for the claim at once, from what it says.
    fn provisional_session_begun(&mut self) {
        self.forget_route_resolutions();
        self.text_selection.set(None);
        let (Some(reference), Some(claim)) =
            (self.model.provisional_reference(), self.model.provisional())
        else {
            return;
        };
        let title = claim.prompt().text.trim().to_owned();
        self.ensure_interaction(reference.clone());
        self.aside
            .stand_in_for(reference.clone(), title, true, true);
        // The draft's thumbnails are the claim's own Prompt's.
        self.attachment_previews
            .carry_to(PreviewScope::Session(reference));
    }

    /// The origin-qualified reference a standing claim is keyed by. It names
    /// nothing on any Server: the identity is this client's own.
    fn provisional_reference(&self) -> Option<SessionReference> {
        self.model.provisional_reference()
    }

    /// Every Attachment bound where a strip of thumbnails may show it: by the
    /// open Session's Prompts and Messages, by the Prompts this client sent it
    /// that it has not echoed yet, by the Provisional Session's Prompt, and by
    /// the draft in view.
    fn bound_attachments(&self) -> HashSet<crate::protocol::AttachmentId> {
        let mut bound = HashSet::new();
        if let Some(session) = self.model.open().projection() {
            let snapshot = session.snapshot();
            let prompts = snapshot
                .prompts
                .iter()
                .flat_map(|prompt| &prompt.attachments);
            let messages = snapshot
                .messages
                .iter()
                .flat_map(|message| &message.attachments);
            bound.extend(
                prompts
                    .chain(messages)
                    .map(|binding| binding.attachment_id.clone()),
            );
            bound.extend(
                self.pending_prompts(snapshot.session.id)
                    .into_iter()
                    .flat_map(|pending| pending.prompt.attachments)
                    .map(|binding| binding.attachment_id),
            );
        }
        if let Some(provisional) = self.model.provisional() {
            bound.extend(
                provisional
                    .prompt()
                    .attachments
                    .iter()
                    .map(|binding| binding.attachment_id.clone()),
            );
        }
        bound.extend(self.composers().bound_attachments(&self.composer_key()));
        bound
    }

    /// Where the Landing stands, as the model is handed it for a Prompt
    /// submitted from it.
    fn landing_place(&self) -> LandingPlace {
        self.model.landing_place(
            self.resolving_workspace()
                .map(shaman_client_model::landing::LandingWait::Chosen),
        )
    }

    pub(super) fn provisional_interaction(&self) -> Option<&SessionInteraction> {
        self.session_interaction(&self.provisional_reference()?)
    }

    /// Lets go of what the TUI kept for the claim `claim` names, however it
    /// ended: given up by the reader, or answered by the Session it was a
    /// claim on. Nothing keyed by its local identity outlives it.
    fn let_go_of_claim(&mut self, claim: Option<SessionReference>) {
        self.return_landing();
        self.forget_claim(claim);
    }

    /// Lets go of the view state the TUI kept for the claim `claim` names,
    /// and of the Aside's stand-in for it, the Landing having already gone
    /// where the claim's end leaves it.
    fn forget_claim(&mut self, claim: Option<SessionReference>) {
        if let Some(reference) = claim {
            self.session_interactions.remove(&reference);
        }
        self.aside.drop_stand_in();
    }

    /// The Session the Provisional Session draws as, built from what this
    /// client knows and held nowhere: a claim it renders from rather than a
    /// Session anything may act on. It describes the Attachments its Prompt
    /// binds by what this client uploaded, as the Session will once it
    /// arrives.
    pub(super) fn provisional_snapshot(&self) -> Option<SessionSnapshot> {
        self.model.provisional_snapshot(
            self.model.landing().workspace(),
            self.model.landing().execution_directory(),
        )
    }

    /// The Provisional Session's one row, projected exactly as the Transcript
    /// projects a Prompt admitted and not yet delivered, so the row the reader
    /// is looking at survives the Session's arrival unchanged.
    pub(super) fn provisional_transcript_view(
        &self,
        snapshot: &SessionSnapshot,
        theme: &Theme,
        width: u16,
    ) -> Option<std::cell::Ref<'_, TranscriptView>> {
        let provisional = self.model.provisional()?;
        // A claim has no disclosure of its own: nothing in it folds, groups,
        // or hides, so the axes open at their default and die with the frame.
        let folds = TranscriptFolds::default();
        let groups = TranscriptGroups::default();
        let turns = TranscriptTurnFolds::default();
        // The reader's own first Prompt, which no one sent on their behalf.
        let pending = PendingPrompt::users(provisional.prompt().clone());
        let diagrams = TranscriptDiagrams::default();
        Some(self.transcript_cache.view_with_model_names(
            self.model.transcript_plan(),
            self.model.transcript_generation(),
            snapshot,
            &[&pending],
            TranscriptDisclosure {
                folds: &folds,
                groups: &groups,
                turns: &turns,
                visibility: TranscriptVisibility::of(&self.settings().transcript),
                grouping: Grouping::of(&self.settings().transcript),
            },
            &self.attachment_previews,
            &self.visual_previews,
            &diagrams,
            theme,
            width,
            self.hyperlinks,
            Some(TranscriptModelNames {
                catalog: self.model_picker.catalog_names(),
                outlook: self.model.outlook(),
                revision: self.model_picker.catalog_revision(self.model.outlook()),
            }),
            Some(SpawnPlaces {
                heading: self.model.outlook(),
                pairings: &self.model.pairings(),
                paths: self.model.checkouts_and_paths(),
            }),
            InterventionRows::Answered,
        ))
    }

    pub(super) fn queued_prompts(&self, session_id: SessionId) -> Vec<QueuedPrompt<'_>> {
        self.model.queued_prompts(session_id)
    }

    /// The moment on the presentation clock.
    fn moment(&self) -> Instant {
        self.presentation_clock.now()
    }
}

/// Whether the Model catalog listing behind a result has finished, so pending
/// Model Options either wait for more of it or give up with a message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CatalogListing {
    InFlight,
    Complete,
}

/// Which way a list is being read: toward its head, or toward its tail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScrollDirection {
    Up,
    Down,
}

/// The last left press, kept beside the press history so that nothing that
/// clears or copies a Text Selection can reset the click count: only time,
/// distance, and target do.
#[derive(Clone, Copy, Debug)]
struct LastClick {
    count: u8,
    target: ClickTarget,
    position: Position,
    at: Instant,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ClickTarget {
    Blank,
    Selection(SelectionSurface),
    SidebarEdge,
    AsideEdge,
}

impl LastClick {
    /// Whether `next` continues this click's count: same target, within the
    /// interval, and within the slop on either axis.
    fn continues(&self, next: &LastClick, interval: Duration) -> bool {
        self.target == next.target
            && next.at.saturating_duration_since(self.at) <= interval
            && self.position.x.abs_diff(next.position.x) <= CLICK_SLOP
            && self.position.y.abs_diff(next.position.y) <= CLICK_SLOP
    }
}

#[derive(Clone, Debug)]
struct LeftPress {
    position: Position,
    /// The modifiers held as it was pressed, which a surface may read a
    /// click differently by.
    modifiers: KeyModifiers,
    pointer: Position,
    dragged: bool,
    outside_overlay: bool,
    selection_anchor: Option<(SelectionCell, u64, SelectionSurface)>,
    composer_anchor: Option<std::ops::Range<usize>>,
}

impl LeftPress {
    /// Follows the held pointer to `position`, marking the press dragged
    /// once it has left where it was pressed, so letting go is no click.
    fn move_to(&mut self, position: Position) {
        self.pointer = position;
        self.dragged |= position != self.position;
    }
}

pub struct Application {
    pub(super) state: TuiState,
    pub(super) slots: RenderSlots,
    pub(super) terminal_facts: TerminalFacts,
    pub(super) theme: Theme,
    pub(super) config_root: Option<PathBuf>,
    pub(super) theme_catalog: ThemeCatalog,
}

impl std::fmt::Debug for Application {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Application")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl Default for Application {
    fn default() -> Self {
        Self::from_state(TuiState::default(), TerminalFacts::default())
    }
}

#[derive(Debug)]
pub enum ApplicationEvent {
    Command(CommandId),
    /// The run loop's presentation-only wakeup. Kept as an event so headless
    /// rendering tests can drive latency behavior through the same boundary.
    SpinnerTick,
    /// The optimistic shell's quiet-period wakeup. Kept explicit so another
    /// ready event cannot consume the deadline without dirtying a frame.
    OpeningLoadingDelayElapsed,
    /// One Origin's loss has outlived its grace period and is now the
    /// reader's to see.
    ReconnectingElapsed(Outlook),
    ReconnectGraceElapsed(Outlook),
    Managed(ManagedEvent),
    OriginCatalog {
        outlook: Outlook,
        event: ManagedEvent,
    },
    Session(SessionEvent),
    SessionSubscriptionEnded,
    /// One event from the per-tree subscription asked through `through`,
    /// which is how the Aside's Subagents Section learns the tree the open
    /// Session belongs to.
    SubagentTree {
        through: SessionReference,
        event: SubagentTreeEvent,
    },
    PromptAdmissionSucceeded {
        session: SessionReference,
        prompt_id: PromptId,
    },
    PromptAdmissionFailed {
        session: SessionReference,
        prompt_id: PromptId,
        error: String,
    },
    CheckoutRemoval {
        request_id: CheckoutRemovalId,
        result: Result<crate::protocol::RemoveCheckoutResult, String>,
    },
    CheckoutPrepared {
        attempt_id: uuid::Uuid,
        prompt_id: PromptId,
        result: crate::protocol::PrepareCheckoutResult,
    },
    /// The preparation `attempt_id` for `prompt_id` failed outright, as
    /// `failure` says why.
    CheckoutPreparationFailed {
        attempt_id: uuid::Uuid,
        prompt_id: PromptId,
        failure: PreparationFailure,
    },
    SessionCreationFailed {
        prompt_id: PromptId,
        code: Option<SessionErrorCode>,
        error: String,
    },
    SessionAttached(SessionSnapshot),
    OriginSessionAttached {
        reference: SessionReference,
        snapshot: SessionSnapshot,
    },
    SessionsListed {
        request: SessionListRequest,
        sessions: Vec<SessionListItem>,
    },
    SessionListingFailed {
        request: SessionListRequest,
        error: String,
    },
    /// The Workspace listing the Workspace Picker's Outlook's Server
    /// answered with: its Workspaces, in the order it lists them, at the
    /// revision it gave them.
    WorkspacesListed {
        request: WorkspaceListRequest,
        listing: crate::protocol::WorkspaceListing,
    },
    WorkspaceListingFailed {
        request: WorkspaceListRequest,
        error: String,
    },
    ModelsListed {
        request: ModelListRequest,
        catalog: ModelCatalog,
    },
    ModelsRefreshed {
        request: ModelListRequest,
        catalog: ModelCatalog,
    },
    ModelListingFailed {
        request: ModelListRequest,
        error: String,
    },
    SkillsListed {
        request: SkillCatalogRequest,
        catalog: SkillCatalog,
    },
    SkillListingFailed {
        request: SkillCatalogRequest,
        error: String,
    },
    LandingAgentSelectionConfirmed(AgentSelection),
    LandingAgentSelectionConfirmationFailed(String),
    AgentSelectionUpdated {
        operation_id: AgentSelectionOperationId,
        selection: AgentSelection,
    },
    AgentSelectionUpdateFailed {
        operation_id: AgentSelectionOperationId,
        error: String,
    },
    SessionAttachFailed(String),
    /// The attach of `reference` failed, as `failure` says why.
    OriginSessionAttachFailed {
        reference: SessionReference,
        failure: AttachFailure,
    },
    SessionDeletionFailed {
        reference: SessionReference,
        error: String,
    },
    SessionCreated(SessionSnapshot),
    PromptCancelFailed {
        session: SessionReference,
        prompt_id: crate::protocol::PromptId,
        error: String,
    },
    SessionOperationFailed {
        /// The Session open when it was asked for: its failure is said beneath
        /// that Session's composer, and no other's.
        asked_from: Option<SessionReference>,
        error: String,
    },
    /// What a Session's Server made of a Move this Client asked of it. The
    /// Move itself reaches every Client viewing the Session on its stream.
    SessionMoved {
        session: SessionReference,
        outcome: crate::protocol::MoveOutcome,
    },
    /// A Session's Server refused a Move this Client asked of it, or could not
    /// be asked, in words the reader can be shown.
    SessionMoveFailed {
        session: SessionReference,
        error: String,
    },
    /// Whether a Session's Origin would derive a Title proposal for the
    /// rename dialog opening named.
    TitleProposalOffered {
        opening: uuid::Uuid,
        offered: bool,
    },
    /// The proposal a rename dialog asked for, or why there is none.
    TitleProposed {
        request: uuid::Uuid,
        result: Result<String, String>,
    },
    /// A rename landed on the Session's Origin. The Title itself reaches every
    /// client through the catalog stream; this says only that the dialog
    /// waiting on it may close.
    SessionTitleSaved {
        session: SessionReference,
    },
    /// A rename was refused or could not be sent.
    SessionTitleSetFailed {
        session: SessionReference,
        error: String,
    },
    /// A Description the reader saved landed on its Workspace's Server. The
    /// Description itself reaches every client through the catalog stream;
    /// this says only that the draft held for it may go.
    WorkspaceDescriptionSaved {
        origin: Outlook,
        workspace_id: WorkspaceId,
    },
    /// A Description the reader saved was refused or could not be sent.
    WorkspaceDescriptionSetFailed {
        origin: Outlook,
        workspace_id: WorkspaceId,
        error: String,
    },
    QuestionnaireSubmissionReconciled {
        id: crate::protocol::QuestionnaireId,
        session: SessionReference,
        snapshot: Option<SessionSnapshot>,
        error: Option<String>,
    },
    ApprovalSubmissionReconciled {
        id: crate::protocol::ApprovalId,
        session: SessionReference,
        snapshot: Option<SessionSnapshot>,
        error: Option<String>,
    },
    /// The Server's word that the edit asked for under `request` landed.
    /// What it left in force reaches the Client on the Server's own stream,
    /// which carries every change in the order the Server made them, whereas
    /// answers to edits arrive in no order of their own; so an answer is
    /// never taken for the settings in force.
    SettingMutated {
        request: SettingRequest,
    },
    /// Why the edit asked for under `request` never landed.
    SettingMutationFailed {
        request: SettingRequest,
        error: String,
    },
    /// Serving is enabled (where needed) and the ways an Invite may offer —
    /// the machine's current addresses — are ready for the reader to choose
    /// among.
    ServingPrepared {
        request: ServeRequest,
        candidates: Vec<crate::protocol::Way>,
        addresses_unavailable: Option<String>,
    },
    ServingPreparationFailed {
        request: ServeRequest,
        error: String,
        /// Why the Server's identity key could not be got, where that is why.
        identity_problem: Option<Box<crate::protocol::IdentityKeyProblem>>,
    },
    /// The Invite `request` asked for, issued.
    InviteIssued {
        request: ServeRequest,
        invite: crate::protocol::IssuedInvite,
    },
    /// The Server issued no Invite for `request`, in words the reader can be
    /// shown.
    InviteIssuanceFailed {
        request: ServeRequest,
        error: shaman_client_model::invite_ways::IssueFailure,
    },
    Peers(PeerAnswer<ServeRequest, String>),
    RemotesListed(Vec<crate::protocol::Remote>),
    RemoteListingFailed(String),
    /// The paired-Remote list requested specifically for an Everywhere
    /// Session surface. It is distinct from the Connect overlay's listing,
    /// which also probes the Remotes it presents.
    EverywhereRemotesListed {
        request: EverywhereListRequest,
        remotes: Vec<crate::protocol::Remote>,
    },
    EverywhereRemoteListingFailed {
        request: EverywhereListRequest,
        error: String,
    },
    Discovery(ConnectRequest, shaman_client_model::discovery::Answer),
    /// Live state update from `D`'s interactive pairing SSE stream.
    InteractiveDesktopUpdated {
        owner_id: uuid::Uuid,
        state: crate::protocol::interactive_pairing::InteractiveDesktopState,
    },
    /// Opening `D`'s interactive pairing attempt failed before streaming began.
    InteractiveDesktopOpenFailed {
        owner_id: uuid::Uuid,
        error: String,
    },
    /// Answer to submitting `L -> D` on `D`.
    InteractiveDesktopCodeAnswered {
        owner_id: uuid::Uuid,
        answer: crate::protocol::interactive_pairing::InteractiveDesktopSubmitAnswer,
    },
    /// Answer to cancelling `D`'s interactive pairing attempt (serialized
    /// against Invite release).
    InteractiveDesktopCancelAnswered {
        owner_id: uuid::Uuid,
        answer: crate::protocol::interactive_pairing::InteractiveDesktopCancelAnswer,
    },
    /// Live state update from `L`'s interactive pairing SSE stream.
    InteractiveLaptopUpdated {
        owner_id: uuid::Uuid,
        state: crate::protocol::interactive_pairing::InteractiveLaptopState,
    },
    /// Starting `L`'s interactive pairing exchange failed before streaming began.
    InteractiveLaptopStartFailed {
        owner_id: uuid::Uuid,
        error: String,
    },
    /// Answer to submitting `D -> L` on `L`.
    InteractiveLaptopCodeAnswered {
        owner_id: uuid::Uuid,
        answer: crate::protocol::interactive_pairing::InteractiveLaptopSubmitAnswer,
    },
    /// What the preview `request` asked for found the Invite to offer.
    InvitePreviewed {
        request: ConnectRequest,
        invite: crate::protocol::InviteText,
        preview: crate::protocol::InvitePreview,
    },
    InvitePreviewFailed {
        request: ConnectRequest,
        invite: crate::protocol::InviteText,
        error: String,
    },
    /// Authenticated `Prepare` answer before commit (#1274, #1292).
    InviteVerification(shaman_client_model::invite::VerificationAnswer),
    InvitePrepared {
        request: ConnectRequest,
        prepared: crate::protocol::PreparedInvite,
    },
    InvitePrepareFailed {
        request: ConnectRequest,
        error: String,
    },
    /// The Remote the redemption `request` asked for paired with.
    RemoteRedeemed {
        request: ConnectRequest,
        remote: crate::protocol::Remote,
    },
    /// The Server refused the redemption `request` asked for, in words the
    /// reader can be shown. A commit never starts a login.
    InviteRedemptionFailed {
        request: ConnectRequest,
        error: String,
        /// Why the Server's identity key could not be got, where that is why.
        identity_problem: Option<Box<crate::protocol::IdentityKeyProblem>>,
    },
    RemoteProbed {
        name: String,
        result: Result<crate::protocol::RemoteHealth, String>,
    },
    RemoteConnectivityUpdated(Vec<crate::protocol::RemoteConnectivitySnapshot>),
    IncomingConnectivity(Box<crate::protocol::LocalConnectivitySnapshot>),
    ServingStandingRead(crate::protocol::ServingStanding),
    /// The Client's own Server's Relays, each with how it stands and the
    /// latest login begun there, answering the listing `request` asked for.
    RelaysListed {
        request: RelayRequest,
        listing: crate::protocol::RelayListing,
    },
    RelayListingFailed {
        request: RelayRequest,
        error: String,
    },
    RelayAdded {
        request: RelayRequest,
        relay: crate::protocol::Relay,
    },
    /// The Server refused the address typed, or could not be asked, in words
    /// the reader can be shown.
    RelayAdditionFailed {
        request: RelayRequest,
        error: String,
    },
    /// The login `request` asked for, begun or found under way: where its user
    /// goes and what they enter there.
    RelayLoginBegun {
        request: RelayRequest,
        login: crate::protocol::RelayLogin,
    },
    RelayBrowserFailed(uuid::Uuid),
    /// The Server found the Login `request` asked for standing, and began none.
    RelayLoginStands {
        request: RelayRequest,
        relay: Box<crate::protocol::Relay>,
    },
    RelayLoginNotBegun {
        request: RelayRequest,
        /// The Relay the login was to be at.
        address: String,
        error: String,
        /// Why the Server's identity key could not be got, where that is why.
        identity_problem: Option<Box<crate::protocol::IdentityKeyProblem>>,
    },
    /// What the Client's own Server answered the act on its identity key the
    /// identity modal asked under `request`: done, or why not, in words the
    /// reader can be shown.
    IdentityActed {
        request: IdentityRequest,
        result: Result<(), String>,
    },
    /// A reply for one local identity setup attempt.
    IdentityAnswer(shaman_client_model::identity_step::IdentityAnswer),
    /// How the login the follower `request` followed ended.
    RelayLoginSettled {
        request: RelayRequest,
        login: crate::protocol::RelayLogin,
    },
    /// The follower `request` stopped before the login it followed ended,
    /// which may go on at the Server all the same.
    RelayLoginLost {
        request: RelayRequest,
        error: String,
    },
    /// How the removal `request` asked for ended: the Server forgot the
    /// Relay, and the removal says whether the Relay itself answered; or why
    /// it could not.
    RelayRemoved {
        request: RelayRequest,
        result: std::result::Result<crate::protocol::RelayRemoval, String>,
    },
    /// The Server answered this Client's claim of the Notice of the Relay at
    /// `address` coming to need a login in `lapse`: `claimed` where it gave
    /// this Client that Notice, which it then raises, and otherwise not,
    /// another Client having been given it, or the lapse having ended.
    RelayLoginNeededNoticeClaimed {
        address: String,
        lapse: uuid::Uuid,
        claimed: bool,
    },
    /// What one of the TUI's asks of this machine's Server's updater came to.
    Update(super::update::UpdateAnswer),
    /// What one of `/wsl`'s asks of the local Windows Server came to.
    Wsl(super::wsl::WslAnswer),
    /// What one of Settings → Integrations' asks of a Forge came to.
    Forge(super::integrations::ForgeAnswer),
    /// What one of the Issues browser's asks came to.
    Issues(super::issues::IssuesAnswer),
    /// What one of the asks of the work on pull requests came to.
    Work(super::pull_requests::WorkAnswer),
    /// How the pull requests one ask named stand.
    PullRequestStatuses(shaman_client_model::pull_request_statuses::PullRequestStatusesAnswer),
    /// The Server answered this Client's claim of the Notice of the offer `id`:
    /// `claimed` where it gave this Client that Notice, which it then raises.
    OfferNoticeClaimed {
        id: uuid::Uuid,
        claimed: bool,
    },
    /// The Server took, or refused for `error`, this Client's reader's answer
    /// to the offer `id`.
    OfferAnswered {
        id: uuid::Uuid,
        error: Option<String>,
    },
    /// The Server took, or refused for `error`, the withdrawal of an offer.
    OfferWithdrawn {
        error: Option<String>,
    },
    /// The Server stored the Serve-through choice `request` asked for, and
    /// the Relay stood as `relay` once it had.
    RelayServeThroughSet {
        request: RelayRequest,
        relay: crate::protocol::Relay,
    },
    RelayServeThroughFailed {
        request: RelayRequest,
        error: String,
    },
    WorkspaceResolved {
        outlook: Outlook,
        surface: WorkspaceResolutionSurface,
        request_id: u64,
        result: std::result::Result<crate::protocol::ResolvedWorkspace, String>,
    },
    /// The Outlook's Server's answer to the Directory Browser's listing
    /// `listing_id`: the directory's children, or why it would not read them.
    DirectoryListed {
        listing_id: DirectoryListingId,
        result: std::result::Result<crate::protocol::DirectoryListing, String>,
    },
    /// What the host clipboard held when a paste read it.
    ClipboardRead {
        paste: PasteId,
        read: ClipboardRead,
    },
    /// A pasted image's upload stored it as this Attachment.
    AttachmentUploaded {
        paste: PasteId,
        descriptor: crate::protocol::AttachmentDescriptor,
    },
    /// A pasted image's upload was refused, or never reached its Server, in
    /// words the reader can be shown.
    AttachmentUploadFailed {
        paste: PasteId,
        reason: String,
    },
    /// The thumbnail the [`ApplicationTransition::FetchAttachment`] naming
    /// `request` asked for, made at `cell_size`.
    AttachmentThumbnail {
        request: ThumbnailRequest,
        attachment_id: AttachmentId,
        cell_size: CellSize,
        thumbnail: Thumbnail,
    },
    /// The fetch or the decode behind a thumbnail failed, so the Attachment's
    /// dimmed line stands in its place for as long as the Session is open.
    AttachmentThumbnailFailed {
        request: ThumbnailRequest,
        attachment_id: AttachmentId,
        cell_size: CellSize,
    },
    /// The decoded still preview for the published HTML visual requested by
    /// [`ApplicationTransition::FetchVisualStill`] under `request`.
    VisualStill {
        request: VisualStillRequest,
        still: VisualStill,
    },
    /// Fetching or decoding a published HTML visual's still preview failed,
    /// leaving its readable error beside the visual's title and description.
    VisualStillFailed {
        request: VisualStillRequest,
        failure: VisualStillFailure,
    },
    /// Saving a standalone HTML visual export on the viewing device finished
    /// (with the saved local path) or failed.
    VisualExportFinished {
        outcome: std::result::Result<std::path::PathBuf, String>,
    },
    /// Which of a check's Attachments their Server no longer stores, or why
    /// it could not be asked.
    AttachmentsChecked {
        check: AttachmentCheckId,
        result: std::result::Result<Vec<AttachmentId>, String>,
    },
    /// What a Session's Provider said fills its context, or why it said
    /// nothing, in answer to [`ApplicationTransition::ReadContextBreakdown`].
    ContextBreakdownRead {
        request_id: uuid::Uuid,
        result: std::result::Result<crate::protocol::ContextBreakdown, ContextBreakdownRefusal>,
    },
    /// The Usage Metrics a Server reported, or why it reported none, in
    /// answer to [`ApplicationTransition::ReadUsageMetrics`].
    UsageMetricsRead {
        request_id: uuid::Uuid,
        result: std::result::Result<crate::protocol::UsageMetricsReport, MetricsReadRefusal>,
    },
    /// The Insights a Server reported, or why it reported none, in answer to
    /// [`ApplicationTransition::ReadInsightsAndWorkspaces`].
    InsightsRead {
        request_id: uuid::Uuid,
        result: std::result::Result<crate::protocol::InsightsReport, MetricsReadRefusal>,
    },
    /// The Client's own Server's answer to Onboarding's re-check `recheck`:
    /// the Model Catalog as every Provider was read anew, or why it was not.
    ProvidersRechecked {
        recheck: uuid::Uuid,
        result: std::result::Result<ModelCatalog, String>,
    },
    /// The Client's own Server's answer to the inventory read `request`.
    ProviderInventoryRead {
        request: ProviderRequest,
        result: std::result::Result<crate::protocol::ProviderInventory, ProviderFailure>,
    },
    /// The Client's own Server's answer to the ACP Registry read `request`.
    AcpRegistryRead {
        request: ProviderRequest,
        result: std::result::Result<crate::protocol::RegistryCatalog, ProviderFailure>,
    },
    /// What the Client's own Server told once it read the ACP Registry afresh
    /// for the update check `request`, or why it could not.
    ProviderUpdatesChecked {
        request: ProviderRequest,
        result: std::result::Result<super::provider_management::UpdatesChecked, ProviderFailure>,
    },
    /// What the Client's own Server made of the act `request` on `provider`.
    ProviderManaged {
        request: ProviderRequest,
        provider: crate::protocol::ProviderId,
        result: std::result::Result<ProviderManaged, ProviderFailure>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommandId {
    Palette(PaletteInput),
    QuestionnaireInsert(String),
    QuestionnaireDelete,
    ClearOrExit,
    SubmitSteer,
    SubmitQueue,
    InsertNewline,
    DeleteBackward,
    DeleteForward,
    MoveCursorLeft,
    MoveCursorRight,
    MoveCursorLineStart,
    MoveCursorLineEnd,
    ExtendSelectionLeft,
    ExtendSelectionRight,
    ExtendSelectionUp,
    ExtendSelectionDown,
    ExtendSelectionLineStart,
    ExtendSelectionLineEnd,
    SelectAll,
    CutSelection,
    HistoryPrevious,
    HistoryNext,
    ScrollTranscriptPageUp,
    ScrollTranscriptPageDown,
    FollowLatest,
    /// One step of the wheel, at the cell the pointer stood on. Where it
    /// stood decides what moves — the Sidebar's list over the Sidebar, the
    /// Transcript anywhere else — so it is resolved against the frame's own
    /// geometry, as a click is, rather than by who has the keys.
    WheelAt {
        position: Position,
        direction: ScrollDirection,
    },
    /// Begins a left-button gesture without acting on the surface beneath it.
    PressAt {
        position: Position,
        modifiers: KeyModifiers,
    },
    ReleaseAt {
        position: Position,
    },
    DragAt {
        position: Position,
    },
    /// A click resolved through the active input mode.
    ClickAt {
        position: Position,
    },
    /// Where the reader asked for a context menu. Only the Sidebar's own rows
    /// offer one; everywhere else the ask puts away whatever menu was up.
    OpenContextMenuAt {
        position: Position,
    },
    BeginLeader,
    OpenQueuedPrompts,
    SelectPreviousQueuedPrompt,
    SelectNextQueuedPrompt,
    PromoteSelectedPrompt,
    CancelSelectedPrompt,
    RequestInterrupt,
    ConfirmInterrupt,
    CloseCommandMode,
    SelectPreviousCompletion,
    SelectNextCompletion,
    DismissCompletion,
    ConfirmSelectedCompletion,
    ActivateCompletion(CompletionMode),
    InsertSessionSearch(String),
    DeleteSessionSearchBackward,
    /// What the reader typed into the Sidebar's search box.
    InsertSidebarText(String),
    DeleteSidebarTextBackward,
    SelectPreviousSession,
    SelectNextSession,
    PagePreviousSessions,
    PageNextSessions,
    ToggleSessionScope,
    SelectSession,
    CloseSessionPicker,
    InsertModelSearch(String),
    DeleteModelSearchBackward,
    SelectPreviousModel,
    SelectNextModel,
    PagePreviousModels,
    PageNextModels,
    SelectModel,
    CloseModelPicker,
    InsertThemeSearch(String),
    DeleteThemeSearchBackward,
    SelectPreviousTheme,
    SelectNextTheme,
    PagePreviousThemes,
    PageNextThemes,
    SelectTheme,
    CloseThemePicker,
    InsertWorkspaceSearch(String),
    DeleteWorkspaceSearchBackward,
    SelectPreviousWorkspace,
    SelectNextWorkspace,
    PagePreviousWorkspaces,
    PageNextWorkspaces,
    SelectWorkspace,
    CloseWorkspacePicker,
    SelectPreviousSubagent,
    SelectNextSubagent,
    OpenSelectedSubagent,
    StopSelectedSubagent,
    CloseSubagentPicker,
    /// Where in the settings panel the reader pointed, which the panel resolves
    /// against the geometry the frame in force drew.
    FocusSettingsPanelAt {
        column: u16,
        screen_row: u16,
    },
    /// Toggles the serving-side connection-sharing choice during `/serve` invite creation.
    ServeToggleNetworkSharing,
    /// Toggles this machine's connection-sharing choice during `/pair` or pair-back review.
    ConnectToggleNetworkSharing,
    /// Toggles reverse pair-back `network:read` during `/pair` review.
    ConnectTogglePairBackNetworkRead,
    /// Toggles reverse pair-back connection sharing during `/pair` review.
    ConnectTogglePairBackNetworkSharing,
    InvokeSemantic(SemanticCommandId),
    /// A semantic command that carries typed text as its own payload rather
    /// than acting on a target already in view state — the Icon Picker's
    /// search insert is the first of these, so it still reaches
    /// `Application::invoke_semantic` like every other semantic command
    /// rather than mutating picker state directly from the keymap.
    InvokeSemanticText(SemanticCommandId, String),
    /// An input command scoped to the Windows-only `/wsl` overlay.
    Wsl(super::wsl::WslInputCommand),
    /// An input command scoped to the settings panel's Integrations tab.
    Integrations(super::integrations::IntegrationsInputCommand),
    /// An input command scoped to the Issues browser.
    Issues(super::issues::IssuesInputCommand),
    /// An input command scoped to the work on pull requests.
    Work(super::pull_requests::WorkInputCommand),
    /// Quiet Windows Onboarding Step 1 escape hatch: marks local onboarding
    /// handled and opens `/wsl`.
    OnboardingSkipToWsl,
    InsertText(String),
    PasteText(String),
    InsertConnectText(String),
    DeleteConnectTextBackward,
    InsertServeInteractiveText(String),
    DeleteServeInteractiveTextBackward,
}

/// What one terminal event came to: whether it changed anything on screen,
/// and the transition the command it made asks for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalEventTaken {
    pub changed: bool,
    pub transition: ApplicationTransition,
}

/// A client-local token naming one Setting mutation the Application asked
/// for, carried back with the Server's answer to it, so a surface awaiting
/// its own edit tells that answer from the answer to any other. It never
/// leaves the Client.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SettingRequest(uuid::Uuid);

impl SettingRequest {
    /// A request no other is.
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }
}

impl Default for SettingRequest {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ApplicationTransition {
    SubmitDecision {
        session: SessionReference,
        id: crate::protocol::ApprovalId,
        decision: crate::protocol::Decision,
    },
    SubmitQuestionnaire {
        session: SessionReference,
        id: crate::protocol::QuestionnaireId,
        submission: crate::protocol::QuestionnaireSubmission,
    },
    Continue,
    Exit,
    SessionEnded,
    DetachSession,
    DeleteSession(SessionReference),
    /// A Session set aside as done for now, or brought back off the shelf.
    /// Which of the two is stated rather than toggled, so a client acting on a
    /// listing that has moved on cannot flip a Session it meant to leave
    /// alone.
    SettleSession {
        session: SessionReference,
        settled: bool,
    },
    /// A user's own choice of a Session's Icon by Icon Catalog name, made
    /// through the Icon Picker. Routed to the Session's own Origin like every
    /// other Session act.
    SetSessionIcon {
        session: SessionReference,
        icon: String,
    },
    /// A Title the user wrote for a Session, routed to its Origin like every
    /// other Session act.
    SetSessionTitle {
        session: SessionReference,
        title: String,
    },
    /// Asks a Session's Origin whether it would derive a Title proposal for
    /// it, on behalf of the rename dialog opening named.
    AskTitleProposalOffer {
        session: SessionReference,
        opening: uuid::Uuid,
    },
    /// Asks a Session's Origin for a Title proposal derived from its Prompts
    /// so far, answered under `request`.
    ProposeSessionTitle {
        session: SessionReference,
        request: uuid::Uuid,
    },
    /// A user's own choice of a Workspace's Icon by Icon Catalog name, made
    /// through the Icon Picker. Routed to the Workspace's own Origin like
    /// every other Workspace act.
    SetWorkspaceIcon {
        origin: Outlook,
        workspace_id: WorkspaceId,
        icon: String,
    },
    /// What a reader wrote as a Workspace's Description in the Workspace
    /// Picker, sent to the Workspace's own Origin like its chosen Icon:
    /// blank text clears it, so Shaman may derive one again. `path` is where
    /// the Workspace is presented, which lets its Server take as its own a
    /// Workspace no Session has been begun in yet.
    SetWorkspaceDescription {
        origin: Outlook,
        workspace_id: WorkspaceId,
        path: PathBuf,
        description: String,
    },
    /// Both removal requests are boxed: each carries a whole Repository and
    /// Checkout, which would otherwise size every transition to them.
    PreviewCheckoutRemoval {
        request_id: CheckoutRemovalId,
        target: Box<crate::protocol::CheckoutRemovalTarget>,
    },
    RemoveCheckout {
        request_id: CheckoutRemovalId,
        request: Box<crate::protocol::RemoveCheckoutRequest>,
    },
    PrepareCheckout {
        attempt_id: uuid::Uuid,
        prompt_id: PromptId,
        request: crate::protocol::PrepareCheckoutRequest,
    },
    CreateSession(CreateSessionRequest),
    AdmitPrompt {
        session: SessionReference,
        request: AdmitPromptRequest,
    },
    PromotePrompt {
        session: SessionReference,
        prompt_id: PromptId,
    },
    CancelPrompt {
        session: SessionReference,
        prompt_id: PromptId,
    },
    /// Stop what a Session is doing — its active Turn and the Subagents it
    /// spawned, or the Subagents alone once the Turn has settled. Naming a
    /// Subagent's own Session stops that one Subagent.
    InterruptSession {
        session: SessionReference,
    },
    /// Ask a Session's Provider to compact its context now, which begins a
    /// Turn of its own holding that Compaction (ADR 0041).
    CompactSession {
        session: SessionReference,
        request: crate::protocol::CompactSessionRequest,
    },
    /// Ask a Session's Server to Move it to another of its directories. The
    /// Move reaches every Client viewing the Session on its own stream; only
    /// a refusal is answered to the Client that asked.
    MoveSession {
        session: SessionReference,
        request: crate::protocol::MoveSessionRequest,
    },
    /// Ask a Session's Provider what fills its context, answering with
    /// [`ApplicationEvent::ContextBreakdownRead`] under the same request.
    ReadContextBreakdown {
        session: SessionReference,
        request_id: uuid::Uuid,
    },
    /// Ask the Server `origin` names for its Usage Metrics, answering with
    /// [`ApplicationEvent::UsageMetricsRead`] under the same request.
    ReadUsageMetrics {
        origin: Outlook,
        request_id: uuid::Uuid,
        query: crate::protocol::UsageMetricsQuery,
    },
    /// Ask the Server `origin` names for its Insights, answering with
    /// [`ApplicationEvent::InsightsRead`] under the same request, and
    /// beside them for its Usage Metrics in one bucket over the same
    /// interval by Workspace, which the Workspaces panel ranks, answering
    /// with [`ApplicationEvent::UsageMetricsRead`] under
    /// `workspaces_request_id`.
    ReadInsightsAndWorkspaces {
        origin: Outlook,
        request_id: uuid::Uuid,
        query: crate::protocol::InsightsQuery,
        workspaces_request_id: uuid::Uuid,
        workspaces: crate::protocol::UsageMetricsQuery,
    },
    SubscribeSession(SessionReference),
    /// Report a root Session as Viewed without changing the main-view route.
    /// Produced when its Turn Settles while it is already open.
    ViewSession(SessionReference),
    /// Report a listed root Session as Viewed while beginning its attach.
    /// Keeping this distinct from `AttachSession` makes Subagent navigation
    /// incapable of accidentally reporting a child as Viewed.
    ViewAndAttachSession(SessionReference),
    AttachSession(SessionReference),
    ListSessions(SessionListRequest),
    /// Ask the Outlook's Server for the Workspaces its Workspace Registry
    /// lists, answering with [`ApplicationEvent::WorkspacesListed`] under the
    /// same request.
    ListWorkspaces(WorkspaceListRequest),
    /// Reconcile the Remote catalog streams the runtime keeps and dispatch any
    /// initial listings whose Origins established that desired set.
    ReconcileCatalogOrigins {
        catalog_origins: HashSet<Outlook>,
        requests: Vec<SessionListRequest>,
    },
    /// Restart one recovering Remote catalog stream immediately and re-ask
    /// the listing whose cached rows remain on show.
    RetryCatalogOrigin(SessionListRequest),
    ListModels(ModelListRequest),
    RefreshSkills(SkillCatalogRequest),
    ConfirmLandingAgentSelection(AgentSelection),
    UpdateAgentSelection {
        session: SessionReference,
        request: UpdateAgentSelectionRequest,
    },
    UpdateApprovalPosture {
        session: SessionReference,
        request: crate::protocol::UpdateApprovalPostureRequest,
    },
    /// One Setting's typed edit, on its way to the server that owns the file
    /// under `request`, which the answer to it comes back with.
    MutateSetting {
        mutation: SettingMutation,
        request: SettingRequest,
    },
    /// Ask the Client's own Server to mark itself onboarded, as finishing or
    /// leaving Onboarding does. Every attached Client hears that it is.
    MarkOnboarded,
    /// Ask the Client's own Server to re-read every Provider's Availability
    /// for Onboarding, answering with [`ApplicationEvent::ProvidersRechecked`]
    /// under the same `recheck`. The flow's own request rather than one of
    /// the Model picker's listings, so it supersedes none of them whichever
    /// Outlook is on screen.
    RecheckProviders {
        recheck: uuid::Uuid,
    },
    /// Ask the Client's own Server for every Provider it hosts, answering
    /// with [`ApplicationEvent::ProviderInventoryRead`] under the same
    /// request.
    ReadProviderInventory(ProviderRequest),
    /// Ask the Client's own Server for the ACP Registry, read afresh where
    /// `refresh` asks, answering with [`ApplicationEvent::AcpRegistryRead`].
    ReadAcpRegistry {
        request: ProviderRequest,
        refresh: bool,
    },
    /// Ask the Client's own Server to read the ACP Registry afresh, which is
    /// how it learns which installs have updates, and then for every
    /// Provider it hosts, answering with
    /// [`ApplicationEvent::ProviderUpdatesChecked`].
    CheckProviderUpdates(ProviderRequest),
    /// Ask the Client's own Server to act on one Provider, answering with
    /// [`ApplicationEvent::ProviderManaged`] under the same request.
    ManageProvider {
        request: ProviderRequest,
        provider: crate::protocol::ProviderId,
        ask: ProviderAsk,
    },
    /// Confirmed activation from settings or the pair-back option.
    ActivateServing,
    /// Prepare an Invite for `/serve`: the Server turns Serving on where it was
    /// off, or asks for it again where it could not start, and says which of
    /// this machine's addresses an Invite may offer.
    BeginServing {
        review: Box<shaman_protocol::ServingReview>,
        request: ServeRequest,
    },
    /// Issue a fresh Invite offering exactly the ways the reader chose, and
    /// answer with [`ApplicationEvent::InviteIssued`] or
    /// [`ApplicationEvent::InviteIssuanceFailed`], either naming `request`.
    IssueInvite {
        request: ServeRequest,
        issuance: crate::protocol::IssueInviteRequest,
    },
    CopyToClipboard(super::ClipboardContent),
    /// Read the host clipboard for a paste, off the UI thread, and answer
    /// with [`ApplicationEvent::ClipboardRead`].
    ReadClipboard(PasteId),
    /// Upload a pasted image's PNG bytes to `origin` — through this Client's
    /// own Server, which carries them on to a Remote — and answer with
    /// [`ApplicationEvent::AttachmentUploaded`] or
    /// [`ApplicationEvent::AttachmentUploadFailed`].
    UploadAttachment {
        paste: PasteId,
        origin: Outlook,
        png: Vec<u8>,
    },
    /// Fetch an Attachment's bytes from `origin` and make its thumbnail at
    /// `cell_size` for `protocol`, off the UI thread, answering with
    /// [`ApplicationEvent::AttachmentThumbnail`] or
    /// [`ApplicationEvent::AttachmentThumbnailFailed`], either naming
    /// `request`.
    FetchAttachment {
        request: ThumbnailRequest,
        origin: Outlook,
        attachment_id: AttachmentId,
        cell_size: CellSize,
        protocol: GraphicsProtocol,
    },
    /// Fetch a published HTML visual's still preview PNG from `session`'s
    /// owning Server, decode it off the UI thread, and answer with
    /// [`ApplicationEvent::VisualStill`] or
    /// [`ApplicationEvent::VisualStillFailed`], naming `request`.
    FetchVisualStill {
        request: VisualStillRequest,
        session: SessionReference,
        visual_id: crate::protocol::VisualId,
    },
    /// Fetch a standalone offline HTML export for a published visual from
    /// `session`'s owning Server so the TUI can save it on the viewing device.
    ExportVisual {
        request: VisualExportRequest,
        session: SessionReference,
        visual_id: crate::protocol::VisualId,
    },
    /// Ask `origin` whether it still stores each of `attachments`, which a
    /// Prompt recalled from composer history binds, without fetching their
    /// bytes, and answer with [`ApplicationEvent::AttachmentsChecked`].
    CheckAttachments {
        check: AttachmentCheckId,
        origin: Outlook,
        attachments: Vec<AttachmentId>,
    },
    OpenHyperlink(String),
    OpenRelayBrowser {
        target: String,
        attempt: uuid::Uuid,
    },
    Peers(PeerAsk<ServeRequest>),
    /// Explicitly runs a bounded connectivity check for one Remote in
    /// `/connect` (replaces automatic diagnostic polling on open, ADR-0124).
    CheckRemoteConnectivity(String, u64),
    /// Answers the offer to pair back `id` as its reader did.
    AnswerOffer {
        id: uuid::Uuid,
        answer: crate::protocol::AnswerOfferRequest,
    },
    /// Withdraws the offer to pair back `id`.
    WithdrawOffer(uuid::Uuid),
    /// Ask the Client's own Server for its Relays, whichever way the Outlook
    /// is turned.
    ListRelays(RelayRequest),
    /// Add the Relay at the address the reader typed to the Client's own
    /// Server.
    AddRelay {
        request: RelayRequest,
        address: String,
    },
    /// Have the Client's own Server log in at the Relay at `address`, which it
    /// decides: `afresh` asks for a login where one stands, for a reader who
    /// would stand under another Account.
    BeginRelayLogin {
        request: RelayRequest,
        address: String,
        afresh: bool,
    },
    /// Follow the latest login at each of these Relays until it ends, in
    /// place of whatever followed an earlier one there, and answer each with
    /// [`ApplicationEvent::RelayLoginSettled`] or
    /// [`ApplicationEvent::RelayLoginLost`].
    FollowRelayLogins(Vec<RelayLoginFollow>),
    /// Asks the Client's own Server for `act` on its identity key, confirmed
    /// in the identity modal, and answers with
    /// [`ApplicationEvent::IdentityActed`] under `request`.
    ActOnIdentity {
        review: Option<[u8; 32]>,
        request: IdentityRequest,
        act: IdentityAct,
    },
    /// Has the Client's own Server keep the Notice of its software-backed
    /// identity key of `fingerprint`, which hardware could keep instead,
    /// dismissed for good: across its restarts and for every Client. Nothing
    /// is answered: the Server pushes how the key stands as it keeps it.
    DismissIdentitySoftwareNotice {
        fingerprint: String,
    },
    /// Has the Client's own Server persist dismissal of a voluntary post-quantum
    /// upgrade notice keyed by `(fingerprint, best_available)` across restarts.
    DismissIdentityUpgradeNotice(crate::protocol::IdentityNoticeDismissal),
    /// Probe only for an explicit action.
    BeginFirstUseIdentity,
    TurnOffServingForIdentity,
    /// Asks the Server/custody layer to prepare and install the chosen first-use
    /// identity target (`hardware`, `hybrid`, or confirmed `software`).
    PrepareFirstUseIdentity(FirstUseTarget),
    /// Re-runs the capability probe from the inline first-use identity step (`r`).
    RetryFirstUseIdentityProbe,
    /// Remove the Relay at `address`, which the reader confirmed by pressing
    /// the removal key a second time.
    RemoveRelay {
        review: crate::protocol::RelayReview,
        request: RelayRequest,
        address: String,
    },
    /// Choose whether the Client's own Server Serves through the Relay at
    /// `address`, and answer with [`ApplicationEvent::RelayServeThroughSet`]
    /// or [`ApplicationEvent::RelayServeThroughFailed`].
    SetRelayServeThrough {
        review: shaman_protocol::RelayLoginReview,
        request: RelayRequest,
        address: String,
        serve_through: bool,
    },
    BeginConnecting,
    /// Ask the local Server for paired Remotes, as [`Self::BeginConnecting`]
    /// does, and look for machines as [`Self::FindMachines`] does.
    BeginPairing(ConnectRequest),
    /// Ask the local Server which Relays it holds, answering with
    /// [`ApplicationEvent::Discovery`], and ask each which machines are
    /// logged in there, each answering by itself with
    /// [`ApplicationEvent::Discovery`], all naming the request.
    FindMachines(ConnectRequest),
    /// Ask the local Server for paired Remotes without opening or refreshing
    /// the Connect overlay.
    ListEverywhereRemotes(EverywhereListRequest),
    /// Explicitly open ONE interactive pairing attempt on `D` and stream state
    /// updates back to `/serve`.
    OpenInteractiveDesktop(crate::protocol::interactive_pairing::OpenInteractiveDesktopRequest),
    /// Submit the user-typed `L -> D` code on `D`.
    SubmitInteractiveDesktopCode(
        crate::protocol::interactive_pairing::SubmitInteractiveCodeRequest,
    ),
    /// Explicitly cancel `D`'s active interactive pairing attempt (serialized
    /// against release) and drop the owning stream.
    CancelInteractiveDesktop {
        owner_id: uuid::Uuid,
    },
    /// Start ONE locked interactive pairing exchange on `L` and stream state
    /// updates back to `/pair`.
    StartInteractiveLaptop(crate::protocol::interactive_pairing::StartInteractiveLaptopRequest),
    /// Submit the user-typed `D -> L` code on `L`.
    SubmitInteractiveLaptopCode(crate::protocol::interactive_pairing::SubmitInteractiveCodeRequest),
    /// Explicitly cancel `L`'s active interactive pairing exchange and drop the
    /// owning stream.
    CancelInteractiveLaptop {
        owner_id: uuid::Uuid,
    },
    /// Inspect a pasted Invite, and answer with
    /// [`ApplicationEvent::InvitePreviewed`] or
    /// [`ApplicationEvent::InvitePreviewFailed`], either naming `request`.
    PreviewInvite {
        request: ConnectRequest,
        invite: crate::protocol::InviteText,
    },
    /// Run authenticated `Prepare` before commit without spending the invite
    /// or modifying permissions (#1274, #1292).
    PrepareInvite {
        request: ConnectRequest,
        prepare: crate::protocol::PrepareInviteRequest,
    },
    /// Redeem an Invite as the reader configured it, and answer with
    /// [`ApplicationEvent::RemoteRedeemed`] or
    /// [`ApplicationEvent::InviteRedemptionFailed`], either naming
    /// `request`.
    RedeemInvite {
        request: ConnectRequest,
        redemption: crate::protocol::RedeemInviteRequest,
    },
    /// Turn to one Server and name the Remote catalog streams the runtime
    /// should keep open after the turn. Keeping the desired set in the
    /// transition lets headless clients observe the same ownership decision
    /// without establishing a network connection.
    TurnOutlook {
        outlook: Outlook,
        catalog_origins: HashSet<Outlook>,
    },
    /// Turn to one Server and land in a Workspace of its already chosen:
    /// [`Self::TurnOutlook`] with the resolution [`Self::DetachSessionAndResolveWorkspace`]
    /// asks for in place of where the Outlook last stood there.
    TurnOutlookAndResolveWorkspace {
        outlook: Outlook,
        catalog_origins: HashSet<Outlook>,
        request_id: u64,
        request: ResolveWorkspaceRequest,
    },
    /// Turn to a foreign listed Session's Origin, report it Viewed, and attach
    /// it, while retaining the independent scopes of the listing surfaces.
    TurnOutlookAndViewAndAttach {
        session: SessionReference,
        catalog_origins: HashSet<Outlook>,
    },
    /// Re-establish the live retrying subscription of an already-hydrated open
    /// Session under its Remote's new name, while reconciling Remote catalog
    /// streams.
    FollowRenamedSession {
        session: SessionReference,
        catalog_origins: HashSet<Outlook>,
    },
    CancelWorkspaceResolution(WorkspaceResolutionSurface),
    ResolveWorkspace {
        outlook: Outlook,
        surface: WorkspaceResolutionSurface,
        request_id: u64,
        request: ResolveWorkspaceRequest,
    },
    /// Let go of whatever Session the client was on or on its way to, as
    /// [`Self::DetachSession`] does, for the Landing a Workspace chosen in the
    /// Workspace Picker has opened, and ask `outlook`'s Server to resolve that
    /// Workspace, answering as the [`WorkspaceResolutionSurface::WorkspacePicker`]
    /// resolution `request_id`.
    DetachSessionAndResolveWorkspace {
        outlook: Outlook,
        request_id: u64,
        request: ResolveWorkspaceRequest,
    },
    /// Ask `outlook`'s Server for its Sidekick Workspace, which it makes the
    /// first time it is asked, and answer with it as the
    /// [`WorkspaceResolutionSurface::Sidekick`] resolution `request_id`.
    ResolveSidekickWorkspace {
        outlook: Outlook,
        request_id: u64,
    },
    /// Ask `outlook`'s Server for the children of the directory `request`
    /// names, for the Directory Browser, answering as its listing
    /// `listing_id`.
    ListDirectory {
        outlook: Outlook,
        listing_id: DirectoryListingId,
        request: crate::protocol::ListDirectoryRequest,
    },
}

impl ApplicationTransition {
    /// One Setting's typed edit, under a request of its own.
    fn mutate_setting(mutation: SettingMutation) -> Self {
        Self::MutateSetting {
            mutation,
            request: SettingRequest::new(),
        }
    }
}

impl Application {
    /// The live readings behind the terminal, independent of its private overlays.
    pub fn client_model(&self) -> &ClientModel {
        &self.state.model
    }

    pub fn verification_request(
        &mut self,
        prepare: crate::protocol::PrepareInviteRequest,
    ) -> Option<shaman_client_model::invite::Verify> {
        let (_, preview) = self.state.connect_overlay.preparing()?;
        Some(self.state.model.verify_request(
            prepare,
            preview.fingerprint.clone(),
            preview.hostname.clone(),
        ))
    }
    pub fn take_invite_resume(&mut self) -> Option<ApplicationTransition> {
        let draft = self.state.connect_overlay.details()?;
        if !self.state.model.take_invite_resume(draft.name, draft.ways) {
            return None;
        }
        let (request, prepare) = self.state.connect_overlay.retry_prepare()?;
        Some(ApplicationTransition::PrepareInvite { request, prepare })
    }
    pub fn take_relay_request(&mut self) -> Option<shaman_client_model::relays::Request> {
        self.state.model.take_relay_request()
    }
    pub fn receive_relay_answer(
        &mut self,
        answer: shaman_client_model::relays::Answer,
    ) -> Option<(u64, shaman_client_model::relays::Outcome)> {
        let result = self.state.model.take_relay_answer(answer);
        if let Some(problem) = self.state.model.take_invite_login_problem() {
            self.state
                .open_identity_problem(Some(problem), IdentityUse::PrepareInvite);
        }
        result
    }
    pub fn finish_remote_edit(&mut self, answer: shaman_client_model::remote_edit::Answer) {
        if let Some(error) = self.state.model.remote_editor().finish(answer) {
            self.state.model.say(error);
        }
    }
    pub fn take_remote_edit(&mut self) -> Option<crate::protocol::RemoteEdit> {
        self.state.model.remote_editor().take()
    }

    pub fn new(workspace: impl AsRef<Path>, terminal_facts: TerminalFacts) -> Self {
        Self::from_state(TuiState::new(workspace), terminal_facts)
    }

    fn from_state(mut state: TuiState, terminal_facts: TerminalFacts) -> Self {
        state.hyperlinks = terminal_facts.hyperlinks;
        let mut application = Self {
            state,
            slots: RenderSlots::builtins(),
            terminal_facts,
            theme: Theme::system(),
            config_root: None,
            theme_catalog: ThemeCatalog::default(),
        };
        application.resolve_theme();
        application.hold_attachment_previews();
        application
    }

    /// Points this Client at its machine's Config root and reads user Themes
    /// before its first frame. The same root remains in force across Outlook
    /// changes because appearance belongs to the Client, not the Server being
    /// viewed.
    pub fn with_config_root(mut self, config_root: impl AsRef<Path>) -> Self {
        self.config_root = Some(config_root.as_ref().to_path_buf());
        self.refresh_user_themes();
        self.resolve_theme();
        self
    }

    /// Overrides the value-based platform used to gate Windows-only surfaces
    /// (`/wsl`, `/pair` WSL shortcut, Windows Onboarding Step 1 escape hatch)
    /// for cross-platform tests.
    pub fn with_platform(mut self, platform: shaman_client_model::chord::Platform) -> Self {
        self.set_platform(platform);
        self
    }

    /// Updates the value-based platform for cross-platform tests.
    pub fn set_platform(&mut self, platform: shaman_client_model::chord::Platform) {
        self.state.platform = platform;
        if platform != shaman_client_model::chord::Platform::Windows {
            self.state.close_wsl();
        }
        self.state.sync_composer_completion();
    }

    fn refresh_user_themes(&mut self) {
        let (catalog, diagnostics) = ThemeCatalog::scan(self.config_root.as_deref());
        for diagnostic in &diagnostics {
            tracing::warn!(
                path = %diagnostic.file.display(),
                reason = %diagnostic.message,
                "ignored user theme"
            );
        }
        self.theme_catalog = catalog;
        self.state
            .application_notice
            .receive_theme_diagnostics(diagnostics, self.state.model.settings_diagnostics());
    }

    /// Re-resolves presentation from a fresh reading of the attached
    /// terminal. Startup supplies the first reading; live re-detection may
    /// replace it through the same boundary later.
    pub fn set_terminal_facts(&mut self, terminal_facts: TerminalFacts) {
        if self.terminal_facts == terminal_facts {
            return;
        }
        self.terminal_facts = terminal_facts;
        self.state.hyperlinks = terminal_facts.hyperlinks;
        self.resolve_theme();
        self.hold_attachment_previews();
    }

    fn resolve_theme(&mut self) {
        let name = self
            .state
            .theme_picker
            .preview()
            .unwrap_or(&self.state.model.settings().appearance.theme)
            .to_owned();
        self.resolve_theme_name(&name);
    }

    fn resolve_theme_name(&mut self, name: &str) {
        match self.theme_catalog.resolve(
            name,
            self.state.model.settings().appearance.mode,
            &self.terminal_facts,
        ) {
            Ok(theme) => self.theme = theme,
            Err(_) => {
                self.theme = Theme::system();
                self.state.application_notice.receive_theme_fallback(name);
            }
        }
    }

    pub(super) fn first_frame_ready(&self) -> bool {
        self.state.model.settings_received()
    }

    pub(super) fn pending_workspace_resolution(
        &self,
        surface: WorkspaceResolutionSurface,
    ) -> Option<u64> {
        self.state
            .pending_workspace_resolutions
            .get(&surface)
            .copied()
    }

    /// Injects the clock used by presentation latency. Production uses the
    /// monotonic system clock; tests can advance a deterministic clock without
    /// waiting out the configured delay.
    pub fn with_presentation_clock(
        mut self,
        clock: impl Fn() -> Instant + Send + Sync + 'static,
    ) -> Self {
        self.state.presentation_clock = PresentationClock(Arc::new(clock));
        // The caret began its blink on the clock this one replaces.
        self.state.caret = super::caret::Caret::new(self.state.presentation_clock.now());
        self
    }

    /// Complete a clipboard write for this invite only.
    pub fn invite_copied(&mut self, serial: u64, ok: bool) {
        self.state.model.invite_copied(serial, ok)
    }

    /// Injects the wall clock the Aside's elapsed times are read against.
    /// Production reads the system clock, as the Server stamps its Sessions;
    /// tests move a deterministic one to see a time advance.
    pub fn with_session_clock(
        mut self,
        clock: impl Fn() -> crate::protocol::SessionTimestamp + Send + Sync + 'static,
    ) -> Self {
        self.state.session_clock = SessionClock(Arc::new(clock));
        self
    }

    /// Injects the time zone the Usage Metrics calendar is cut in.
    /// Production reads the host's zone each time; tests name one, so a
    /// local day is the same wherever they run.
    pub fn with_time_zone(mut self, zone: jiff::tz::TimeZone) -> Self {
        self.state.local_zone = LocalZone(Arc::new(move || zone.clone()));
        self
    }

    /// Injects how long after one left press a second one continues the click
    /// count. Production uses the fixed interval; tests shorten it or advance
    /// the presentation clock instead of waiting.
    pub fn with_click_interval(mut self, interval: Duration) -> Self {
        self.state.click_interval = interval;
        self
    }

    /// Injects how long a self-presented Intervention panel ignores keys.
    /// Production uses the fixed delay; tests shorten it or advance the
    /// presentation clock instead of waiting.
    pub fn with_intervention_arming_delay(mut self, delay: Duration) -> Self {
        self.state.intervention_arming_delay = delay;
        self
    }

    /// Enables or disables Phase 1 direct ways in `/serve` (defaults to
    /// `true` after the #1177 cutover).
    pub fn set_staged_serve_direct_ways(&mut self, enabled: bool) {
        self.state.serve_overlay.set_staged_direct_ways(enabled);
    }

    /// Adds a validated invite-only hostname (`HOST` or `HOST:PORT`) to the
    /// active staged `/serve` draft.
    pub fn add_staged_serve_hostname(&mut self, raw: &str) -> std::result::Result<(), String> {
        self.state
            .model
            .invite_extras_mut()?
            .save_as(None, raw, DirectExtraKind::Hostname)
    }

    /// Adds a validated manual IP endpoint (`IP:PORT` or `[IPV6]:PORT`) to the
    /// active staged `/serve` draft.
    pub fn add_staged_serve_manual_ip(&mut self, raw: &str) -> std::result::Result<(), String> {
        self.state
            .model
            .invite_extras_mut()?
            .save_as(None, raw, DirectExtraKind::ManualIp)
    }

    /// Returns the active [`shaman_client_model::connectivity::StagedInviteDraft`]
    /// while `/serve` is choosing ways.
    pub fn staged_serve_draft(
        &self,
    ) -> Option<shaman_client_model::connectivity::StagedInviteDraft> {
        self.state
            .serve_overlay
            .staged_draft(self.state.serve_ways())
    }

    /// The one-shot delay remaining before an optimistic Session shell should
    /// reveal `Loading`. A reached but unobserved threshold returns zero; `None`
    /// means the run loop has observed it or the opening was cancelled.
    pub fn opening_loading_wakeup(&self) -> Option<Duration> {
        self.opening_loading_deadline()
            .map(|deadline| deadline.saturating_duration_since(self.state.presentation_clock.now()))
    }

    /// How long until the line above the open Session's composer next
    /// changes of its own accord, on the Session clock: when the countdown to
    /// its Prompt Cache's lapse comes to stand, each second it counts, and the
    /// lapse itself, none of which anything its Server sends will draw. None
    /// once nothing will change until the Server says so — before any
    /// Prompt Cache, while Working, once cold — for a Subagent's view, which
    /// has no composer to speak above, and wherever the last frame did not
    /// lay the line out, so a line nobody can see wakes nothing.
    pub fn composer_top_wakeup(&self) -> Option<Duration> {
        self.composer_top_due().map(|(_, wait)| wait)
    }

    /// The next moment anything a frame drew changes of its own accord, and
    /// how long until then: the line above the composer, or a countdown on
    /// Settings → Integrations or in the Issues browser, whichever comes
    /// first.
    pub(super) fn presentation_change_due(
        &self,
    ) -> Option<(crate::protocol::SessionTimestamp, Duration)> {
        self.composer_top_due()
            .into_iter()
            .chain(super::integrations::countdown_due(&self.state))
            .chain(super::issues::countdown_due(&self.state))
            .chain(super::pull_requests::work_due(&self.state))
            .min_by_key(|(moment, _)| *moment)
    }

    /// Whether `moment` has come on the Session clock.
    pub(super) fn has_passed_on_session_clock(
        &self,
        moment: crate::protocol::SessionTimestamp,
    ) -> bool {
        moment <= self.state.session_now()
    }

    /// The moment the line above the open Session's composer next changes,
    /// and how long until then, as [`Self::composer_top_wakeup`] reads them.
    pub(super) fn composer_top_due(&self) -> Option<(crate::protocol::SessionTimestamp, Duration)> {
        let now = self.state.session_now();
        let snapshot = self.state.model.open().projection()?.snapshot();
        if self.state.composer_top_drawn.get() != Some(snapshot.session.id) {
            return None;
        }
        let changes_at = super::composer_top::ComposerTop::of(snapshot, now).changes_at?;
        let ahead = changes_at.0.checked_sub(now.0).filter(|ahead| *ahead > 0)?;
        Some((changes_at, Duration::from_millis(ahead)))
    }

    pub(super) fn opening_loading_deadline(&self) -> Option<Instant> {
        self.state.model.open().loading_deadline()
    }

    pub(super) fn current_creation_attempt(
        &self,
    ) -> Option<shaman_client_model::submission::CreationAttempt> {
        self.state.model.current_creation_attempt()
    }

    pub(super) fn handle_session_creation_failed(
        &mut self,
        attempt: shaman_client_model::submission::CreationAttempt,
        prompt_id: PromptId,
        code: Option<SessionErrorCode>,
        error: String,
    ) -> Result<ApplicationTransition> {
        self.state.remember_agent_selection_presentation();
        let applied = self
            .state
            .apply_letting_go(ClientEvent::SessionCreationFailed {
                attempt,
                prompt_id,
                code,
                error,
            });
        if applied.answered {
            self.state.note_claim_refused();
        }
        self.state.hand_on_relay_outcome();
        Ok(application_transition(applied.transition))
    }

    pub fn identity_attempt(&self) -> Option<uuid::Uuid> {
        self.state.model.identity_step.id()
    }

    pub fn handle_event(&mut self, event: ApplicationEvent) -> Result<ApplicationTransition> {
        if let ApplicationEvent::Managed(ManagedEvent::IdentityStanding(next)) = &event
            && let Some(old) = self.state.model.identity_standing()
        {
            if old.record != next.record || old.review != next.review {
                self.state.identity_modal.invalidate();
            }
            if self.state.model.identity_changed(next) {
                self.state.serve_overlay.invalidate_identity();
                self.state
                    .connect_overlay
                    .close(&mut self.state.model.discovery);
                self.state.receive_offers(Default::default());
                self.state.relay_overlay.invalidate_identity();
            }
        }
        let winner =
            if let ApplicationEvent::Managed(ManagedEvent::IdentityStanding(standing)) = &event {
                standing
                    .record
                    .as_ref()
                    .and_then(shaman_client_model::identity_step::saved_notice)
            } else {
                None
            };
        let carries_settings = matches!(
            &event,
            ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(_))
        );
        let mutation_failed = matches!(&event, ApplicationEvent::SettingMutationFailed { .. });
        let theme_name = self.state.model.settings().appearance.theme.clone();
        self.state.remember_agent_selection_presentation();
        let mentioning = self.state.composer_completion.completing_model();
        let transition = self.handle_event_inner(event)?;
        if mentioning != self.state.composer_completion.completing_model()
            && !self.state.model.remotes().listed().is_empty()
        {
            self.state
                .provider_asks
                .push(ApplicationTransition::ReconcileCatalogOrigins {
                    catalog_origins: self.state.catalog_origins(),
                    requests: Vec::new(),
                });
        }
        self.state.hand_on_relay_outcome();
        if let (Some(session), Some(projection)) = (
            self.state.model.open().reference(),
            self.state.model.open().projection(),
        ) {
            self.state
                .questionnaires
                .reconcile(session, projection.snapshot());
        }
        if carries_settings || mutation_failed {
            self.state.theme_picker.settle_preview();
        }
        if carries_settings
            || mutation_failed
            || self.state.model.settings().appearance.theme != theme_name
        {
            self.resolve_theme();
        }
        self.state.remember_agent_selection_presentation();
        self.follow_access();
        self.present_intervention();
        self.hold_attachment_previews();
        self.state.mark_logins_needed();
        if let Some(notice) = winner
            && self.state.model.identity_step.is_open()
        {
            let action = self.state.model.identity_step.ready(notice);
            return Ok(self.take_identity_step_action(action));
        }
        Ok(transition)
    }

    /// Keeps the thumbnails held to the open Session's, presented as the
    /// Setting and the terminal allow, and to the Attachments it and the
    /// draft in view still bind. Read from state after every event rather
    /// than at each place a Session opens or a draft changes, so no route
    /// into another Session can keep the last one's thumbnails and no image
    /// deleted from a draft keeps its own.
    fn hold_attachment_previews(&mut self) {
        let scope = self
            .state
            .model
            .open()
            .route()
            .cloned()
            .or_else(|| self.state.provisional_reference())
            .map_or_else(
                || PreviewScope::Landing(self.state.model.outlook().clone()),
                PreviewScope::Session,
            );
        let mode = PreviewMode::of(
            self.state.settings().transcript.image_previews,
            self.terminal_facts.graphics,
            self.terminal_facts.cell_size,
        );
        self.state.attachment_previews.hold_for(scope.clone(), mode);
        self.state.visual_previews.hold_for(scope, mode);
        self.state
            .visual_exports
            .cancel_not_in(self.state.model.open().reference());
        if self.state.attachment_previews.holds_any() {
            let bound = self.state.bound_attachments();
            self.state.attachment_previews.retain_bound(&bound);
        }
    }

    /// The next thumbnail the last frame drew a strip for and none is held or
    /// coming for, as the fetch that makes it; `Continue` once there is none.
    /// A caller that draws frames drains this after each one.
    pub fn take_attachment_fetch(&mut self) -> ApplicationTransition {
        let Some((request, attachment_id, cell_size, protocol)) =
            self.state.attachment_previews.take_fetch()
        else {
            return ApplicationTransition::Continue;
        };
        let origin = self.state.model.open().route().map_or_else(
            || self.state.model.outlook().clone(),
            |route| route.origin.clone(),
        );
        ApplicationTransition::FetchAttachment {
            request,
            origin,
            attachment_id,
            cell_size,
            protocol,
        }
    }

    /// The next published HTML visual still the last frame showed in view and
    /// none is held or coming for; `Continue` once there is none.
    pub fn take_visual_still_fetch(&mut self) -> ApplicationTransition {
        let Some((request, session, visual_id)) = self.state.visual_previews.take_fetch() else {
            return ApplicationTransition::Continue;
        };
        ApplicationTransition::FetchVisualStill {
            request,
            session,
            visual_id,
        }
    }

    /// Whether the thumbnail fetch `request` names is still waited on, which
    /// stops being so once its answer lands or the thumbnails it would join
    /// are dropped. A caller running fetches aborts those no longer waited on.
    pub fn awaits_thumbnail(&self, request: ThumbnailRequest) -> bool {
        self.state.attachment_previews.awaits(request)
    }

    /// Every thumbnail fetch whose answer is still awaited.
    pub(super) fn awaited_thumbnails(&self) -> std::collections::HashSet<ThumbnailRequest> {
        self.state.attachment_previews.awaited()
    }

    /// Whether the visual still fetch `request` names is still waited on.
    pub fn awaits_visual_still(&self, request: VisualStillRequest) -> bool {
        self.state.visual_previews.awaits(request)
    }

    /// Every visual still fetch whose answer is still awaited.
    pub(super) fn awaited_visual_stills(&self) -> std::collections::HashSet<VisualStillRequest> {
        self.state.visual_previews.awaited()
    }

    /// Every standalone HTML visual export fetch whose answer is still awaited.
    pub(super) fn awaited_visual_exports(&self) -> std::collections::HashSet<VisualExportRequest> {
        self.state.visual_exports.awaited()
    }

    /// Claims the local viewing-device destination for an awaited visual export
    /// fetch, returning `None` if it was cancelled or the Session changed.
    pub(super) fn take_pending_visual_export(
        &mut self,
        request: VisualExportRequest,
    ) -> Option<std::path::PathBuf> {
        let pending = self.state.visual_exports.take(request)?;
        if self.state.model.open().reference() != Some(&pending.session) {
            return None;
        }
        Some(pending.destination)
    }

    /// Runs `/export-visual` (`/export`) against the open Session's published
    /// visuals, dispatching a standalone HTML fetch from the Session's owning
    /// Server and saving on the viewing device.
    fn run_visual_export_command(&mut self, subject: SemanticSubject) -> ApplicationTransition {
        let Some(session) = self.state.model.open().reference().cloned() else {
            self.state
                .model
                .say("Open a session to export a visual.".to_owned());
            return ApplicationTransition::Continue;
        };
        let Some(snapshot) = self.state.model.open().snapshot() else {
            self.state
                .model
                .say("Wait for the session to finish loading before exporting.".to_owned());
            return ApplicationTransition::Continue;
        };
        let base_dir = match self.state.visual_exports.base_dir() {
            Ok(dir) => dir,
            Err(err) => {
                self.state.model.say(err);
                return ApplicationTransition::Continue;
            }
        };
        let raw_args = match &subject {
            SemanticSubject::Text(text) => Some(text.as_str()),
            _ => None,
        };
        match plan_visual_export_command(snapshot, session, raw_args, &base_dir) {
            ExportVisualPlan::Export {
                session,
                visual_id,
                title,
                destination,
            } => {
                let request = self.state.visual_exports.begin(
                    session.clone(),
                    visual_id.clone(),
                    title.clone(),
                    destination.clone(),
                );
                self.state.model.say(format!(
                    "Exporting \"{title}\" to {}…",
                    destination.display()
                ));
                ApplicationTransition::ExportVisual {
                    request,
                    session,
                    visual_id,
                }
            }
            ExportVisualPlan::List(summary) => {
                self.state.model.say(summary);
                ApplicationTransition::Continue
            }
            ExportVisualPlan::Cancel => {
                let cancelled = self.state.visual_exports.cancel_all();
                if cancelled > 0 {
                    self.state.model.say("Cancelled visual export.".to_owned());
                } else {
                    self.state
                        .model
                        .say("No visual export is in progress.".to_owned());
                }
                ApplicationTransition::Continue
            }
            ExportVisualPlan::Refused(reason) => {
                self.state.model.say(reason);
                ApplicationTransition::Continue
            }
        }
    }

    /// Target terminal geometry and graphics protocol for pre-encoding the
    /// visual still fetched under `request` off the UI thread.
    pub(super) fn visual_still_decode_target(
        &self,
        request: VisualStillRequest,
    ) -> Option<VisualDecodeTarget> {
        self.state.visual_previews.decode_target(request)
    }

    /// Follows what the event just taken moved of what the Remotes allow, in
    /// what the TUI holds of its own: the keys go to the composer or to the
    /// line of commands in its place, what stands open and is allowed no longer
    /// says so, and what was not asked for while it was not allowed is asked
    /// for now.
    fn follow_access(&mut self) {
        let moved = std::mem::take(&mut self.state.access_moved);
        if moved.remotes.contains(self.state.model.open_origin()) {
            if !self.state.takes_commands_only() {
                let commands = self.state.model.draft_in_view().commands();
                self.state.composers_mut().clear(commands);
            }
            self.state.close_composer_mode();
            self.state.sync_composer_completion();
        }
        let outlook = self.state.model.outlook().clone();
        if !moved.remotes.contains(&outlook) {
            return;
        }
        // Refused there where they may not be read.
        if self.state.metrics_view.is_open() {
            let read = self.read_metrics_tab();
            self.state.asked_again.push(read);
        }
        if let Some(why) = self.state.model.why_browsing_not_allowed(&outlook) {
            if self.state.browser_choice_lands() && self.state.model.directory_browser().is_open() {
                self.state.model.directory_browser_mut().refuse(why);
            }
        } else if self.state.outlook_unresolved {
            let surface = WorkspaceResolutionSurface::Outlook;
            let request_id = self.state.begin_workspace_resolution(surface);
            let request = self.current_workspace_request();
            self.state
                .asked_again
                .push(ApplicationTransition::ResolveWorkspace {
                    outlook,
                    surface,
                    request_id,
                    request,
                });
        }
    }

    /// Says in the open Usage Metrics view that `origin` does not let this
    /// side read its figures, where it does not, answering whether it did.
    fn refuse_metrics(&mut self, origin: &Outlook) -> bool {
        let Some(why) = self.state.model.why_metrics_not_allowed(origin) else {
            return false;
        };
        self.state
            .metrics_view
            .refuse_showing(origin.clone(), MetricsReadRefusal::Refused(why));
        true
    }

    /// Presents the open Session's oldest Intervention when nothing stands in
    /// its way. This is read from state rather than driven by an arrival, so
    /// opening a Session that already owes the reader something, coming back
    /// from a picker, and reconnecting all reach the same panel; and it runs
    /// before the frame, so the reader never sees a Session that owes them a
    /// Decision without the panel that takes it.
    fn present_intervention(&mut self) {
        let Some(owner) = self.state.model.open().reference().cloned() else {
            return;
        };
        self.state.prune_dismissed_interventions();
        // An Origin that has stopped answering takes its panels off the frame
        // rather than leaving one standing that no key reaches and no Decision
        // leaves. Hidden, not dismissed: it presents itself again, unanswered,
        // as soon as the Remote answers. Neither does one that does not let
        // this side answer for its Sessions.
        if self.state.model.interventions_are_out_of_reach() {
            self.state.approvals.hide();
            self.state.questionnaires.hide();
            return;
        }
        if self.state.palette_visible() || self.state.surface_above_interventions().is_some() {
            return;
        }
        // An arrival waits rather than replacing work already in progress.
        if self.state.approvals.is_open(Some(&owner))
            || self.state.questionnaires.is_open(Some(&owner))
        {
            return;
        }
        let Some(intervention) = self.state.next_intervention() else {
            return;
        };
        match intervention {
            PresentableIntervention::Approval(id) => self.state.approvals.present(owner, id),
            PresentableIntervention::Questionnaire(questionnaire) => {
                self.state.questionnaires.present(owner, &questionnaire);
            }
        }
        self.state.intervention_armed_until = self
            .state
            .presentation_clock
            .now()
            .checked_add(self.state.intervention_arming_delay);
    }

    fn handle_event_inner(&mut self, event: ApplicationEvent) -> Result<ApplicationTransition> {
        match event {
            ApplicationEvent::Command(command) => self.handle_command(command),
            ApplicationEvent::Update(answer) => Ok(self.hear_update_answer(answer)),
            ApplicationEvent::Wsl(answer) => {
                self.take_wsl_answer(answer);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::Forge(answer) => {
                self.take_forge_answer(answer);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::Issues(answer) => {
                self.take_issues_answer(answer);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::Work(answer) => Ok(self.take_work_answer(answer)),
            ApplicationEvent::PullRequestStatuses(answer) => {
                self.state.model.pull_requests_mut().take_answer(answer);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::SpinnerTick => {
                self.advance_spinner();
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::OpeningLoadingDelayElapsed => {
                let moment = self.state.moment();
                self.state
                    .apply_event(ClientEvent::OpeningLoadingDelayElapsed(moment));
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::ReconnectingElapsed(outlook) => {
                self.state.present_reconnecting(&outlook);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::ReconnectGraceElapsed(outlook) => {
                Ok(self.elapse_reconnect_grace(&outlook))
            }
            ApplicationEvent::ClipboardRead { paste, read } => {
                Ok(self.receive_clipboard_read(paste, read))
            }
            ApplicationEvent::AttachmentUploaded { paste, descriptor } => {
                self.receive_uploaded_attachment(paste, descriptor);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::AttachmentsChecked { check, result } => {
                self.receive_attachment_check(check, result);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::ContextBreakdownRead { request_id, result } => {
                self.state.context_overlay.receive(request_id, result);
                Ok(ApplicationTransition::Continue)
            }
            // The Insights tab's Workspace read answers as Overview's reads
            // do, told apart by its request.
            ApplicationEvent::UsageMetricsRead { request_id, result }
                if self
                    .state
                    .metrics_view
                    .insights()
                    .awaits_workspaces(request_id) =>
            {
                self.state
                    .metrics_view
                    .insights_mut()
                    .receive_workspaces(request_id, result);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::UsageMetricsRead { request_id, result } => {
                Ok(match self.state.metrics_view.receive(request_id, result) {
                    MetricsReceipt::ReadAgain => self.read_usage_metrics(),
                    MetricsReceipt::Settled => ApplicationTransition::Continue,
                })
            }
            ApplicationEvent::InsightsRead { request_id, result } => {
                self.state
                    .metrics_view
                    .insights_mut()
                    .receive(request_id, result);
                Ok(ApplicationTransition::Continue)
            }
            // Only the re-check the flow awaits answers for the rows, and what
            // it read reaches the Local catalog as a push would, unless the
            // Server has pushed one since it was asked: that is its newer word.
            // A failure is the Derivation step's to offer a retry of too.
            ApplicationEvent::ProvidersRechecked { recheck, result } => {
                let failure = result.as_ref().err().cloned();
                if let Some(pushes) = self.state.onboarding.settle_recheck(recheck, failure) {
                    match result {
                        Ok(catalog) => {
                            self.state
                                .model_picker
                                .adopt_reading(Outlook::Local, catalog, pushes);
                            self.state.refresh_onboarding(Heard::Catalog);
                        }
                        Err(error) => self.state.onboarding.fail_listing(&error),
                    }
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::ProviderInventoryRead { request, result } => {
                let owed = match result {
                    Ok(inventory) => {
                        let (adopted, owed) =
                            self.state.provider_inventory.adopt(request, inventory);
                        if adopted {
                            self.state.share_inventory();
                        }
                        owed
                    }
                    // The inventory last told stands, and the Providers tab
                    // says it could not be read.
                    Err(failure) => {
                        tracing::warn!(
                            "could not read the provider inventory: {}",
                            failure.message
                        );
                        self.state
                            .provider_inventory
                            .fail(request, failure.message)
                            .1
                    }
                };
                self.state.send_inventory_read(owed);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::AcpRegistryRead { request, result } => {
                // A read an update from a Provider's details asked is the
                // panel's, which updates or asks the reader as it finds.
                if let Some(opened) = self.state.settings_panel.take_update_catalog(
                    request,
                    result.as_ref(),
                    &self.state.provider_inventory,
                ) {
                    return Ok(self.carry_out_provider_act(opened));
                }
                self.state.registry_browser.adopt_catalog(request, result);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::ProviderUpdatesChecked { request, result } => {
                if let Ok(checked) = &result {
                    self.state
                        .provider_inventory
                        .adopt_told(checked.inventory.clone());
                    self.state.share_inventory();
                }
                self.state.settings_panel.settle_update_check(
                    request,
                    result.as_ref().map(|checked| checked.stale),
                    &self.state.provider_inventory,
                );
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::ProviderManaged {
                request,
                provider: _,
                result,
            } => Ok(self.settle_provider_act(request, &result)),
            ApplicationEvent::AttachmentUploadFailed { paste, reason } => {
                if self.state.clipboard_pastes.finish(paste).is_some() {
                    self.paste_failed(paste, super::clipboard_paste::refused(reason));
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::AttachmentThumbnail {
                request,
                attachment_id,
                cell_size,
                thumbnail,
            } => {
                self.state.attachment_previews.receive(
                    request,
                    attachment_id,
                    cell_size,
                    Some(thumbnail),
                );
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::AttachmentThumbnailFailed {
                request,
                attachment_id,
                cell_size,
            } => {
                self.state
                    .attachment_previews
                    .receive(request, attachment_id, cell_size, None);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::VisualStill { request, still } => {
                self.state.visual_previews.receive(request, still);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::VisualStillFailed { request, failure } => {
                self.state
                    .visual_previews
                    .receive_failure(request, &failure);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::VisualExportFinished { outcome } => {
                match outcome {
                    Ok(path) => {
                        self.state
                            .model
                            .say(format!("Saved standalone HTML to {}", path.display()));
                    }
                    Err(reason) => {
                        self.state.model.say(reason);
                    }
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::Managed(event) => self.handle_managed_event(event),
            ApplicationEvent::OriginCatalog { outlook, event } => {
                self.handle_origin_catalog(outlook, event)
            }
            ApplicationEvent::Session(event) => {
                if let SessionEvent::Snapshot(snapshot) = &event {
                    self.state.visual_previews.clear_transient_failures();
                    let reference = self.state.model.in_outlook(snapshot.session.id);
                    self.state.approvals.reconcile(&reference, snapshot);
                    for questionnaire in super::questionnaire::pending(snapshot) {
                        self.state.questionnaires.reconcile_submission(
                            &reference,
                            questionnaire.id,
                            snapshot,
                        );
                    }
                }
                let taken = self.state.apply_session(event)?;
                Ok(taken.viewed.filter(|_| taken.landed).map_or(
                    ApplicationTransition::Continue,
                    ApplicationTransition::ViewSession,
                ))
            }
            ApplicationEvent::SubagentTree { through, event } => {
                // A tree is its Origin's, and a change it passed over says
                // that Origin is newer.
                if matches!(event, SubagentTreeEvent::ChangeSkipped) {
                    self.state.note_newer_server(&through.origin);
                    return Ok(ApplicationTransition::Continue);
                }
                // The shared model follows the tree, which the Aside, the
                // Subagent Picker and stepping back from a Subagent all read.
                let named = self.state.model.subagent_tree().catalog_origins();
                self.state
                    .apply_event(ClientEvent::SubagentTree { through, event });
                // The tree has landed, replacing any stand-in in place.
                if let Some(open) = self.state.model.open().route()
                    && self.state.model.subagent_tree().tree_for(open).is_some()
                {
                    self.state.aside.drop_stand_in();
                }
                // The tree may name Sessions on Remotes whose catalogs say what
                // their Providers and Models are called.
                if self.state.model.subagent_tree().catalog_origins() == named {
                    Ok(ApplicationTransition::Continue)
                } else {
                    Ok(ApplicationTransition::ReconcileCatalogOrigins {
                        catalog_origins: self.state.catalog_origins(),
                        requests: Vec::new(),
                    })
                }
            }
            ApplicationEvent::SessionSubscriptionEnded => Ok(self
                .session_reference()
                .map_or(ApplicationTransition::Continue, |session_id| {
                    ApplicationTransition::SubscribeSession(session_id)
                })),
            ApplicationEvent::SessionCreated(snapshot) => self.take_created_session(snapshot),
            ApplicationEvent::SessionAttached(snapshot) => {
                let reference = self.state.model.in_outlook(snapshot.session.id);
                self.attach_session(reference, snapshot)
            }
            ApplicationEvent::OriginSessionAttached {
                reference,
                snapshot,
            } => {
                if !self.state.attaches_here(&reference)
                    || reference.session_id != snapshot.session.id
                {
                    return Ok(ApplicationTransition::Continue);
                }
                self.attach_session(reference, snapshot)
            }
            ApplicationEvent::SessionAttachFailed(error) => {
                if self.state.sidebar.is_attaching()
                    || (self.state.model.open().route().is_some()
                        && self.state.model.open().projection().is_none())
                {
                    // The target remains the route and the refusal belongs to
                    // its main content, not to the listing that led there.
                    Ok(self.fail_open_session_attach(AttachFailure::other(error)))
                } else {
                    Ok(Self::session_picker_listing_transition(
                        self.state.session_picker.fail_attach(error),
                    ))
                }
            }
            ApplicationEvent::OriginSessionAttachFailed { reference, failure } => {
                if let Some(opening) = self
                    .state
                    .opening_led
                    .take_if(|opening| opening.session == reference)
                {
                    self.state.model.say(format!(
                        "Could not open {}: {}",
                        opening.named, failure.error
                    ));
                    return Ok(ApplicationTransition::Continue);
                }
                if !self.state.attaches_here(&reference) {
                    return Ok(ApplicationTransition::Continue);
                }
                if self.state.model.open().route() == Some(&reference)
                    && self.state.model.open().projection().is_none()
                {
                    Ok(self.fail_open_session_attach(failure))
                } else {
                    Ok(Self::session_picker_listing_transition(
                        self.state.session_picker.fail_attach(failure.error),
                    ))
                }
            }
            ApplicationEvent::SessionDeletionFailed { reference, error } => {
                // Whichever surface asked is the one that answers, so the
                // refusal is drawn where the reader was looking.
                if !self.state.sidebar.fail_deletion(
                    self.state.model.sidebar_mut(),
                    &reference,
                    error.clone(),
                ) {
                    self.state.session_picker.fail_deletion(&reference, error);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::QuestionnaireSubmissionReconciled {
                session,
                id,
                snapshot,
                error,
            } => {
                if let Some(snapshot) = snapshot {
                    if self.state.model.open().reference() == Some(&session)
                        && self.state.model.open().projection().is_some_and(|current| {
                            current.snapshot().revision.0 > snapshot.revision.0
                        })
                    {
                        return Ok(ApplicationTransition::Continue);
                    }
                    self.state
                        .questionnaires
                        .reconcile_submission(&session, id, &snapshot);
                    if self.state.model.open().reference() == Some(&session)
                        && self.state.model.open().projection().is_none_or(|current| {
                            current.snapshot().revision.0 <= snapshot.revision.0
                        })
                    {
                        self.state
                            .apply_session(SessionEvent::Snapshot(Box::new(snapshot)))?;
                    }
                }
                if self.state.model.open().reference() == Some(&session) {
                    let confirmed = self.state.model.open().projection().is_some_and(|current| current.snapshot().activities.iter().any(|activity| matches!(activity,
                        Activity::Questionnaire { questionnaire, outcome: crate::protocol::QuestionnaireOutcome::Answered | crate::protocol::QuestionnaireOutcome::Declined, .. } if questionnaire.id == id)));
                    self.state
                        .model
                        .set_composer_line(if confirmed { None } else { error });
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::ApprovalSubmissionReconciled {
                session,
                id,
                snapshot,
                error,
            } => {
                if let Some(snapshot) = snapshot {
                    if self.state.model.open().reference() == Some(&session)
                        && self.state.model.open().projection().is_some_and(|current| {
                            current.snapshot().revision.0 > snapshot.revision.0
                        })
                    {
                        return Ok(ApplicationTransition::Continue);
                    }
                    self.state
                        .approvals
                        .reconcile_submission(&session, id, &snapshot);
                    if self.state.model.open().reference() == Some(&session)
                        && self.state.model.open().projection().is_none_or(|current| {
                            current.snapshot().revision.0 <= snapshot.revision.0
                        })
                    {
                        self.state
                            .apply_session(SessionEvent::Snapshot(Box::new(snapshot)))?;
                    }
                }
                if self.state.model.open().reference() == Some(&session) {
                    self.state.model.set_composer_line(error);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::PromptCancelFailed {
                session,
                prompt_id,
                error,
            } => {
                self.state.apply_event(ClientEvent::PromptCancelFailed {
                    session,
                    prompt_id,
                    error,
                });
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::SessionOperationFailed { asked_from, error } => {
                self.state
                    .apply_event(ClientEvent::SessionOperationFailed { asked_from, error });
                Ok(ApplicationTransition::Continue)
            }
            // A Move that stands reaches this Client on the Session's own
            // stream, as it reaches every other, so its answer adds nothing.
            // One that waits, or changes nothing, is said beneath the composer
            // of the Session it was asked of, if that is still the one open.
            ApplicationEvent::SessionMoved { session, outcome } => {
                self.state.apply_event(ClientEvent::SessionMoved {
                    session,
                    outcome: Box::new(outcome),
                });
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::SessionMoveFailed { session, error } => {
                self.state
                    .apply_event(ClientEvent::SessionMoveFailed { session, error });
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::TitleProposalOffered { opening, offered } => {
                self.state.rename_dialog.offer_answered(opening, offered);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::TitleProposed { request, result } => {
                self.state.rename_dialog.proposal_answered(request, result);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::SessionTitleSaved { session } => {
                self.state.rename_dialog.saved(&session);
                Ok(ApplicationTransition::Continue)
            }
            // Said beside the text that did not land while the dialog stands
            // to hold it, and beside the composer otherwise.
            ApplicationEvent::SessionTitleSetFailed { session, error } => {
                if !self
                    .state
                    .rename_dialog
                    .save_failed(&session, error.clone())
                {
                    self.state.model.say(error);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::WorkspaceDescriptionSaved {
                origin,
                workspace_id,
            } => {
                self.state
                    .model
                    .workspace_picker_mut()
                    .description_saved(&origin, &workspace_id);
                Ok(ApplicationTransition::Continue)
            }
            // Said beside the draft that did not land while the Workspace
            // Picker stands to hold it, and beside the composer otherwise.
            ApplicationEvent::WorkspaceDescriptionSetFailed {
                origin,
                workspace_id,
                error,
            } => {
                let recovered = self
                    .state
                    .model
                    .workspace_picker_mut()
                    .description_save_failed(&origin, &workspace_id, error.clone());
                if recovered {
                    self.state.workspace_picker.close_menu();
                } else {
                    self.state.model.say(error);
                }
                Ok(ApplicationTransition::Continue)
            }
            // Onboarding settles what it awaits by its own requests, and
            // finishes once the pin of its last answer lands, so the mark
            // never runs ahead of an answer the Server refuses.
            ApplicationEvent::SettingMutated { request } => {
                let finished = self
                    .state
                    .onboarding
                    .edit_landed(request, self.state.model.settings());
                Ok(if finished {
                    self.state.take_onboarding()
                } else {
                    ApplicationTransition::Continue
                })
            }
            // The refusal of an edit Onboarding awaits is said there, where
            // the reader can try it again.
            ApplicationEvent::SettingMutationFailed { request, error } => {
                if !self.state.onboarding.edit_refused(request, &error)
                    && !self.state.connect_overlay.setting_refused(&error)
                {
                    self.state.settings_panel.report_failure(error);
                }
                Ok(ApplicationTransition::Continue)
            }
            // A preparation the reader has moved past changes nothing: what
            // Settings it left in force reach the Client as the Server pushes
            // them all the same.
            ApplicationEvent::ServingPrepared {
                request,
                candidates,
                addresses_unavailable,
            } => {
                if !self.state.serve_overlay.awaits_preparation(request) {
                    return Ok(ApplicationTransition::Continue);
                }
                // Settings come only from the ordered local stream. A late
                // preparation reply can predate another client's stop.
                self.state.model.prepare_invite_ways(
                    candidates,
                    addresses_unavailable,
                    self.state.relay_overlay.held_relays(),
                );
                self.state.serve_overlay.choose(request, None);
                self.state.serve_overlay.restore_choices(&self.state.model);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::ServingPreparationFailed {
                request,
                error,
                identity_problem,
            } => {
                let awaited = self.state.serve_overlay.awaits_preparation(request);
                self.state.serve_overlay.choose(request, Some(error));
                if awaited {
                    self.state
                        .model
                        .begin_with_relays(self.state.relay_overlay.held_relays());
                    self.state
                        .open_identity_problem(identity_problem, IdentityUse::Serve);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InviteIssued { request, invite } => {
                let id = request.issuance_id();
                if let Some(grant) = self.state.model.pending_grant(id).cloned() {
                    self.state.serve_overlay.show_invite(&invite, grant);
                    if self.state.model.finish_issuance(id, Ok(invite))
                        && self.state.model.issuance().showing_qr
                    {
                        self.state
                            .serve_overlay
                            .show_qr_code(self.state.invite_now(), &self.state.model);
                    }
                    self.state
                        .serve_overlay
                        .reconcile_handoff(&self.state.model, self.state.invite_now());
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InviteIssuanceFailed { request, error } => {
                let id = request.issuance_id();
                if self.state.model.pending_grant(id).is_none() {
                    return Ok(ApplicationTransition::Continue);
                }
                let identity_problem = match &error {
                    shaman_client_model::invite_ways::IssueFailure::Refused(e) => {
                        e.identity_problem.clone()
                    }
                    _ => None,
                };
                let picker = self.state.serve_overlay.submitting();
                self.state.model.finish_issuance(id, Err(error));
                if let Some(note) = self.state.model.issuance().message.clone() {
                    self.state.serve_overlay.issuance_failed(note);
                }
                if picker {
                    self.state
                        .open_identity_problem(identity_problem, IdentityUse::IssueInvite);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::Peers(answer) => {
                match answer {
                    PeerAnswer::Updated { request_id, result } => {
                        self.state.serve_overlay.grant_answered(request_id, result)
                    }
                    PeerAnswer::Removed { request_id, result } => self
                        .state
                        .serve_overlay
                        .removal_answered(request_id, result),
                    PeerAnswer::RemoteRemoved { request_id, result } => {
                        if let Some(outcome) = self
                            .state
                            .connect_overlay
                            .removal_answered(request_id, result)
                        {
                            self.state.model.say(outcome);
                        }
                    }
                    PeerAnswer::NetworkSharingSet { .. } => {} // Only desktop issues this request.
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::RemotesListed(remotes) => {
                self.state.know_remote_icons(&remotes);
                self.state
                    .connect_overlay
                    .load_remotes(remotes, self.state.model.outlook());
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::RemoteListingFailed(error) => {
                self.state.connect_overlay.fail_invite_entry(error);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::Discovery(request, answer) => {
                self.state.model.discovery.receive(request, answer);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::EverywhereRemotesListed { request, remotes } => {
                let requests = match request.surface() {
                    SessionListSurface::SessionPicker => self
                        .state
                        .session_picker
                        .load_everywhere_remotes(request, remotes.clone()),
                    SessionListSurface::Sidebar => self
                        .state
                        .model
                        .sidebar_mut()
                        .load_everywhere_remotes(request, remotes.clone()),
                    SessionListSurface::Notifications => None,
                };
                if requests.is_some() {
                    self.state.know_remote_icons(&remotes);
                }
                Ok(
                    requests.map_or(ApplicationTransition::Continue, |requests| {
                        ApplicationTransition::ReconcileCatalogOrigins {
                            catalog_origins: self.state.catalog_origins(),
                            requests,
                        }
                    }),
                )
            }
            ApplicationEvent::EverywhereRemoteListingFailed { request, error } => {
                match request.surface() {
                    SessionListSurface::SessionPicker => {
                        self.state
                            .session_picker
                            .fail_everywhere_remotes(request, error);
                    }
                    SessionListSurface::Sidebar => {
                        self.state
                            .model
                            .sidebar_mut()
                            .fail_everywhere_remotes(request, error);
                    }
                    SessionListSurface::Notifications => {}
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InteractiveDesktopUpdated { owner_id, state } => {
                let now = self.state.interactive_now();
                if let Some(session) = self.state.serve_overlay.interactive_mut()
                    && session.owner_id() == owner_id
                {
                    session.apply_state(state, now);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InteractiveDesktopOpenFailed { owner_id, error } => {
                if let Some(session) = self.state.serve_overlay.interactive_mut()
                    && session.owner_id() == owner_id
                {
                    session.apply_open_failed(error);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InteractiveDesktopCodeAnswered { owner_id, answer } => {
                if let Some(session) = self.state.serve_overlay.interactive_mut()
                    && session.owner_id() == owner_id
                {
                    session.apply_submit_answer(answer);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InteractiveDesktopCancelAnswered { owner_id, answer } => {
                if let Some(session) = self.state.serve_overlay.interactive_mut()
                    && session.owner_id() == owner_id
                {
                    session.apply_cancel_answer(answer);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InteractiveLaptopUpdated { owner_id, state } => {
                self.expire_exchange();
                match state {
                    crate::protocol::interactive_pairing::InteractiveLaptopState::Delivered {
                        invite,
                        preview,
                        ..
                    } => {
                        if self
                            .state
                            .connect_overlay
                            .interactive()
                            .is_some_and(|session| session.owner_id() == owner_id && matches!(session.phase,shaman_client_model::exchange::LaptopInteractivePhase::ShowingSecondCode{..}))
                        {
                            self.state.model.review_with_listing(
                                invite,
                                preview,
                                self.state.connect_overlay.listed_for_review(),
                            );
                            self.state.connect_overlay.reviewing();
                        }
                    }
                    other => {
                        let now = self.state.interactive_now();
                        if let Some(session) = self.state.connect_overlay.interactive_mut()
                            && session.owner_id() == owner_id
                        {
                            session.apply_state(other, now);
                        }
                    }
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InteractiveLaptopStartFailed { owner_id, error } => {
                if let Some(session) = self.state.connect_overlay.interactive_mut()
                    && session.owner_id() == owner_id
                {
                    session.apply_start_failed(error);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InteractiveLaptopCodeAnswered { owner_id, answer } => {
                if let Some(session) = self.state.connect_overlay.interactive_mut()
                    && session.owner_id() == owner_id
                {
                    session.apply_submit_answer(answer);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InvitePreviewed {
                request,
                invite,
                preview,
            } => {
                if self.state.connect_overlay.awaits_preview(request) {
                    self.state.model.review_with_listing(
                        invite,
                        preview,
                        self.state.connect_overlay.listed_for_review(),
                    );
                    self.state.connect_overlay.reviewing();
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InvitePreviewFailed {
                request,
                invite,
                error,
            } => {
                self.state
                    .connect_overlay
                    .fail_preview(request, invite, error);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InviteVerification(answer) => {
                if let Some(result) = self.state.model.receive_verification(answer) {
                    if let Some((request, _)) = self.state.connect_overlay.preparing() {
                        return self.handle_event_inner(match result {
                            Ok(prepared) => ApplicationEvent::InvitePrepared { request, prepared },
                            Err(error) => ApplicationEvent::InvitePrepareFailed { request, error },
                        });
                    } else if let Err(error) = result {
                        self.state.connect_overlay.expire_review(error)
                    }
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InvitePrepared { request, prepared } => {
                self.state.connect_overlay.show_prepared(request, prepared);
                self.state
                    .connect_overlay
                    .observe_reverse(&self.state.model);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InvitePrepareFailed { request, error } => {
                self.state.connect_overlay.fail_prepare(request, error);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::RemoteRedeemed { request, remote } => {
                self.state
                    .connect_overlay
                    .remote_redeemed(request, remote, &self.state.model);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::InviteRedemptionFailed {
                request,
                error,
                identity_problem,
            } => {
                if self.state.connect_overlay.awaits_redemption(request) {
                    self.state.connect_overlay.redemption_failed(request, error);
                    self.state
                        .open_identity_problem(identity_problem, IdentityUse::Redeem);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::RemoteProbed { name, result } => {
                self.state.model.finish_connectivity_check(&name);
                self.state.connect_overlay.remote_probed(&name, result);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::RemoteConnectivityUpdated(snapshots) => {
                self.state.remote_connectivity = snapshots
                    .into_iter()
                    .map(|snapshot| (snapshot.remote.clone(), snapshot))
                    .collect();
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::IncomingConnectivity(snapshot) => {
                self.state.model.observe_incoming(snapshot);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::ServingStandingRead(standing) => {
                // Listener changes arrive in order over the lifecycle stream.
                self.state
                    .model
                    .hear_invite_udp(standing.udp_listener.clone());
                self.state.serving_udp_listener = standing.udp_listener;
                self.state.serving_forwarding_warnings = standing.forwarding_warnings;
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::RelaysListed { request, listing } => {
                self.state.model.relay_listing(&listing);
                let landed = self
                    .state
                    .picture_relays(|overlay| overlay.load(request, listing));
                Ok(match landed {
                    ListingLanded::Follow(follows) => follow_relay_logins(follows),
                    ListingLanded::LogIn(act) => self.start_login(Some(act)),
                })
            }
            ApplicationEvent::RelayListingFailed { request, error } => {
                self.state.relay_overlay.fail_listing(request, error);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::RelayAdded { request, relay } => {
                let list = self.state.relay_overlay.relay_added(request, &relay);
                if self.state.model.take_added_login(&relay.address) {
                    self.state.relay_overlay.login_after_listing(relay.address);
                }
                Ok(ApplicationTransition::ListRelays(list))
            }
            ApplicationEvent::RelayAdditionFailed { request, error } => {
                self.state.relay_overlay.addition_failed(request, error);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::RelayBrowserFailed(attempt) => {
                if self
                    .state
                    .visible_relay_login()
                    .is_some_and(|login| login.attempt == attempt)
                {
                    self.state.model.relay_browser_failed(attempt);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::RelayLoginBegun { request, login } => {
                let follows = self.state.relay_overlay.login_begun(request, login);
                Ok(follow_relay_logins(follows.into_iter().collect()))
            }
            ApplicationEvent::RelayLoginStands { request, relay } => Ok(self
                .state
                .relay_overlay
                .login_stands(request, &relay)
                .map_or(
                    ApplicationTransition::Continue,
                    ApplicationTransition::ListRelays,
                )),
            ApplicationEvent::RelayLoginNotBegun {
                request,
                address,
                error,
                identity_problem,
            } => {
                let interrupted = self
                    .state
                    .relay_overlay
                    .awaits_beginning(request)
                    .then_some(IdentityUse::RelayLogin(address));
                self.state.relay_overlay.login_not_begun(request, &error);
                if let Some(interrupted) = interrupted {
                    self.state
                        .open_identity_problem(identity_problem, interrupted);
                }
                Ok(ApplicationTransition::Continue)
            }
            // Done, the use the act put right is tried again. The Peers of an
            // act that ended every Pairing are heard listed anew by themselves.
            ApplicationEvent::IdentityActed { request, result } => {
                Ok(match self.state.identity_modal.acted(request, result) {
                    Some(IdentityActed {
                        retry: Some(interrupted),
                        ..
                    }) => self.use_identity_again(interrupted),
                    Some(_) | None => ApplicationTransition::Continue,
                })
            }
            ApplicationEvent::IdentityAnswer(answer) => {
                let action = self.state.model.identity_step.receive(answer);
                Ok(self.take_identity_step_action(action))
            }
            ApplicationEvent::RelayLoginSettled { request, login } => {
                let Some((_, listing)) = self.state.relay_overlay.login_settled(request, &login)
                else {
                    return Ok(ApplicationTransition::Continue);
                };
                Ok(ApplicationTransition::ListRelays(listing))
            }
            ApplicationEvent::RelayLoginLost { request, error } => {
                self.state.relay_overlay.login_lost(request, &error);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::RelayRemoved { request, result } => Ok(match result {
                Ok(removal) => ApplicationTransition::ListRelays(
                    self.state.relay_overlay.relay_removed(request, &removal),
                ),
                Err(error) => {
                    self.state.relay_overlay.removal_failed(request, error);
                    ApplicationTransition::Continue
                }
            }),
            ApplicationEvent::RelayLoginNeededNoticeClaimed {
                address,
                lapse,
                claimed,
            } => {
                // Raised only where this Client still awaits the answer, and
                // the lapse still lasts as it pictures its Relays: an answer
                // coming after the lapse ended raises nothing.
                if self
                    .state
                    .model
                    .accept_login_claim(&address, lapse, claimed)
                {
                    self.state
                        .application_notice
                        .receive_relay_login_needed(&address, lapse);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::OfferNoticeClaimed { id, claimed } => {
                if let Some(offer) = self.state.offer_notices.claimed(
                    id,
                    claimed,
                    &self.state.model.access_reading().offers.held,
                ) {
                    let peer = offer.peer.clone();
                    self.state
                        .application_notice
                        .receive_pair_back_offered(id, &peer);
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::OfferAnswered { id, error } => {
                self.state.connect_overlay.offer_answered(id, error);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::OfferWithdrawn { error } => {
                self.state.connect_overlay.offer_withdrawn(error);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::RelayServeThroughSet { request, relay } => {
                let serving = self.state.model.settings().serving.enabled;
                Ok(ApplicationTransition::ListRelays(
                    self.state
                        .relay_overlay
                        .serve_through_set(request, &relay, serving),
                ))
            }
            ApplicationEvent::RelayServeThroughFailed { request, error } => {
                self.state
                    .relay_overlay
                    .serve_through_failed(request, &error);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::WorkspaceResolved {
                outlook,
                surface,
                request_id,
                result,
            } => {
                if outlook != *self.state.model.outlook()
                    || !self.state.accept_workspace_resolution(surface, request_id)
                {
                    return Ok(ApplicationTransition::Continue);
                }
                match result {
                    Ok(workspace) => {
                        // A Worktree chosen outright is where the reader now
                        // stands. Another Workspace leaves the one they were
                        // in to remember where they stood before the claim,
                        // since adopting it lets go of the claim. An Outlook's
                        // answer belongs to a turn that already let go of any
                        // claim before it, so it settles nothing here.
                        match surface {
                            WorkspaceResolutionSurface::WorktreeList => {
                                self.state.adopt_context(workspace.clone());
                                self.state.model.worktree_picker_mut().load(workspace);
                                Ok(ApplicationTransition::Continue)
                            }
                            WorkspaceResolutionSurface::Move => {
                                self.state.stand_in(workspace);
                                if self.state.cancel_workspace_resolution(
                                    WorkspaceResolutionSurface::Outlook,
                                ) {
                                    self.state.sidebar.refresh_after_outlook_workspace(
                                        self.state.model.sidebar_mut(),
                                    );
                                    return Ok(self.take_session_listing_transition());
                                }
                                Ok(ApplicationTransition::Continue)
                            }
                            WorkspaceResolutionSurface::MovePicker => {
                                let before = self.state.model.worktree_picker().row_count();
                                self.state
                                    .model
                                    .worktree_picker_mut()
                                    .take_move_reading(Ok(workspace));
                                if self.state.model.worktree_picker().row_count() != before {
                                    self.state.worktree_picker.window.open();
                                }
                                Ok(ApplicationTransition::Continue)
                            }
                            WorkspaceResolutionSurface::MoveWorkspace => {
                                Ok(self.move_to_resolved_workspace(workspace))
                            }
                            WorkspaceResolutionSurface::WorktreeSelection => {
                                self.state.model.landing_mut().forget_return();
                                self.state.adopt_context(workspace);
                                self.state.model.worktree_picker_mut().close();
                                Ok(ApplicationTransition::Continue)
                            }
                            WorkspaceResolutionSurface::Outlook => {
                                self.state.adopt_context(workspace);
                                self.state.sidebar.refresh_after_outlook_workspace(
                                    self.state.model.sidebar_mut(),
                                );
                                Ok(self.take_session_listing_transition())
                            }
                            // The reader has stood on this Workspace's Landing
                            // since choosing it, so its answer fills in the
                            // rest beneath whatever they have begun writing
                            // rather than opening a fresh one over it.
                            WorkspaceResolutionSurface::WorkspacePicker => {
                                self.state.return_landing();
                                self.state.adopt_context(workspace);
                                self.state.chosen_workspace = None;
                                // Nor is the Landing still waiting, whatever
                                // it told a reader who pressed Enter meanwhile.
                                self.state.model.clear_composer_line();
                                Ok(ApplicationTransition::Continue)
                            }
                            WorkspaceResolutionSurface::Sidekick => {
                                self.state.return_landing();
                                self.state.adopt_context(workspace);
                                Ok(self.open_landing())
                            }
                        }
                    }
                    Err(error) => {
                        match surface {
                            // Asked before its Server said it lets no
                            // directory be read, it is asked again once one
                            // may be, and the Landing stands nowhere till then
                            // or till a Workspace is chosen.
                            WorkspaceResolutionSurface::Outlook => {
                                self.state.outlook_unresolved = true;
                                if self.state.model.landing_stands_nowhere() {
                                    self.state.model.landing_mut().turn_to(
                                        &outlook,
                                        (Workspace::directory(PathBuf::from(".")), None),
                                    );
                                }
                                self.state.model.say(error);
                            }
                            // The Session Moved whatever the answer, so the
                            // Client goes on working where it stood; the
                            // Session's own view already names where it is.
                            WorkspaceResolutionSurface::Move => {}
                            // The ways out of the picker stand, so a Session
                            // whose directory has gone can still leave it.
                            WorkspaceResolutionSurface::MovePicker => {
                                let before = self.state.model.worktree_picker().row_count();
                                self.state
                                    .model
                                    .worktree_picker_mut()
                                    .take_move_reading(Err(error));
                                if self.state.model.worktree_picker().row_count() != before {
                                    self.state.worktree_picker.window.open();
                                }
                            }
                            // Nothing Moved; the picker that chose says why.
                            WorkspaceResolutionSurface::MoveWorkspace => {
                                self.state.refuse_move_choice(error);
                            }
                            // The reader stays where they were, told why the
                            // Sidekick could not be reached.
                            WorkspaceResolutionSurface::Sidekick => {
                                self.state
                                    .model
                                    .say(format!("Could not open the sidekick workspace: {error}"));
                            }
                            WorkspaceResolutionSurface::WorktreeList
                            | WorkspaceResolutionSurface::WorktreeSelection => {
                                self.state.model.worktree_picker_mut().fail(error);
                            }
                            // The Landing the choice opened goes back to
                            // naming the Workspace the client still works in,
                            // since a refused choice moves nothing, and says
                            // why above the draft the reader goes on keeping.
                            WorkspaceResolutionSurface::WorkspacePicker => {
                                let (_, chosen) = self
                                    .state
                                    .chosen_workspace
                                    .take()
                                    .expect("a workspace picker resolution names its choice");
                                if self
                                    .state
                                    .model
                                    .why_browsing_not_allowed(&outlook)
                                    .is_some()
                                {
                                    let listed = self.state.model.workspace_as_listed(chosen);
                                    self.state.adopt_context(listed);
                                    return Ok(ApplicationTransition::Continue);
                                }
                                let name = self
                                    .state
                                    .workspace_name(self.state.model.outlook(), &chosen.path);
                                self.state
                                    .model
                                    .say(format!("Could not open the {name} workspace: {error}"));
                            }
                        }
                        Ok(ApplicationTransition::Continue)
                    }
                }
            }
            // An answer to a listing the browser no longer awaits — one an
            // earlier opening asked for — moves nothing; a refusal of the
            // path field's leading part asks for the next shorter part.
            ApplicationEvent::DirectoryListed { listing_id, result } => {
                let before = self.state.model.directory_browser().focused().clone();
                let ask = self
                    .state
                    .model
                    .directory_browser_mut()
                    .load(listing_id, result);
                if self.state.model.directory_browser().focused() != &before {
                    self.state.directory_browser.window.reveal();
                }
                Ok(ask.map_or(ApplicationTransition::Continue, |ask| {
                    self.list_directory(ask)
                }))
            }
            ApplicationEvent::PromptAdmissionSucceeded { session, prompt_id } => {
                self.apply_to_model(ClientEvent::PromptAdmitted { session, prompt_id })
            }
            ApplicationEvent::PromptAdmissionFailed {
                session,
                prompt_id,
                error,
            } => self.apply_to_model(ClientEvent::PromptAdmissionFailed {
                session,
                prompt_id,
                error,
            }),
            ApplicationEvent::CheckoutRemoval { request_id, result } => {
                self.state
                    .model
                    .take_checkout_removal_result(request_id, result);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::CheckoutPrepared {
                attempt_id,
                prompt_id,
                result,
            } => {
                let Some(attempt) = preparation_attempt(attempt_id) else {
                    return Ok(ApplicationTransition::Continue);
                };
                // The Landing moves into the Worktree made while the claim
                // stands, or where it stays in new Worktrees.
                let moves = result.location.is_some()
                    && (self.state.model.provisional().is_some()
                        || self.state.model.landing_stays_in_new_worktrees());
                let Some(applied) = self
                    .state
                    .model
                    .take_checkout_prepared(attempt, prompt_id, result)
                else {
                    return Ok(ApplicationTransition::Continue);
                };
                if moves {
                    self.state.landing_moved();
                }
                if applied.transition == ClientTransition::Continue {
                    // Preparation refusals have the same retry affordance as
                    // creation refusals.
                    self.state.note_claim_refused();
                    self.state.sync_composer_completion();
                }
                Ok(application_transition(applied.transition))
            }
            ApplicationEvent::CheckoutPreparationFailed {
                attempt_id,
                prompt_id,
                failure,
            } => {
                let Some(attempt) = preparation_attempt(attempt_id) else {
                    return Ok(ApplicationTransition::Continue);
                };
                let applied = self
                    .state
                    .apply_letting_go(ClientEvent::CheckoutPreparationFailed {
                        attempt,
                        prompt_id,
                        failure,
                    });
                if applied.answered {
                    self.state.note_claim_refused();
                    self.state.sync_composer_completion();
                }
                Ok(application_transition(applied.transition))
            }
            ApplicationEvent::SessionCreationFailed {
                prompt_id,
                code,
                error,
            } => {
                let attempt = self
                    .state
                    .model
                    .current_creation_attempt()
                    .unwrap_or_else(|| {
                        shaman_client_model::submission::CreationAttempt::from_count(0)
                    });
                let applied = self
                    .state
                    .apply_letting_go(ClientEvent::SessionCreationFailed {
                        attempt,
                        prompt_id,
                        code,
                        error,
                    });
                if applied.answered {
                    self.state.note_claim_refused();
                }
                Ok(application_transition(applied.transition))
            }
            ApplicationEvent::SessionsListed { request, sessions } => {
                match request.surface() {
                    SessionListSurface::SessionPicker => {
                        let current = self.state.model.open().route().cloned();
                        self.state
                            .session_picker
                            .load(&request, sessions, current.as_ref());
                    }
                    SessionListSurface::Sidebar => {
                        let open = self.state.sidebar_highlight();
                        self.state.sidebar.load(
                            self.state.model.sidebar_mut(),
                            &request,
                            sessions,
                            open.as_ref(),
                        );
                    }
                    SessionListSurface::Notifications => {}
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::SessionListingFailed { request, error } => {
                match request.surface() {
                    SessionListSurface::SessionPicker => {
                        self.state.session_picker.fail_listing(&request, error);
                    }
                    SessionListSurface::Sidebar => {
                        self.state.model.sidebar_mut().fail_listing(&request, error)
                    }
                    SessionListSurface::Notifications => {}
                }
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::WorkspacesListed { request, listing } => {
                self.state
                    .model
                    .workspace_picker_mut()
                    .load(&request, listing);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::WorkspaceListingFailed { request, error } => {
                self.state
                    .model
                    .workspace_picker_mut()
                    .fail_listing(&request, error);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::ModelsListed { request, catalog } => {
                Ok(self.load_model_catalog(&request, catalog, CatalogListing::InFlight))
            }
            ApplicationEvent::ModelsRefreshed { request, catalog } => {
                Ok(self.load_model_catalog(&request, catalog, CatalogListing::Complete))
            }
            ApplicationEvent::ModelListingFailed { request, error } => {
                Ok(self.fail_model_catalog(&request, error))
            }
            ApplicationEvent::SkillsListed { request, catalog } => {
                self.state.load_skill_catalog(request, catalog);
                Ok(ApplicationTransition::Continue)
            }
            // Nothing lists a request again once it has been asked, so a failed
            // listing stands as a Catalog that could not be read, which is
            // what a retry looks for.
            ApplicationEvent::SkillListingFailed { request, error } => {
                let catalog = SkillCatalog {
                    provider: request.provider.clone(),
                    execution_directory: request.execution_directory.clone(),
                    skills: Vec::new(),
                    capabilities: crate::protocol::SkillCatalogCapabilities {
                        max_distinct_invocations: None,
                        supported_deliveries: Vec::new(),
                    },
                    status: crate::protocol::SkillCatalogStatus::Unavailable { message: error },
                };
                self.state.load_skill_catalog(request, catalog);
                Ok(ApplicationTransition::Continue)
            }
            ApplicationEvent::LandingAgentSelectionConfirmed(selection) => {
                self.confirm_landing_agent_selection(selection)
            }
            ApplicationEvent::LandingAgentSelectionConfirmationFailed(error) => {
                self.fail_landing_agent_selection(error)
            }
            ApplicationEvent::AgentSelectionUpdated {
                operation_id,
                selection,
            } => self.accept_agent_selection_update(operation_id, selection),
            ApplicationEvent::AgentSelectionUpdateFailed {
                operation_id,
                error,
            } => self.fail_agent_selection_update(operation_id, error),
        }
    }

    /// Records one left press against its resolved target, sharing the same
    /// interval, slop, and count limit across selectable text and the Sidebar
    /// edge without sending the edge through either surface's click routing.
    fn record_click(&mut self, target: ClickTarget, position: Position) -> LastClick {
        let mut click = LastClick {
            count: 1,
            target,
            position,
            at: self.state.presentation_clock.now(),
        };
        if let Some(last) = self.state.last_click
            && last.continues(&click, self.state.click_interval)
        {
            click.count = last.count.saturating_add(1).min(CLICK_COUNT_LIMIT);
        }
        self.state.last_click = Some(click);
        click
    }

    /// Routes a command to the handler for the surface it acts on. This match
    /// is exhaustive, so a newly added [`CommandId`] has to be routed to a
    /// surface before it compiles; the handler it lands in then ignores
    /// anything outside its own group.
    fn handle_command(&mut self, command: CommandId) -> Result<ApplicationTransition> {
        // Every command is an interaction, whatever surface raised it and even
        // where an overlay is about to swallow it: the reader looked away from
        // the Notice either way. Onboarding alone keeps it, beneath the flow,
        // to be read once the flow closes.
        if !self.state.onboarding.is_open() {
            self.state.application_notice.dismiss();
        }
        // This machine's own Server going away stands the whole frame down,
        // and only leaving is still answered: a reader must always be able to
        // quit whatever the connection is doing.
        if self.state.reconnect_overlay_visible() && !leaves_the_application(&command) {
            return Ok(ApplicationTransition::Continue);
        }
        if self.defers_for_agent_selection(&command) {
            return Ok(ApplicationTransition::Continue);
        }
        // One choke point decides every refusal a Remote that stopped
        // answering makes: the question is only ever whether what this command
        // would do goes to an Origin nothing reaches.
        if let Some(origin) = self.command_origin(&command)
            && self.refuse_if_unreachable(&origin)
        {
            return Ok(ApplicationTransition::Continue);
        }
        match command {
            CommandId::ClearOrExit | CommandId::OpenContextMenuAt { .. }
                if self.state.has_text_selection() =>
            {
                let transition = self.invoke_semantic(SemanticCommandId::TextSelectionCopy)?;
                self.invoke_semantic(SemanticCommandId::TextSelectionClear)?;
                Ok(transition)
            }
            CommandId::Palette(input) => self.handle_palette(input),
            CommandId::QuestionnaireInsert(text) => {
                if let Some(questionnaire) = self.state.open_questionnaire().cloned() {
                    self.state.questionnaires.insert(&questionnaire, &text);
                }
                Ok(ApplicationTransition::Continue)
            }
            CommandId::QuestionnaireDelete => {
                self.state.questionnaires.delete();
                Ok(ApplicationTransition::Continue)
            }
            CommandId::SubmitSteer => Ok(self.submit_prompt(PromptDelivery::Steer)),
            CommandId::SubmitQueue => Ok(self.submit_prompt(PromptDelivery::Queue)),
            CommandId::InvokeSemantic(command) => self.invoke_semantic(command),
            CommandId::InvokeSemanticText(command, text) => {
                self.invoke_semantic(command.on_text(text))
            }
            CommandId::Wsl(command) => Ok(self.handle_wsl_command(command)),
            CommandId::Integrations(command) => Ok(self.handle_integrations_command(command)),
            CommandId::Issues(command) => Ok(self.handle_issues_command(command)),
            CommandId::Work(command) => Ok(self.handle_work_command(command)),
            CommandId::OnboardingSkipToWsl => {
                if self.state.onboarding.is_open() && self.state.wsl_escape_hatch() {
                    let transition = self.state.take_onboarding();
                    self.state.open_wsl();
                    Ok(transition)
                } else {
                    Ok(ApplicationTransition::Continue)
                }
            }
            CommandId::ServeToggleNetworkSharing => {
                self.state.serve_overlay.toggle_network_sharing();
                Ok(ApplicationTransition::Continue)
            }
            CommandId::ConnectToggleNetworkSharing => {
                self.state.connect_overlay.toggle_network_sharing();
                Ok(ApplicationTransition::Continue)
            }
            CommandId::ConnectTogglePairBackNetworkRead => {
                self.state.connect_overlay.toggle_pair_back_network_read();
                Ok(ApplicationTransition::Continue)
            }
            CommandId::ConnectTogglePairBackNetworkSharing => {
                self.state
                    .connect_overlay
                    .toggle_pair_back_network_sharing();
                Ok(ApplicationTransition::Continue)
            }
            CommandId::InsertConnectText(text) => {
                if self.state.model.invite_review().is_some() {
                    self.state.model.insert_invite_name(&text);
                } else {
                    self.state
                        .connect_overlay
                        .insert(&mut self.state.model.discovery, &text);
                }
                Ok(ApplicationTransition::Continue)
            }
            CommandId::DeleteConnectTextBackward => {
                if self.state.model.invite_review().is_some() {
                    self.state.model.backspace_invite_name();
                } else {
                    self.state
                        .connect_overlay
                        .delete_backward(&mut self.state.model.discovery);
                }
                Ok(ApplicationTransition::Continue)
            }
            CommandId::InsertServeInteractiveText(text) => {
                if let Some(session) = self.state.serve_overlay.interactive_mut() {
                    session.insert_text(&text);
                }
                Ok(ApplicationTransition::Continue)
            }
            CommandId::DeleteServeInteractiveTextBackward => {
                if let Some(session) = self.state.serve_overlay.interactive_mut() {
                    session.delete_backward();
                }
                Ok(ApplicationTransition::Continue)
            }
            CommandId::ActivateCompletion(mode) => {
                self.state.composer_completion.activate(mode);
                Ok(ApplicationTransition::Continue)
            }
            command @ (CommandId::ClearOrExit
            | CommandId::InsertText(_)
            | CommandId::PasteText(_)
            | CommandId::InsertNewline
            | CommandId::DeleteBackward
            | CommandId::DeleteForward
            | CommandId::MoveCursorLeft
            | CommandId::MoveCursorRight
            | CommandId::MoveCursorLineStart
            | CommandId::MoveCursorLineEnd
            | CommandId::ExtendSelectionLeft
            | CommandId::ExtendSelectionRight
            | CommandId::ExtendSelectionUp
            | CommandId::ExtendSelectionDown
            | CommandId::ExtendSelectionLineStart
            | CommandId::ExtendSelectionLineEnd
            | CommandId::SelectAll
            | CommandId::CutSelection
            | CommandId::HistoryPrevious
            | CommandId::HistoryNext) => Ok(self.handle_composer_command(command)),
            command @ (CommandId::ScrollTranscriptPageUp
            | CommandId::ScrollTranscriptPageDown
            | CommandId::FollowLatest) => self.handle_transcript_command(command),
            CommandId::WheelAt {
                position,
                direction,
            } => {
                self.state.wheel_at(position, direction);
                Ok(ApplicationTransition::Continue)
            }
            CommandId::PressAt {
                position,
                modifiers,
            } => {
                // The edge is a pointer surface only in the plain
                // Sidebar-beside-main state. Check it before any row,
                // composer, or Text Selection can claim the press; overlays
                // remain newer surfaces and keep their existing routing.
                if self.state.top_selection_overlay().is_none()
                    && !self.state.overlay_owns_input()
                    && self.state.sidebar.column_mut().hold_edge_at(position)
                {
                    self.invoke_semantic(SemanticCommandId::TextSelectionClear)?;
                    self.state.left_press = None;
                    let click = self.record_click(ClickTarget::SidebarEdge, position);
                    if click.count == 2 {
                        self.invoke_semantic(SemanticCommandId::SidebarWidthReset)?;
                    }
                    return Ok(ApplicationTransition::Continue);
                }
                // The Aside's edge answers on the same terms, beside an open
                // Session where the Aside stands.
                if self.state.top_selection_overlay().is_none()
                    && !self.state.overlay_owns_input()
                    && self.state.aside_is_present()
                    && self.state.aside.column_mut().hold_edge_at(position)
                {
                    self.invoke_semantic(SemanticCommandId::TextSelectionClear)?;
                    self.state.left_press = None;
                    let click = self.record_click(ClickTarget::AsideEdge, position);
                    if click.count == 2 {
                        self.invoke_semantic(SemanticCommandId::AsideWidthReset)?;
                    }
                    return Ok(ApplicationTransition::Continue);
                }
                self.invoke_semantic(SemanticCommandId::TextSelectionClear)?;
                let selection_anchor = self
                    .state
                    .selection_frames
                    .borrow()
                    .iter()
                    .rev()
                    .find(|frame| {
                        frame.area.contains(position)
                            && self.state.selection_surface_visible(frame.surface)
                    })
                    .and_then(|frame| {
                        frame
                            .cell(position)
                            .map(|cell| (cell, frame.epoch(), frame.surface))
                    })
                    .or_else(|| {
                        self.transcript_cell(position).map(|cell| {
                            (
                                cell,
                                self.state.transcript_cache.selection_epoch(),
                                SelectionSurface::Transcript,
                            )
                        })
                    });

                let composer_anchor = selection_anchor
                    .filter(|(_, _, surface)| *surface == SelectionSurface::Composer)
                    .and_then(|(cell, _, _)| {
                        self.state.composers().selection_frame()?.cell_range(cell)
                    });
                self.state.left_press = Some(LeftPress {
                    position,
                    modifiers,
                    pointer: position,
                    dragged: false,
                    outside_overlay: self
                        .state
                        .active_selection_overlay_area()
                        .is_some_and(|area| !area.contains(position)),
                    selection_anchor,
                    composer_anchor,
                });
                let click = self.record_click(
                    selection_anchor.map_or(ClickTarget::Blank, |(_, _, surface)| {
                        ClickTarget::Selection(surface)
                    }),
                    position,
                );
                if click.count >= 2
                    && click.target == ClickTarget::Selection(SelectionSurface::Transcript)
                {
                    self.invoke_semantic(SemanticInvocation {
                        id: if click.count == 2 {
                            SemanticCommandId::TextSelectionWord
                        } else {
                            SemanticCommandId::TextSelectionLine
                        },
                        subject: SemanticSubject::ScreenPosition(position),
                    })?;
                }
                Ok(ApplicationTransition::Continue)
            }
            CommandId::DragAt { position } => self.invoke_semantic(SemanticInvocation {
                id: SemanticCommandId::PointerDrag,
                subject: SemanticSubject::ScreenPosition(position),
            }),
            CommandId::ReleaseAt { position } => {
                if self.state.sidebar.column_mut().release_edge()
                    | self.state.aside.column_mut().release_edge()
                {
                    // Reset is decided by the press count. Release merely
                    // ends the held paint and cannot become a row click or a
                    // Text Selection copy.
                    self.state.left_press = None;
                    return Ok(ApplicationTransition::Continue);
                }
                if self
                    .state
                    .left_press
                    .as_ref()
                    .is_some_and(|press| press.outside_overlay)
                {
                    let press = self.state.left_press.take().expect("outside press exists");
                    return self.click(press.position, press.modifiers);
                }
                if self
                    .state
                    .left_press
                    .as_ref()
                    .is_some_and(|press| press.dragged)
                {
                    self.refresh_text_selection();
                    self.update_text_selection_drag(position, 0);
                    self.state.left_press = None;
                    return if self.state.model.settings().text_selection.copy
                        == TextSelectionCopy::Release
                    {
                        self.invoke_semantic(SemanticCommandId::TextSelectionCopy)
                    } else {
                        Ok(ApplicationTransition::Continue)
                    };
                }

                let Some(press) = self.state.left_press.take() else {
                    return Ok(ApplicationTransition::Continue);
                };
                let mut transition = ApplicationTransition::Continue;
                if !press.dragged && press.position == position {
                    transition = self.click(position, press.modifiers)?;
                }
                // A press that marked a word or Line made a selection the way a drag
                // does, so its release copies the way a drag's does; the copy
                // is what the release reports when both happen.
                if self.state.model.settings().text_selection.copy == TextSelectionCopy::Release
                    && self.state.text_selection.get().is_some_and(|selection| {
                        selection.granularity != SelectionGranularity::Cell
                    })
                {
                    let copy = self.invoke_semantic(SemanticCommandId::TextSelectionCopy)?;
                    if matches!(copy, ApplicationTransition::CopyToClipboard(_)) {
                        return Ok(copy);
                    }
                }
                Ok(transition)
            }
            CommandId::ClickAt { position } => self.handle_click(position),
            CommandId::OpenContextMenuAt { position } => {
                self.state.composer_menu.close();
                if self.state.model.workspace_picker().is_open() {
                    let show_icons = self.state.settings().appearance.show_icons;
                    self.state
                        .workspace_picker
                        .open_menu_at(position, show_icons);
                } else if !self.open_composer_menu_at(position) {
                    self.state
                        .sidebar
                        .open_menu_at(self.state.model.sidebar(), position);
                }
                Ok(ApplicationTransition::Continue)
            }
            command @ (CommandId::SelectPreviousCompletion
            | CommandId::SelectNextCompletion
            | CommandId::DismissCompletion
            | CommandId::ConfirmSelectedCompletion) => self.handle_completion_command(command),
            command @ (CommandId::InsertSessionSearch(_)
            | CommandId::DeleteSessionSearchBackward
            | CommandId::SelectPreviousSession
            | CommandId::SelectNextSession
            | CommandId::PagePreviousSessions
            | CommandId::PageNextSessions
            | CommandId::ToggleSessionScope
            | CommandId::SelectSession
            | CommandId::CloseSessionPicker) => Ok(self.handle_session_picker_command(command)),
            command @ (CommandId::InsertSidebarText(_) | CommandId::DeleteSidebarTextBackward) => {
                Ok(self.handle_sidebar_text_command(command))
            }
            command @ (CommandId::InsertModelSearch(_)
            | CommandId::DeleteModelSearchBackward
            | CommandId::SelectPreviousModel
            | CommandId::SelectNextModel
            | CommandId::PagePreviousModels
            | CommandId::PageNextModels
            | CommandId::SelectModel
            | CommandId::CloseModelPicker) => self.handle_model_picker_command(command),
            command @ (CommandId::InsertThemeSearch(_)
            | CommandId::DeleteThemeSearchBackward
            | CommandId::SelectPreviousTheme
            | CommandId::SelectNextTheme
            | CommandId::PagePreviousThemes
            | CommandId::PageNextThemes
            | CommandId::SelectTheme
            | CommandId::CloseThemePicker) => Ok(self.handle_theme_picker_command(command)),
            command @ (CommandId::InsertWorkspaceSearch(_)
            | CommandId::DeleteWorkspaceSearchBackward
            | CommandId::SelectPreviousWorkspace
            | CommandId::SelectNextWorkspace
            | CommandId::PagePreviousWorkspaces
            | CommandId::PageNextWorkspaces
            | CommandId::SelectWorkspace
            | CommandId::CloseWorkspacePicker) => self.handle_workspace_picker_command(command),
            command @ (CommandId::SelectPreviousSubagent
            | CommandId::SelectNextSubagent
            | CommandId::OpenSelectedSubagent
            | CommandId::StopSelectedSubagent
            | CommandId::CloseSubagentPicker) => self.handle_subagent_picker_command(command),
            CommandId::FocusSettingsPanelAt { column, screen_row } => {
                let read = self.state.settings_panel.focus_at(
                    column,
                    screen_row,
                    self.state.model.settings(),
                    &self.state.provider_inventory,
                );
                Ok(self.answer_availability_read(read))
            }
            CommandId::OpenQueuedPrompts => {
                self.invoke_semantic(SemanticCommandId::QueuedPromptsOpen)
            }
            command @ (CommandId::BeginLeader
            | CommandId::SelectPreviousQueuedPrompt
            | CommandId::SelectNextQueuedPrompt
            | CommandId::PromoteSelectedPrompt
            | CommandId::CancelSelectedPrompt
            | CommandId::RequestInterrupt
            | CommandId::ConfirmInterrupt
            | CommandId::CloseCommandMode) => Ok(self.handle_command_mode_command(command)),
        }
    }

    /// Commands that begin a Turn or retarget the Agent wait for an in-flight
    /// Agent Selection update instead of racing it. Choosing a Workspace, or a
    /// directory in the Directory Browser, is one of them: it opens the
    /// Landing, which takes over the Agent Selection from the Session being
    /// left. Choosing the Workspace Picker's Browse row only opens the
    /// browser, so it does not wait, and nor does a directory chosen for the
    /// list editor, which lands nowhere.
    fn defers_for_agent_selection(&self, command: &CommandId) -> bool {
        if !self.state.model.selection_update_pending() {
            return false;
        }
        match command {
            CommandId::SelectWorkspace => !self.state.model.workspace_picker().browse_is_selected(),
            CommandId::InvokeSemantic(SemanticCommandId::DirectoryBrowserChoose) => {
                self.state.browser_choice_lands()
            }
            command => matches!(
                command,
                CommandId::SubmitSteer
                    | CommandId::SubmitQueue
                    | CommandId::SelectSession
                    | CommandId::SelectModel
                    | CommandId::InvokeSemantic(SemanticCommandId::ModelOptionsApply)
            ),
        }
    }

    fn begin_pairing(&mut self, pin: Option<String>) -> ApplicationTransition {
        self.state.connect_overlay.open_invite_entry();
        let machines = self.state.model.start_discovery(false);
        if let Some(pin) = pin {
            self.state.model.expect_machine(pin);
        }
        self.state.close_composer_mode();
        ApplicationTransition::BeginPairing(machines)
    }

    /// Tries an Origin that has stopped answering again, now, rather than
    /// waiting its backoff out. It is this Client's own reading of what is
    /// recovering that says whether there is anything to try — not the
    /// Sidebar's, which knows only the Origins its chosen scope lists — so the
    /// banner above the composer and the `[unreachable]` row reach the retry
    /// on the very same terms.
    ///
    /// Where a Relay needs a login for the Origin to be reached, trying again
    /// cannot help until there is one, so the offer leads to that login
    /// instead — what `relay.login` does naming that Relay — and the Origin
    /// is tried again on its own schedule meanwhile.
    fn retry_origin(&mut self, outlook: Outlook) -> ApplicationTransition {
        if !self.state.is_unreachable(&outlook) {
            return ApplicationTransition::Continue;
        }
        use shaman_client_model::relays::{RecoveryAction, RelayRemedy};
        match self.state.recovery_action(&outlook) {
            RecoveryAction::PairAgain => {
                let pin = outlook
                    .remote_name()
                    .and_then(|name| self.state.model.remotes().named(name))
                    .map(|remote| remote.fingerprint.clone());
                self.begin_pairing(pin)
            }
            RecoveryAction::Relay {
                address,
                remedy: RelayRemedy::Review,
            } => {
                self.state.close_composer_mode();
                ApplicationTransition::ListRelays(self.state.relay_overlay.review_at(address))
            }
            RecoveryAction::Relay { address, .. } => self.log_in_at_relay(address),
            RecoveryAction::Details { .. } => {
                self.state.close_composer_mode();
                self.state
                    .connect_overlay
                    .open_for(&mut self.state.model.discovery, outlook);
                ApplicationTransition::BeginConnecting
            }
            RecoveryAction::Retry => ApplicationTransition::RetryCatalogOrigin(
                self.state.model.sidebar_mut().retry_origin(outlook),
            ),
        }
    }

    /// What the identity modal's button pressed asks for.
    fn take_identity_choice(&mut self, choice: IdentityChoice) -> ApplicationTransition {
        match choice {
            IdentityChoice::Nothing => ApplicationTransition::Continue,
            IdentityChoice::Retry(interrupted) => self.use_identity_again(interrupted),
            IdentityChoice::Act { request, act } => ApplicationTransition::ActOnIdentity {
                request,
                act,
                review: self.state.model.reviewed_identity(),
            },
        }
    }

    /// Maps an inline [`IdentityStepAction`] into the corresponding transition,
    /// preserving overlay state and explaining cancellation in place.
    fn take_identity_step_action(&mut self, action: IdentityStepAction) -> ApplicationTransition {
        match action {
            IdentityStepAction::ServingChanged { overlay, result } => {
                let failed = result.is_err();
                self.state.identity_step_notice = Some((
                    overlay,
                    result.map_or_else(|message| message, |()| "Serving enabled.".into()),
                    failed,
                ));
                ApplicationTransition::Continue
            }
            IdentityStepAction::Completed(done) => {
                self.state.identity_step_notice = Some((done.overlay, done.notice, false));
                if done.resume == IdentityUse::EnableServing {
                    self.state.model.review_serving(done.overlay);
                    return ApplicationTransition::Continue;
                }
                self.use_identity_again(done.resume)
            }
            IdentityStepAction::Nothing => ApplicationTransition::Continue,
            IdentityStepAction::PrepareInvite(review) => ApplicationTransition::BeginServing {
                request: self.state.begin_invite(),
                review,
            },
            IdentityStepAction::Activate => ApplicationTransition::ActivateServing,
            IdentityStepAction::TurnOffServing => ApplicationTransition::TurnOffServingForIdentity,
            IdentityStepAction::RetryProbe => ApplicationTransition::RetryFirstUseIdentityProbe,
            IdentityStepAction::Prepare(target) => {
                ApplicationTransition::PrepareFirstUseIdentity(target)
            }
            IdentityStepAction::Cancelled {
                overlay,
                explanation,
            } => {
                self.state.identity_step_notice = Some((overlay, explanation.to_owned(), true));
                ApplicationTransition::Continue
            }
        }
    }

    fn setup_identity(
        &mut self,
        overlay: RequestingOverlay,
        resume: IdentityUse,
    ) -> ApplicationTransition {
        self.state.identity_step_notice = None;
        if let IdentityUse::LoginSelected(address, _)
        | IdentityUse::LoginFromServe(address)
        | IdentityUse::LoginFromConnect(address) = &resume
        {
            self.state.model.defer_relay_login(
                address,
                matches!(&resume, IdentityUse::LoginSelected(_, true)),
            );
        }
        let action = self.state.model.start_identity_step(overlay, resume);
        if action == IdentityStepAction::RetryProbe {
            ApplicationTransition::BeginFirstUseIdentity
        } else {
            self.take_identity_step_action(action)
        }
    }

    fn start_login(&mut self, act: Option<RelayLoginAct>) -> ApplicationTransition {
        if let Some(RelayLoginAct::Begin {
            address, afresh, ..
        }) = &act
            && self.state.needs_first_use_identity()
        {
            self.state.relay_overlay.defer_login();
            return self.setup_identity(
                RequestingOverlay::Relay,
                IdentityUse::LoginSelected(address.clone(), *afresh),
            );
        }
        relay_login_transition(act)
    }

    fn open_serving(&mut self) {
        self.state.close_composer_mode();
        self.state.model.reveal_invite(false);
        self.state.serve_overlay.open();
    }

    /// Settings opens the peer list passively. Both routes check the local
    /// identity before preparing an invite, including a replacement.
    fn start_serve_action(&mut self, action: IdentityUse) -> ApplicationTransition {
        if let Some(refused) = self
            .state
            .model
            .identity_standing()
            .filter(|standing| standing.release_build)
            .and_then(|standing| standing.runtime_permanent_failure.clone())
        {
            self.state
                .open_identity_problem(Some(Box::new(refused)), action);
            ApplicationTransition::Continue
        } else if self.state.needs_first_use_identity() {
            self.setup_identity(RequestingOverlay::Serve, action)
        } else if action == IdentityUse::IssueInvite {
            let live = self.state.model.live_serial(self.state.invite_now());
            self.state
                .with_serve_ways(|overlay, ways| overlay.reviewed_request(ways, live))
                .map_or(ApplicationTransition::Continue, |(request, issuance)| {
                    if self
                        .state
                        .model
                        .track_issuance(request.issuance_id(), &issuance)
                    {
                        ApplicationTransition::IssueInvite { request, issuance }
                    } else {
                        ApplicationTransition::Continue
                    }
                })
        } else {
            self.use_identity_again(action)
        }
    }

    /// Tries again the use of the identity key `interrupted` names, now its
    /// problem is put right: the reader lands where they were going.
    fn use_identity_again(&mut self, interrupted: IdentityUse) -> ApplicationTransition {
        match interrupted {
            // The view stands beneath already, and reads nothing of the key.
            IdentityUse::Create => ApplicationTransition::Continue,
            IdentityUse::EnableServing => {
                self.state.model.review_serving(RequestingOverlay::Settings);
                ApplicationTransition::Continue
            }
            IdentityUse::PrepareInvite => self
                .state
                .connect_overlay
                .begin_prepare(self.state.model.take_invite_for_verification())
                .or_else(|| self.state.connect_overlay.retry_prepare())
                .map_or(ApplicationTransition::Continue, |(request, prepare)| {
                    ApplicationTransition::PrepareInvite { request, prepare }
                }),
            IdentityUse::InteractiveDesktop => self
                .state
                .serve_overlay
                .open_interactive(self.state.invite_now(), &self.state.model)
                .map_or_else(
                    |error| {
                        self.state.serve_overlay.set_view_error(error);
                        ApplicationTransition::Continue
                    },
                    ApplicationTransition::OpenInteractiveDesktop,
                ),
            IdentityUse::InteractiveLaptop => self
                .state
                .connect_overlay
                .interactive_mut()
                .and_then(|session| session.confirm_relay(&self.state.model))
                .map_or(
                    ApplicationTransition::Continue,
                    ApplicationTransition::StartInteractiveLaptop,
                ),
            IdentityUse::LoginSelected(ref address, _)
            | IdentityUse::LoginFromServe(ref address)
            | IdentityUse::LoginFromConnect(ref address)
                if self.state.model.resume_relay_login(address).is_none() =>
            {
                ApplicationTransition::Continue
            }
            IdentityUse::LoginSelected(address, afresh) => {
                relay_login_transition(self.state.relay_overlay.resume_login(address, afresh))
            }
            IdentityUse::LoginFromServe(address) => relay_login_transition(
                self.state
                    .relay_overlay
                    .log_in_for(RelaySurface::Serve, &address),
            ),
            IdentityUse::LoginFromConnect(address) => relay_login_transition(
                self.state
                    .relay_overlay
                    .log_in_for(RelaySurface::Connect, &address),
            ),
            IdentityUse::Serve => {
                if !self.state.settings().serving.enabled {
                    self.state.model.review_serving(RequestingOverlay::Serve);
                    return ApplicationTransition::Continue;
                }
                ApplicationTransition::BeginServing {
                    request: self.state.begin_invite(),
                    review: Box::new(self.state.model.serving_review()),
                }
            }
            // The previous confirmation predates setup or recovery. Keep the
            // selected ways for review and require a fresh press of Enter.
            IdentityUse::IssueInvite => ApplicationTransition::Continue,
            IdentityUse::Redeem => self.state.connect_overlay.begin_redemption().map_or(
                ApplicationTransition::Continue,
                |(request, redemption)| ApplicationTransition::RedeemInvite {
                    request,
                    redemption,
                },
            ),
            IdentityUse::RelayLogin(address) => self.log_in_at_relay(address),
        }
    }

    /// Leads to a login at the Relay at `address` whatever else is open: the
    /// Relay list opens on it, and logs in there.
    fn log_in_at_relay(&mut self, address: String) -> ApplicationTransition {
        match self.state.relay_overlay.log_in_at(address) {
            RelayLoginLead::Now(act) => self.start_login(act),
            RelayLoginLead::Listing(request) => {
                self.state.close_composer_mode();
                ApplicationTransition::ListRelays(request)
            }
        }
    }

    /// Refuses, where the reader can see it, work that was bound for a Remote
    /// that has stopped answering, and answers whether it did. Every refusal a
    /// lost Remote makes is decided here and nowhere else, so a key, a slash,
    /// a pointer and a Sidebar row all get the same answer.
    fn refuse_if_unreachable(&mut self, origin: &Outlook) -> bool {
        let Some(refusal) = self.state.model.connection().unreachable_refusal(origin) else {
            return false;
        };
        self.say_refusal(origin, refusal);
        true
    }

    /// Refuses `command`, where the reader can see it, where the Server its
    /// work is bound for does not let this side do it, and answers whether it
    /// did. What changes a Session or a Workspace it names is refused as every
    /// such act is ([`Self::refuse_act_on`]). The Usage Metrics view opens
    /// whatever is allowed, and says so itself.
    fn refuse_if_not_allowed(
        &mut self,
        command: SemanticCommandId,
        subject: &SemanticSubject,
    ) -> bool {
        if matches!(
            command,
            SemanticCommandId::MetricsShow | SemanticCommandId::MetricsRefresh
        ) {
            return false;
        }
        match subject {
            SemanticSubject::Session(SessionReference { origin, .. })
            | SemanticSubject::Origin(origin)
            | SemanticSubject::Workspace { origin, .. } => {
                operates_sessions(command) && self.refuse_act_on(origin)
            }
            _ => {
                let Some(why) = self.state.model.why_command_not_allowed(command) else {
                    return false;
                };
                self.state.close_composer_mode();
                let origin = self.state.model.open_origin().clone();
                self.say_refusal(&origin, why);
                true
            }
        }
    }

    /// Refuses an act on a Session or a Workspace of `origin` as the model
    /// does, saying why in whatever stands over the composer line too, and
    /// answers whether it did.
    fn refuse_act_on(&mut self, origin: &Outlook) -> bool {
        if !self.state.model.refuse_act_on(origin) {
            return false;
        }
        self.state.close_composer_mode();
        if let Some(why) = self.state.model.composer_line().map(str::to_owned) {
            self.say_refusal(origin, why);
        }
        true
    }

    /// Says `refusal`, of what was asked of `origin`, where the reader is
    /// looking.
    fn say_refusal(&mut self, origin: &Outlook, refusal: String) {
        // The Directory Browser and the Workspace Picker each stand over the
        // Landing and keep the keys, so what either asked for is refused
        // inside it, where the reader is looking; the Landing goes on saying
        // it once that overlay closes.
        if self.state.model.directory_browser().is_open() {
            self.state
                .model
                .directory_browser_mut()
                .refuse(refusal.clone());
        }
        if self.state.model.workspace_picker().is_open() {
            self.state
                .model
                .workspace_picker_mut()
                .refuse(refusal.clone());
        }
        if self.state.model.worktree_picker().open {
            self.state
                .model
                .worktree_picker_mut()
                .refuse(refusal.clone());
        }
        // The Usage Metrics view covers the whole frame, so it says so itself,
        // and leaves nothing behind for the screen it returns to.
        if self.state.metrics_view.is_open() {
            self.state
                .metrics_view
                .refuse_showing(origin.clone(), MetricsReadRefusal::Failed(refusal));
            return;
        }
        self.state.model.say(refusal);
    }

    /// Asks the shared model whether `command` can act right now in the TUI.
    fn command_availability(&self, command: SemanticCommandId) -> CommandAvailability {
        self.state
            .with_availability(|context| self.state.model.command_availability(command, context))
    }

    fn refuse_pending_selection(&mut self, command: SemanticCommandId) -> bool {
        self.state.model.selection_update_pending()
            && matches!(
                command,
                SemanticCommandId::SessionList
                    | SemanticCommandId::SessionNew
                    | SemanticCommandId::SessionSidekick
            )
            && self.refuse_if_unavailable(command)
    }

    /// Refuses `command` on the composer line with the shared model's sentence
    /// when it cannot act, closing any composer mode (such as Leader) first,
    /// and answers whether it was refused.
    fn refuse_if_unavailable(&mut self, command: SemanticCommandId) -> bool {
        let CommandAvailability::Unavailable(reason) = self.command_availability(command) else {
            return false;
        };
        self.state.close_composer_mode();
        self.state.model.say(reason);
        true
    }

    /// The Origin a command's work is bound for, if it is bound for one.
    ///
    /// A command that only moves what the Client already holds — reading a
    /// Transcript, walking the Sidebar, Settings, Themes, turning the Outlook,
    /// leaving — answers `None`, because nothing it does has to reach a
    /// Server. The rest answer the Origin they would act on: the Session's own
    /// where the command names one, and otherwise the Outlook's, since that is
    /// the Server everything which acts or begins answers for.
    fn command_origin(&self, command: &CommandId) -> Option<Outlook> {
        match command {
            // A Prompt is delivered to the Session it was written for, or
            // begins one on the Server the Outlook is turned toward.
            CommandId::SubmitSteer | CommandId::SubmitQueue => {
                Some(self.state.model.open().reference().map_or_else(
                    || self.state.model.outlook().clone(),
                    |open| open.origin.clone(),
                ))
            }
            // A picker's choice is applied on the Server it was fetched from.
            CommandId::SelectModel | CommandId::SelectWorkspace => {
                Some(self.state.model.outlook().clone())
            }
            // Interrupting a Turn, and promoting or withdrawing a Prompt it
            // has not started, are all asked of the Session's own Server.
            CommandId::RequestInterrupt
            | CommandId::ConfirmInterrupt
            | CommandId::PromoteSelectedPrompt
            | CommandId::CancelSelectedPrompt => self
                .state
                .model
                .open()
                .reference()
                .map(|open| open.origin.clone()),
            // A semantic command is refused in `invoke_semantic`, where the
            // subject it names is known — and where a Sidebar row or a menu
            // item reaches it without passing through here at all.
            _ => None,
        }
    }

    /// The Origin a semantic command acts on, if its work goes to a Server at
    /// all. The subject decides which Origin: a command naming a Session, an
    /// Origin, or a Workspace acts on that one, and everything else acts on
    /// the Outlook's.
    fn semantic_origin(&self, id: SemanticCommandId, subject: &SemanticSubject) -> Option<Outlook> {
        if super::commands::descriptor(id).reach != super::commands::SemanticReach::Origin {
            return None;
        }
        // A directory chosen for the list editor is an entry of its draft,
        // which asks nothing of any Server.
        if id == SemanticCommandId::DirectoryBrowserChoose && !self.state.browser_choice_lands() {
            return None;
        }
        Some(match subject {
            SemanticSubject::Session(reference) => reference.origin.clone(),
            SemanticSubject::Origin(outlook) => outlook.clone(),
            SemanticSubject::Workspace { origin, .. } => origin.clone(),
            _ => self.state.model.outlook().clone(),
        })
    }

    /// Handles the composer editing commands routed here; any other command
    /// leaves the composer untouched.
    fn handle_composer_command(&mut self, command: CommandId) -> ApplicationTransition {
        let may_retry_skills =
            matches!(&command, CommandId::InsertText(text) if text.as_str() == "$");
        match command {
            CommandId::ClearOrExit => {
                let key = self.state.composer_key();
                if self.state.composers().is_empty(key) {
                    return ApplicationTransition::Exit;
                }
                self.state
                    .edit_composer(|composers, key| composers.clear(key));
            }
            CommandId::InsertText(text) => self
                .state
                .edit_composer(|composers, key| composers.insert(key, &text)),
            CommandId::PasteText(text) => self.state.paste_into_composer(&text),
            CommandId::InsertNewline => self
                .state
                .edit_composer(|composers, key| composers.insert(key, "\n")),
            // With nothing left in the Landing's composer to delete, what the
            // next Session begins from is what stands before the caret.
            CommandId::DeleteBackward
                if self.state.landing_begins_from_something()
                    && self.state.composers().is_empty(DraftKey::Landing) =>
            {
                self.state.detach_from_landing();
            }
            CommandId::DeleteBackward => self
                .state
                .edit_composer(|composers, key| composers.delete_backward(key)),
            CommandId::DeleteForward => self
                .state
                .edit_composer(|composers, key| composers.delete_forward(key)),
            command @ (CommandId::ExtendSelectionLeft
            | CommandId::ExtendSelectionRight
            | CommandId::ExtendSelectionUp
            | CommandId::ExtendSelectionDown
            | CommandId::ExtendSelectionLineStart
            | CommandId::ExtendSelectionLineEnd) => {
                let motion = match command {
                    CommandId::ExtendSelectionLeft => SelectionMotion::Left,
                    CommandId::ExtendSelectionRight => SelectionMotion::Right,
                    CommandId::ExtendSelectionUp => SelectionMotion::Up,
                    CommandId::ExtendSelectionDown => SelectionMotion::Down,
                    CommandId::ExtendSelectionLineStart => SelectionMotion::LineStart,
                    CommandId::ExtendSelectionLineEnd => SelectionMotion::LineEnd,
                    _ => unreachable!(),
                };
                self.state.text_selection.set(None);
                self.state
                    .navigate_composer(|composers, key| composers.extend_selection(key, motion));
            }
            CommandId::SelectAll => {
                let key = self.state.composer_key();
                if self.state.composers_mut().select_all(key) {
                    self.state.text_selection.set(None);
                    self.state.sync_composer_completion();
                }
            }
            CommandId::CutSelection => {
                let mut copied = None;
                self.state.edit_composer(|composers, key| {
                    copied = composers.cut_selection(key);
                });
                if let Some(text) = copied {
                    return ApplicationTransition::CopyToClipboard(text.into());
                }
            }
            CommandId::MoveCursorLeft => self
                .state
                .navigate_composer(|composers, key| composers.move_left(key)),
            CommandId::MoveCursorRight => self
                .state
                .navigate_composer(|composers, key| composers.move_right(key)),
            CommandId::MoveCursorLineStart => self
                .state
                .navigate_composer(|composers, key| composers.move_line_start(key)),
            CommandId::MoveCursorLineEnd => self
                .state
                .navigate_composer(|composers, key| composers.move_line_end(key)),
            CommandId::HistoryPrevious => {
                return self
                    .state
                    .restore_composer_history(|composers, key| composers.history_previous(key));
            }
            // Down serves the composer first — caret movement within the
            // draft, then the history walk — and the Subagent Picker takes
            // exactly the key's one free meaning: Down at rest, which today
            // does nothing. With nothing to browse the open ask leaves the
            // view put, so the key stays as inert as it was.
            CommandId::HistoryNext => {
                if self.state.composer_down_is_inert() {
                    self.state.composers_mut().clear_selections();
                    self.state.open_subagent_picker();
                } else {
                    return self
                        .state
                        .restore_composer_history(|composers, key| composers.history_next(key));
                }
            }
            _ => {}
        }
        if may_retry_skills && let Some(request) = self.state.skill_catalog_retry_request() {
            return ApplicationTransition::RefreshSkills(request);
        }
        ApplicationTransition::Continue
    }

    /// Handles the transcript navigation commands routed here; any other
    /// command leaves the viewport where it is.
    fn handle_transcript_command(&mut self, command: CommandId) -> Result<ApplicationTransition> {
        match command {
            CommandId::ScrollTranscriptPageUp => {
                self.state.navigate_transcript_page(ScrollDirection::Up);
            }
            CommandId::ScrollTranscriptPageDown => {
                self.state.navigate_transcript_page(ScrollDirection::Down);
            }
            CommandId::FollowLatest => self.state.follow_latest(),
            _ => {}
        }
        Ok(ApplicationTransition::Continue)
    }

    /// Answers a click at one cell of the frame, asking the layers in the
    /// order they were drawn: the Sidebar owns the columns it drew, and a
    /// click it does not claim reaches the composer or Transcript beside it.
    fn handle_click(&mut self, position: Position) -> Result<ApplicationTransition> {
        // `/update` stands over everything but the Usage Metrics view: a press
        // on one of its actions, or on a button of the confirmation, runs
        // what its key does, and one anywhere else inside it moves nothing.
        if self.state.update.is_open() && !self.state.metrics_view.is_open() {
            return match self.state.update.targets.at(position) {
                Some(super::update::UpdateTarget::Command(command)) => {
                    self.invoke_semantic(command)
                }
                Some(super::update::UpdateTarget::Link(url)) => {
                    Ok(ApplicationTransition::OpenHyperlink(url))
                }
                None => Ok(ApplicationTransition::Continue),
            };
        }
        if self.state.wsl_is_open() && !self.state.metrics_view.is_open() {
            return match self.state.wsl.targets.at(position) {
                Some(target) => {
                    Ok(self.handle_wsl_command(super::wsl::WslInputCommand::Pointer(target)))
                }
                None => Ok(ApplicationTransition::Continue),
            };
        }
        if self.state.connect_overlay.is_open()
            && self.state.platform == shaman_client_model::chord::Platform::Windows
            && self
                .state
                .connect_overlay
                .wsl_shortcut_target
                .at(position)
                .is_some()
        {
            return self.invoke_semantic(SemanticCommandId::WslOpen);
        }
        if let Some(pressed) = self.press_pointer_list(position) {
            return pressed;
        }
        // The identity modal stands over everything. A press on one of its
        // buttons takes it as its key would; one elsewhere inside it moves
        // nothing; and one outside it never reaches here, since
        // `PointerClick` already turned it into the Escape that cancels it —
        // which an act awaiting the Server's answer stands through.
        if self.state.identity_modal.is_open() {
            let choice = match self.state.identity_modal.press_at(position) {
                Some(IdentityPress::Cancel) => {
                    self.state.identity_modal.cancel();
                    IdentityChoice::Nothing
                }
                Some(press) => self.state.identity_modal.press(press),
                None => IdentityChoice::Nothing,
            };
            return Ok(self.take_identity_choice(choice));
        }
        // The rename dialog stands over everything, the Icon Picker included,
        // since it is opened over a Session the way the picker is and never
        // from inside one. A press on its derive affordance asks for a
        // proposal, the command its key invokes; one elsewhere inside it
        // moves nothing, and one outside it never reaches here, since
        // `PointerClick` already turned it into the Escape that closes it.
        if self.state.rename_dialog.is_open() {
            return match self.state.rename_dialog.press_at(position) {
                RenamePress::Derive => self.invoke_semantic(SemanticCommandId::RenameDerive),
                RenamePress::Inside | RenamePress::Outside => Ok(ApplicationTransition::Continue),
            };
        }
        // The Icon Picker stands over everything below while it is up, so it
        // answers first, ahead of even the Subagent Picker: a press on one of
        // its cells chooses the glyph it names — the same command Enter
        // invokes — and a press anywhere else puts the picker away without
        // choosing, since it has no clear action to fall back on.
        if self.state.icon_picker.is_open() {
            return Ok(match self.state.icon_picker.hit(position) {
                Some(name) => {
                    self.state.icon_picker.focus(name);
                    self.choose_icon()
                }
                None => {
                    self.close_icon_picker();
                    ApplicationTransition::Continue
                }
            });
        }
        // The Directory Browser stands over the Workspace Picker and the
        // Landing while it is up. A press on one of its rows puts focus there
        // and opens or closes the row through the command Space invokes, and
        // a second press on that row within the double-press interval
        // chooses it through the command Enter invokes, so the choice waits
        // and is refused exactly as Enter's is. A press anywhere else inside
        // its box moves nothing; one outside it never reaches here, since
        // `PointerClick` already turned it into the Escape that closes it.
        if self.state.model.directory_browser().is_open() {
            let repeats = self.state.last_click.is_some_and(|click| click.count >= 2);
            return match self.state.directory_browser.press_at(
                self.state.model.directory_browser_mut(),
                position,
                repeats,
            ) {
                Some(command) => self.invoke_semantic(command),
                None => Ok(ApplicationTransition::Continue),
            };
        }
        if self
            .state
            .model
            .workspace_picker()
            .description_editor_is_open()
        {
            return Ok(ApplicationTransition::Continue);
        }
        if self.state.workspace_picker.menu_is_open() {
            if self.state.workspace_picker.menu_hit(position) {
                return self.activate_workspace_picker_menu();
            }
            return Ok(ApplicationTransition::Continue);
        }
        if self.state.composer_menu.is_open() {
            if self.state.composer_menu.hit(position) {
                return self.activate_composer_menu();
            }
            return Ok(ApplicationTransition::Continue);
        }
        if self.state.model.workspace_picker().is_open() {
            if self
                .state
                .workspace_picker
                .row_hit(self.state.model.workspace_picker_mut(), position)
            {
                return self.handle_command(CommandId::SelectWorkspace);
            }
            return Ok(ApplicationTransition::Continue);
        }
        // The Subagent Picker stands over everything below while it is up, so
        // it answers first: a press on one of its rows opens the Subagent the
        // row names — the same command Enter invokes — and a press anywhere
        // else puts the picker away, as it does for the Sidebar's menu.
        if self.state.subagent_picker.is_open() {
            let pressed = self.state.subagent_picker.hit(position);
            self.state.subagent_picker.close();
            return match pressed {
                Some(session) => {
                    self.invoke_semantic(SemanticCommandId::SubagentOpen.on_session(session))
                }
                None => Ok(ApplicationTransition::Continue),
            };
        }
        let press = self
            .state
            .sidebar
            .press_at(self.state.model.sidebar(), position);
        if press != SidebarPress::Elsewhere {
            return self.answer_sidebar_press(press);
        }
        // An Aside entry opens the Session it stands for without taking the
        // keys, as a Sidebar row does; the rest of the Aside answers nothing.
        match self.state.aside.press_at(position) {
            AsidePress::Elsewhere => {}
            AsidePress::Inert => return Ok(ApplicationTransition::Continue),
            AsidePress::Invoke(invocation) => return self.invoke_semantic(invocation),
        }
        // The header draws the open Session's Icon as its own leading span
        // only while Icons are shown and the Session has one to draw, so a
        // press over that blank space when either is untrue hits nothing
        // recorded here and falls through like any other press.
        let header_icon = self.state.header_icon_area.borrow().clone();
        if let Some(icon) = header_icon
            && icon.contains(position)
            && let Some(session) = self.state.model.open().reference().cloned()
        {
            return self.invoke_semantic(SemanticCommandId::SessionIconChoose.on_session(session));
        }
        // The Title beside it is the way into renaming the open Session.
        let header_title = self.state.header_title_area.borrow().clone();
        if let Some(title) = header_title
            && title.contains(position)
            && let Some(session) = self.state.model.open().reference().cloned()
        {
            return self.invoke_semantic(SemanticCommandId::SessionRename.on_session(session));
        }
        // A reading that is a way in — beneath the Landing's composer, in the
        // Session header, or in either footer — leads into the surface that
        // changes it, invoked as that surface's own command is.
        let reading = self
            .state
            .pointable_readings
            .borrow()
            .iter()
            .find(|(span, _)| span.contains(position))
            .map(|(_, invocation)| invocation.clone());
        if let Some(invocation) = reading {
            return self.invoke_semantic(invocation);
        }
        // The name of a Sidekick that sent a queued Prompt leads into its
        // Session, as the heading of a Prompt it sent does in the Transcript.
        let named = self
            .state
            .queued_sidekick_names
            .borrow()
            .iter()
            .find(|(name, _)| name.contains(position))
            .map(|(_, sidekick)| *sidekick);
        if let Some(sidekick) = named
            && let Some(session) = self.state.reference_in_current_origin(sidekick)
        {
            return self.invoke_semantic(SemanticCommandId::SidekickOpen.on_session(session));
        }
        // The Notice's pointer at logging in at a Relay, which leads to the
        // very login `/relay` begins there.
        let notice = self.state.relay_notice_area.borrow().clone();
        if let Some((affordance, invocation)) = notice
            && affordance.contains(position)
        {
            return self.invoke_semantic(invocation);
        }
        // The banner's retry, which is the same command the Sidebar's
        // `[unreachable]` row invokes and names the same Origin.
        let banner = self.state.unreachable_banner_area.borrow().clone();
        if let Some(affordance) = banner
            && affordance.contains(position)
        {
            let origin = self.state.model.open_origin().clone();
            return self.invoke_semantic(SemanticCommandId::RemoteRetry.on_origin(origin));
        }
        // A thumbnail is drawn over the rows of the composer or Transcript it
        // stands in, so it answers before either of them.
        if let Some(invocation) = self.state.attachment_previews.press_at(position) {
            return self.invoke_semantic(invocation);
        }
        if let Some(target) = self
            .state
            .composers()
            .hit(self.state.composer_key(), position)
        {
            return self.invoke_semantic(SemanticInvocation {
                id: SemanticCommandId::ComposerPlaceCursor,
                subject: SemanticSubject::ComposerCursor(target),
            });
        }
        if let Some(target) = self.state.transcript_references.at(position) {
            return self.invoke_semantic(SemanticInvocation {
                id: SemanticCommandId::HyperlinkOpen,
                subject: SemanticSubject::Reference(target),
            });
        }
        if let Some(target) = self.transcript_hyperlink(position) {
            return self.invoke_semantic(SemanticCommandId::HyperlinkOpen.on_hyperlink(target));
        }
        if let Some(diagram) = self.state.diagram_toggle_at(position) {
            return self
                .invoke_semantic(SemanticCommandId::DiagramSourceToggle.on_diagram(diagram));
        }
        if let Some(invocation) = self.state.toggle_disclosure_at(position) {
            return self.invoke_semantic(invocation);
        }
        // Whatever else of the main view was pressed — the Transcript, the
        // composer's frame, the space between them — is the reader turning
        // back to it, so the keys go to the composer. A press on either side
        // column's blank space is that column's, and moves nothing.
        let in_column = [self.state.sidebar.column(), self.state.aside.column()]
            .iter()
            .any(|column| {
                column
                    .drawn_area()
                    .is_some_and(|area| area.contains(position))
            });
        if in_column {
            return Ok(ApplicationTransition::Continue);
        }
        self.invoke_semantic(SemanticCommandId::ComposerFocus)
    }

    fn toggle_diagram_source(&mut self, subject: SemanticSubject) {
        self.state.close_composer_mode();
        match subject {
            SemanticSubject::Diagram(DiagramTarget::Issue(id)) => {
                self.state.issues.toggle_diagram_source(id);
            }
            SemanticSubject::Diagram(DiagramTarget::Transcript(id)) => {
                if let Some(session) = self.state.model.open().reference().cloned() {
                    self.state
                        .ensure_interaction(session)
                        .diagrams
                        .toggle_source(id);
                }
            }
            _ if self.state.model.issues().is_open() => {
                self.state.issues.toggle_active_diagram();
            }
            _ => {
                let Some(session) = self.state.model.open().reference().cloned() else {
                    return;
                };
                let target =
                    self.state
                        .session_interactions
                        .get(&session)
                        .and_then(|interaction| {
                            interaction
                                .viewport
                                .borrow()
                                .as_ref()
                                .and_then(TranscriptViewport::active_diagram_toggle)
                        });
                if let Some(id) = target {
                    self.state
                        .ensure_interaction(session)
                        .diagrams
                        .toggle_source(id);
                }
            }
        }
    }

    /// Answers what one press of the Sidebar came to. A press mints no
    /// behavior of its own, so all that is left is to invoke the command it
    /// named.
    fn answer_sidebar_press(&mut self, press: SidebarPress) -> Result<ApplicationTransition> {
        match press {
            SidebarPress::Invoke(invocation) => self.invoke_semantic(invocation),
            SidebarPress::NewSession => self.new_session_from_sidebar(),
            SidebarPress::Answered | SidebarPress::Elsewhere => Ok(ApplicationTransition::Continue),
        }
    }

    /// Turns the Outlook toward `outlook`, whose Landing says why none of its
    /// Sessions are listed; where it is turned there already, its Landing.
    fn face_outlook(&mut self, outlook: Outlook) -> ApplicationTransition {
        self.state
            .sidebar
            .hand_back_keys(self.state.model.sidebar());
        if *self.state.model.outlook() == outlook {
            return self.open_landing();
        }
        self.state.turn_outlook(outlook.clone());
        ApplicationTransition::TurnOutlook {
            outlook,
            catalog_origins: self.state.catalog_origins(),
        }
    }

    /// Opens the Landing for the Sidebar's new-Session affordance by invoking
    /// `/new` itself, so it is refused exactly where `/new` is. Only a Landing
    /// that opened takes the keys from the Sidebar, the reader being done
    /// choosing as they are when a Session opens: a refusal leaves the query,
    /// the selector, and row focus exactly as they stood.
    fn new_session_from_sidebar(&mut self) -> Result<ApplicationTransition> {
        let transition = self.invoke_semantic(SemanticCommandId::SessionNew)?;
        if transition == ApplicationTransition::DetachSession {
            self.state
                .sidebar
                .hand_back_keys(self.state.model.sidebar());
        }
        Ok(transition)
    }

    /// The Worktree Selector's commands. Choosing a row concludes as the
    /// purpose the selector was opened for says.
    fn handle_worktree_command(&mut self, command: SemanticCommandId) -> ApplicationTransition {
        match command {
            SemanticCommandId::WorktreeRemove | SemanticCommandId::WorktreeForceRemove => {
                let force = command == SemanticCommandId::WorktreeForceRemove;
                match self
                    .state
                    .model
                    .worktree_picker_mut()
                    .request_removal(force, " (F)")
                {
                    Some(WorktreeRemovalAsk::Preview { request_id, target }) => {
                        return ApplicationTransition::PreviewCheckoutRemoval {
                            request_id,
                            target,
                        };
                    }
                    Some(WorktreeRemovalAsk::Remove {
                        request_id,
                        request,
                    }) => {
                        return ApplicationTransition::RemoveCheckout {
                            request_id,
                            request,
                        };
                    }
                    None => {}
                }
            }
            SemanticCommandId::WorktreeList => {
                if self.refuse_if_unavailable(SemanticCommandId::WorktreeList) {
                    return ApplicationTransition::Continue;
                }
                if self.state.resolving_workspace().is_some() {
                    return ApplicationTransition::Continue;
                }
                self.state
                    .model
                    .worktree_picker_mut()
                    .open(DestinationPurpose::Landing);
                self.state.model.worktree_picker_mut().offer_pull_requests();
                self.state.worktree_picker.window.open();
                self.state.close_composer_mode();
                let request = self.current_workspace_request();
                return self.resolve_worktree(WorkspaceResolutionSurface::WorktreeList, request);
            }
            SemanticCommandId::WorktreePrevious => {
                self.state.model.worktree_picker_mut().move_by(-1);
                self.state.worktree_picker.window.reveal();
            }
            SemanticCommandId::WorktreeNext => {
                self.state.model.worktree_picker_mut().move_by(1);
                self.state.worktree_picker.window.reveal();
            }
            SemanticCommandId::WorktreeClose => {
                if self.state.model.worktree_picker_mut().cancel_removal() {
                    return ApplicationTransition::Continue;
                }
                if self.state.model.worktree_picker_mut().withdraw_question() {
                    if !self.state.model.directory_browser().is_open() {
                        self.state.model.workspace_picker_mut().step_back();
                    }
                    return ApplicationTransition::Continue;
                }
                self.state.model.worktree_picker_mut().close();
                for surface in [
                    WorkspaceResolutionSurface::WorktreeList,
                    WorkspaceResolutionSurface::WorktreeSelection,
                    WorkspaceResolutionSurface::MovePicker,
                ] {
                    if self.state.cancel_workspace_resolution(surface) {
                        return ApplicationTransition::CancelWorkspaceResolution(surface);
                    }
                }
            }
            SemanticCommandId::WorktreeSelect => {
                if self.state.model.worktree_picker().removal.is_some() {
                    return self.handle_worktree_command(SemanticCommandId::WorktreeRemove);
                }
                let Some(purpose) = self.state.model.worktree_picker().purpose().cloned() else {
                    return ApplicationTransition::Continue;
                };
                match self.state.model.worktree_picker().selected_row() {
                    Some(WorktreePickerRow::Worktree(choice)) => {
                        return self.conclude(purpose, Destination::Worktree(choice));
                    }
                    Some(WorktreePickerRow::PullRequest) => {
                        self.open_pull_request_checkout(None);
                    }
                    Some(WorktreePickerRow::AnotherWorkspace) => {
                        self.state.model.worktree_picker_mut().step_aside();
                        self.state.workspace_picker.close_menu();
                        self.state.workspace_picker.window.open();
                        return ApplicationTransition::ListWorkspaces(
                            self.state.model.workspace_picker_mut().open(purpose),
                        );
                    }
                    Some(WorktreePickerRow::Browse) | None => {}
                }
            }
            _ => {}
        }
        ApplicationTransition::Continue
    }

    fn resolve_worktree(
        &mut self,
        surface: WorkspaceResolutionSurface,
        request: ResolveWorkspaceRequest,
    ) -> ApplicationTransition {
        if let Some(why) = self
            .state
            .model
            .why_browsing_not_allowed(self.state.model.outlook())
        {
            self.state.model.worktree_picker_mut().fail(why);
            return ApplicationTransition::Continue;
        }
        let request_id = self.state.begin_workspace_resolution(surface);
        ApplicationTransition::ResolveWorkspace {
            outlook: self.state.model.outlook().clone(),
            surface,
            request_id,
            request,
        }
    }

    pub(super) fn current_workspace_request(&self) -> ResolveWorkspaceRequest {
        self.state
            .model
            .landing()
            .current_request(self.state.model.outlook())
    }

    fn handle_workspace_picker_command(
        &mut self,
        command: CommandId,
    ) -> Result<ApplicationTransition> {
        match command {
            CommandId::InsertWorkspaceSearch(text) => {
                self.state.model.workspace_picker_mut().insert(&text);
                self.state.workspace_picker.window.open();
            }
            CommandId::DeleteWorkspaceSearchBackward => {
                self.state.model.workspace_picker_mut().delete_backward();
                self.state.workspace_picker.window.open();
            }
            CommandId::SelectPreviousWorkspace => {
                self.state.model.workspace_picker_mut().select_previous();
                self.state.workspace_picker.window.reveal();
            }
            CommandId::SelectNextWorkspace => {
                self.state.model.workspace_picker_mut().select_next();
                self.state.workspace_picker.window.reveal();
            }
            CommandId::PagePreviousWorkspaces => {
                self.state.model.workspace_picker_mut().page_previous();
                self.state.workspace_picker.window.reveal();
            }
            CommandId::PageNextWorkspaces => {
                self.state.model.workspace_picker_mut().page_next();
                self.state.workspace_picker.window.reveal();
            }
            CommandId::CloseWorkspacePicker => {
                let moving = self
                    .state
                    .model
                    .workspace_picker()
                    .purpose()
                    .is_some_and(DestinationPurpose::is_move);
                self.state.workspace_picker.close_menu();
                self.state.model.workspace_picker_mut().close();
                if moving {
                    self.state.model.worktree_picker_mut().step_back();
                    let surface = WorkspaceResolutionSurface::MoveWorkspace;
                    if self.state.cancel_workspace_resolution(surface) {
                        return Ok(ApplicationTransition::CancelWorkspaceResolution(surface));
                    }
                }
            }
            CommandId::SelectWorkspace => {
                match self.state.model.workspace_picker().offer_selected() {
                    Some(WorkspacePickerChoice::Browse) => {
                        return self.invoke_semantic(SemanticCommandId::WorkspaceBrowse);
                    }
                    Some(WorkspacePickerChoice::Refused(refusal)) => {
                        self.state.model.workspace_picker_mut().refuse(refusal);
                    }
                    Some(WorkspacePickerChoice::Workspace(workspace)) => {
                        if let Some(purpose) =
                            self.state.model.workspace_picker().purpose().cloned()
                        {
                            return Ok(self.conclude(purpose, Destination::Workspace(workspace)));
                        }
                    }
                    None => {}
                }
            }
            _ => {}
        }
        Ok(ApplicationTransition::Continue)
    }

    /// Concludes a destination picker: acts on where the reader chose there
    /// as the purpose the picker was opened for says. The Directory Browser
    /// has put itself away by now; the Worktree Selector and the Workspace
    /// Picker are the purpose's to close, since either may stand while the
    /// purpose waits on its Server.
    fn conclude(
        &mut self,
        purpose: DestinationPurpose,
        destination: Destination,
    ) -> ApplicationTransition {
        match purpose {
            DestinationPurpose::Landing => self.land_at(destination),
            DestinationPurpose::Move { session } => self.move_to(session, destination),
        }
    }

    /// Moves `session` where the reader chose. A Worktree and a directory are
    /// asked of its Server at once; a Workspace only says where once that
    /// Server has resolved it, and the Workspace Picker stands until it does.
    fn move_to(
        &mut self,
        session: SessionReference,
        destination: Destination,
    ) -> ApplicationTransition {
        match destination {
            Destination::Worktree(choice) => self.move_to_worktree(session, choice),
            Destination::Workspace(workspace) => {
                if self
                    .state
                    .model
                    .why_browsing_not_allowed(&session.origin)
                    .is_some()
                {
                    return self.issue_move_to(session, workspace.path);
                }
                let request = self.workspace_landing_request(&session.origin, &workspace);
                let surface = WorkspaceResolutionSurface::MoveWorkspace;
                ApplicationTransition::ResolveWorkspace {
                    outlook: session.origin,
                    surface,
                    request_id: self.state.begin_workspace_resolution(surface),
                    request,
                }
            }
            // The Session's Server reads a relative path from where the
            // Session works, which is what the browser listed it from.
            Destination::Directory(chosen) => self.issue_move_to(session, chosen.path),
        }
    }

    /// Moves `session` to a Worktree chosen in the Move picker. Choosing the
    /// one it stands in asks for where it stands, not that Worktree's root, so
    /// a Session beneath the root stays put; its Server takes that as staying,
    /// which changes nothing and cancels a pending Move.
    fn move_to_worktree(
        &mut self,
        session: SessionReference,
        choice: WorktreeChoice,
    ) -> ApplicationTransition {
        if let WorktreeChoice::Checkout(checkout) = &choice
            && self.state.model.worktree_picker().current_checkout()
                == Some(&checkout.association.id)
            && let Some(directory) = self.state.open_session_directory()
        {
            return self.issue_move_to(session, directory);
        }
        if let Some(reason) = self.state.model.worktree_picker().refusal(&choice) {
            self.state.model.worktree_picker_mut().refuse(reason);
            return ApplicationTransition::Continue;
        }
        match choice {
            WorktreeChoice::New => {
                let Some(directory) = self.state.model.worktree_picker().repository_directory()
                else {
                    return ApplicationTransition::Continue;
                };
                self.issue_move(
                    session,
                    crate::protocol::MoveDestination::NewWorktree { directory },
                )
            }
            WorktreeChoice::Checkout(checkout) => {
                self.issue_move_to(session, checkout.association.root)
            }
        }
    }

    fn move_to_resolved_workspace(
        &mut self,
        context: crate::protocol::ResolvedWorkspace,
    ) -> ApplicationTransition {
        use crate::protocol::ExecutionDirectoryStatus;
        let Some(DestinationPurpose::Move { session }) = self
            .state
            .model
            .directory_browser()
            .purpose()
            .or(self.state.model.workspace_picker().purpose())
            .cloned()
        else {
            return ApplicationTransition::Continue;
        };
        match (&context.execution_status, &context.execution_directory) {
            (ExecutionDirectoryStatus::RequiresWorkingCopy, _) => {
                self.state.workspace_picker.close_menu();
                self.state.model.workspace_picker_mut().step_aside();
                self.state
                    .model
                    .worktree_picker_mut()
                    .ask_which(DestinationPurpose::Move { session }, context);
                self.state.worktree_picker.window.open();
                ApplicationTransition::Continue
            }
            (ExecutionDirectoryStatus::Unavailable { reason }, _) => {
                self.state.refuse_move_choice(reason.clone());
                ApplicationTransition::Continue
            }
            (ExecutionDirectoryStatus::Available, None) => {
                self.state
                    .refuse_move_choice("That workspace names no directory to work in".to_owned());
                ApplicationTransition::Continue
            }
            (ExecutionDirectoryStatus::Available, Some(directory)) => {
                let path = directory.path.clone();
                self.issue_move_to(session, path)
            }
            (ExecutionDirectoryStatus::Unknown, _) => {
                self.state.refuse_move_choice(
                    "That workspace stands in a way this Shaman does not know".to_owned(),
                );
                ApplicationTransition::Continue
            }
        }
    }

    /// Asks `session`'s Server to Move it to the directory at `path`.
    fn issue_move_to(&mut self, session: SessionReference, path: PathBuf) -> ApplicationTransition {
        self.issue_move(
            session,
            crate::protocol::MoveDestination::Directory { path },
        )
    }

    /// Asks `session`'s Server to Move it to `destination`, done with every
    /// picker that led here. Whatever it answers is said on the composer's
    /// error line, and reaches every Client viewing the Session on its own
    /// stream.
    fn issue_move(
        &mut self,
        session: SessionReference,
        destination: crate::protocol::MoveDestination,
    ) -> ApplicationTransition {
        self.state.close_move_pickers();
        application_transition(
            self.state
                .apply_reader(ReaderAct::MoveTo {
                    session,
                    destination,
                })
                .transition,
        )
    }

    /// What a Workspace chosen on `origin`'s Server resolves as: the Client's
    /// last Execution Directory there, or else its main Worktree.
    fn workspace_landing_request(
        &self,
        origin: &Outlook,
        workspace: &Workspace,
    ) -> ResolveWorkspaceRequest {
        self.state
            .model
            .landing()
            .workspace_request(origin, workspace)
    }

    /// Opens the Landing where the reader chose, for the next Session to begin
    /// there. A Workspace or a directory is landed in at once and adopted in
    /// full once its Server has resolved it, which can take that Server
    /// seconds the reader need not spend watching a picker; a Worktree is
    /// resolved first, its selector standing until the answer lands.
    fn land_at(&mut self, destination: Destination) -> ApplicationTransition {
        match destination {
            Destination::Worktree(choice) => self.land_in_worktree(choice),
            Destination::Workspace(workspace) => {
                self.state.workspace_picker.close_menu();
                self.state.model.workspace_picker_mut().close();
                self.land_in_workspace(workspace)
            }
            // Until the Server answers, all the client knows of where the
            // reader chose is the directory itself, so that is what the
            // Landing names while it waits.
            Destination::Directory(chosen) => {
                let directory = Workspace::directory(chosen.path.clone());
                self.land_in_chosen_workspace(directory, chosen.into_workspace_resolution())
            }
        }
    }

    /// Opens the Landing in `workspace`, one of the Server's the Outlook is
    /// turned toward.
    pub(super) fn land_in_workspace(&mut self, workspace: Workspace) -> ApplicationTransition {
        let request = self.workspace_landing_request(self.state.model.outlook(), &workspace);
        self.land_in_chosen_workspace(workspace, request)
    }

    /// Opens the Workspace Picker for the next Session to begin in what is
    /// picked, answering the listing it needs.
    pub(super) fn open_workspaces_to_land_in(&mut self) -> ApplicationTransition {
        self.state.workspace_picker.close_menu();
        self.state.workspace_picker.window.open();
        let request = self
            .state
            .model
            .workspace_picker_mut()
            .open(DestinationPurpose::Landing);
        self.state.close_composer_mode();
        ApplicationTransition::ListWorkspaces(request)
    }

    /// Takes the Landing to a Worktree chosen in the Worktree Selector, which
    /// affects the next Session's execution context only: a new Worktree is
    /// an intent made on first Prompt submission, and an existing one is
    /// resolved before the selector closes.
    fn land_in_worktree(&mut self, choice: WorktreeChoice) -> ApplicationTransition {
        // Choosing the Worktree the next Session already stands in is saying
        // to stay put: there is nothing to resolve, and a pending intention to
        // make another one is what the reader has just taken back.
        if let WorktreeChoice::Checkout(checkout) = &choice
            && self.state.model.worktree_picker().current_checkout()
                == Some(&checkout.association.id)
        {
            self.state.model.landing_mut().forget_return();
            self.state.cancel_worktree_intent();
            self.state.model.worktree_picker_mut().close();
            return ApplicationTransition::Continue;
        }
        if let Some(reason) = self.state.model.worktree_picker().refusal(&choice) {
            self.state.model.worktree_picker_mut().fail(reason);
            return ApplicationTransition::Continue;
        }
        match choice {
            WorktreeChoice::New => {
                let Some(selection) = self.state.model.landing_agent_selection() else {
                    self.state
                        .model
                        .worktree_picker_mut()
                        .fail("Choose an agent first".to_owned());
                    return ApplicationTransition::Continue;
                };
                let landing = self.state.model.landing();
                if landing.new_worktree().is_none() {
                    let intent = crate::protocol::PrepareCheckoutRequest {
                        intended_session: None,
                        id: Default::default(),
                        source: crate::protocol::ExecutionDirectory {
                            path: landing.source_directory(),
                        },
                        prompt: Default::default(),
                        provider: selection.provider.clone(),
                    };
                    self.state
                        .model
                        .landing_mut()
                        .set_new_worktree(Some(intent));
                }
                self.state.model.worktree_picker_mut().close();
                ApplicationTransition::Continue
            }
            WorktreeChoice::Checkout(checkout) => {
                let request = ResolveWorkspaceRequest {
                    checkout_id: Some(checkout.association.id),
                    remembered_execution_directory: None,
                    workspace_id: Some(self.state.model.landing().workspace().id.clone()),
                    base: None,
                    path: self.state.model.landing().workspace().path.clone(),
                };
                self.state.model.worktree_picker_mut().loading = true;
                self.resolve_worktree(WorkspaceResolutionSurface::WorktreeSelection, request)
            }
        }
    }

    /// Turns the Client to the Server of `origin`, where it is turned to
    /// another, and has `land` open the Landing there.
    pub(super) fn land_on(
        &mut self,
        origin: Outlook,
        land: impl FnOnce(&mut Self) -> ApplicationTransition,
    ) -> ApplicationTransition {
        let turned = origin != *self.state.model.outlook();
        if turned {
            self.state.turn_outlook_to_land(origin);
        }
        match land(self) {
            ApplicationTransition::DetachSessionAndResolveWorkspace {
                outlook,
                request_id,
                request,
            } if turned => ApplicationTransition::TurnOutlookAndResolveWorkspace {
                catalog_origins: self.state.catalog_origins(),
                outlook,
                request_id,
                request,
            },
            landed => landed,
        }
    }

    /// Opens the Landing in `workspace` at once, letting go of whatever the
    /// client was on, and asks the Outlook's Server to resolve `request` for
    /// it. The Workspace Picker and the Directory Browser both choose this
    /// way, so the answer is taken as the Workspace Picker's: it fills in the
    /// Landing beneath whatever the reader has begun writing, a refusal is
    /// said there, and a newer route lets go of it.
    pub(super) fn land_in_chosen_workspace(
        &mut self,
        workspace: Workspace,
        request: ResolveWorkspaceRequest,
    ) -> ApplicationTransition {
        let ApplicationTransition::DetachSession = self.open_landing() else {
            unreachable!("opening the landing lets go of the session being left");
        };
        // A Server that does not let its directories be read resolves none,
        // and begins a Session in a Workspace it listed all the same.
        if self
            .state
            .model
            .why_browsing_not_allowed(self.state.model.outlook())
            .is_some()
        {
            self.state.outlook_unresolved = false;
            let listed = self.state.model.workspace_as_listed(workspace);
            self.state.adopt_context(listed);
            return ApplicationTransition::DetachSession;
        }
        let request_id = self
            .state
            .begin_workspace_resolution(WorkspaceResolutionSurface::WorkspacePicker);
        self.state.chosen_workspace = Some((request_id, workspace));
        ApplicationTransition::DetachSessionAndResolveWorkspace {
            outlook: self.state.model.outlook().clone(),
            request_id,
            request,
        }
    }

    /// Opens the Directory Browser, on the Server the Outlook is turned toward:
    /// at the directory the Landing would begin a Session in, or for a Move at
    /// where the Session stands. Opened over the Workspace Picker — by its
    /// Browse row or its key — or from the Move picker's row, it stands in that
    /// picker's place, which steps aside until the browser is done. For a Move
    /// the Outlook's Server is the Session's Origin, since turning the Outlook
    /// leaves the Session it viewed.
    fn open_directory_browser(&mut self) -> ApplicationTransition {
        let outlook = self.state.model.outlook().clone();
        let provenance = if self.state.model.worktree_picker().open
            && self.state.model.worktree_picker().is_moving()
            && let Some(purpose) = self.state.model.worktree_picker().purpose().cloned()
        {
            self.state.model.worktree_picker_mut().step_aside();
            DirectoryBrowserProvenance::FromMovePicker(purpose)
        } else if self.state.model.workspace_picker().is_open()
            && let Some(purpose) = self.state.model.workspace_picker().purpose().cloned()
        {
            self.state.workspace_picker.close_menu();
            self.state.model.workspace_picker_mut().step_aside();
            self.state
                .cancel_workspace_resolution(WorkspaceResolutionSurface::MoveWorkspace);
            DirectoryBrowserProvenance::FromWorkspacePicker(purpose)
        } else {
            DirectoryBrowserProvenance::Standalone(DestinationPurpose::Landing)
        };
        let moving = provenance
            .purpose()
            .is_some_and(DestinationPurpose::is_move);
        let execution_directory = moving
            .then(|| self.state.open_session_directory())
            .flatten()
            .unwrap_or_else(|| self.state.browse_root(&outlook));
        let ask =
            self.state
                .model
                .directory_browser_mut()
                .open(outlook, execution_directory, provenance);
        self.state.directory_browser.clear_pressed();
        self.state.directory_browser.window.open();
        self.state.close_composer_mode();
        self.list_directory(ask)
    }

    fn handle_directory_browser_command(
        &mut self,
        command: SemanticCommandId,
        subject: SemanticSubject,
    ) -> ApplicationTransition {
        if !self.state.model.directory_browser().is_open() {
            return ApplicationTransition::Continue;
        }
        let ask = match command {
            SemanticCommandId::DirectoryBrowserPrevious => {
                self.state.model.directory_browser_mut().select_previous();
                self.state.directory_browser.window.reveal();
                None
            }
            SemanticCommandId::DirectoryBrowserNext => {
                self.state.model.directory_browser_mut().select_next();
                self.state.directory_browser.window.reveal();
                None
            }
            SemanticCommandId::DirectoryBrowserRowToggle => {
                let before = self.state.model.directory_browser().focused().clone();
                let was_drive_list = self.state.model.directory_browser().stands_on_drive_list();
                let ask = self.state.model.directory_browser_mut().toggle_focused();
                if was_drive_list && !self.state.model.directory_browser().stands_on_drive_list() {
                    let after = self.state.model.directory_browser().focused().clone();
                    self.state.directory_browser.note_rerooted(&before, &after);
                }
                ask
            }
            SemanticCommandId::DirectoryBrowserRowEnter => {
                let before = self.state.model.directory_browser().focused().clone();
                let ask = self.state.model.directory_browser_mut().enter_focused();
                if self.state.model.directory_browser().focused() != &before {
                    self.state.directory_browser.window.reveal();
                }
                ask
            }
            SemanticCommandId::DirectoryBrowserRowParent => {
                let ask = self.state.model.directory_browser_mut().focus_parent();
                self.state.directory_browser.window.reveal();
                ask
            }
            SemanticCommandId::DirectoryBrowserPathInsert => match subject {
                SemanticSubject::Text(text) => {
                    let ask = self
                        .state
                        .model
                        .directory_browser_mut()
                        .type_into_field(&text);
                    self.state.directory_browser.window.reveal();
                    ask
                }
                _ => None,
            },
            SemanticCommandId::DirectoryBrowserPathDeleteBackward => {
                let ask = self.state.model.directory_browser_mut().delete_from_field();
                self.state.directory_browser.window.reveal();
                ask
            }
            SemanticCommandId::DirectoryBrowserPathComplete => {
                let ask = self.state.model.directory_browser_mut().complete_field();
                self.state.directory_browser.window.reveal();
                ask
            }
            SemanticCommandId::DirectoryBrowserChoose => {
                if self
                    .state
                    .model
                    .directory_browser()
                    .purpose()
                    .is_some_and(DestinationPurpose::is_move)
                    && self.state.model.directory_browser().focused_is_bare()
                {
                    let surface = WorkspaceResolutionSurface::MoveWorkspace;
                    let outlook = self.state.model.directory_browser().server().clone();
                    let request = self.state.model.directory_browser().focused_resolution();
                    return ApplicationTransition::ResolveWorkspace {
                        outlook,
                        surface,
                        request,
                        request_id: self.state.begin_workspace_resolution(surface),
                    };
                }
                let Some((provenance, chosen)) =
                    self.state.model.directory_browser_mut().choose_focused()
                else {
                    return ApplicationTransition::Continue;
                };
                self.state.directory_browser.clear_pressed();
                let purpose = match provenance {
                    DirectoryBrowserProvenance::Standalone(purpose) => purpose,
                    DirectoryBrowserProvenance::FromWorkspacePicker(purpose) => {
                        self.state.workspace_picker.close_menu();
                        self.state.model.workspace_picker_mut().close();
                        purpose
                    }
                    DirectoryBrowserProvenance::FromMovePicker(purpose) => {
                        self.state.model.worktree_picker_mut().close();
                        purpose
                    }
                    DirectoryBrowserProvenance::FromListEditor => {
                        if let Some(editor) = self.state.settings_panel.edit_list() {
                            editor.choose_directory(chosen.path.to_string_lossy().into_owned());
                        }
                        return ApplicationTransition::Continue;
                    }
                    DirectoryBrowserProvenance::FromOnboarding => {
                        self.state.onboarding.edit_roots(RootsEdit::Choose(
                            chosen.path.to_string_lossy().into_owned(),
                        ));
                        return ApplicationTransition::Continue;
                    }
                };
                return self.conclude(purpose, Destination::Directory(chosen));
            }
            SemanticCommandId::DirectoryBrowserClose => {
                self.state.directory_browser.clear_pressed();
                match self.state.model.directory_browser_mut().close() {
                    Some(DirectoryBrowserProvenance::Standalone(_)) | None => {}
                    Some(DirectoryBrowserProvenance::FromWorkspacePicker(_)) => {
                        self.state.model.workspace_picker_mut().step_back();
                    }
                    Some(DirectoryBrowserProvenance::FromMovePicker(_)) => {
                        self.state.model.worktree_picker_mut().step_back();
                    }
                    Some(
                        DirectoryBrowserProvenance::FromListEditor
                        | DirectoryBrowserProvenance::FromOnboarding,
                    ) => {}
                }
                self.state
                    .cancel_workspace_resolution(WorkspaceResolutionSurface::MoveWorkspace);
                None
            }
            SemanticCommandId::DirectoryBrowserHiddenToggle => {
                self.state.model.directory_browser_mut().toggle_hidden();
                self.state.directory_browser.window.reveal();
                None
            }
            _ => None,
        };
        ask.map_or(ApplicationTransition::Continue, |ask| {
            self.list_directory(ask)
        })
    }

    fn list_directory(&self, ask: DirectoryListingAsk) -> ApplicationTransition {
        ApplicationTransition::ListDirectory {
            outlook: self.state.model.directory_browser().server().clone(),
            listing_id: ask.listing_id,
            request: ask.request,
        }
    }

    /// Handles the Subagent Picker's commands; any other command leaves the
    /// picker alone.
    fn handle_subagent_picker_command(
        &mut self,
        command: CommandId,
    ) -> Result<ApplicationTransition> {
        match command {
            CommandId::SelectPreviousSubagent => self.state.move_subagent_selection(-1),
            CommandId::SelectNextSubagent => self.state.move_subagent_selection(1),
            CommandId::CloseSubagentPicker => self.state.subagent_picker.close(),
            CommandId::OpenSelectedSubagent => {
                if let Some(session) = self.state.selected_working_subagent() {
                    self.state.subagent_picker.close();
                    return self
                        .invoke_semantic(SemanticCommandId::SubagentOpen.on_session(session));
                }
            }
            CommandId::StopSelectedSubagent => {
                // The picker stays up: the row the stop lands on settles out
                // of it live, and the reader keeps their place among the
                // Subagents still working. No confirmation — interrupting
                // never asks.
                if let Some(session) = self.state.selected_working_subagent()
                    && self.state.subagent_stop_offered(&session)
                {
                    return self
                        .invoke_semantic(SemanticCommandId::SubagentStop.on_session(session));
                }
            }
            _ => {}
        }
        Ok(ApplicationTransition::Continue)
    }

    /// Handles composer completion commands; any other command leaves the
    /// suggestion list alone.
    fn handle_completion_command(&mut self, command: CommandId) -> Result<ApplicationTransition> {
        match command {
            CommandId::SelectPreviousCompletion => {
                self.state.composer_completion.select_previous();
            }
            CommandId::SelectNextCompletion => self.state.composer_completion.select_next(),
            CommandId::DismissCompletion => {
                self.state.composer_completion.dismiss_active();
            }
            CommandId::ConfirmSelectedCompletion => return self.accept_completion(),
            _ => {}
        }
        Ok(ApplicationTransition::Continue)
    }

    fn accept_completion(&mut self) -> Result<ApplicationTransition> {
        let Some(confirmation) = self.state.composer_completion.selected_confirmation() else {
            return Ok(ApplicationTransition::Continue);
        };
        match confirmation {
            CompletionConfirmation::InvokeSemantic(command) => {
                if self.refuse_pending_selection(command) {
                    return Ok(ApplicationTransition::Continue);
                }
                let key = self.state.composer_key();
                self.state.composers_mut().clear(key);
                self.state.sync_composer_completion();
                self.invoke_semantic(command)
            }
            CompletionConfirmation::Insert {
                replacement,
                canonical,
            } => {
                let inserted = format!("{canonical} ");
                self.state.edit_composer(|composers, key| {
                    composers.replace(key, replacement, &inserted);
                });
                Ok(ApplicationTransition::Continue)
            }
            CompletionConfirmation::InsertReference {
                replacement,
                target,
            } => {
                let label = self.state.model.reference_label(&target);
                self.state.edit_composer(|composers, key| {
                    composers.insert_reference(key, replacement, &target, &label);
                });
                Ok(ApplicationTransition::Continue)
            }
            CompletionConfirmation::InsertSkill { replacement, skill } => {
                self.state.edit_composer(|composers, key| {
                    composers.insert_skill(key, replacement, &skill);
                });
                Ok(ApplicationTransition::Continue)
            }
        }
    }

    /// Handles the Session picker commands routed here; any other command
    /// leaves the picker alone.
    fn session_picker_listing_transition(listing: SessionPickerListing) -> ApplicationTransition {
        match listing {
            SessionPickerListing::Origin(request) => ApplicationTransition::ListSessions(request),
            SessionPickerListing::Everywhere(request) => {
                ApplicationTransition::ListEverywhereRemotes(request)
            }
        }
    }

    fn handle_session_picker_command(&mut self, command: CommandId) -> ApplicationTransition {
        match command {
            CommandId::InsertSessionSearch(text) => {
                self.edit_session_picker(|picker| picker.insert(&text));
            }
            CommandId::DeleteSessionSearchBackward => {
                self.edit_session_picker(SessionPicker::delete_backward);
            }
            CommandId::SelectPreviousSession => {
                self.edit_session_picker(SessionPicker::select_previous);
            }
            CommandId::SelectNextSession => self.edit_session_picker(SessionPicker::select_next),
            CommandId::PagePreviousSessions => {
                self.edit_session_picker(SessionPicker::page_previous);
            }
            CommandId::PageNextSessions => self.edit_session_picker(SessionPicker::page_next),
            CommandId::ToggleSessionScope => {
                if self.state.session_picker.is_busy() {
                    return ApplicationTransition::Continue;
                }
                let left_everywhere = self.state.session_picker.is_everywhere();
                return match self.state.session_picker.toggle_scope() {
                    SessionPickerListing::Origin(request) if left_everywhere => {
                        ApplicationTransition::ReconcileCatalogOrigins {
                            catalog_origins: self.state.catalog_origins(),
                            requests: vec![request],
                        }
                    }
                    listing => Self::session_picker_listing_transition(listing),
                };
            }
            CommandId::SelectSession => {
                let Some(target) = self.state.session_picker.begin_attach() else {
                    return ApplicationTransition::Continue;
                };
                if target.origin == *self.state.model.outlook() {
                    self.state.session_picker.close();
                    self.state.open_session_route(target.clone());
                    return ApplicationTransition::ViewAndAttachSession(target);
                }
                let Some(context) = self.state.session_picker.context_of(&target) else {
                    return ApplicationTransition::Continue;
                };
                self.state.turn_outlook_for_session(target.clone(), context);
                return ApplicationTransition::TurnOutlookAndViewAndAttach {
                    catalog_origins: self.state.catalog_origins(),
                    session: target,
                };
            }
            CommandId::CloseSessionPicker => self.edit_session_picker(SessionPicker::close),
            _ => {}
        }
        ApplicationTransition::Continue
    }

    /// Handles what the reader typed into the Sidebar's search box; any other
    /// command leaves it alone. A Sidebar the reader has closed takes no
    /// typing, for the same reason it takes no arrows.
    fn handle_sidebar_text_command(&mut self, command: CommandId) -> ApplicationTransition {
        if self.state.sidebar.is_revealed() {
            match command {
                CommandId::InsertSidebarText(text) => {
                    self.state.sidebar.insert(self.state.model.sidebar(), &text)
                }
                CommandId::DeleteSidebarTextBackward => self
                    .state
                    .sidebar
                    .delete_backward(self.state.model.sidebar()),
                _ => {}
            }
        }
        ApplicationTransition::Continue
    }

    /// Handles the Sidebar commands routed here; any other command leaves the
    /// Sidebar alone. A Sidebar the reader has closed is not one they are
    /// driving, so nothing routed here acts on a list nobody can see.
    fn handle_sidebar_command(
        &mut self,
        command: SemanticCommandId,
    ) -> Result<ApplicationTransition> {
        if !self.state.sidebar.is_revealed() {
            return Ok(ApplicationTransition::Continue);
        }
        match command {
            SemanticCommandId::SidebarPrevious => self
                .state
                .sidebar
                .focus_previous(self.state.model.sidebar()),
            SemanticCommandId::SidebarNext => {
                self.state.sidebar.focus_next(self.state.model.sidebar())
            }
            SemanticCommandId::SidebarLeave => self.state.sidebar.leave(self.state.model.sidebar()),
            SemanticCommandId::SidebarAttach => {
                let settled = self.state.settled_open_session().cloned();
                return Ok(
                    match self
                        .state
                        .sidebar
                        .activate(self.state.model.sidebar_mut(), settled.as_ref())
                    {
                        SidebarActivation::Answered => ApplicationTransition::Continue,
                        SidebarActivation::ListEverywhereRemotes => {
                            ApplicationTransition::ListEverywhereRemotes(
                                self.state
                                    .model
                                    .sidebar_mut()
                                    .take_everywhere_remote_request()
                                    .expect("choosing Everywhere queues its remote discovery"),
                            )
                        }
                        SidebarActivation::CatalogOriginsChanged => {
                            ApplicationTransition::ReconcileCatalogOrigins {
                                catalog_origins: self.state.catalog_origins(),
                                requests: Vec::new(),
                            }
                        }
                        // The `[unreachable]` row's offer is the banner's, on the
                        // same terms: a login where one is needed, else a retry.
                        SidebarActivation::RetryOrigin(outlook) => self.retry_origin(outlook),
                        // Enter and a press both arrive here, so both open the
                        // Session the same way: the route moves now and the
                        // attach follows it.
                        SidebarActivation::Attach { session, context } => {
                            if session.origin == *self.state.model.outlook() {
                                self.state.open_session_route(session.clone());
                                ApplicationTransition::ViewAndAttachSession(session)
                            } else {
                                self.state
                                    .turn_outlook_for_session(session.clone(), *context);
                                ApplicationTransition::TurnOutlookAndViewAndAttach {
                                    catalog_origins: self.state.catalog_origins(),
                                    session,
                                }
                            }
                        }
                        SidebarActivation::NewSession => {
                            return self.new_session_from_sidebar();
                        }
                        SidebarActivation::TurnOutlook(outlook) => self.face_outlook(outlook),
                    },
                );
            }
            _ => {}
        }
        Ok(ApplicationTransition::Continue)
    }

    fn handle_sidebar_width_command(
        &mut self,
        command: SemanticCommandId,
    ) -> ApplicationTransition {
        match command {
            SemanticCommandId::SidebarWiden => self.state.sidebar.column_mut().widen(),
            SemanticCommandId::SidebarNarrow => self.state.sidebar.column_mut().narrow(),
            SemanticCommandId::SidebarWidthSet { columns } => {
                self.state.sidebar.column_mut().set_width(columns);
            }
            SemanticCommandId::SidebarWidthReset => {
                let initial_width = self.state.model.settings().sidebar.initial_width;
                self.state.sidebar.column_mut().set_width(initial_width);
            }
            _ => {}
        }
        ApplicationTransition::Continue
    }

    /// Handles the Sidebar context menu's commands routed here; any other
    /// command leaves the menu alone. A menu that is not open answers none of
    /// them, so an invocation arriving from elsewhere cannot act on a row the
    /// reader cannot see.
    fn handle_sidebar_menu_command(
        &mut self,
        command: SemanticCommandId,
    ) -> Result<ApplicationTransition> {
        if !self.state.sidebar.menu_is_open() {
            return Ok(ApplicationTransition::Continue);
        }
        match command {
            SemanticCommandId::SidebarMenuPrevious => self.state.sidebar.menu_select_previous(),
            SemanticCommandId::SidebarMenuNext => self.state.sidebar.menu_select_next(),
            SemanticCommandId::SidebarMenuClose => self.state.sidebar.close_menu(),
            SemanticCommandId::SidebarMenuSelect => {
                let press = self.state.sidebar.activate_menu_item();
                return self.answer_sidebar_press(press);
            }
            _ => {}
        }
        Ok(ApplicationTransition::Continue)
    }

    /// Opens the composer's menu on the Collapsed Paste drawn at `position`,
    /// with the cursor put just after it so the menu's command acts on the
    /// paste the reader pointed at. Answers whether one is drawn there: a
    /// right press anywhere else in the draft opens nothing here.
    fn open_composer_menu_at(&mut self, position: Position) -> bool {
        if self.state.overlay_owns_input() || self.state.model.is_subagent_session() {
            return false;
        }
        let Some(paste) = self
            .state
            .composers()
            .paste_under(self.state.composer_key(), position)
        else {
            return false;
        };
        self.state.text_selection.set(None);
        self.state
            .navigate_composer(|composers, key| composers.select(key, paste.end, paste.end));
        self.state
            .composer_menu
            .open_at(position, vec![ComposerMenuItem::ExpandPaste]);
        true
    }

    /// Handles the composer menu's own commands, routed here only while it
    /// is open: the arrows walk its items, and Enter and a click on an item
    /// both invoke the command that item names.
    fn handle_composer_menu_command(
        &mut self,
        command: SemanticCommandId,
    ) -> Result<ApplicationTransition> {
        if !self.state.composer_menu.is_open() {
            return Ok(ApplicationTransition::Continue);
        }
        match command {
            SemanticCommandId::ComposerMenuPrevious => self.state.composer_menu.select_previous(),
            SemanticCommandId::ComposerMenuNext => self.state.composer_menu.select_next(),
            SemanticCommandId::ComposerMenuClose => self.state.composer_menu.close(),
            SemanticCommandId::ComposerMenuSelect => return self.activate_composer_menu(),
            _ => {}
        }
        Ok(ApplicationTransition::Continue)
    }

    /// Acts on the composer menu's selected item and closes it, whether
    /// asked for by Enter or by a press inside the menu's own box.
    fn activate_composer_menu(&mut self) -> Result<ApplicationTransition> {
        let command = self.state.composer_menu.selected_command();
        self.state.composer_menu.close();
        command.map_or(Ok(ApplicationTransition::Continue), |command| {
            self.invoke_semantic(command)
        })
    }

    /// Puts the words of the Collapsed Paste the composer's cursor stands
    /// beside back in place of its label. When the draft holds no Collapsed
    /// Paste (or in a Subagent's Session), refuses with the model's sentence
    /// on the composer line.
    fn expand_paste(&mut self) -> ApplicationTransition {
        // Asked through the Leader, the command spends it whether or not a
        // paste stands at the cursor.
        if matches!(self.state.model.composer_mode(), ComposerMode::Leader) {
            self.state.close_composer_mode();
        }
        if self.state.overlay_owns_input() || self.state.reconnect_overlay_visible() {
            return ApplicationTransition::Continue;
        }
        if self.refuse_if_unavailable(SemanticCommandId::ComposerPasteExpand) {
            return ApplicationTransition::Continue;
        }
        if !self
            .state
            .composers()
            .cursor_is_beside_paste(self.state.composer_key())
        {
            self.state
                .model
                .say("Move the cursor beside a collapsed paste to expand it");
            return ApplicationTransition::Continue;
        }
        self.state.text_selection.set(None);
        self.state
            .edit_composer_without_completion(|composers, key| {
                composers.expand_paste(key);
            });
        ApplicationTransition::Continue
    }

    /// Handles the Workspace Picker row menu's own commands, routed here only
    /// while it is open: the arrows walk its items, and Enter and a click on
    /// an item both ask for the very same invocation the menu already knows
    /// how to build.
    fn handle_workspace_picker_menu_command(
        &mut self,
        command: SemanticCommandId,
    ) -> Result<ApplicationTransition> {
        if !self.state.workspace_picker.menu_is_open() {
            return Ok(ApplicationTransition::Continue);
        }
        match command {
            SemanticCommandId::WorkspacePickerMenuPrevious => {
                self.state.workspace_picker.menu_select_previous();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::WorkspacePickerMenuNext => {
                self.state.workspace_picker.menu_select_next();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::WorkspacePickerMenuClose => {
                self.state.workspace_picker.close_menu();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::WorkspacePickerMenuSelect => self.activate_workspace_picker_menu(),
            _ => Ok(ApplicationTransition::Continue),
        }
    }

    /// Renames `session`: to `written` at once where it can stand as written,
    /// and otherwise by opening the dialog over it — holding `written` where
    /// there is any, so a Title too long to keep is put right there rather
    /// than lost.
    fn rename(
        &mut self,
        session: SessionReference,
        written: Option<String>,
    ) -> ApplicationTransition {
        let written = written.filter(|text| !one_line_title(text).is_empty());
        if let Some(text) = &written {
            let title = one_line_title(text);
            if title.chars().count() <= MAX_TITLE_CHARS {
                return ApplicationTransition::SetSessionTitle { session, title };
            }
        }
        let (title, icon) = self.state.titled(&session);
        let opening = self
            .state
            .rename_dialog
            .open(session.clone(), &title, icon, written);
        ApplicationTransition::AskTitleProposalOffer { session, opening }
    }

    /// Handles the rename dialog's own commands, routed here only while it
    /// stands.
    fn handle_rename_command(
        &mut self,
        command: SemanticCommandId,
        subject: SemanticSubject,
    ) -> ApplicationTransition {
        let dialog = &mut self.state.rename_dialog;
        if !dialog.is_open() {
            return ApplicationTransition::Continue;
        }
        match command {
            SemanticCommandId::RenameInsert => {
                if let SemanticSubject::Text(text) = subject {
                    dialog.insert(&text);
                }
            }
            SemanticCommandId::RenameDeleteBackward => dialog.delete_backward(),
            SemanticCommandId::RenameClear => dialog.clear(),
            SemanticCommandId::RenameDerive => {
                if let Some((session, request)) = dialog.derive() {
                    return ApplicationTransition::ProposeSessionTitle { session, request };
                }
            }
            SemanticCommandId::RenameSave => {
                if let Some((session, title)) = dialog.save() {
                    return ApplicationTransition::SetSessionTitle { session, title };
                }
            }
            // The run loop lets go of a proposal the dialog no longer waits
            // on, so stopping one needs no transition of its own.
            SemanticCommandId::RenameCancel => dialog.cancel(),
            _ => {}
        }
        ApplicationTransition::Continue
    }

    /// Handles the Description editor's own commands, routed here only while
    /// it stands over the Workspace Picker; saving answers with the
    /// Description bound for its Workspace's own Origin.
    fn handle_workspace_description_command(
        &mut self,
        command: SemanticCommandId,
        subject: SemanticSubject,
    ) -> ApplicationTransition {
        let picker = self.state.model.workspace_picker_mut();
        if !picker.description_editor_is_open() {
            return ApplicationTransition::Continue;
        }
        match command {
            SemanticCommandId::WorkspaceDescriptionInsert => {
                if let SemanticSubject::Text(text) = subject {
                    picker.insert_description(&text);
                }
            }
            SemanticCommandId::WorkspaceDescriptionDeleteBackward => {
                picker.delete_description_backward();
            }
            SemanticCommandId::WorkspaceDescriptionClear => picker.clear_description(),
            SemanticCommandId::WorkspaceDescriptionCancel => picker.cancel_description(),
            SemanticCommandId::WorkspaceDescriptionSave => {
                if let Some(edit) = picker.save_description() {
                    return ApplicationTransition::SetWorkspaceDescription {
                        origin: edit.origin,
                        workspace_id: edit.workspace_id,
                        path: edit.path,
                        description: edit.text,
                    };
                }
            }
            _ => {}
        }
        ApplicationTransition::Continue
    }

    /// Acts on the Workspace Picker row menu's selected item and closes it,
    /// whether asked for by Enter or by a press inside the menu's own box.
    fn activate_workspace_picker_menu(&mut self) -> Result<ApplicationTransition> {
        let invocation = self.state.workspace_picker.activate_menu();
        self.state.workspace_picker.close_menu();
        match invocation {
            Some(invocation) => self.invoke_semantic(invocation),
            None => Ok(ApplicationTransition::Continue),
        }
    }

    /// Handles the Model picker commands routed here; any other command leaves
    /// the picker alone.
    fn handle_model_picker_command(&mut self, command: CommandId) -> Result<ApplicationTransition> {
        match command {
            CommandId::InsertModelSearch(text) => self.state.model_picker.keys().insert(&text),
            CommandId::DeleteModelSearchBackward => {
                self.state.model_picker.keys().delete_backward();
            }
            CommandId::SelectPreviousModel => self.state.model_picker.keys().select_previous(),
            CommandId::SelectNextModel => self.state.model_picker.keys().select_next(),
            CommandId::PagePreviousModels => self.state.model_picker.keys().page_previous(),
            CommandId::PageNextModels => self.state.model_picker.keys().page_next(),
            CommandId::CloseModelPicker => self.state.model_picker.close(),
            CommandId::SelectModel => return self.choose_model(),
            _ => {}
        }
        Ok(ApplicationTransition::Continue)
    }

    /// Applies Theme picker movement entirely inside this Client. Only a
    /// confirmed choice becomes a Setting mutation for the runtime to send.
    fn handle_theme_picker_command(&mut self, command: CommandId) -> ApplicationTransition {
        let mut restore = None;
        let transition = match command {
            CommandId::InsertThemeSearch(text) => {
                self.state.theme_picker.insert(&text);
                ApplicationTransition::Continue
            }
            CommandId::DeleteThemeSearchBackward => {
                self.state.theme_picker.delete_backward();
                ApplicationTransition::Continue
            }
            CommandId::SelectPreviousTheme => {
                self.state.theme_picker.select_previous();
                ApplicationTransition::Continue
            }
            CommandId::SelectNextTheme => {
                self.state.theme_picker.select_next();
                ApplicationTransition::Continue
            }
            CommandId::PagePreviousThemes => {
                self.state.theme_picker.page_previous();
                ApplicationTransition::Continue
            }
            CommandId::PageNextThemes => {
                self.state.theme_picker.page_next();
                ApplicationTransition::Continue
            }
            CommandId::SelectTheme => self.state.theme_picker.confirm().map_or(
                ApplicationTransition::Continue,
                ApplicationTransition::mutate_setting,
            ),
            CommandId::CloseThemePicker => {
                restore = self.state.theme_picker.cancel();
                ApplicationTransition::Continue
            }
            _ => ApplicationTransition::Continue,
        };
        if let Some(name) = restore {
            self.resolve_theme_name(&name);
        } else {
            self.resolve_theme();
        }
        transition
    }

    fn choose_model(&mut self) -> Result<ApplicationTransition> {
        let purpose = self.state.model_picker.purpose();
        match self.state.model_picker.list().choose() {
            Some(AgentSelectionAction::Retry) => Ok(self.state.model_picker.begin_retry().map_or(
                ApplicationTransition::Continue,
                ApplicationTransition::ListModels,
            )),
            Some(AgentSelectionAction::Select(model)) => {
                let current = self
                    .state
                    .model_picker
                    .selection_in_force(self.state.agent_selection());
                self.state.model_picker.close();
                // Left open as its Server came to allow no change, it changes
                // nothing.
                if matches!(purpose, ModelPickerPurpose::AgentSelection)
                    && self.refuse_act_on(&self.state.model.open_origin().clone())
                {
                    return Ok(ApplicationTransition::Continue);
                }
                let model = Box::new(super::model_options::on_offer(*model, purpose));
                if model.options.is_empty() {
                    return self.apply_chosen_selection(model.default_agent_selection(), purpose);
                }
                self.state.model_options.open_for(
                    *model,
                    current.as_ref(),
                    purpose,
                    ModelOptionsOwner::Standalone,
                );
                Ok(ApplicationTransition::Continue)
            }
            // The picker names no rows of its own above the Models.
            Some(AgentSelectionAction::Named(_)) | None => Ok(ApplicationTransition::Continue),
        }
    }

    /// Handles the leader, queued Prompt, and interrupt confirmation commands
    /// routed here; any other command leaves the command mode alone.
    fn handle_command_mode_command(&mut self, command: CommandId) -> ApplicationTransition {
        let command = match command {
            CommandId::BeginLeader => ReaderAct::BeginLeader,
            CommandId::CloseCommandMode => ReaderAct::CloseComposerMode,
            CommandId::OpenQueuedPrompts => ReaderAct::OpenQueuedPrompts,
            CommandId::SelectPreviousQueuedPrompt => {
                ReaderAct::SelectQueuedPrompt(QueuedPromptStep::Previous)
            }
            CommandId::SelectNextQueuedPrompt => {
                ReaderAct::SelectQueuedPrompt(QueuedPromptStep::Next)
            }
            CommandId::PromoteSelectedPrompt => ReaderAct::PromoteSelectedPrompt,
            CommandId::CancelSelectedPrompt => ReaderAct::CancelSelectedPrompt,
            CommandId::RequestInterrupt => ReaderAct::RequestInterrupt(self.state.moment()),
            CommandId::ConfirmInterrupt => return self.confirm_interrupt(),
            _ => return ApplicationTransition::Continue,
        };
        self.apply_to_model(ClientEvent::Reader(command))
            .unwrap_or(ApplicationTransition::Continue)
    }

    fn confirm_interrupt(&mut self) -> ApplicationTransition {
        let moment = self.state.moment();
        let applied = self
            .state
            .apply_letting_go(ClientEvent::Reader(ReaderAct::ConfirmInterrupt(moment)));
        if applied.released.is_some() {
            // The claim was still preparing its Worktree, and its Prompt is
            // back in the Landing's draft.
            self.state.sync_composer_completion();
        }
        if let ClientTransition::InterruptSession { session } = &applied.transition {
            self.state.ensure_interaction(session.clone());
        }
        application_transition(applied.transition)
    }

    /// Takes the Session the Server made in place of the claim the client drew
    /// for it, through the model's steps of a created Session with the TUI's
    /// own work between them, and answers with the interrupt the reader
    /// confirmed while there was nothing yet to send it to.
    ///
    /// A claim the reader has since left is not replaced: a newer route stands,
    /// and no late answer pulls them back to a Session they stopped waiting on.
    fn take_created_session(&mut self, snapshot: SessionSnapshot) -> Result<ApplicationTransition> {
        let claimed = self.state.model.provisional_reference();
        let claim = match self.state.model.take_created_session(&snapshot) {
            CreationTaken::AnswersAnotherClaim => return Ok(ApplicationTransition::Continue),
            CreationTaken::Detached => return Ok(ApplicationTransition::Continue),
            CreationTaken::Open { released } => released,
        };
        if claim.is_some() {
            self.state.let_go_of_claim(claimed);
        }
        let title = snapshot.title.clone();
        let title_pending = snapshot.title_pending;
        let answered = claim.is_some();
        self.state.apply_session(SessionEvent::snapshot(snapshot))?;
        // The Session answering a claim carries on the Aside entry the claim
        // stood in, until the per-tree subscription's tree replaces it in
        // place, so the Aside neither blanks nor says Loading between them.
        if answered && let Some(session) = self.state.model.open().reference().cloned() {
            self.state
                .aside
                .stand_in_for(session.clone(), title, title_pending, true);
            // So does it carry on the thumbnails the claim held.
            let carried = PreviewScope::Session(session);
            self.state.attachment_previews.carry_to(carried.clone());
            self.state.visual_previews.carry_to(carried);
        }
        Ok(application_transition(
            self.state.model.send_held_interrupt(claim.as_ref()),
        ))
    }

    fn submit_prompt(&mut self, delivery: PromptDelivery) -> ApplicationTransition {
        if self.state.model.intercept_invite(self.state.composer_key()) {
            self.state.show_invite();
            return ApplicationTransition::Continue;
        }
        // With nothing written, a Session is asked the words of what it
        // begins from, which its reader must have been shown.
        if self.state.landing_asks_unseen_words() {
            self.state.model.say(
                "What this begins from isn't shown in full — write a prompt, or make the \
                 terminal larger",
            );
            return ApplicationTransition::Continue;
        }
        // A draft opening with a slash command that takes text — `/compact`,
        // with instructions or without — is that command, never a Prompt for
        // the Agent, wherever it is written. Its draft is spent once the
        // command sets off, and kept to be corrected where it is refused.
        //
        // The draft is read as it is written, so nothing inside a Collapsed
        // Paste can make a command of it; a command the reader did write
        // takes its text with every paste put back.
        let key = self.state.composer_key();
        if let Some((command, _)) = super::commands::slash_text_invocation_on(
            self.state.composers().text(key.clone()),
            self.state.platform,
        ) {
            let text = super::commands::slash_text_invocation_on(
                &self.state.composers().expanded_text(key.clone()),
                self.state.platform,
            )
            .and_then(|(_, text)| text);
            let invocation = text.map_or_else(|| command.into(), |text| command.on_text(text));
            let transition = self
                .dispatch_semantic(invocation, Some(key.clone()))
                .unwrap_or(ApplicationTransition::Continue);
            if transition != ApplicationTransition::Continue {
                self.state.composers_mut().clear(key);
                self.state.sync_composer_completion();
            }
            return transition;
        }
        // A draft opening with a slash command no command answers to is a
        // mistyped command, not a Prompt: it is refused with the name it
        // spelled, and the draft stays to be corrected.
        if let Some(name) = super::commands::unknown_slash_command_on(
            self.state.composers().text(key.clone()),
            self.state.platform,
        ) {
            self.state.model.say(format!("Unknown command /{name}"));
            return ApplicationTransition::Continue;
        }
        // Where only commands are taken, what is no command goes nowhere, and
        // the line it was typed over says why again.
        let untouched = self.state.composers().text(key).trim().is_empty();
        if self.state.takes_commands_only() {
            if !untouched && let Some(why) = self.state.model.why_no_composer() {
                self.state.model.say(why);
            }
            return ApplicationTransition::Continue;
        }
        // With nothing typed, Enter takes the one step that lets a Session
        // above this side's Posture Ceiling be sent to.
        if untouched && self.state.model.open_above_ceiling().is_some() {
            return self
                .invoke_semantic(SemanticCommandId::ApprovalPostureLowerToCeiling)
                .unwrap_or(ApplicationTransition::Continue);
        }
        // The draft's Skills are resolved against what this Client knows of
        // its Catalog before the model reads whether they bar it.
        self.state.sync_composer_completion();
        let landing = self.state.landing_place();
        let Ok(applied) = self
            .state
            .model
            .apply(ClientEvent::Reader(ReaderAct::Submit { delivery, landing }))
        else {
            return ApplicationTransition::Continue;
        };
        match applied.submitted {
            None | Some(SubmissionOutcome::Nothing) => {}
            Some(SubmissionOutcome::SkillRefused { asks_again }) => {
                self.state.composer_completion.dismiss_active();
                if !asks_again {
                    return ApplicationTransition::Continue;
                }
                return self
                    .state
                    .carried_skills_retry_request()
                    .map_or(ApplicationTransition::Continue, |request| {
                        ApplicationTransition::RefreshSkills(request)
                    });
            }
            Some(SubmissionOutcome::Admitted) => self.state.sync_composer_completion(),
            Some(SubmissionOutcome::Claimed { retried }) => {
                // The intent the Worktree is asked for is kept as it was asked,
                // the Prompt and the Provider written into it.
                if let ClientTransition::PrepareCheckout { request, .. } = &applied.transition {
                    self.state
                        .model
                        .landing_mut()
                        .set_new_worktree(Some(request.clone()));
                }
                self.state.sync_composer_completion();
                if retried {
                    if let (Some(claimed), Some(claim)) = (
                        self.state.model.provisional_reference(),
                        self.state.model.provisional(),
                    ) {
                        let title = claim.prompt().text.trim().to_owned();
                        self.state.aside.stand_in_for(claimed, title, true, true);
                    }
                } else {
                    self.state.provisional_session_begun();
                }
            }
        }
        application_transition(applied.transition)
    }

    fn take_session_command(&mut self, invocation: SemanticInvocation) -> ApplicationTransition {
        let id = invocation.id;
        let subject = match invocation.subject {
            SemanticSubject::Text(text) => CommandSubject::Text(text),
            SemanticSubject::Turn(turn_id) => CommandSubject::Turn(turn_id),
            _ => CommandSubject::View,
        };
        let mut context = CommandContext::default();
        let leaves_route = id == SemanticCommandId::SessionNew;
        if leaves_route {
            self.state.leave_issues();
        }
        match id {
            SemanticCommandId::SessionMove => {
                context.in_sidekick_workspace = self.state.open_session_is_sidekicks();
            }
            // Beginning anew from the Landing leaves the route, and lets go of
            // any claim standing, whose TUI half goes first, while the Landing
            // is still the one in view.
            SemanticCommandId::SessionNew => {
                self.state.forget_route_resolutions();
                self.state.opening_led = None;
                self.state.let_go_of_any_claim();
            }
            _ => self.state.hold_open_view(),
        }
        let command = ClientEvent::Reader(ReaderAct::Command(SemanticSessionCommand {
            id,
            subject,
            context,
        }));
        if leaves_route {
            self.state.apply_event(command);
            self.state.leave_route_surfaces();
            self.state.abandon_pending_attach();
            self.state.sync_composer_completion();
            // Detaching whether or not a Session was on screen: a Session
            // being opened is one the reader is on their way to, and the
            // Landing is them saying they are not going. The client has to
            // let go of it here or its answer arrives as an answer to a
            // question they stopped asking.
            return ApplicationTransition::DetachSession;
        }
        let applied = self.state.apply_letting_go(command);
        if let Some(session) = applied.opens_move_picker {
            return self.open_move_picker(session);
        }
        // A Move asked is done with every picker that led toward one.
        if matches!(applied.transition, ClientTransition::MoveSession { .. }) {
            self.state.close_move_pickers();
        }
        application_transition(applied.transition)
    }

    /// Opens the Move picker on `session`, and reads it.
    fn open_move_picker(&mut self, session: SessionReference) -> ApplicationTransition {
        self.state.model.clear_composer_line();
        let outlook = session.origin.clone();
        self.state
            .model
            .worktree_picker_mut()
            .open(DestinationPurpose::Move { session });
        self.state.worktree_picker.window.open();
        self.read_move_picker(outlook)
    }

    /// Reads the open Session's own Repository for the Move picker, from where
    /// it stands, on `origin`, its own Server. The answer is the picker's
    /// alone: nothing of the Client's current Workspace or Landing adopts it.
    fn read_move_picker(&mut self, origin: Outlook) -> ApplicationTransition {
        let Some(snapshot) = self
            .state
            .model
            .open()
            .projection()
            .map(|open| open.snapshot())
        else {
            self.state.close_move_pickers();
            return self.state.refuse("Open a session to move it");
        };
        if let Some(why) = self.state.model.why_browsing_not_allowed(&origin) {
            self.state
                .model
                .worktree_picker_mut()
                .take_move_reading(Err(why));
            return ApplicationTransition::Continue;
        }
        let request = ResolveWorkspaceRequest {
            checkout_id: None,
            remembered_execution_directory: Some(snapshot.session.execution_directory.clone()),
            workspace_id: Some(snapshot.session.workspace.id.clone()),
            base: None,
            path: snapshot.session.workspace.path.clone(),
        };
        let surface = WorkspaceResolutionSurface::MovePicker;
        ApplicationTransition::ResolveWorkspace {
            outlook: origin,
            surface,
            request_id: self.state.begin_workspace_resolution(surface),
            request,
        }
    }

    /// Opens the Context overlay on the open Session and asks its Provider
    /// what fills that Session's context.
    fn read_open_session_context(&mut self) -> ApplicationTransition {
        if self.refuse_if_unavailable(SemanticCommandId::SessionContext) {
            return ApplicationTransition::Continue;
        }
        let Some(session) = self.state.model.open().reference().cloned() else {
            return ApplicationTransition::Continue;
        };
        self.state.model.clear_composer_line();
        let snapshot = self
            .state
            .model
            .open()
            .projection()
            .map(|session| session.snapshot());
        let provider = self.state.model.open_session_provider_name();
        let request_id = uuid::Uuid::new_v4();
        self.state.context_overlay.open(
            request_id,
            snapshot.and_then(|snapshot| snapshot.session.context_fill),
            provider,
        );
        ApplicationTransition::ReadContextBreakdown {
            session,
            request_id,
        }
    }

    /// Shows `range` in the open Usage Metrics view, reading it where that
    /// changed what the view shows.
    fn choose_metrics_range(&mut self, range: MetricsRange) -> ApplicationTransition {
        let view = &mut self.state.metrics_view;
        if view.is_open() && view.choose_range(range) {
            self.read_metrics_tab_lacking()
        } else {
            ApplicationTransition::Continue
        }
    }

    /// Shows `tab` in the open Usage Metrics view, reading it where it has
    /// no figures for the range: each tab keeps what it read, so switching
    /// back and forth reads nothing again.
    fn choose_metrics_tab(&mut self, tab: MetricsTab) -> ApplicationTransition {
        let view = &mut self.state.metrics_view;
        if view.is_open() && view.choose_tab(tab) {
            self.read_metrics_tab_lacking()
        } else {
            ApplicationTransition::Continue
        }
    }

    /// Reads the tab of the open Usage Metrics view showing, where it has
    /// no figures for the range and none are on their way.
    fn read_metrics_tab_lacking(&mut self) -> ApplicationTransition {
        let view = &self.state.metrics_view;
        let lacking = match view.tab() {
            MetricsTab::Overview => view.overview_lacks_report(self.state.model.outlook()),
            MetricsTab::Insights => view
                .insights()
                .lacks(self.state.model.outlook(), view.range()),
        };
        if lacking {
            self.read_metrics_tab()
        } else {
            ApplicationTransition::Continue
        }
    }

    /// Reads the tab of the open Usage Metrics view showing again, as `r`
    /// does, letting go first of every figure the other tab keeps, and of
    /// Insights' other ranges, which would otherwise show older figures
    /// than the refresh beside nothing saying so: each is read again when
    /// next shown.
    fn refresh_metrics_tab(&mut self) -> ApplicationTransition {
        let view = &mut self.state.metrics_view;
        match view.tab() {
            MetricsTab::Overview => view.insights_mut().forget_all(),
            MetricsTab::Insights => {
                let range = view.range();
                view.insights_mut().forget_all_but(range);
                view.forget_overview_report();
            }
        }
        self.read_metrics_tab()
    }

    /// Reads the tab of the open Usage Metrics view showing.
    fn read_metrics_tab(&mut self) -> ApplicationTransition {
        match self.state.metrics_view.tab() {
            MetricsTab::Overview => self.read_usage_metrics(),
            MetricsTab::Insights => self.read_insights(),
        }
    }

    /// Asks the Server the Outlook is turned toward for the Insights of the
    /// Usage Metrics view's range, cut by the reader's calendar now.
    fn read_insights(&mut self) -> ApplicationTransition {
        let origin = self.state.model.outlook().clone();
        if self.refuse_if_unreachable(&origin) || self.refuse_metrics(&origin) {
            return ApplicationTransition::Continue;
        }
        let now = self.state.session_now();
        let zone = self.state.local_zone.now();
        let range = self.state.metrics_view.range();
        let insights = self.state.metrics_view.insights_mut();
        match insights.ask(origin.clone(), range, now, &zone) {
            Some(asked) => ApplicationTransition::ReadInsightsAndWorkspaces {
                origin,
                request_id: asked.request_id,
                query: asked.query,
                workspaces_request_id: asked.workspaces_request_id,
                workspaces: asked.workspaces,
            },
            None => ApplicationTransition::Continue,
        }
    }

    /// Opens the `item`-th Workspace the open Usage Metrics view's
    /// Workspaces panel ranks on Overview, split by Workspace and showing
    /// it alone, as its trend over the range: Overview reads the Workspace
    /// breakdown where it shows another, and shows the Workspace alone once
    /// that lands.
    fn open_metrics_workspace(&mut self, item: usize) -> ApplicationTransition {
        let view = &mut self.state.metrics_view;
        let range = view.range();
        let Some(key) = view
            .is_open()
            .then(|| {
                view.insights()
                    .workspace(self.state.model.outlook(), range, item)
            })
            .flatten()
        else {
            return ApplicationTransition::Continue;
        };
        view.choose_tab(MetricsTab::Overview);
        view.choose_breakdown(UsageMetricsBreakdown::Workspace);
        view.show_alone(key);
        self.read_metrics_tab_lacking()
    }

    /// Scrolls an Insights panel's rows a row `to`; where they stand at
    /// that end already, or all in view, the panels scroll through the
    /// body a wheel's step instead, so the wheel carries on past a panel's
    /// rows as it would have scrolled past a panel without any.
    fn scroll_metrics_panel(
        &mut self,
        panel: InsightsPanel,
        to: RowScroll,
    ) -> ApplicationTransition {
        self.act_on_metrics_insights(|insights, origin, range| {
            if !insights.scroll(origin, range, panel, to) {
                insights.scroll_body(to, METRICS_WHEEL_ROWS);
            }
        })
    }

    /// Acts on the open Usage Metrics view's Insights, which reads nothing:
    /// the report shown holds every panel's figures.
    fn act_on_metrics_insights(
        &mut self,
        act: impl FnOnce(&mut InsightsView, &Outlook, MetricsRange),
    ) -> ApplicationTransition {
        let view = &mut self.state.metrics_view;
        if view.is_open() {
            let range = view.range();
            act(view.insights_mut(), self.state.model.outlook(), range);
        }
        ApplicationTransition::Continue
    }

    /// Splits the open Usage Metrics view's bars by `breakdown`, reading
    /// them where that changed what the view shows, as a range is chosen.
    fn choose_metrics_breakdown(
        &mut self,
        breakdown: UsageMetricsBreakdown,
    ) -> ApplicationTransition {
        let view = &mut self.state.metrics_view;
        if view.is_open() && view.choose_breakdown(breakdown) {
            self.read_metrics_tab_lacking()
        } else {
            ApplicationTransition::Continue
        }
    }

    /// Files the open Usage Metrics view's work under `model_view`, reading
    /// it where that changed what the view shows, as a breakdown is chosen.
    fn choose_metrics_model_view(
        &mut self,
        model_view: UsageMetricsModelView,
    ) -> ApplicationTransition {
        let view = &mut self.state.metrics_view;
        if view.is_open() && view.choose_model_view(model_view) {
            self.read_metrics_tab_lacking()
        } else {
            ApplicationTransition::Continue
        }
    }

    /// Plots `measure` in the open Usage Metrics view, as a range is chosen
    /// only there.
    fn choose_metrics_measure(&mut self, measure: MetricsMeasure) {
        let view = &mut self.state.metrics_view;
        if view.is_open() {
            view.choose_measure(measure);
        }
    }

    /// Moves the open Usage Metrics view's bucket selection, which reads
    /// nothing: the report shown holds every bucket's figures.
    fn move_metrics_selection(&mut self, to: BucketMove) -> ApplicationTransition {
        let view = &mut self.state.metrics_view;
        if view.is_open() {
            view.move_selection(to);
        }
        ApplicationTransition::Continue
    }

    /// Moves the open Usage Metrics view's focus among the rows of its
    /// lists, which reads nothing.
    fn move_metrics_focus(&mut self, to: FocusMove) -> ApplicationTransition {
        let view = &mut self.state.metrics_view;
        if view.is_open() {
            view.move_focus(to);
        }
        ApplicationTransition::Continue
    }

    /// Opens the `place`-th of the Sessions the open Usage Metrics view lists
    /// as costing the most, closing the view, as a Sidebar row opens one: it
    /// lives on the Server the report naming it was read from, the one the
    /// Outlook names, so the route moves now and the attach follows it. The
    /// Session already open is only uncovered.
    fn open_metrics_session(&mut self, place: usize) -> ApplicationTransition {
        let view = &mut self.state.metrics_view;
        let Some(session) = view.is_open().then(|| view.top_session(place)).flatten() else {
            return ApplicationTransition::Continue;
        };
        view.close();
        if self.state.settled_open_session() == Some(&session) {
            return ApplicationTransition::Continue;
        }
        self.state.open_session_route(session.clone());
        ApplicationTransition::ViewAndAttachSession(session)
    }

    /// Asks the Server the Outlook is turned toward for the Usage Metrics
    /// view's buckets, cut by the reader's calendar now.
    fn read_usage_metrics(&mut self) -> ApplicationTransition {
        // A range chosen while the Origin has stopped answering is still
        // chosen, and its read refused in the view.
        let origin = self.state.model.outlook().clone();
        if self.refuse_if_unreachable(&origin) || self.refuse_metrics(&origin) {
            return ApplicationTransition::Continue;
        }
        let now = self.state.session_now();
        let zone = self.state.local_zone.now();
        match self.state.metrics_view.ask(origin.clone(), now, &zone) {
            Some((request_id, query)) => ApplicationTransition::ReadUsageMetrics {
                origin,
                request_id,
                query,
            },
            None => ApplicationTransition::Continue,
        }
    }

    /// Asks for the host clipboard to be read into the composer that has the
    /// keys. Anywhere else the command does nothing, as Ctrl+V always has.
    fn paste_from_clipboard(&mut self) -> ApplicationTransition {
        if self.state.overlay_owns_input()
            || self.state.reconnect_overlay_visible()
            || self.state.model.is_subagent_session()
            || self.state.takes_commands_only()
            || !matches!(self.state.model.composer_mode(), ComposerMode::Draft)
        {
            return ApplicationTransition::Continue;
        }
        let draft = self.state.composer_key();
        self.state.composers_mut().keep_draft(draft.clone());
        ApplicationTransition::ReadClipboard(self.state.clipboard_pastes.begin(draft))
    }

    /// Answers a paste's read of the clipboard in the draft it was asked for:
    /// text pastes there as a bracketed paste would, and an image goes on to
    /// be uploaded unless it could never be attached.
    fn receive_clipboard_read(
        &mut self,
        paste: PasteId,
        read: ClipboardRead,
    ) -> ApplicationTransition {
        let Some(draft) = self.state.clipboard_pastes.draft(paste).cloned() else {
            return ApplicationTransition::Continue;
        };
        if !self.state.composers().has_draft(&draft) {
            self.state.clipboard_pastes.finish(paste);
            return ApplicationTransition::Continue;
        }
        let png = match read {
            ClipboardRead::Image { png } => png,
            ClipboardRead::Text(text) => {
                self.state.clipboard_pastes.finish(paste);
                if !text.is_empty() {
                    self.state.paste_into_draft(draft, &text);
                }
                return ApplicationTransition::Continue;
            }
            ClipboardRead::Empty => {
                self.state.clipboard_pastes.finish(paste);
                return ApplicationTransition::Continue;
            }
            ClipboardRead::Unsupported { format } => {
                self.state.clipboard_pastes.finish(paste);
                self.paste_failed(paste, super::clipboard_paste::unsupported(&format));
                return ApplicationTransition::Continue;
            }
            ClipboardRead::Failed { reason } => {
                self.state.clipboard_pastes.finish(paste);
                self.paste_failed(paste, super::clipboard_paste::unreadable(&reason));
                return ApplicationTransition::Continue;
            }
        };
        // A Provider whose catalog says it takes no images is never sent one.
        if let Some(refusal) = self.state.model.image_attachment_refusal() {
            self.state.clipboard_pastes.finish(paste);
            self.paste_failed(paste, (PasteFailure::ImagesRefused, refusal));
            return ApplicationTransition::Continue;
        }
        if let Some(refusal) = super::clipboard_paste::refuse_image(
            &png,
            self.state.composers().attachment_count(draft.clone()),
            self.state.clipboard_pastes.uploads_into(&draft),
        ) {
            self.state.clipboard_pastes.finish(paste);
            self.paste_failed(paste, refusal);
            return ApplicationTransition::Continue;
        }
        self.state.clipboard_pastes.begin_upload(paste);
        let origin = draft.origin(self.state.model.outlook()).clone();
        ApplicationTransition::UploadAttachment { paste, origin, png }
    }

    /// Writes an uploaded image's label into the draft it was pasted into.
    fn receive_uploaded_attachment(
        &mut self,
        paste: PasteId,
        descriptor: crate::protocol::AttachmentDescriptor,
    ) {
        let Some(draft) = self.state.clipboard_pastes.finish(paste) else {
            return;
        };
        if !self.state.composers().has_draft(&draft) {
            return;
        }
        if let Some(refusal) = super::clipboard_paste::refuse_binding(
            self.state.composers().attachment_count(draft.clone()),
        ) {
            self.paste_failed(paste, refusal);
            return;
        }
        self.state
            .edit_draft_without_completion(draft, |composers, key| {
                composers.insert_attachment(key, descriptor);
            });
    }

    /// Answers a check of a recall's Attachments in the draft it was asked
    /// for: each label the recall bound whose Attachment the Server no longer
    /// stores is demoted to plain text, and a Notice names them. A check that
    /// could not be made leaves the draft bound, for admission to judge; one
    /// whose labels are gone from the draft since changes nothing.
    fn receive_attachment_check(
        &mut self,
        check: AttachmentCheckId,
        result: std::result::Result<Vec<AttachmentId>, String>,
    ) {
        let Some(pending) = self.state.attachment_checks.finish(check) else {
            return;
        };
        let missing = match result {
            Ok(missing) => missing,
            Err(reason) => {
                tracing::warn!(
                    ?check,
                    %reason,
                    "could not check whether a recalled prompt's attachments are still stored; \
                     their labels stay bound"
                );
                return;
            }
        };
        // A draft that has held other content since — cleared, sent, handed
        // a Prompt back, or walked to another entry — owes this answer
        // nothing, even where a paste since binds the same image.
        if missing.is_empty()
            || self.state.composers().generation(&pending.draft) != Some(pending.generation)
        {
            return;
        }
        let mut demoted = Vec::new();
        self.state
            .edit_draft_without_completion(pending.draft.clone(), |composers, key| {
                demoted =
                    composers.demote_attachments(&key, |bound| pending.demotes(bound, &missing));
            });
        self.state
            .report_demoted_attachments(&demoted, AttachmentDemotion::NoLongerStored);
    }

    /// Says why a paste inserted nothing, and keeps the whole of it in the Log.
    fn paste_failed(&mut self, paste: PasteId, (failure, summary): (PasteFailure, String)) {
        tracing::warn!(?paste, ?failure, reason = %summary, "paste from the clipboard inserted nothing");
        self.state
            .application_notice
            .receive_paste_failure(paste, failure, summary);
    }

    /// One Origin's loss has outlived its grace, so it becomes the reader's to
    /// see: a banner above the composer for a Remote, and the whole-frame
    /// modal for this machine's own Server.
    fn elapse_reconnect_grace(&mut self, outlook: &Outlook) -> ApplicationTransition {
        self.state.present_recovery(outlook);
        if outlook == &Outlook::Local && self.state.reconnect_overlay_visible() {
            // The modal owns input, including the release that would end a drag.
            self.state.left_press = None;
        }
        ApplicationTransition::Continue
    }

    fn handle_managed_event(&mut self, event: ManagedEvent) -> Result<ApplicationTransition> {
        match event {
            ManagedEvent::Fatal(error) => Err(anyhow!(error)),
            // The `shaman` on disk is the Server's new build: Shaman was
            // updated under this Client, which hands over to it where it
            // watched the apply, and otherwise names the side to update.
            ManagedEvent::AnotherRelease(
                shaman_client_model::another_release::AnotherRelease::Updated,
            ) if self.state.model.update().updated_under().is_some() => {
                self.state.update_handoff = self.state.model.update().updated_under();
                Ok(ApplicationTransition::Exit)
            }
            ManagedEvent::AnotherRelease(release) => Err(anyhow!(release.in_a_terminal())),
            event @ ManagedEvent::ServerShutdown(_) => {
                self.state.apply(event);
                Ok(ApplicationTransition::Exit)
            }
            ManagedEvent::Remotes(remotes) => Ok(self.follow_remotes(remotes)),
            event => {
                let resolve_launch = matches!(&event, ManagedEvent::Connected(_))
                    && !self.state.initial_context_resolved
                    && *self.state.model.outlook() == Outlook::Local;
                let had_session = self.state.model.open().projection().is_some();
                let applied = self.state.apply(event);
                // Answering as another build, the Server was updated under
                // this Client, which leaves to hand over to the new one.
                if let Some(handoff) = applied.update_handoff {
                    self.state.update_handoff = Some(handoff);
                    return Ok(ApplicationTransition::Exit);
                }
                // What a Server answering asks again of what its loss cut
                // off goes beside whatever this event's own transition is,
                // for the Client to take after it.
                if applied.transition != ClientTransition::Continue {
                    self.state
                        .asked_again
                        .push(application_transition(applied.transition));
                }
                if let Some(route) = applied.reattach {
                    self.state
                        .asked_again
                        .push(ApplicationTransition::AttachSession(route));
                }
                if resolve_launch {
                    self.state.initial_context_resolved = true;
                    let request_id = self
                        .state
                        .begin_workspace_resolution(WorkspaceResolutionSurface::Outlook);
                    return Ok(ApplicationTransition::ResolveWorkspace {
                        outlook: Outlook::Local,
                        surface: WorkspaceResolutionSurface::Outlook,
                        request_id,
                        request: self.state.model.landing().launch_request(),
                    });
                }
                if had_session && self.state.model.open().projection().is_none() {
                    Ok(ApplicationTransition::SessionEnded)
                } else {
                    Ok(self.take_session_listing_transition())
                }
            }
        }
    }

    /// Carries out what the Client's own Server's listing of its Remotes
    /// changed, whichever Client or command changed it. A Remote removed ends
    /// as its Pairing does, and where the Outlook was turned toward it, the
    /// reader is told so on this machine's Landing. A Remote renamed is
    /// re-keyed in one atomic pass across the model and TUI — keeping open
    /// Sessions, drafts, and in-flight Prompts intact — and one gained joins
    /// whatever lists Everywhere; nothing is said of either.
    fn follow_remotes(&mut self, remotes: Vec<crate::protocol::Remote>) -> ApplicationTransition {
        let applied = self.state.apply(ManagedEvent::Remotes(remotes.clone()));
        if matches!(
            self.state.icon_picker.target(),
            Some(IconPickerTarget::Remote(_))
        ) && self.state.model.access_reading().editor.draft().is_none()
        {
            if let Some(notice) = self
                .state
                .model
                .access_reading()
                .editor
                .notice()
                .map(str::to_owned)
            {
                self.state.model.say(notice);
            }
            self.close_icon_picker();
        }

        self.state.know_remote_icons(&remotes);
        let changed = applied.remotes.unwrap_or_default();
        self.state
            .connect_overlay
            .take_remotes(remotes.clone(), &changed);
        if let Some(reference) = &applied.ended {
            self.state.session_interactions.remove(reference);
        }
        // Purge removed Remotes' TUI-only memories BEFORE re-keying renamed
        // Remotes, matching the model's remove-before-rename order so a
        // coalesced `remove(X) + rename(Y -> X)` never wipes live Y.
        for name in &changed.removed {
            self.state
                .purge_removed_tui_origin(&Outlook::Remote(name.clone()));
        }
        let mut turned = if let Some(outlook_removed) = &changed.outlook_removed {
            self.state
                .finish_turning_to_local_after_removal(applied.left_behind);
            self.state
                .settle_remote_failure(outlook_removed.message.clone());
            self.state.sync_composer_completion();
            Some(ApplicationTransition::TurnOutlook {
                outlook: Outlook::Local,
                catalog_origins: self.state.catalog_origins(),
            })
        } else {
            None
        };
        let renames = shaman_client_model::remotes::RemoteRenames::from_renamed(&changed.renamed);
        self.state.rename_outlook_memories(&renames);
        if let Some(outlook_renamed) = &changed.outlook_renamed
            && let Some(session) = &outlook_renamed.open_session
        {
            let catalog_origins = self.state.catalog_origins();
            turned = Some(if outlook_renamed.hydrated {
                ApplicationTransition::FollowRenamedSession {
                    catalog_origins,
                    session: session.clone(),
                }
            } else {
                ApplicationTransition::TurnOutlookAndViewAndAttach {
                    catalog_origins,
                    session: session.clone(),
                }
            });
        }
        let mut requests = self.state.model.sidebar_mut().take_remotes(&remotes);
        requests.extend(self.state.session_picker.take_remotes(&remotes));
        let reconciled = ApplicationTransition::ReconcileCatalogOrigins {
            catalog_origins: self.state.catalog_origins(),
            requests,
        };
        let Some(turned) = turned else {
            return reconciled;
        };
        // The turn goes first, and the streams and listings what else the
        // listing changed asks for go after it.
        self.state.asked_again.push(reconciled);
        turned
    }

    /// The one path a Pairing's end takes, whether the Remote revoked it or
    /// this user removed it: an Outlook turned toward it leaves first, so the
    /// turn's own bookkeeping cannot re-remember what is about to go, then
    /// its rows leave every listing and the memories held for that Outlook go
    /// with them.
    fn end_pairing(&mut self, outlook: &Outlook, message: &str) -> ApplicationTransition {
        let was_current = *outlook == *self.state.model.outlook();
        if was_current {
            self.leave_current_remote(outlook, message);
        }
        self.state.end_pairing_memories(outlook);
        self.state.sync_composer_completion();
        if was_current {
            return ApplicationTransition::TurnOutlook {
                outlook: Outlook::Local,
                catalog_origins: self.state.catalog_origins(),
            };
        }
        ApplicationTransition::ReconcileCatalogOrigins {
            catalog_origins: self.state.catalog_origins(),
            requests: Vec::new(),
        }
    }

    /// Turns the Outlook back to this Client's own Server because the Remote
    /// it was turned toward can no longer be worked in: whatever was about to
    /// be submitted there fails with `message`, and an open Session's composer
    /// and interaction state come home rather than stranding.
    fn leave_current_remote(&mut self, outlook: &Outlook, message: &str) {
        let applied = self.state.apply_letting_go(ClientEvent::RemoteLeft {
            origin: outlook.clone(),
            message: message.to_owned(),
        });
        if let Some(reference) = &applied.ended {
            self.state.session_interactions.remove(reference);
        }
        self.state.turn_outlook(Outlook::Local);
    }

    fn handle_origin_catalog(
        &mut self,
        outlook: Outlook,
        event: ManagedEvent,
    ) -> Result<ApplicationTransition> {
        if let ManagedEvent::RemoteFailed { status, message } = &event {
            let is_current = outlook == *self.state.model.outlook();
            let Some(name) = outlook.remote_name().map(str::to_owned) else {
                return Ok(ApplicationTransition::Continue);
            };
            if is_current {
                self.state.connect_overlay.remote_failed(&name, *status);
            }
            if *status == crate::protocol::RemoteStatus::Revoked {
                let transition = self.end_pairing(&outlook, message);
                if is_current {
                    self.state.settle_remote_failure(message.clone());
                }
                return Ok(transition);
            }
            self.state.model.model_picker_mut().forget_origin(&outlook);
            self.state.drop_origin_rows(&outlook);
            if !is_current {
                return Ok(ApplicationTransition::ReconcileCatalogOrigins {
                    catalog_origins: self.state.catalog_origins(),
                    requests: Vec::new(),
                });
            }
            self.leave_current_remote(&outlook, message);
            self.state.settle_remote_failure(message.clone());
            self.state.sync_composer_completion();
            return Ok(ApplicationTransition::TurnOutlook {
                outlook: Outlook::Local,
                catalog_origins: self.state.catalog_origins(),
            });
        }
        let had_session = self.state.model.open().projection().is_some();
        self.state.apply_origin_catalog(&outlook, event);
        if had_session && self.state.model.open().projection().is_none() {
            Ok(ApplicationTransition::SessionEnded)
        } else {
            Ok(self.take_session_listing_transition())
        }
    }

    /// Whether an Origin-stamped catalog event can change client state now.
    /// The current Outlook takes every event; a background Origin participates
    /// only while Everywhere includes it, for catalog movement and the Remote
    /// reachability transitions represented beside its cached rows — or, for
    /// its Model Catalog alone, while the Aside names a Session there.
    /// A model search also follows catalogs and reachability. The
    /// Workspace listing of every Origin followed is kept, so the Workspace
    /// Picker turned toward it opens on it at once.
    pub(super) fn accepts_catalog_event(&self, outlook: &Outlook, event: &ManagedEvent) -> bool {
        let listed_by_sidebar = self.state.model.sidebar().includes_origin(outlook);
        let listed_by_picker = self.state.session_picker.includes_origin(outlook);
        let named_by_aside = self
            .state
            .model
            .subagent_tree()
            .catalog_origins()
            .contains(outlook);
        let mentioning = self.state.composer_completion.completing_model();
        outlook == self.state.model.outlook()
            || (mentioning && event.changes_model_mentions())
            // That an Origin is newer is said whichever Outlook is turned to.
            || matches!(event, ManagedEvent::ChangeSkipped)
            || matches!(event, ManagedEvent::WorkspaceListing(_))
            || (matches!(event, ManagedEvent::ModelCatalog(_))
                && (listed_by_sidebar || listed_by_picker || named_by_aside))
            || (event.moves_the_session_catalog() && (listed_by_sidebar || listed_by_picker))
            || ((listed_by_sidebar || listed_by_picker)
                && matches!(event, ManagedEvent::RemoteFailed { .. }))
            || ((listed_by_sidebar || listed_by_picker)
                && matches!(
                    event,
                    ManagedEvent::Recovering(_)
                        | ManagedEvent::RemoteRecovered
                        | ManagedEvent::RemoteForbidden(_)
                        | ManagedEvent::RemoteRemoved
                ))
    }

    fn attach_session(
        &mut self,
        reference: SessionReference,
        snapshot: SessionSnapshot,
    ) -> Result<ApplicationTransition> {
        let closes_picker = self.state.session_picker.attaching_to(&reference);
        let answers_sidebar = self.state.sidebar.attaching_to(&reference);
        let taken = self.state.apply_attached_session(snapshot)?;
        if closes_picker {
            self.state.session_picker.close();
        }
        if answers_sidebar {
            self.state.sidebar.finish_attach();
        }
        // The model answers the viewing of the Session attached, a root.
        Ok(taken.viewed.map_or(
            ApplicationTransition::Continue,
            ApplicationTransition::ViewSession,
        ))
    }

    fn fail_open_session_attach(&mut self, failure: AttachFailure) -> ApplicationTransition {
        let left = self.state.fail_opening_session(failure);
        self.state.sidebar.fail_attach();
        if left {
            ApplicationTransition::DetachSession
        } else {
            ApplicationTransition::Continue
        }
    }

    fn load_model_catalog(
        &mut self,
        request: &ModelListRequest,
        catalog: ModelCatalog,
        listing: CatalogListing,
    ) -> ApplicationTransition {
        let accepted = self.state.model_picker.is_active_request(request);
        let current = self.state.agent_selection().cloned();
        if accepted {
            self.state
                .model
                .model_picker_mut()
                .adopt_catalog(request.outlook().clone(), catalog.clone());
            if self.state.composer_completion.completing_model() {
                self.state.sync_composer_completion();
            }
        }
        self.state.settings_panel.adopt_catalog(request, &catalog);
        self.state
            .model_picker
            .load(request, catalog, current.as_ref());
        if accepted && request.outlook() == &Outlook::Local {
            self.state.refresh_onboarding(Heard::Catalog);
        }
        if listing == CatalogListing::Complete {
            self.state.model_picker.finish(request);
        }
        if accepted {
            self.reconcile_model_options(listing);
        }
        ApplicationTransition::Continue
    }

    fn fail_model_catalog(
        &mut self,
        request: &ModelListRequest,
        error: String,
    ) -> ApplicationTransition {
        let accepted = self.state.model_picker.is_active_request(request);
        self.state
            .settings_panel
            .report_read_failure(request, &error);
        // A failed listing of the Client's own Server is Onboarding's to
        // retry too, whichever Outlook is on screen.
        if accepted && request.outlook() == &Outlook::Local {
            self.state.onboarding.fail_listing(&error);
        }
        self.state.model_picker.fail(request, error);
        if accepted {
            self.reconcile_model_options(CatalogListing::Complete);
        }
        ApplicationTransition::Continue
    }

    fn confirm_landing_agent_selection(
        &mut self,
        selection: AgentSelection,
    ) -> Result<ApplicationTransition> {
        self.apply_to_model(ClientEvent::LandingAgentSelectionConfirmed(selection))
    }

    fn fail_landing_agent_selection(&mut self, error: String) -> Result<ApplicationTransition> {
        self.apply_to_model(ClientEvent::LandingAgentSelectionConfirmationFailed(error))
    }

    /// Hands `event` to the model's one entrance, where the TUI has nothing
    /// of its own to do but let go of a claim the event let go of, and asks
    /// of a Server what the model asks.
    fn apply_to_model(&mut self, event: ClientEvent) -> Result<ApplicationTransition> {
        Ok(application_transition(
            self.state.apply_letting_go(event).transition,
        ))
    }

    fn accept_agent_selection_update(
        &mut self,
        operation_id: AgentSelectionOperationId,
        selection: AgentSelection,
    ) -> Result<ApplicationTransition> {
        self.apply_to_model(ClientEvent::AgentSelectionUpdated {
            operation_id,
            selection,
        })
    }

    fn fail_agent_selection_update(
        &mut self,
        operation_id: AgentSelectionOperationId,
        error: String,
    ) -> Result<ApplicationTransition> {
        self.apply_to_model(ClientEvent::AgentSelectionUpdateFailed {
            operation_id,
            error,
        })
    }

    /// Input may arrive after a Session update and before the next draw. Resolve
    /// selection validity against that update before acting on cached cells.
    fn refresh_text_selection(&self) {
        if self
            .state
            .text_selection
            .get()
            .is_some_and(|selection| !self.state.selection_surface_visible(selection.surface))
        {
            self.state.text_selection.set(None);
        }
        if self.state.text_selection.get().is_none()
            && self
                .state
                .left_press
                .as_ref()
                .is_none_or(|press| press.selection_anchor.is_none())
        {
            return;
        }
        let Some(interaction) = self
            .state
            .model
            .open()
            .reference()
            .and_then(|reference| self.state.session_interaction(reference))
        else {
            return;
        };
        let Some(width) = interaction
            .viewport
            .borrow()
            .as_ref()
            .map(|view| view.content_width)
        else {
            return;
        };
        self.state.transcript_view(&self.theme, width);
        if self.state.text_selection.get().is_some_and(|selection| {
            selection.surface == SelectionSurface::Transcript
                && selection.epoch != self.state.transcript_cache.selection_epoch()
        }) {
            self.state.text_selection.set(None);
        }
    }

    /// The Transcript cell under a screen position while the Transcript can
    /// take the pointer: no overlay owns input and the position lies on a
    /// projected row.
    fn transcript_cell(&self, position: Position) -> Option<SelectionCell> {
        if self.state.overlay_owns_input()
            || self.state.reconnect_overlay_visible()
            || self.state.active_selection_overlay_area().is_some()
        {
            return None;
        }
        let interaction = self
            .state
            .model
            .open()
            .reference()
            .and_then(|session| self.state.session_interaction(session))?;
        let viewport = interaction.viewport.borrow();
        let viewport = viewport.as_ref()?;
        // The cell immediately past the edge's grab zone belongs to ordinary
        // main-view Text Selection even though the Content Column's layout
        // padding leaves its first painted cell one column farther right.
        // Map only that boundary cell; the rest of a centered gutter remains
        // inert as ADR 0012 requires.
        let position = if self
            .state
            .sidebar
            .column()
            .borders_edge_on_main_side(position)
        {
            Position::new(viewport.content_left, position.y)
        } else if self
            .state
            .aside
            .column()
            .borders_edge_on_main_side(position)
        {
            Position::new(
                viewport
                    .content_left
                    .saturating_add(viewport.content_width.saturating_sub(1)),
                position.y,
            )
        } else {
            position
        };
        let row = viewport.transcript_row(position)?;
        (row < self.state.transcript_cache.row_count()).then_some(SelectionCell {
            row,
            column: usize::from(position.x - viewport.content_left),
        })
    }

    fn transcript_hyperlink(&self, position: Position) -> Option<String> {
        let cell = self.transcript_cell(position)?;
        self.state
            .transcript_cache
            .hyperlink_at(cell.row, cell.column)
    }

    /// Marks the word or whole Line under a Transcript cell.
    fn select_transcript_text(&mut self, position: Position, granularity: SelectionGranularity) {
        let Some(cell) = self.transcript_cell(position) else {
            return;
        };
        let bounds = match granularity {
            SelectionGranularity::Word => self
                .state
                .transcript_cache
                .word_cells(cell.row, cell.column),
            SelectionGranularity::Line => self.state.transcript_cache.line_cells(cell.row),
            SelectionGranularity::Cell => None,
        };
        let Some((anchor, focus)) = bounds else {
            return;
        };
        self.state.composers_mut().clear_selections();
        self.state.text_selection.set(Some(TextSelection {
            surface: SelectionSurface::Transcript,
            anchor,
            focus,
            epoch: self.state.transcript_cache.selection_epoch(),
            granularity,
        }));
    }

    /// Distance beyond the Transcript determines rows per presentation tick.
    fn transcript_drag_scroll(&self) -> Option<(ScrollDirection, usize)> {
        let press = self.state.left_press.as_ref()?;
        let (_, epoch, surface) = press.selection_anchor?;
        if surface != SelectionSurface::Transcript {
            return None;
        }
        if !press.dragged || epoch != self.state.transcript_cache.selection_epoch() {
            return None;
        }
        let interaction = self
            .state
            .session_interaction(self.state.model.open().reference()?)?;
        let viewport = interaction.viewport.borrow();
        let viewport = viewport.as_ref()?;
        if viewport.content_rows == 0 || viewport.content_width == 0 {
            return None;
        }
        let bottom = viewport.content_top + viewport.content_rows;
        if press.pointer.y < viewport.content_top {
            Some((
                ScrollDirection::Up,
                usize::from(viewport.content_top - press.pointer.y),
            ))
        } else if press.pointer.y >= bottom {
            Some((
                ScrollDirection::Down,
                usize::from(press.pointer.y - bottom) + 1,
            ))
        } else {
            None
        }
    }

    /// Clicks at `position` with `modifiers` held.
    fn click(
        &mut self,
        position: Position,
        modifiers: KeyModifiers,
    ) -> Result<ApplicationTransition> {
        self.invoke_semantic(SemanticInvocation {
            id: SemanticCommandId::PointerClick {
                modifiers: super::commands::model_modifiers(modifiers),
            },
            subject: SemanticSubject::ScreenPosition(position),
        })
    }

    /// Resolves a pointer gesture at `position`, with `modifiers` held,
    /// through the same mode table as other input, so the surface that owns
    /// the pointer acts on it.
    fn resolve_pointer(
        &mut self,
        kind: MouseEventKind,
        position: Position,
        modifiers: KeyModifiers,
    ) -> Result<ApplicationTransition> {
        let event = InputEvent::Mouse(MouseEvent {
            kind,
            column: position.x,
            row: position.y,
            modifiers,
        });
        self.command_for_input_mode(event)
            .map_or(Ok(ApplicationTransition::Continue), |command| {
                self.handle_command(command)
            })
    }

    fn update_text_selection_drag(&mut self, position: Position, scroll_rows: usize) {
        let Some(press) = &mut self.state.left_press else {
            return;
        };
        press.move_to(position);
        if let Some(anchor) = press.composer_anchor.clone() {
            if press.dragged
                && let Some(frame) = self.state.composers().selection_frame()
                && let Some(cell) = frame.cell(position)
                && let Some(focus) = frame.cell_range(cell)
            {
                let (anchor, focus) = if focus.start < anchor.start {
                    (anchor.end, focus.start)
                } else if focus.start > anchor.start {
                    (anchor.start, focus.end)
                } else {
                    (anchor.start, anchor.start)
                };
                self.state.text_selection.set(None);
                let key = self.state.composer_key();
                let marked = self.state.composers().marked(&key);
                let (anchor, focus) = (marked.written(anchor), marked.written(focus));
                self.state.composers_mut().select(key, anchor, focus);
            }
            return;
        }
        if let Some((anchor, epoch, surface)) = press.selection_anchor
            && surface != SelectionSurface::Transcript
        {
            if press.dragged
                && let Some(frame) = self
                    .state
                    .selection_frames
                    .borrow()
                    .iter()
                    .find(|frame| frame.surface == surface && frame.epoch() == epoch)
                && let Some(focus) = frame.cell(position)
            {
                self.state
                    .text_selection
                    .set((anchor != focus).then_some(TextSelection {
                        anchor,
                        focus,
                        epoch,
                        surface,
                        granularity: SelectionGranularity::Cell,
                    }));
            }
            return;
        }
        if scroll_rows > 0
            && let Some((direction, _)) = self.transcript_drag_scroll()
        {
            self.state.navigate_transcript(direction, Some(scroll_rows));
        }
        if let Some(press) = &self.state.left_press
            && press.dragged
            && let Some((anchor, epoch, surface)) = press.selection_anchor
            && epoch == self.state.transcript_cache.selection_epoch()
            && let Some(interaction) = self
                .state
                .model
                .open()
                .reference()
                .and_then(|session| self.state.session_interactions.get(session))
            && let Some(viewport) = interaction.viewport.borrow().as_ref()
            && viewport.content_width > 0
            && viewport.content_rows > 0
        {
            let row = viewport.scroll_position
                + usize::from(
                    position.y.clamp(
                        viewport.content_top,
                        viewport.content_top + viewport.content_rows - 1,
                    ) - viewport.content_top,
                );
            let column = usize::from(
                position.x.clamp(
                    viewport.content_left,
                    viewport.content_left + viewport.content_width - 1,
                ) - viewport.content_left,
            );
            let focus = SelectionCell {
                row: row.min(self.state.transcript_cache.row_count().saturating_sub(1)),
                column,
            };
            self.state
                .text_selection
                .set((anchor != focus).then_some(TextSelection {
                    anchor,
                    focus,
                    epoch,
                    surface,
                    granularity: SelectionGranularity::Cell,
                }));
        }
    }

    /// Runs one semantic command against what it names. Every surface that can
    /// drive the view — a keybinding, a slash command, a click, and one day a
    /// plugin — arrives here, so a behavior is defined once and invoked by
    /// its ID rather than reimplemented per input.
    /// Opens the Session `subject` names from a Transcript entry leading into
    /// it — a Session heading a tree of its own, which may since have been
    /// deleted — naming it `named` should it fail to open. The Transcript the
    /// reader asked from stays on show until that Session is in hand, and
    /// stays if it cannot be opened. One known to be gone is not asked for,
    /// nor is anything when the invocation names no Session.
    fn open_led_session(
        &mut self,
        subject: SemanticSubject,
        named: &'static str,
    ) -> ApplicationTransition {
        match subject {
            SemanticSubject::Session(session) if !self.state.model.has_departed(&session) => {
                // Leaving for another Session takes no selection along, so
                // the press that asked is a way in and never a copy.
                self.state.text_selection.set(None);
                if session.origin != *self.state.model.outlook() {
                    return self.open_across_outlook(session);
                }
                self.state.opening_led = Some(LedOpening {
                    session: session.clone(),
                    named,
                });
                ApplicationTransition::ViewAndAttachSession(session)
            }
            SemanticSubject::Session(_)
            | SemanticSubject::View
            | SemanticSubject::ScreenPosition(_)
            | SemanticSubject::ComposerCursor(_)
            | SemanticSubject::Turn(_)
            | SemanticSubject::Approval(_)
            | SemanticSubject::Questionnaire(_)
            | SemanticSubject::Origin(_)
            | SemanticSubject::Reference(_)
            | SemanticSubject::Hyperlink(_)
            | SemanticSubject::Attachment(_)
            | SemanticSubject::Diagram(_)
            | SemanticSubject::Workspace { .. }
            | SemanticSubject::Text(_)
            | SemanticSubject::Relay(_) => ApplicationTransition::Continue,
        }
    }

    /// Opens `session`, a Session of the tree the reader is in, on the
    /// Server it lives on, which is not the one the Outlook faces: a remote
    /// Subagent, or the Session a Subagent there steps back to. The Outlook
    /// stays on the tree's heading Origin, so the Sidebar stays put and New
    /// Session keeps its target; the route moves at once and the Session is
    /// attached where it lives.
    fn open_within_outlook(&mut self, session: SessionReference) -> ApplicationTransition {
        self.state.open_session_route(session.clone());
        ApplicationTransition::AttachSession(session)
    }

    /// Opens `session`, a top-level Session heading a tree of its own — a
    /// Sidekick's, opened from a Prompt it sent — on the Server it lives on,
    /// which is not the one the Outlook faces. The Outlook turns toward it as
    /// opening a row of it under Everywhere does, toward the Workspace the
    /// client remembers there, since that Session is now what the main view
    /// is for.
    pub(super) fn open_across_outlook(
        &mut self,
        session: SessionReference,
    ) -> ApplicationTransition {
        self.state.turn_outlook_for_session(
            session.clone(),
            crate::protocol::ResolvedWorkspace::directory(PathBuf::from(".")),
        );
        ApplicationTransition::TurnOutlookAndViewAndAttach {
            catalog_origins: self.state.catalog_origins(),
            session,
        }
    }

    /// What takes the keys of `/serve`'s overlay, where it has them.
    fn serve_input_mode(&self) -> Option<ServeInputMode> {
        self.state
            .serve_overlay_has_the_keys()
            .then(|| self.state.serve_overlay.input_mode(self.state.serve_ways()))
    }

    pub(super) fn invoke_semantic(
        &mut self,
        invocation: impl Into<SemanticInvocation>,
    ) -> Result<ApplicationTransition> {
        self.dispatch_semantic(invocation.into(), None)
    }

    fn start_interactive_receiver(&mut self) -> ApplicationTransition {
        if let Some(session) = self.state.connect_overlay.interactive_mut() {
            if session.choose_another_relay() {
                return ApplicationTransition::Continue;
            }
            if self.state.model.interactive_available().is_err() {
                session.confirm_relay(&self.state.model);
                return ApplicationTransition::Continue;
            }
        } else if self.state.model.interactive_available().is_err()
            || !self
                .state
                .connect_overlay
                .choose_machine_interactive(&self.state.model.discovery)
        {
            return ApplicationTransition::Continue;
        }
        if self.state.needs_first_use_identity() {
            self.setup_identity(RequestingOverlay::Pair, IdentityUse::InteractiveLaptop)
        } else {
            self.use_identity_again(IdentityUse::InteractiveLaptop)
        }
    }

    // A draft belongs to an invocation only when the reader submitted it.
    // A palette choice or shortcut can happen over identical unsent text.
    fn dispatch_semantic(
        &mut self,
        invocation: SemanticInvocation,
        submitted: Option<DraftKey>,
    ) -> Result<ApplicationTransition> {
        self.refresh_text_selection();
        let command = match invocation.id {
            SemanticCommandId::PeersOpen => SemanticCommandId::ServeOpen,
            other => other,
        };
        if !self.state.model.access_reading().ready
            && matches!(
                command,
                SemanticCommandId::ServeOpen
                    | SemanticCommandId::ServeInvitePhone
                    | SemanticCommandId::ServeEndInvite
                    | SemanticCommandId::ServeRemovePeer
                    | SemanticCommandId::ConnectRemoveRemote
                    | SemanticCommandId::ConnectOpen
                    | SemanticCommandId::ConnectEditRemote
                    | SemanticCommandId::RemoteIconChoose
                    | SemanticCommandId::RemoteEditSave
                    | SemanticCommandId::PairOpen
                    | SemanticCommandId::RelayOpen
            )
        {
            return Ok(ApplicationTransition::Continue);
        }
        // A surface that names its own subject — a Sidebar row, a picker row,
        // a menu item — reaches a semantic command without passing the
        // CommandId choke point, so the same one question is asked of the
        // invocation it built.
        if let Some(origin) = self.semantic_origin(command, &invocation.subject)
            && self.refuse_if_unreachable(&origin)
        {
            return Ok(ApplicationTransition::Continue);
        }
        if self.refuse_if_not_allowed(command, &invocation.subject) {
            return Ok(ApplicationTransition::Continue);
        }
        if self.refuse_pending_selection(command)
            || (command == SemanticCommandId::DirectoryBrowserChoose
                && self.state.model.selection_update_pending()
                && self.state.browser_choice_lands())
        {
            return Ok(ApplicationTransition::Continue);
        }
        // Choice pickers can sit above the settings panel. Semantic
        // invocations obey the same ownership as terminal input: an editor
        // hidden beneath a newer overlay accepts nothing.
        if (self.state.theme_picker.is_open() || self.state.model_picker.is_open())
            && matches!(
                command,
                SemanticCommandId::SettingsNumericInsert(_)
                    | SemanticCommandId::SettingsNumericDeleteBackward
                    | SemanticCommandId::SettingsNumericApply
                    | SemanticCommandId::SettingsNumericCancel
            )
        {
            return Ok(ApplicationTransition::Continue);
        }
        // The list editor takes a command only while it holds the keys, read
        // off the one surface terminal input is routed to, so no overlay
        // standing over it — a picker the panel opened, or any other — lets
        // an edit, a cancel or a save reach a draft the reader cannot see.
        if matches!(
            command,
            SemanticCommandId::SettingsListPrevious
                | SemanticCommandId::SettingsListNext
                | SemanticCommandId::SettingsListInsert
                | SemanticCommandId::SettingsListDeleteBackward
                | SemanticCommandId::SettingsListRemove
                | SemanticCommandId::SettingsListBrowse
                | SemanticCommandId::SettingsListSave
                | SemanticCommandId::SettingsListCancel
        ) && !matches!(
            self.state.surface_above_interventions(),
            Some(SurfaceAboveInterventions::Selection(
                SelectionSurface::ListEditor
            ))
        ) {
            return Ok(ApplicationTransition::Continue);
        }
        if let Some(transition) = self.invoke_update_command(command) {
            return Ok(transition);
        }
        // What the model says acts on a Session is the model's to carry out.
        if SemanticSessionCommand::acts_on_session(command) {
            return Ok(self.take_session_command(invocation));
        }
        match command {
            // Reserved for opening an Attachment at full size, which is a later
            // change: a thumbnail's click target reaches it, and it does
            // nothing yet.
            SemanticCommandId::AttachmentOpen => Ok(ApplicationTransition::Continue),
            SemanticCommandId::DiagramSourceToggle => {
                self.toggle_diagram_source(invocation.subject);
                Ok(ApplicationTransition::Continue)
            }
            // Desktop-only Mermaid diagram and expanded viewer commands
            // (`only: Some(ClientKind::Desktop)` in the catalog).
            SemanticCommandId::DiagramExpand
            | SemanticCommandId::DiagramCopySource
            | SemanticCommandId::DiagramCopyImage
            | SemanticCommandId::DiagramSaveSvg
            | SemanticCommandId::DiagramSavePng
            | SemanticCommandId::DiagramViewerZoomIn
            | SemanticCommandId::DiagramViewerZoomOut
            | SemanticCommandId::DiagramViewerFit
            | SemanticCommandId::DiagramViewerReset
            | SemanticCommandId::DiagramViewerClose
            | SemanticCommandId::VisualOpen
            | SemanticCommandId::VisualActivate
            | SemanticCommandId::VisualRestart
            | SemanticCommandId::VisualFocus
            | SemanticCommandId::VisualFocusRelease
            | SemanticCommandId::VisualCopyDescription
            | SemanticCommandId::VisualViewerClose
            | SemanticCommandId::VisualViewSource
            | SemanticCommandId::VisualCopySource
            | SemanticCommandId::VisualCopyImage
            | SemanticCommandId::VisualSavePng => Ok(ApplicationTransition::Continue),
            SemanticCommandId::VisualSaveHtml => {
                Ok(self.run_visual_export_command(invocation.subject))
            }
            // Carried out above, by `/update`'s own surface.
            SemanticCommandId::UpdateOpen
            | SemanticCommandId::UpdateCheck
            | SemanticCommandId::UpdateClose
            | SemanticCommandId::UpdateActionPrevious
            | SemanticCommandId::UpdateActionNext
            | SemanticCommandId::UpdateActionRun
            | SemanticCommandId::UpdateNotesPageUp
            | SemanticCommandId::UpdateNotesPageDown
            | SemanticCommandId::UpdateSnooze
            | SemanticCommandId::UpdateStage
            | SemanticCommandId::UpdateApplyConfirm
            | SemanticCommandId::UpdateApply
            | SemanticCommandId::UpdateApplyCancel
            | SemanticCommandId::UpdateCopyCommand
            | SemanticCommandId::UpdateCopyReleaseUrl
            | SemanticCommandId::NetworkMapToggle
            | SemanticCommandId::NetworkMapBack
            | SemanticCommandId::NetworkMapForward
            | SemanticCommandId::NetworkMapSearch
            | SemanticCommandId::NetworkMapZoomIn
            | SemanticCommandId::NetworkMapZoomOut
            | SemanticCommandId::NetworkMapFitAll
            | SemanticCommandId::NetworkMapResetLayout
            | SemanticCommandId::NetworkMapCentre
            | SemanticCommandId::NetworkMapFocusSelection
            | SemanticCommandId::NetworkMapShowGraph
            | SemanticCommandId::NetworkMapShowList => Ok(ApplicationTransition::Continue),
            SemanticCommandId::WslOpen => Ok(self.invoke_wsl_open()),
            SemanticCommandId::HyperlinkOpen => {
                let target = match invocation.subject {
                    SemanticSubject::Hyperlink(target) => target,
                    SemanticSubject::Reference(reference) => {
                        let model = &self.state.model;
                        if let Some(at) = model.reference_reader(model.open_origin(), &reference) {
                            if !model.issues().is_open() {
                                self.invoke_semantic(SemanticCommandId::IssuesToggle)?;
                            }
                            if self.state.model.issues().is_open() {
                                self.state.model.issues_mut().show_issue(at);
                                return Ok(ApplicationTransition::Continue);
                            }
                        }
                        reference.url.clone()
                    }
                    _ => return Ok(ApplicationTransition::Continue),
                };
                Ok(super::clipboard::safe_hyperlink_target(&target)
                    .map_or(ApplicationTransition::Continue, |target| {
                        ApplicationTransition::OpenHyperlink(target.to_owned())
                    }))
            }
            SemanticCommandId::PointerClick { modifiers } => {
                let SemanticSubject::ScreenPosition(position) = invocation.subject else {
                    return Ok(ApplicationTransition::Continue);
                };
                if self
                    .state
                    .active_selection_overlay_area()
                    .is_some_and(|area| !area.contains(position))
                {
                    return self
                        .command_for_input_mode(InputEvent::Key(KeyEvent::new(
                            KeyCode::Esc,
                            KeyModifiers::NONE,
                        )))
                        .map_or(Ok(ApplicationTransition::Continue), |command| {
                            self.handle_command(command)
                        });
                }
                // Resolve a recognized click through the same mode table as other
                // input, so overlays retain their ownership of pointer actions.
                self.resolve_pointer(
                    MouseEventKind::Up(MouseButton::Left),
                    position,
                    super::commands::terminal_modifiers(modifiers),
                )
            }
            SemanticCommandId::PointerDrag => {
                // The Usage Metrics view covers the whole frame and holds no
                // text to select, so a drag over it is its own, through the
                // same table as its clicks. The drag still marks the press as
                // dragged, so letting go is not a click where it ends.
                if self.state.metrics_view.is_open() {
                    let SemanticSubject::ScreenPosition(position) = invocation.subject else {
                        return Ok(ApplicationTransition::Continue);
                    };
                    if let Some(press) = &mut self.state.left_press {
                        press.move_to(position);
                    }
                    return self.resolve_pointer(
                        MouseEventKind::Drag(MouseButton::Left),
                        position,
                        KeyModifiers::NONE,
                    );
                }
                if self.state.sidebar.column().edge_is_held() {
                    let SemanticSubject::ScreenPosition(position) = &invocation.subject else {
                        return Ok(ApplicationTransition::Continue);
                    };
                    // The Sidebar column includes its rule, so a choice one
                    // wider than the pointer's zero-based screen column puts
                    // that rule directly under the pointer. The Sidebar
                    // resolves that choice under the last frame's floors,
                    // then the semantic setter owns the view-state mutation.
                    let Some(columns) = self.state.sidebar.column().width_at_held_edge(*position)
                    else {
                        return Ok(ApplicationTransition::Continue);
                    };
                    return self.invoke_semantic(SemanticCommandId::SidebarWidthSet { columns });
                }
                if self.state.aside.column().edge_is_held() {
                    let SemanticSubject::ScreenPosition(position) = &invocation.subject else {
                        return Ok(ApplicationTransition::Continue);
                    };
                    let Some(columns) = self.state.aside.column().width_at_held_edge(*position)
                    else {
                        return Ok(ApplicationTransition::Continue);
                    };
                    return self.invoke_semantic(SemanticCommandId::AsideWidthSet { columns });
                }
                if let SemanticSubject::ScreenPosition(position) = invocation.subject {
                    self.update_text_selection_drag(position, 1);
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::TextSelectionWord | SemanticCommandId::TextSelectionLine => {
                if let SemanticSubject::ScreenPosition(position) = invocation.subject {
                    let granularity = if invocation.id == SemanticCommandId::TextSelectionWord {
                        SelectionGranularity::Word
                    } else {
                        SelectionGranularity::Line
                    };
                    self.select_transcript_text(position, granularity);
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::TextSelectionClear => {
                self.state.text_selection.set(None);
                self.state.composers_mut().clear_selections();
                if let Some(press) = &mut self.state.left_press {
                    press.selection_anchor = None;
                    press.composer_anchor = None;
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::TextSelectionCopy => {
                if let Some(text) = self
                    .state
                    .composers()
                    .copy_selection(self.state.composer_key())
                {
                    return Ok(ApplicationTransition::CopyToClipboard(text.into()));
                }
                Ok(self
                    .state
                    .text_selection
                    .get()
                    .and_then(|selection| match selection.surface {
                        SelectionSurface::Transcript => self.state.transcript_cache.copy_selection(
                            selection,
                            self.state.model.settings().text_selection.plain_text,
                        ),
                        _ => self
                            .state
                            .selection_frames
                            .borrow()
                            .iter()
                            .find(|frame| {
                                frame.surface == selection.surface
                                    && frame.epoch() == selection.epoch
                            })
                            .and_then(|frame| frame.copy(selection))
                            .map(Into::into),
                    })
                    .map_or(
                        ApplicationTransition::Continue,
                        ApplicationTransition::CopyToClipboard,
                    ))
            }
            SemanticCommandId::ComposerPlaceCursor => {
                if !self.state.overlay_owns_input()
                    && !self.state.reconnect_overlay_visible()
                    && !self.state.model.is_subagent_session()
                    && let SemanticSubject::ComposerCursor(target) = invocation.subject
                {
                    self.state
                        .sidebar
                        .hand_back_keys(self.state.model.sidebar());
                    self.state.aside.hand_back_keys();
                    self.state.close_composer_mode();
                    self.state
                        .navigate_composer(|composers, key| composers.place_cursor(key, target));
                }
                Ok(ApplicationTransition::Continue)
            }
            // Only a side column's claim is given up: a composer that already
            // has the keys keeps whatever it was in the middle of, an armed
            // interrupt or a queued Prompt in hand included.
            SemanticCommandId::ComposerFocus => {
                if !self.state.overlay_owns_input()
                    && !self.state.reconnect_overlay_visible()
                    && !self.state.composer_focused()
                {
                    self.state
                        .sidebar
                        .hand_back_keys(self.state.model.sidebar());
                    self.state.aside.hand_back_keys();
                    self.state.close_composer_mode();
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ComposerClipboardPaste => Ok(self.paste_from_clipboard()),
            SemanticCommandId::ComposerPasteExpand => Ok(self.expand_paste()),
            command @ (SemanticCommandId::ComposerMenuPrevious
            | SemanticCommandId::ComposerMenuNext
            | SemanticCommandId::ComposerMenuSelect
            | SemanticCommandId::ComposerMenuClose) => self.handle_composer_menu_command(command),
            SemanticCommandId::ApplicationExit => Ok(ApplicationTransition::Exit),
            SemanticCommandId::QueuedPromptsOpen => {
                if self.refuse_if_unavailable(SemanticCommandId::QueuedPromptsOpen) {
                    return Ok(ApplicationTransition::Continue);
                }
                self.apply_to_model(ClientEvent::Reader(ReaderAct::OpenQueuedPrompts))
            }
            SemanticCommandId::CommandPaletteOpen => {
                self.state.toggle_palette();
                Ok(ApplicationTransition::Continue)
            }
            command @ (SemanticCommandId::LinkAdd
            | SemanticCommandId::InviteComputer
            | SemanticCommandId::SidebarScopeChoose
            | SemanticCommandId::ServerRestart
            | SemanticCommandId::TranscriptFocus
            | SemanticCommandId::SettingsRowDetailsToggle
            | SemanticCommandId::SettingsRowKeyCopy) => {
                self.refuse_if_unavailable(command);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectOpen => {
                self.state
                    .connect_overlay
                    .open(&mut self.state.model.discovery);
                self.state.close_composer_mode();
                Ok(ApplicationTransition::BeginConnecting)
            }
            SemanticCommandId::PairOpen => Ok(self.begin_pairing(None)),
            SemanticCommandId::ConnectInteractivePair => Ok(self.start_interactive_receiver()),
            SemanticCommandId::VerifyInteractiveCode => {
                if self
                    .state
                    .serve_overlay
                    .interactive()
                    .is_some_and(|x| x.is_awaiting_code_input())
                {
                    self.invoke_semantic(SemanticCommandId::ServeConfirm)
                } else if self
                    .state
                    .connect_overlay
                    .interactive()
                    .is_some_and(|x| x.is_awaiting_code_input())
                {
                    self.invoke_semantic(SemanticCommandId::ConnectConfirm)
                } else {
                    Ok(ApplicationTransition::Continue)
                }
            }
            SemanticCommandId::EndInteractivePair => {
                if self.state.serve_overlay.interactive().is_some() {
                    self.invoke_semantic(SemanticCommandId::ServeClose)
                } else if self.state.connect_overlay.interactive().is_some() {
                    self.invoke_semantic(SemanticCommandId::ConnectClose)
                } else {
                    Ok(ApplicationTransition::Continue)
                }
            }
            SemanticCommandId::ConnectConfirm => {
                if self.state.model.has_retarget_warning() {
                    self.state.model.accept_invite_target();
                    return Ok(ApplicationTransition::Continue);
                }
                if self.state.model.invite_login_open() {
                    self.state.model.begin_invite_login();
                    return Ok(ApplicationTransition::Continue);
                }
                if self.state.connect_overlay.invite_entry().is_some() {
                    let found = &self.state.model.discovery;
                    if found.missing().is_some() {
                        return Ok(ApplicationTransition::Continue);
                    }
                    if let Some(name) = found.selected().and_then(|machine| {
                        machine
                            .saved_remote(&self.state.model.machines())
                            .map(str::to_owned)
                    }) {
                        self.state
                            .connect_overlay
                            .open_for(&mut self.state.model.discovery, Outlook::Remote(name));
                        return Ok(ApplicationTransition::BeginConnecting);
                    }
                }

                if self.state.connect_overlay.details().is_some()
                    && let Some((request, prepare)) = self.state.connect_overlay.retry_prepare()
                {
                    return Ok(ApplicationTransition::PrepareInvite { request, prepare });
                }
                if let Some((id, answer)) = self.state.connect_overlay.accept_offer() {
                    return Ok(ApplicationTransition::AnswerOffer { id, answer });
                }
                if self.state.connect_overlay.accepting().is_some() {
                    return Ok(ApplicationTransition::Continue);
                }
                if self
                    .state
                    .connect_overlay
                    .interactive()
                    .is_some_and(|s| s.is_choosing_relay())
                {
                    return Ok(self.start_interactive_receiver());
                }
                if self
                    .state
                    .connect_overlay
                    .interactive_mut()
                    .is_some_and(|s| s.retry())
                {
                    return Ok(self.start_interactive_receiver());
                }
                self.expire_exchange();
                if let Some(session) = self.state.connect_overlay.interactive_mut() {
                    if let Some(code_req) = session.submit_code() {
                        return Ok(ApplicationTransition::SubmitInteractiveLaptopCode(code_req));
                    }
                    return Ok(ApplicationTransition::Continue);
                }
                if matches!(self.state.model.invite_review(), Some(Review::Ready { .. })) {
                    if self.state.model.invite_name_error().is_some() {
                        return Ok(ApplicationTransition::Continue);
                    }
                    return Ok(if self.state.needs_first_use_identity() {
                        self.setup_identity(RequestingOverlay::Pair, IdentityUse::PrepareInvite)
                    } else {
                        self.use_identity_again(IdentityUse::PrepareInvite)
                    });
                }
                if self.state.connect_overlay.invite_entry().is_some()
                    && self.state.model.discovery.selected().is_some_and(|m| {
                        !self
                            .state
                            .model
                            .discovery
                            .waiting_relays(&m.fingerprint)
                            .is_empty()
                    })
                    && self.state.model.interactive_available().is_ok()
                {
                    return Ok(self.start_interactive_receiver());
                }
                if self
                    .state
                    .connect_overlay
                    .choose_machine(&mut self.state.model)
                {
                    return Ok(ApplicationTransition::Continue);
                }
                if self
                    .state
                    .connect_overlay
                    .details()
                    .is_some_and(|d| d.pair_back.chosen())
                    && self.state.pair_back_option() != PairBackOption::Offerable
                {
                    self.state.connect_overlay.refuse_offer();
                    return Ok(ApplicationTransition::Continue);
                }
                if let Some((request, redemption)) = self.state.connect_overlay.begin_redemption() {
                    return Ok(ApplicationTransition::RedeemInvite {
                        request,
                        redemption,
                    });
                }
                Ok(self
                    .state
                    .connect_overlay
                    .begin_preview(&mut self.state.model.discovery)
                    .map_or(ApplicationTransition::Continue, |(request, invite)| {
                        ApplicationTransition::PreviewInvite { request, invite }
                    }))
            }
            SemanticCommandId::ConnectFocusNext => {
                if self.state.model.invite_review().is_some() {
                    self.state.model.focus_next_invite_field();
                } else {
                    self.state
                        .connect_overlay
                        .focus_next(&mut self.state.model.discovery);
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectPrevious => {
                self.state
                    .connect_overlay
                    .select_previous(&mut self.state.model.discovery);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectNext => {
                self.state
                    .connect_overlay
                    .select_next(&mut self.state.model.discovery);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::OutlookSelect => {
                let Some(outlook) = self.state.connect_overlay.selected_outlook() else {
                    return Ok(ApplicationTransition::Continue);
                };
                self.state
                    .connect_overlay
                    .close(&mut self.state.model.discovery);
                if *self.state.model.outlook() == outlook {
                    return Ok(ApplicationTransition::Continue);
                }
                self.state.turn_outlook(outlook.clone());
                let catalog_origins = self.state.catalog_origins();
                Ok(ApplicationTransition::TurnOutlook {
                    outlook,
                    catalog_origins,
                })
            }
            SemanticCommandId::ConnectRestoreOrder => {
                self.state.model.restore_invite_order();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectMoveAddressUp => {
                if self.state.model.invite_review().is_some() {
                    self.state.model.move_invite_way(None, -1);
                } else {
                    self.state.connect_overlay.move_way_up();
                    self.state.invalidate_changed_ways();
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectMoveAddressDown => {
                if self.state.model.invite_review().is_some() {
                    self.state.model.move_invite_way(None, 1);
                } else {
                    self.state.connect_overlay.move_way_down();
                    self.state.invalidate_changed_ways();
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectPairAnother => {
                if self.state.connect_overlay.picker_rows().is_none() {
                    return Ok(ApplicationTransition::Continue);
                }
                self.state.connect_overlay.open_invite_entry();
                Ok(ApplicationTransition::FindMachines(
                    self.state.model.start_discovery(false),
                ))
            }
            SemanticCommandId::ConnectPasteSelected => {
                if self.state.connect_overlay.invite_entry().is_some()
                    && self.state.model.discovery.selected().is_some()
                {
                    self.state.model.expect_selected_machine();
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectLookAgain => {
                if self.state.connect_overlay.invite_entry().is_none()
                    || !self.state.model.discovery.can_refresh()
                {
                    return Ok(ApplicationTransition::Continue);
                }
                Ok(ApplicationTransition::FindMachines(
                    self.state.model.start_discovery(true),
                ))
            }
            SemanticCommandId::ConnectToggleOfferSharing => {
                self.state.connect_overlay.toggle_network_sharing();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectAcceptOffer => {
                self.state.connect_overlay.begin_accepting();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectDeclineOffer => Ok(self
                .state
                .connect_overlay
                .decline_selected()
                .map_or(ApplicationTransition::Continue, |(id, answer)| {
                    ApplicationTransition::AnswerOffer { id, answer }
                })),
            SemanticCommandId::ConnectEditRemote => {
                if let Some(super::pair_back::PickerRow::Remote(remote)) =
                    self.state.connect_overlay.selected_row()
                {
                    self.state.model.remote_editor().open(remote);
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::RemoteEditInsert
            | SemanticCommandId::RemoteEditDelete
            | SemanticCommandId::RemoteEditPreviousIcon
            | SemanticCommandId::RemoteEditNextIcon
            | SemanticCommandId::RemoteEditSave
            | SemanticCommandId::RemoteEditCancel => {
                let model = &mut self.state.model;
                match command {
                    SemanticCommandId::RemoteEditInsert => {
                        if let SemanticSubject::Text(text) = invocation.subject {
                            model.remote_editor().insert(&text);
                        }
                    }
                    SemanticCommandId::RemoteEditDelete => model.remote_editor().delete_backward(),
                    SemanticCommandId::RemoteEditNextIcon
                    | SemanticCommandId::RemoteEditPreviousIcon => model
                        .remote_editor()
                        .cycle_icon(command == SemanticCommandId::RemoteEditNextIcon),
                    SemanticCommandId::RemoteEditSave => {
                        model.save_remote();
                    }
                    SemanticCommandId::RemoteEditCancel => model.remote_editor().close(),
                    _ => unreachable!(),
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectRemoveRemote => {
                let request_id = self.state.serve_overlay.issue();
                Ok(self.state.connect_overlay.remove_remote(request_id).map_or(
                    ApplicationTransition::Continue,
                    |target| {
                        ApplicationTransition::Peers(RemovalTarget::Remote(target).ask(request_id))
                    },
                ))
            }
            SemanticCommandId::ConnectWithdrawOffer => {
                Ok(self.state.connect_overlay.confirm_withdrawal().map_or(
                    ApplicationTransition::Continue,
                    ApplicationTransition::WithdrawOffer,
                ))
            }
            SemanticCommandId::ConnectPairBackAct => Ok(self.act_on_pair_back()),
            SemanticCommandId::ConnectPairBackAddRelay => {
                if matches!(
                    self.state.pair_back_option(),
                    PairBackOption::Withheld { can_add: true, .. }
                ) && let Some(choice) = self.state.connect_overlay.pair_back_with_keys()
                {
                    choice.toggle(false);
                    self.state.relay_overlay.add_for(RelaySurface::Connect);
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectScrollUp => {
                self.state.connect_overlay.scroll_by(-1);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectScrollDown => {
                self.state.connect_overlay.scroll_by(1);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectPageUp => {
                self.state.connect_overlay.page_by(-1);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectPageDown => {
                self.state.connect_overlay.page_by(1);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectReviewBack | SemanticCommandId::ConnectClose => {
                if self.state.model.has_retarget_warning() {
                    self.state.model.back_to_discovery();
                    self.state.connect_overlay.open_invite_entry();
                    return Ok(ApplicationTransition::Continue);
                }
                if self.state.model.invite_login_open() {
                    self.state.model.hide_relay_login();
                    self.state.model.leave_verification();
                    self.state
                        .connect_overlay
                        .expire_review("Login step closed. Verify again when ready.".into());
                    return Ok(ApplicationTransition::Continue);
                }
                self.state.model.remote_editor().close();
                self.state.model.hide_relay_login();
                if let Some(live_owner) = self.state.connect_overlay.leave_interactive() {
                    return Ok(
                        live_owner.map_or(ApplicationTransition::Continue, |owner_id| {
                            ApplicationTransition::CancelInteractiveLaptop { owner_id }
                        }),
                    );
                }
                self.state.model.close_invite();
                self.state.connect_overlay.back();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeOpen | SemanticCommandId::PeersOpen => {
                self.open_serving();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeRetry => {
                if self.state.model.access_reading().ready && self.state.model.serving_needs_retry()
                {
                    return Ok(self.start_serve_action(IdentityUse::EnableServing));
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeTurnOff => {
                if self.serve_input_mode() == Some(ServeInputMode::Peers)
                    && let Some(mutation) = self.state.model.stop_serving()
                {
                    return Ok(ApplicationTransition::mutate_setting(mutation));
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeInvitePhone
            | SemanticCommandId::ServeIssueInvite
            | SemanticCommandId::ServeRegenerateInvite => {
                if self.state.model.issuance().pending() {
                    return Ok(ApplicationTransition::Continue);
                }
                if command == SemanticCommandId::ServeInvitePhone
                    && !self.state.serve_overlay.is_open()
                {
                    self.open_serving();
                }
                if self.serve_input_mode() != Some(ServeInputMode::Peers) {
                    return Ok(ApplicationTransition::Continue);
                }
                if matches!(command, SemanticCommandId::ServeRegenerateInvite)
                    && self
                        .state
                        .model
                        .live_serial(self.state.invite_now())
                        .is_none()
                {
                    return Ok(ApplicationTransition::Continue);
                }
                self.state.model.choose_delivery(command);
                Ok(self.start_serve_action(IdentityUse::Serve))
            }
            SemanticCommandId::ServeInviteGrant => {
                if matches!(self.serve_input_mode(), Some(ServeInputMode::Ways(_))) {
                    self.state.serve_overlay.edit_invite_grant();
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeEditPeer => {
                self.state.serve_overlay.edit_peer(self.state.model.peers());
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeGrantPreviousChoice => {
                self.state.serve_overlay.change_grant(-1);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeGrantNextChoice => {
                self.state.serve_overlay.change_grant(1);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeGrantSave => {
                let Some(saved) = self.state.serve_overlay.save_grant() else {
                    return Ok(ApplicationTransition::Continue);
                };
                Ok(ApplicationTransition::Peers(PeerAsk::Update {
                    request_id: saved.request,
                    peer_id: saved.peer_id,
                    request: saved.update,
                }))
            }
            SemanticCommandId::ServeGrantCancel => {
                self.state.serve_overlay.cancel_grant();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeMoveToHardware => {
                if let Some((upgrade_target, blast_radius)) = self.state.move_to_hardware_offered()
                {
                    self.state.review_identity();
                    if let Some(target_label) = upgrade_target {
                        if self.state.model.identity_standing().is_some_and(|s| {
                            matches!(
                                s.record,
                                Some(crate::protocol::LocalIdentityRecordState::Unusable { .. })
                            )
                        }) {
                            self.state
                                .identity_modal
                                .recover(target_label, blast_radius);
                        } else {
                            self.state
                                .identity_modal
                                .open_voluntary_upgrade(target_label, blast_radius);
                        }
                    } else {
                        self.state
                            .identity_modal
                            .open_move_to_hardware(blast_radius);
                    }
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::IdentityModalSwitch => {
                self.state.identity_modal.switch();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeDismissIdentityNotice => Ok(self
                .state
                .identity_notice_to_dismiss()
                .map_or(ApplicationTransition::Continue, |dismissal| {
                    if dismissal.best_available.is_some() {
                        ApplicationTransition::DismissIdentityUpgradeNotice(dismissal)
                    } else {
                        ApplicationTransition::DismissIdentitySoftwareNotice {
                            fingerprint: dismissal.fingerprint,
                        }
                    }
                })),
            SemanticCommandId::ServeCreateIdentity => {
                if self.state.model.identity_standing().is_some_and(|s| {
                    matches!(
                        s.record,
                        Some(crate::protocol::LocalIdentityRecordState::Absent)
                    ) && s.blast_radius == Default::default()
                }) {
                    return Ok(self.setup_identity(RequestingOverlay::Serve, IdentityUse::Create));
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeToggleFingerprint => {
                if self.state.local_identity_fingerprint().is_some() {
                    self.state.serve_fingerprint_revealed = !self.state.serve_fingerprint_revealed;
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeCopyFingerprint => {
                let text = if self.state.serve_peer_details_open {
                    let peers = self.state.model.peers();
                    self.state
                        .serve_overlay
                        .selected(peers)
                        .and_then(|idx| peers.get(idx))
                        .map(|peer| peer.fingerprint.clone())
                } else if self.state.serve_fingerprint_revealed {
                    self.state.local_identity_fingerprint().map(str::to_owned)
                } else {
                    None
                };
                Ok(text.map(Into::into).map_or(
                    ApplicationTransition::Continue,
                    ApplicationTransition::CopyToClipboard,
                ))
            }
            SemanticCommandId::ServeCopyPeerRedactedHistory => {
                let peers = self.state.model.peers();
                if self.state.serve_peer_details_open
                    && let Some(peer) = self
                        .state
                        .serve_overlay
                        .selected(peers)
                        .and_then(|i| peers.get(i))
                {
                    let (_, history) = self.state.model.access_reading().incoming(&peer.id);
                    let copy =
                        crate::protocol::RemoteConnectivitySnapshot::format_redacted_history_copy(
                            history,
                        );
                    return Ok(ApplicationTransition::CopyToClipboard(copy.into()));
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeTogglePeerDetails => {
                if !self.state.model.peers().is_empty() {
                    self.state.serve_peer_details_open = !self.state.serve_peer_details_open;
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectToggleRemoteDetails => {
                if matches!(
                    self.state.connect_overlay.selected_row(),
                    Some(super::pair_back::PickerRow::Remote(_))
                ) {
                    self.state.connect_remote_details_open =
                        !self.state.connect_remote_details_open;
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectCheckOffer => {
                if let Some(super::pair_back::PickerRow::Offer(o)) =
                    self.state.connect_overlay.selected_row()
                    && let Some(answer) = shaman_client_model::access::check_pairing(o)
                {
                    return Ok(ApplicationTransition::AnswerOffer { id: o.id, answer });
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ConnectCheckConnectivity => Ok(self
                .state
                .connect_overlay
                .begin_check_connectivity()
                .and_then(|remote| {
                    self.state.model.begin_connectivity_check(remote).map(|id| {
                        ApplicationTransition::CheckRemoteConnectivity(remote.name.clone(), id)
                    })
                })
                .unwrap_or(ApplicationTransition::Continue)),
            SemanticCommandId::ConnectCopyFingerprint => {
                let text =
                    if let Some(Review::Ready { preview, .. }) = self.state.model.invite_review() {
                        Some(preview.fingerprint.clone())
                    } else if let Some(prepared) = self
                        .state
                        .connect_overlay
                        .details()
                        .and_then(|d| d.prepared)
                    {
                        Some(prepared.fingerprint.clone())
                    } else if self.state.connect_remote_details_open {
                        match self.state.connect_overlay.selected_row() {
                            Some(super::pair_back::PickerRow::Remote(remote)) => {
                                Some(remote.fingerprint.clone())
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                Ok(text.map(Into::into).map_or(
                    ApplicationTransition::Continue,
                    ApplicationTransition::CopyToClipboard,
                ))
            }
            SemanticCommandId::ConnectCopyRedactedHistory => {
                let text = if self.state.connect_remote_details_open {
                    match self.state.connect_overlay.selected_row() {
                        Some(super::pair_back::PickerRow::Remote(remote)) => Some(
                            self.state
                                .remote_connectivity
                                .get(&remote.name)
                                .map(shaman_protocol::RemoteConnectivitySnapshot::effective_redacted_history_copy)
                                .unwrap_or_else(|| {
                                    shaman_protocol::RemoteConnectivitySnapshot::format_redacted_history_copy(&[])
                                }),
                        ),
                        _ => None,
                    }
                } else {
                    None
                };
                Ok(text.map(Into::into).map_or(
                    ApplicationTransition::Continue,
                    ApplicationTransition::CopyToClipboard,
                ))
            }
            SemanticCommandId::IdentityStepPrevious => {
                self.state.model.identity_step.step_selection(-1);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::IdentityStepNext => {
                self.state.model.identity_step.step_selection(1);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::IdentityStepConfirm => {
                let action = self.state.model.confirm_identity_step();
                Ok(self.take_identity_step_action(action))
            }
            SemanticCommandId::IdentityStepTurnOffServing => {
                let action = self.state.model.identity_step.turn_off_serving();
                Ok(self.take_identity_step_action(action))
            }
            SemanticCommandId::IdentityStepRetry => {
                let action = self
                    .state
                    .model
                    .identity_step
                    .retry_probe(self.state.settings().serving.enabled);
                Ok(self.take_identity_step_action(action))
            }
            SemanticCommandId::IdentityStepCancel => {
                let action = self.state.model.identity_step.cancel();
                Ok(self.take_identity_step_action(action))
            }
            SemanticCommandId::IdentityModalChoose => {
                let choice = self.state.identity_modal.choose();
                Ok(self.take_identity_choice(choice))
            }
            SemanticCommandId::IdentityModalCancel => {
                self.state.identity_modal.cancel();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServePrevious => {
                self.state.step_serve(-1);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeNext => {
                self.state.step_serve(1);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeNetworkDetails => {
                self.state.model.invite_way_command(
                    SemanticCommandId::ServeNetworkDetails,
                    Some(shaman_client_model::invite_ways::Source::Network),
                );
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeToggleAddress => {
                if let Some(source) = self.state.with_serve_ways(ServeOverlay::toggle_selected) {
                    self.state
                        .model
                        .invite_way_command(SemanticCommandId::ServeToggleAddress, Some(source));
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeConfirm => {
                self.expire_exchange();
                if let Some(session) = self.state.serve_overlay.interactive_mut() {
                    return Ok(session.submit_code().map_or(
                        ApplicationTransition::Continue,
                        ApplicationTransition::SubmitInteractiveDesktopCode,
                    ));
                }
                Ok(self.start_serve_action(IdentityUse::IssueInvite))
            }
            SemanticCommandId::ServeRevealInvite => {
                if self.state.serve_overlay.showing_invite()
                    && self
                        .state
                        .serve_overlay
                        .invite_ended(self.state.invite_now())
                        .is_none()
                {
                    self.state.serve_overlay.secret_row = 0;
                    self.state
                        .model
                        .reveal_invite(!self.state.model.issuance().revealed);
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeCopyInvite => Ok(self
                .state
                .model
                .private_invite(self.state.invite_now())
                .filter(|_| self.state.serve_overlay.showing_invite())
                .map(|i| i.invite.0.clone().into())
                .map_or(
                    ApplicationTransition::Continue,
                    ApplicationTransition::CopyToClipboard,
                )),
            SemanticCommandId::ServeEndInvite => {
                if self
                    .state
                    .serve_overlay
                    .interactive()
                    .is_some_and(|x| x.is_uncertain_delivery())
                {
                    self.state.serve_overlay.dismiss_interactive();
                }

                let Some(serial) = self.state.model.live_serial(self.state.invite_now()) else {
                    return Ok(ApplicationTransition::Continue);
                };
                Ok(self.state.serve_overlay.end_invite(serial).map_or(
                    ApplicationTransition::Continue,
                    |request_id| {
                        ApplicationTransition::Peers(RemovalTarget::Invite(serial).ask(request_id))
                    },
                ))
            }
            SemanticCommandId::ServeRemovePeer => {
                let removed = self
                    .state
                    .serve_overlay
                    .remove_selected(self.state.model.peers());
                Ok(
                    removed.map_or(ApplicationTransition::Continue, |(request_id, peer)| {
                        ApplicationTransition::Peers(
                            RemovalTarget::One(peer.id.clone(), peer.paired_at).ask(request_id),
                        )
                    }),
                )
            }
            SemanticCommandId::ServeRemoveEveryPeer => {
                let review = self.state.model.inbound_review();
                let remove = self.state.serve_overlay.remove_every(review.clone());
                Ok(
                    remove.map_or(ApplicationTransition::Continue, |request_id| {
                        ApplicationTransition::Peers(RemovalTarget::Every(review).ask(request_id))
                    }),
                )
            }
            SemanticCommandId::ServeRelayLogin => {
                let address = self.state.with_serve_ways(ServeOverlay::relay_to_log_in);
                Ok(self.log_in_for(RelaySurface::Serve, address))
            }
            SemanticCommandId::ServeRelayServeThrough => {
                let address = self
                    .state
                    .with_serve_ways(ServeOverlay::relay_to_serve_through);
                Ok(self.serve_through_for(RelaySurface::Serve, address))
            }
            SemanticCommandId::ServeRelayAdd => {
                if self.state.serve_overlay.is_choosing() {
                    self.state.relay_overlay.add_for(RelaySurface::Serve);
                }
                Ok(ApplicationTransition::Continue)
            }
            command @ (SemanticCommandId::ServeEditAddress
            | SemanticCommandId::ServeShareHostname) => {
                self.state
                    .with_serve_ways(|overlay, ways| overlay.edit_direct_extra(ways, command));
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeAddHostname => {
                self.state.with_serve_ways(|overlay, ways| {
                    overlay.begin_direct_extra(DirectExtraKind::Hostname, ways);
                });
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeAddManualIp => {
                self.state.with_serve_ways(|overlay, ways| {
                    overlay.begin_direct_extra(DirectExtraKind::ManualIp, ways);
                });
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeDirectExtraInsert => {
                if let SemanticSubject::Text(text) = invocation.subject {
                    self.state.serve_overlay.insert_direct_extra(&text);
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeDirectExtraBackspace => {
                self.state.serve_overlay.backspace_direct_extra();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeDirectExtraConfirm => {
                let names = self.state.model.settings().serving.hostnames.clone();
                if let Ok(extras) = self.state.model.invite_extras_mut()
                    && let Some(mutation) = self
                        .state
                        .serve_overlay
                        .confirm_direct_extra(&names, extras)
                {
                    return Ok(ApplicationTransition::mutate_setting(mutation));
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeDirectExtraCancel => {
                self.state.serve_overlay.cancel_direct_extra();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeShowQrCode | SemanticCommandId::ServeHideQrCode => {
                let now = self.state.invite_now();
                let show = command == SemanticCommandId::ServeShowQrCode
                    && self.serve_input_mode() == Some(ServeInputMode::Peers);
                self.state.model.show_invite_qr(show, now);
                if self.state.model.issuance().showing_qr {
                    self.state
                        .serve_overlay
                        .show_qr_code(now, &self.state.model);
                } else {
                    self.state.serve_overlay.hide_qr_code();
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ServeInteractivePair => {
                if let Some(session) = self.state.serve_overlay.interactive() {
                    if session.is_live() || session.is_uncertain_delivery() || session.sent() {
                        return Ok(ApplicationTransition::Continue);
                    }
                    self.state.serve_overlay.dismiss_interactive();
                }
                Ok(
                    if self.state.serve_overlay.can_open_interactive(
                        self.state.settings().interactive_pairing,
                        self.state.invite_now(),
                        &self.state.model,
                    ) {
                        self.start_serve_action(IdentityUse::InteractiveDesktop)
                    } else {
                        self.use_identity_again(IdentityUse::InteractiveDesktop)
                    },
                )
            }
            SemanticCommandId::ServeInteractiveReplace => {
                if self
                    .state
                    .serve_overlay
                    .interactive()
                    .is_some_and(|x| x.is_uncertain_delivery())
                {
                    self.state.serve_overlay.dismiss_interactive();
                    self.invoke_semantic(SemanticCommandId::ServeRegenerateInvite)
                } else {
                    Ok(ApplicationTransition::Continue)
                }
            }
            SemanticCommandId::ServeClose => {
                let now = self.state.interactive_now();
                if let Some(session) = self.state.serve_overlay.interactive_mut() {
                    if session.is_live() {
                        let owner_id = session.owner_id();
                        if session.releasing() {
                            use crate::protocol::interactive_pairing::InteractiveDesktopCloseReason;
                            session.interrupt(now, InteractiveDesktopCloseReason::Cancelled);
                        } else {
                            self.state.serve_overlay.dismiss_interactive();
                        }
                        return Ok(ApplicationTransition::CancelInteractiveDesktop { owner_id });
                    }
                    let _ = self.state.serve_overlay.dismiss_interactive();
                    return Ok(ApplicationTransition::Continue);
                }
                self.state.model.cancel_invite_ways();
                self.state.serve_overlay.back();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::OnboardingOpen => {
                self.state.open_onboarding(Opening::Requested);
                self.state.close_composer_mode();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::OnboardingProvidersPrevious => {
                let escape = self.state.wsl_escape_hatch();
                self.state
                    .onboarding
                    .select_previous_provider(self.state.provider_inventory.latest(), escape);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::OnboardingProvidersNext => {
                let escape = self.state.wsl_escape_hatch();
                self.state
                    .onboarding
                    .select_next_provider(self.state.provider_inventory.latest(), escape);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::OnboardingProvidersToggle => {
                let escape = self.state.wsl_escape_hatch();
                Ok(self
                    .state
                    .onboarding
                    .toggle_provider(OwnServer::of(
                        self.state.model.settings(),
                        &self.state.model_picker,
                        self.state.provider_inventory.latest(),
                        escape,
                    ))
                    .map_or(ApplicationTransition::Continue, |(mutation, request)| {
                        ApplicationTransition::MutateSetting { mutation, request }
                    }))
            }
            SemanticCommandId::OnboardingProvidersRecheck => {
                let recheck = self
                    .state
                    .onboarding
                    .begin_recheck(self.state.model_picker.pushes(&Outlook::Local));
                // A Provider installed elsewhere since is listed too, as the
                // settings panel's re-check finds it.
                if recheck.is_some() {
                    self.state.read_providers();
                }
                Ok(recheck.map_or(ApplicationTransition::Continue, |recheck| {
                    ApplicationTransition::RecheckProviders { recheck }
                }))
            }
            SemanticCommandId::OnboardingIconsPrevious => {
                self.state.onboarding.select_previous_icons_answer();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::OnboardingIconsNext => {
                self.state.onboarding.select_next_icons_answer();
                Ok(ApplicationTransition::Continue)
            }
            // Nor is a step confirmed, or left for the one before, from
            // beneath the browser it opened over itself, whose choice would
            // then find no step to land on.
            SemanticCommandId::OnboardingNext | SemanticCommandId::OnboardingBack
                if self
                    .state
                    .model
                    .directory_browser()
                    .opened_from_onboarding() =>
            {
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::OnboardingNext => {
                if !self.state.onboarding.is_open() {
                    return Ok(ApplicationTransition::Continue);
                }
                let escape = self.state.wsl_escape_hatch();
                let server = OwnServer::of(
                    self.state.model.settings(),
                    &self.state.model_picker,
                    self.state.provider_inventory.latest(),
                    escape,
                );
                let advance = self.state.onboarding.next(server);
                Ok(self.follow_onboarding(advance))
            }
            SemanticCommandId::OnboardingBack => {
                self.state.onboarding.back();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::OnboardingLeave => Ok(if self.state.onboarding.is_open() {
                self.state.take_onboarding()
            } else {
                ApplicationTransition::Continue
            }),
            SemanticCommandId::OnboardingDerivationPrevious => {
                self.state
                    .onboarding
                    .move_derivation(DerivationMove::Previous);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::OnboardingDerivationNext => {
                self.state.onboarding.move_derivation(DerivationMove::Next);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::OnboardingDerivationPageUp => {
                self.state
                    .onboarding
                    .move_derivation(DerivationMove::PageUp);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::OnboardingDerivationPageDown => {
                self.state
                    .onboarding
                    .move_derivation(DerivationMove::PageDown);
                Ok(ApplicationTransition::Continue)
            }
            command @ (SemanticCommandId::OnboardingRootsPrevious
            | SemanticCommandId::OnboardingRootsNext
            | SemanticCommandId::OnboardingRootsInsert
            | SemanticCommandId::OnboardingRootsDeleteBackward
            | SemanticCommandId::OnboardingRootsRemove
            | SemanticCommandId::OnboardingRootsBrowse) => {
                Ok(self.handle_onboarding_roots_command(command, invocation.subject))
            }
            SemanticCommandId::RelayOpen => {
                let request = self.state.relay_overlay.open();
                self.state.close_composer_mode();
                Ok(ApplicationTransition::ListRelays(request))
            }
            SemanticCommandId::RelayPrevious => {
                self.state.relay_overlay.select_previous();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::RelayNext => {
                self.state.relay_overlay.select_next();
                Ok(ApplicationTransition::Continue)
            }
            action @ (SemanticCommandId::RelayAddLogin | SemanticCommandId::RelayAdd) => Ok(self
                .state
                .relay_overlay
                .add(
                    &mut self.state.model,
                    action == SemanticCommandId::RelayAddLogin,
                )
                .map_or(ApplicationTransition::Continue, |(request, address)| {
                    ApplicationTransition::AddRelay { request, address }
                })),
            SemanticCommandId::RelayAddressInsert => {
                if let SemanticSubject::Text(text) = invocation.subject {
                    self.state.relay_overlay.insert(&text);
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::RelayAddressDeleteBackward => {
                self.state.relay_overlay.delete_backward();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::RelayLogin => Ok(match invocation.subject {
                // Named, it leads there whatever else is open: the list opens
                // on it, and logs in there.
                SemanticSubject::Relay(address) => self.log_in_at_relay(address),
                _ => {
                    let act = self.state.relay_overlay.log_in();
                    self.start_login(act)
                }
            }),
            // The login on display is copied from whichever surface shows
            // it: the Relay list, drawn over all else, or the pairing that
            // waits on it.
            SemanticCommandId::RelayOpenBrowser => Ok(self
                .state
                .visible_relay_login()
                .and_then(|login| {
                    login
                        .instructions
                        .as_ref()
                        .map(|i| ApplicationTransition::OpenRelayBrowser {
                            target: i.verification_uri.clone(),
                            attempt: login.attempt,
                        })
                })
                .unwrap_or(ApplicationTransition::Continue)),
            SemanticCommandId::RelayCopyAddress => Ok(self
                .state
                .visible_relay_login()
                .and_then(|login| login.instructions.as_ref())
                .map_or(ApplicationTransition::Continue, |i| {
                    ApplicationTransition::CopyToClipboard(i.verification_uri.clone().into())
                })),
            SemanticCommandId::RelayCopyCode => Ok(self
                .state
                .visible_relay_login()
                .and_then(|login| login.instructions.as_ref())
                .map_or(ApplicationTransition::Continue, |i| {
                    ApplicationTransition::CopyToClipboard(i.user_code.clone().into())
                })),
            SemanticCommandId::RelayRemove => Ok(self
                .state
                .relay_overlay
                .remove_selected(&mut self.state.model)
                .map_or(
                    ApplicationTransition::Continue,
                    |(request, address, review)| ApplicationTransition::RemoveRelay {
                        request,
                        address,
                        review,
                    },
                )),
            SemanticCommandId::RelayServeThroughToggle => Ok(serve_through_transition(
                self.state
                    .relay_overlay
                    .toggle_serve_through(&mut self.state.model),
            )),
            SemanticCommandId::RelayClose => {
                self.state.model.hide_relay_login();
                self.state.relay_overlay.back();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ModelList => {
                if self.refuse_if_unavailable(SemanticCommandId::ModelList) {
                    return Ok(ApplicationTransition::Continue);
                }
                let current = self.state.agent_selection().cloned();
                let provider_scope = self
                    .state
                    .model
                    .open()
                    .projection()
                    .and_then(|_| current.as_ref().map(|selection| selection.provider.clone()));
                let request = self.state.model_picker.open(
                    current.as_ref(),
                    provider_scope,
                    ModelPickerPurpose::AgentSelection,
                );
                self.state.close_composer_mode();
                Ok(ApplicationTransition::ListModels(request))
            }
            SemanticCommandId::ApprovalPostureOpen => {
                if self.refuse_if_unavailable(SemanticCommandId::ApprovalPostureOpen) {
                    return Ok(ApplicationTransition::Continue);
                }
                if let Some(posture) = self.state.model.open().projection().and_then(|session| {
                    (!session.snapshot().session.is_subagent()).then_some(())?;
                    session
                        .snapshot()
                        .session
                        .approval_posture
                        .as_ref()
                        .map(|posture| posture.value.clone())
                }) {
                    self.state.approval_posture_picker.open(&posture);
                    self.state.close_composer_mode();
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ApprovalPostureCycle => {
                if self.refuse_if_unavailable(SemanticCommandId::ApprovalPostureCycle) {
                    return Ok(ApplicationTransition::Continue);
                }
                // The model passes over what the Session's Remote does not
                // allow, and says why where nothing else is left.
                Ok(match self.state.model.plan_approval_posture_cycle() {
                    PostureCycle::Session { session, request } => {
                        ApplicationTransition::UpdateApprovalPosture { session, request }
                    }
                    PostureCycle::Unavailable(why) => {
                        self.state.model.say(why);
                        ApplicationTransition::Continue
                    }
                    PostureCycle::Landing(_) => ApplicationTransition::Continue,
                })
            }
            SemanticCommandId::ApprovalPostureLowerToCeiling => Ok(self
                .state
                .model
                .lower_posture_request()
                .map_or(ApplicationTransition::Continue, |(session, request)| {
                    ApplicationTransition::UpdateApprovalPosture { session, request }
                })),
            SemanticCommandId::ApprovalPosturePrevious => {
                self.state.approval_posture_picker.previous();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ApprovalPostureNext => {
                self.state.approval_posture_picker.next();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ApprovalPostureSelect => {
                let bounds = self.state.posture_bounds();
                let request = self.state.approval_posture_picker.choose(&bounds);
                Ok(self.approval_posture_transition(request))
            }
            SemanticCommandId::ApprovalPostureClose => {
                self.state.approval_posture_picker.close();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ThemeList => {
                self.refresh_user_themes();
                let current = self.state.model.settings().appearance.theme.clone();
                self.state.theme_picker.open(
                    &current,
                    |theme| SettingMutation::AppearanceTheme { value: Some(theme) },
                    &self.theme_catalog,
                );
                self.resolve_theme();
                self.state.close_composer_mode();
                Ok(ApplicationTransition::Continue)
            }
            command @ (SemanticCommandId::ModelOptions
            | SemanticCommandId::ModelOptionsPrevious
            | SemanticCommandId::ModelOptionsNext
            | SemanticCommandId::ModelOptionsSelect
            | SemanticCommandId::ModelOptionsApply
            | SemanticCommandId::ModelOptionsCancel
            | SemanticCommandId::ModelOptionReasoningCycle) => {
                self.handle_model_options_command(command)
            }
            command @ (SemanticCommandId::RemoteAccessOpen
            | SemanticCommandId::SettingsOpen
            | SemanticCommandId::SettingsIntegrationsOpen
            | SemanticCommandId::SettingsPrevious
            | SemanticCommandId::SettingsNext
            | SemanticCommandId::SettingsTabPrevious
            | SemanticCommandId::SettingsTabNext
            | SemanticCommandId::SettingsRowOpen
            | SemanticCommandId::SettingsProviderLeave
            | SemanticCommandId::SettingsValueCycle
            | SemanticCommandId::SettingsValuePrevious
            | SemanticCommandId::SettingsValueNext
            | SemanticCommandId::SettingsReset
            | SemanticCommandId::SettingsClose
            | SemanticCommandId::SettingsNumericInsert(_)
            | SemanticCommandId::SettingsNumericDeleteBackward
            | SemanticCommandId::SettingsNumericApply
            | SemanticCommandId::SettingsNumericCancel) => {
                Ok(self.handle_settings_panel_command(command))
            }
            command @ (SemanticCommandId::SettingsListPrevious
            | SemanticCommandId::SettingsListNext
            | SemanticCommandId::SettingsListInsert
            | SemanticCommandId::SettingsListDeleteBackward
            | SemanticCommandId::SettingsListRemove
            | SemanticCommandId::SettingsListBrowse
            | SemanticCommandId::SettingsListSave
            | SemanticCommandId::SettingsListCancel) => {
                Ok(self.handle_list_editor_command(command, invocation.subject))
            }
            command @ (SemanticCommandId::SettingsTextInsert
            | SemanticCommandId::SettingsTextDeleteBackward
            | SemanticCommandId::SettingsTextDeleteForward
            | SemanticCommandId::SettingsTextLeft
            | SemanticCommandId::SettingsTextRight
            | SemanticCommandId::SettingsTextUp
            | SemanticCommandId::SettingsTextDown
            | SemanticCommandId::SettingsTextLineStart
            | SemanticCommandId::SettingsTextLineEnd
            | SemanticCommandId::SettingsTextSave
            | SemanticCommandId::SettingsTextCancel) => {
                Ok(self.handle_text_editor_command(command, invocation.subject))
            }
            command @ (SemanticCommandId::SettingsProvidersBrowseRegistry
            | SemanticCommandId::SettingsProvidersAddManual
            | SemanticCommandId::SettingsProviderToggle
            | SemanticCommandId::SettingsProvidersRecheck
            | SemanticCommandId::SettingsProvidersCheckUpdates
            | SemanticCommandId::SettingsProviderUpdate
            | SemanticCommandId::SettingsProviderUpdateCancel) => {
                Ok(self.handle_settings_panel_command(command))
            }
            command @ (SemanticCommandId::RegistryBrowserPrevious
            | SemanticCommandId::RegistryBrowserNext
            | SemanticCommandId::RegistryBrowserSearchInsert
            | SemanticCommandId::RegistryBrowserSearchDeleteBackward
            | SemanticCommandId::RegistryBrowserChannelCycle
            | SemanticCommandId::RegistryBrowserRefresh
            | SemanticCommandId::RegistryBrowserInstall
            | SemanticCommandId::RegistryBrowserClose
            | SemanticCommandId::RegistryBrowserInstallCancel
            | SemanticCommandId::RegistryBrowserChannelChoose) => {
                Ok(self.handle_registry_browser_command(command, invocation.subject))
            }
            command @ (SemanticCommandId::ManualFormPrevious
            | SemanticCommandId::ManualFormNext
            | SemanticCommandId::ManualFormInsert
            | SemanticCommandId::ManualFormDeleteBackward
            | SemanticCommandId::ManualFormRemoveRow
            | SemanticCommandId::ManualFormRevealToggle
            | SemanticCommandId::ManualFormEnter
            | SemanticCommandId::ManualFormSave
            | SemanticCommandId::ManualFormCancel) => {
                Ok(self.handle_manual_form_command(command, invocation.subject))
            }
            SemanticCommandId::OnboardingProvidersBrowseRegistry => {
                Ok(self.open_registry_browser_over_onboarding())
            }
            SemanticCommandId::SessionList => {
                let listing = self.state.session_picker.open();
                self.state.close_composer_mode();
                Ok(Self::session_picker_listing_transition(listing))
            }
            SemanticCommandId::ApprovalOpen => {
                if !matches!(invocation.subject, SemanticSubject::Approval(_))
                    && self.refuse_if_unavailable(SemanticCommandId::ApprovalOpen)
                {
                    return Ok(ApplicationTransition::Continue);
                }
                let approval = self
                    .state
                    .pending_approvals()
                    .find_map(|activity| match activity {
                        Activity::Approval { approval, .. }
                            if match &invocation.subject {
                                SemanticSubject::Approval(id) => approval.id == *id,
                                _ => true,
                            } =>
                        {
                            Some(approval.id)
                        }
                        _ => None,
                    });
                if let (Some(session), Some(id)) =
                    (self.state.model.open().reference().cloned(), approval)
                {
                    self.state.questionnaires.hide();
                    self.state.recall_dismissed_interventions();
                    self.state.approvals.open(session, id);
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ApprovalHide => {
                // A Decision already sent is left to settle: Esc neither
                // hides the panel nor dismisses anything while it is in
                // flight, so nothing can be delivered twice.
                if !self.state.approvals.awaits_confirmation() {
                    self.state.approvals.hide();
                    self.state.dismiss_interventions();
                }
                Ok(ApplicationTransition::Continue)
            }
            command @ (SemanticCommandId::ApprovalChoicePrevious
            | SemanticCommandId::ApprovalChoiceNext
            | SemanticCommandId::ApprovalChoose
            | SemanticCommandId::ApprovalAccept
            | SemanticCommandId::ApprovalAcceptForSession
            | SemanticCommandId::ApprovalDecline
            | SemanticCommandId::ApprovalDeclineAndInterrupt) => {
                if self.state.open_approval().is_some()
                    && let Some((id, decision)) = self.state.approvals.command(command)
                    && let Some(session) = self.state.model.open().reference().cloned()
                {
                    return Ok(ApplicationTransition::SubmitDecision {
                        session,
                        id,
                        decision,
                    });
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::QuestionnaireRequestPrevious
            | SemanticCommandId::QuestionnaireRequestNext => {
                if let Some(session) = self.state.model.open().reference().cloned() {
                    let requests: Vec<_> = self.state.pending_questionnaires().cloned().collect();
                    if !requests.is_empty() {
                        let current = requests
                            .iter()
                            .position(|q| Some(q.id) == self.state.questionnaires.id());
                        let index = match current {
                            None => 0,
                            Some(index)
                                if command == SemanticCommandId::QuestionnaireRequestNext =>
                            {
                                (index + 1) % requests.len()
                            }
                            Some(index) => (index + requests.len() - 1) % requests.len(),
                        };
                        self.state.questionnaires.open(session, &requests[index]);
                    }
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::QuestionnaireOpen => {
                if !matches!(invocation.subject, SemanticSubject::Questionnaire(_))
                    && self.refuse_if_unavailable(SemanticCommandId::QuestionnaireOpen)
                {
                    return Ok(ApplicationTransition::Continue);
                }
                let questionnaire = self
                    .state
                    .pending_questionnaires()
                    .find(|q| match invocation.subject {
                        SemanticSubject::Questionnaire(id) => q.id == id,
                        _ => true,
                    })
                    .cloned();
                if let (Some(session), Some(questionnaire)) =
                    (self.state.model.open().reference().cloned(), questionnaire)
                {
                    self.state.approvals.hide();
                    self.state.recall_dismissed_interventions();
                    self.state.questionnaires.open(session, &questionnaire);
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::QuestionnaireHide => {
                if !self.state.questionnaires.awaits_confirmation() {
                    self.state.questionnaires.hide();
                    self.state.dismiss_interventions();
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::QuestionnaireDecline => {
                if let (Some(session), Some(id)) = (
                    self.state.model.open().reference().cloned(),
                    self.state.open_questionnaire().map(|q| q.id),
                ) {
                    if !self.state.questionnaires.begin_decline() {
                        return Ok(ApplicationTransition::Continue);
                    }
                    Ok(ApplicationTransition::SubmitQuestionnaire {
                        session,
                        id,
                        submission: crate::protocol::QuestionnaireSubmission::Decline,
                    })
                } else {
                    Ok(ApplicationTransition::Continue)
                }
            }
            SemanticCommandId::QuestionnaireBack
            | SemanticCommandId::QuestionnaireNext
            | SemanticCommandId::QuestionnaireOmit
            | SemanticCommandId::QuestionnaireScrollUp
            | SemanticCommandId::QuestionnaireScrollDown
            | SemanticCommandId::QuestionnaireChoicePrevious
            | SemanticCommandId::QuestionnaireChoiceNext
            | SemanticCommandId::QuestionnaireSelect
            | SemanticCommandId::QuestionnaireReview
            | SemanticCommandId::QuestionnaireSubmit => {
                if let Some(questionnaire) = self.state.open_questionnaire().cloned()
                    && let Some(answer) = self.state.questionnaires.command(&questionnaire, command)
                    && let Some(session) = self.state.model.open().reference().cloned()
                {
                    return Ok(ApplicationTransition::SubmitQuestionnaire {
                        session,
                        id: questionnaire.id,
                        submission: crate::protocol::QuestionnaireSubmission::Answer { answer },
                    });
                }
                Ok(ApplicationTransition::Continue)
            }
            // The Move picker's Browse row is the very command the Workspace
            // Picker's is, and is refused on the same terms.
            SemanticCommandId::WorktreeSelect
                if self.state.model.worktree_picker().removal.is_none()
                    && self.state.model.worktree_picker().purpose().is_some()
                    && matches!(
                        self.state.model.worktree_picker().selected_row(),
                        Some(WorktreePickerRow::Browse)
                    ) =>
            {
                self.invoke_semantic(SemanticCommandId::WorkspaceBrowse)
            }
            SemanticCommandId::WorktreeList
            | SemanticCommandId::WorktreeRemove
            | SemanticCommandId::WorktreeForceRemove
            | SemanticCommandId::WorktreePrevious
            | SemanticCommandId::WorktreeNext
            | SemanticCommandId::WorktreeSelect
            | SemanticCommandId::WorktreeClose => Ok(self.handle_worktree_command(command)),
            SemanticCommandId::WorkspaceList => Ok(self.open_workspaces_to_land_in()),
            SemanticCommandId::WorkspaceBrowse => Ok(self.open_directory_browser()),
            command @ (SemanticCommandId::DirectoryBrowserPrevious
            | SemanticCommandId::DirectoryBrowserNext
            | SemanticCommandId::DirectoryBrowserRowToggle
            | SemanticCommandId::DirectoryBrowserRowEnter
            | SemanticCommandId::DirectoryBrowserRowParent
            | SemanticCommandId::DirectoryBrowserPathInsert
            | SemanticCommandId::DirectoryBrowserPathDeleteBackward
            | SemanticCommandId::DirectoryBrowserPathComplete
            | SemanticCommandId::DirectoryBrowserChoose
            | SemanticCommandId::DirectoryBrowserClose
            | SemanticCommandId::DirectoryBrowserHiddenToggle) => {
                Ok(self.handle_directory_browser_command(command, invocation.subject))
            }
            SemanticCommandId::SubagentBrowse => {
                if self.refuse_if_unavailable(SemanticCommandId::SubagentBrowse) {
                    return Ok(ApplicationTransition::Continue);
                }
                self.state.open_subagent_picker();
                Ok(ApplicationTransition::Continue)
            }
            // The child Session is the command's subject, so an invocation
            // that names none has nothing to open and leaves the view put.
            // An Aside entry, a picker row or a Transcript row may name one on
            // another Server than the Outlook's, which opens inside the tree
            // the reader is in, the Outlook left where it is.
            SemanticCommandId::SubagentOpen => Ok(match invocation.subject {
                SemanticSubject::Session(session)
                    if session.origin != *self.state.model.outlook() =>
                {
                    self.open_within_outlook(session)
                }
                SemanticSubject::Session(session) => {
                    if self.state.is_unreachable(&session.origin) {
                        self.state.open_session_route(session.clone());
                    }
                    ApplicationTransition::AttachSession(session)
                }
                SemanticSubject::View
                | SemanticSubject::ScreenPosition(_)
                | SemanticSubject::ComposerCursor(_)
                | SemanticSubject::Turn(_)
                | SemanticSubject::Approval(_)
                | SemanticSubject::Questionnaire(_)
                | SemanticSubject::Origin(_)
                | SemanticSubject::Reference(_)
                | SemanticSubject::Hyperlink(_)
                | SemanticSubject::Attachment(_)
                | SemanticSubject::Diagram(_)
                | SemanticSubject::Workspace { .. }
                | SemanticSubject::Text(_)
                | SemanticSubject::Relay(_) => ApplicationTransition::Continue,
            }),
            // A Sidekick's Session, opened from a Prompt it sent, heads a tree
            // of its own.
            SemanticCommandId::SidekickOpen => {
                Ok(self.open_led_session(invocation.subject, "the sidekick's session"))
            }
            // Stopping a Subagent is interrupting its child Session, on the
            // same subject terms as opening one.
            SemanticCommandId::SubagentStop => Ok(match invocation.subject {
                SemanticSubject::Session(session) => {
                    ApplicationTransition::InterruptSession { session }
                }
                SemanticSubject::View
                | SemanticSubject::ScreenPosition(_)
                | SemanticSubject::ComposerCursor(_)
                | SemanticSubject::Turn(_)
                | SemanticSubject::Approval(_)
                | SemanticSubject::Questionnaire(_)
                | SemanticSubject::Origin(_)
                | SemanticSubject::Reference(_)
                | SemanticSubject::Hyperlink(_)
                | SemanticSubject::Attachment(_)
                | SemanticSubject::Diagram(_)
                | SemanticSubject::Workspace { .. }
                | SemanticSubject::Text(_)
                | SemanticSubject::Relay(_) => ApplicationTransition::Continue,
            }),
            // Leaving acts on the Session the reader is in: only a Subagent's
            // Session has a parent to return to — on whichever Server it
            // lives, the open tree walking across Servers — so anywhere else,
            // and in a peer-owned Subagent's Session opened apart from its
            // parent's tree, the command has nowhere to go and leaves the view
            // put.
            SemanticCommandId::SubagentLeave => Ok(self.state.model.open_subagent_parent().map_or(
                ApplicationTransition::Continue,
                |target| {
                    if target.origin != *self.state.model.outlook() {
                        return self.open_within_outlook(target);
                    }
                    if self.state.is_unreachable(&target.origin) {
                        self.state.open_session_route(target.clone());
                    }
                    ApplicationTransition::ViewAndAttachSession(target)
                },
            )),
            SemanticCommandId::SessionContext => {
                self.state.close_composer_mode();
                Ok(self.read_open_session_context())
            }
            SemanticCommandId::ContextScrollUp => {
                self.state.context_overlay.scroll_by(-1);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ContextScrollDown => {
                self.state.context_overlay.scroll_by(1);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ContextPageUp => {
                self.state.context_overlay.page_by(-1);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ContextPageDown => {
                self.state.context_overlay.page_by(1);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::ContextClose => {
                self.state.context_overlay.close();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::MetricsShow => {
                self.state.close_composer_mode();
                self.state.model.clear_composer_line();
                // A selection left beneath would take the first Esc or Ctrl+C
                // ahead of the view, which nothing on screen could explain.
                self.invoke_semantic(SemanticCommandId::TextSelectionClear)?;
                self.state.metrics_view.open();
                Ok(self.read_usage_metrics())
            }
            SemanticCommandId::IssuesToggle => {
                self.toggle_issues();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::LandingPullRequestDetach => {
                self.state.model.landing_mut().detach_pull_request();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::LinksToggle => {
                if self.refuse_if_unavailable(command) {
                    return Ok(ApplicationTransition::Continue);
                }
                self.toggle_links();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::WatchesOpen => {
                if self.refuse_if_unavailable(command) {
                    return Ok(ApplicationTransition::Continue);
                }
                self.begin_work_command();
                self.state.model.open_watches();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::Watch | SemanticCommandId::PullRequestUnwatch => {
                if self.refuse_if_unavailable(command) {
                    return Ok(ApplicationTransition::Continue);
                }
                self.begin_work_command();
                let asked = if command == SemanticCommandId::Watch {
                    let until = match &invocation.subject {
                        SemanticSubject::Text(text) => Some(text.as_str()),
                        _ => None,
                    };
                    self.state.model.watch_from_command(until)
                } else {
                    self.state.model.unwatch_pull_request()
                };
                if asked {
                    self.state.clear_submitted_draft(submitted);
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::GitActionsToggle
            | SemanticCommandId::GitCommit
            | SemanticCommandId::GitPush
            | SemanticCommandId::GitPullRequest
            | SemanticCommandId::GitCommitPush
            | SemanticCommandId::GitCommitPushPullRequest => {
                if self.refuse_if_unavailable(command) {
                    return Ok(ApplicationTransition::Continue);
                }
                self.toggle_git_actions(shaman_client_model::pull_request_work::action_of(command));
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::PullRequestCheckout => {
                if self.refuse_if_unavailable(command) {
                    return Ok(ApplicationTransition::Continue);
                }
                let reference = match invocation.subject {
                    SemanticSubject::Text(text) => Some(text),
                    _ => None,
                };
                self.open_pull_request_checkout(reference);
                self.state.clear_submitted_draft(submitted);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::LandingIssueDetach => {
                self.state.model.landing_mut().detach_issues();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::MetricsRefresh => Ok(if self.state.metrics_view.is_open() {
                self.refresh_metrics_tab()
            } else {
                ApplicationTransition::Continue
            }),
            SemanticCommandId::MetricsClose => {
                self.state.metrics_view.close();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::MetricsRangeSelect(range) => Ok(self.choose_metrics_range(range)),
            SemanticCommandId::MetricsRangeNext => {
                let range = self.state.metrics_view.range().next();
                Ok(self.choose_metrics_range(range))
            }
            SemanticCommandId::MetricsRangePrevious => {
                let range = self.state.metrics_view.range().previous();
                Ok(self.choose_metrics_range(range))
            }
            // The report holds every measure, so none is read for.
            SemanticCommandId::MetricsMeasureSelect(measure) => {
                self.choose_metrics_measure(measure);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::MetricsMeasureNext => {
                self.choose_metrics_measure(self.state.metrics_view.measure().next());
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::MetricsBreakdownSelect(breakdown) => {
                Ok(self.choose_metrics_breakdown(breakdown))
            }
            SemanticCommandId::MetricsBreakdownNext => {
                let breakdown = self.state.metrics_view.breakdown().next();
                Ok(self.choose_metrics_breakdown(breakdown))
            }
            SemanticCommandId::MetricsModelViewSelect(model_view) => {
                Ok(self.choose_metrics_model_view(model_view))
            }
            SemanticCommandId::MetricsModelViewToggle => {
                let model_view = self.state.metrics_view.model_view().next();
                Ok(self.choose_metrics_model_view(model_view))
            }
            SemanticCommandId::MetricsBucketPrevious => {
                Ok(self.move_metrics_selection(BucketMove::Previous))
            }
            SemanticCommandId::MetricsBucketNext => {
                Ok(self.move_metrics_selection(BucketMove::Next))
            }
            SemanticCommandId::MetricsBucketFirst => {
                Ok(self.move_metrics_selection(BucketMove::First))
            }
            SemanticCommandId::MetricsBucketLast => {
                Ok(self.move_metrics_selection(BucketMove::Last))
            }
            SemanticCommandId::MetricsBucketSelect { bucket } => {
                Ok(self.move_metrics_selection(BucketMove::To(bucket)))
            }
            SemanticCommandId::MetricsBucketClear => {
                self.state.metrics_view.clear_selection();
                Ok(ApplicationTransition::Continue)
            }
            // Hiding a series changes only what the chart draws, so it reads
            // nothing: the report shown holds every series' figures.
            SemanticCommandId::MetricsSeriesToggle { series } => {
                if self.state.metrics_view.is_open() {
                    self.state.metrics_view.toggle_series(series);
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::MetricsFocusPrevious => {
                Ok(self.move_metrics_focus(FocusMove::Previous))
            }
            SemanticCommandId::MetricsFocusNext => Ok(self.move_metrics_focus(FocusMove::Next)),
            SemanticCommandId::MetricsFocusClear => {
                if self.state.metrics_view.is_open() {
                    self.state.metrics_view.clear_focus();
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::MetricsSeriesSolo { series } => {
                if self.state.metrics_view.is_open() {
                    self.state.metrics_view.solo_series(series);
                }
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::MetricsSessionOpen { session } => {
                Ok(self.open_metrics_session(session))
            }
            SemanticCommandId::MetricsTabSelect(tab) => Ok(self.choose_metrics_tab(tab)),
            SemanticCommandId::MetricsTabNext => {
                let tab = self.state.metrics_view.tab().next();
                Ok(self.choose_metrics_tab(tab))
            }
            SemanticCommandId::MetricsTabPrevious => {
                let tab = self.state.metrics_view.tab().previous();
                Ok(self.choose_metrics_tab(tab))
            }
            SemanticCommandId::MetricsPanelFocus(panel) => {
                Ok(self.act_on_metrics_insights(|insights, _, _| insights.focus(panel)))
            }
            SemanticCommandId::MetricsPanelFocusNext => {
                Ok(self
                    .act_on_metrics_insights(|insights, _, _| insights.move_focus(PanelMove::Next)))
            }
            SemanticCommandId::MetricsPanelFocusPrevious => {
                Ok(self.act_on_metrics_insights(|insights, _, _| {
                    insights.move_focus(PanelMove::Previous)
                }))
            }
            SemanticCommandId::MetricsPanelFocusClear => {
                Ok(self.act_on_metrics_insights(|insights, _, _| insights.clear_focus()))
            }
            SemanticCommandId::MetricsPanelItemClear => {
                Ok(self.act_on_metrics_insights(|insights, _, _| insights.clear_selection()))
            }
            SemanticCommandId::MetricsPanelItemPrevious => {
                Ok(self.act_on_metrics_insights(|insights, origin, range| {
                    insights.move_item(origin, range, ItemMove::Previous)
                }))
            }
            SemanticCommandId::MetricsPanelItemNext => {
                Ok(self.act_on_metrics_insights(|insights, origin, range| {
                    insights.move_item(origin, range, ItemMove::Next)
                }))
            }
            SemanticCommandId::MetricsPanelItemUp => {
                Ok(self.act_on_metrics_insights(|insights, origin, range| {
                    insights.move_item(origin, range, ItemMove::Up)
                }))
            }
            SemanticCommandId::MetricsPanelItemDown => {
                Ok(self.act_on_metrics_insights(|insights, origin, range| {
                    insights.move_item(origin, range, ItemMove::Down)
                }))
            }
            SemanticCommandId::MetricsPanelItemSelect { panel, item } => Ok(self
                .act_on_metrics_insights(|insights, origin, range| {
                    insights.select_item(origin, range, panel, item)
                })),
            SemanticCommandId::MetricsPanelItemOpen { panel, item } => match panel {
                InsightsPanel::Workspaces => Ok(self.open_metrics_workspace(item)),
                InsightsPanel::WhenYouWork
                | InsightsPanel::Turns
                | InsightsPanel::Tools
                | InsightsPanel::Compactions
                | InsightsPanel::Cache
                | InsightsPanel::Approvals
                | InsightsPanel::Delegation => Ok(ApplicationTransition::Continue),
            },
            SemanticCommandId::MetricsPanelScrollUp { panel } => {
                Ok(self.scroll_metrics_panel(panel, RowScroll::Up))
            }
            SemanticCommandId::MetricsPanelScrollDown { panel } => {
                Ok(self.scroll_metrics_panel(panel, RowScroll::Down))
            }
            SemanticCommandId::MetricsToolsSortToggle => {
                Ok(self.act_on_metrics_insights(|insights, _, _| insights.toggle_tools_sort()))
            }
            SemanticCommandId::MetricsInsightsPageUp => {
                Ok(self.act_on_metrics_insights(|insights, _, _| insights.page(RowScroll::Up)))
            }
            SemanticCommandId::MetricsInsightsPageDown => {
                Ok(self.act_on_metrics_insights(|insights, _, _| insights.page(RowScroll::Down)))
            }
            SemanticCommandId::MetricsInsightsScrollUp => {
                Ok(self.act_on_metrics_insights(|insights, _, _| {
                    insights.scroll_body(RowScroll::Up, METRICS_WHEEL_ROWS)
                }))
            }
            SemanticCommandId::MetricsInsightsScrollDown => {
                Ok(self.act_on_metrics_insights(|insights, _, _| {
                    insights.scroll_body(RowScroll::Down, METRICS_WHEEL_ROWS)
                }))
            }
            // The command acts on the Session it names — a Sidebar row names
            // one — and on the Session the reader is in where it names none,
            // so on the Landing there is nothing to set aside and the view
            // stays put.
            command @ (SemanticCommandId::SessionSettle | SemanticCommandId::SessionUnsettle) => {
                if !matches!(invocation.subject, SemanticSubject::Session(_))
                    && self.refuse_if_unavailable(command)
                {
                    return Ok(ApplicationTransition::Continue);
                }
                self.state.close_composer_mode();
                let settled = command == SemanticCommandId::SessionSettle;
                let named = match invocation.subject {
                    SemanticSubject::Session(session) => Some(session),
                    SemanticSubject::View
                    | SemanticSubject::ScreenPosition(_)
                    | SemanticSubject::ComposerCursor(_)
                    | SemanticSubject::Turn(_)
                    | SemanticSubject::Approval(_)
                    | SemanticSubject::Questionnaire(_)
                    | SemanticSubject::Origin(_)
                    | SemanticSubject::Reference(_)
                    | SemanticSubject::Hyperlink(_)
                    | SemanticSubject::Attachment(_)
                    | SemanticSubject::Diagram(_)
                    | SemanticSubject::Workspace { .. }
                    | SemanticSubject::Text(_)
                    | SemanticSubject::Relay(_) => self.session_reference(),
                };
                Ok(named.map_or(ApplicationTransition::Continue, |session| {
                    ApplicationTransition::SettleSession { session, settled }
                }))
            }
            // The Session it names is the picker's target: the Sidebar row's
            // context menu and the header Icon press both build the
            // invocation with one, so the picker never has to guess which
            // Session an unlabeled press meant. Inert while Icons are off,
            // since no Icon Shaman derives, stores, or draws would ever show
            // through a Catalog choice made while they are hidden.
            SemanticCommandId::SessionIconChoose => {
                self.state.close_composer_mode();
                if self.state.settings().appearance.show_icons
                    && let SemanticSubject::Session(session) = invocation.subject
                {
                    self.state
                        .icon_picker
                        .open(IconPickerTarget::Session(session));
                }
                Ok(ApplicationTransition::Continue)
            }
            // The Workspace it names is the picker's target, the same way a
            // Session names it for `SessionIconChoose`: a Sidebar selector
            // entry's context menu and a Workspace Picker row's own menu both
            // build the invocation with one. Inert while Icons are off, for
            // the same reason choosing a Session's Icon is.
            SemanticCommandId::WorkspaceIconChoose => {
                self.state.close_composer_mode();
                if self.state.settings().appearance.show_icons
                    && let SemanticSubject::Workspace {
                        origin,
                        workspace_id,
                    } = invocation.subject
                {
                    self.state.icon_picker.open(IconPickerTarget::Workspace {
                        origin,
                        workspace_id,
                    });
                }
                Ok(ApplicationTransition::Continue)
            }
            // The Remote its Origin names is the picker's target: a press on
            // that Remote's Icon in the Session header builds the invocation
            // with one. Inert while Icons are off, for the same reason
            // choosing a Session's Icon is, and for Local, which no Remote
            // record stands for.
            SemanticCommandId::RemoteIconChoose => {
                self.state.close_composer_mode();
                if self.state.settings().appearance.show_icons
                    && let SemanticSubject::Origin(Outlook::Remote(name)) = invocation.subject
                    && !self.state.model.access_reading().editor.busy()
                    && let Some(remote) = self.state.model.remotes().named(&name).cloned()
                {
                    self.state.model.remote_editor().open(&remote);
                    self.state.icon_picker.open(IconPickerTarget::Remote(name));
                }
                Ok(ApplicationTransition::Continue)
            }
            // The Session it names — a Sidebar row or the header's Title names
            // one — or the open one, which is what the slash means. Text after
            // `/rename` is the Title itself: set at once where it can stand as
            // written, and otherwise opened in the dialog to be put right.
            SemanticCommandId::SessionRename => {
                if !matches!(invocation.subject, SemanticSubject::Session(_))
                    && self.refuse_if_unavailable(SemanticCommandId::SessionRename)
                {
                    return Ok(ApplicationTransition::Continue);
                }
                self.state.close_composer_mode();
                let (named, written) = match invocation.subject {
                    SemanticSubject::Session(session) => (Some(session), None),
                    SemanticSubject::Text(text) => (self.session_reference(), Some(text)),
                    _ => (self.session_reference(), None),
                };
                let Some(session) = named else {
                    return Ok(ApplicationTransition::Continue);
                };
                Ok(self.rename(session, written))
            }
            command @ (SemanticCommandId::RenameInsert
            | SemanticCommandId::RenameDeleteBackward
            | SemanticCommandId::RenameClear
            | SemanticCommandId::RenameDerive
            | SemanticCommandId::RenameSave
            | SemanticCommandId::RenameCancel) => {
                Ok(self.handle_rename_command(command, invocation.subject))
            }
            command @ (SemanticCommandId::IconPickerLeft
            | SemanticCommandId::IconPickerRight
            | SemanticCommandId::IconPickerUp
            | SemanticCommandId::IconPickerDown
            | SemanticCommandId::IconPickerChoose
            | SemanticCommandId::IconPickerClose
            | SemanticCommandId::IconPickerSearchInsert
            | SemanticCommandId::IconPickerSearchDelete) => {
                Ok(self.handle_icon_picker_command(command, invocation.subject))
            }
            // The Workspace it names is the editor's target: a Workspace
            // Picker row's own menu names one, and the picker's key names the
            // row the reader is on. Unlike choosing an Icon, describing a
            // Workspace needs no glyph, so it is offered with Icons hidden.
            SemanticCommandId::WorkspaceDescriptionEdit => {
                let target = match invocation.subject {
                    SemanticSubject::Workspace {
                        origin,
                        workspace_id,
                    } => Some((origin, workspace_id)),
                    _ => self.state.model.workspace_picker().selected_target(),
                };
                if let Some((origin, workspace_id)) = target
                    && self
                        .state
                        .model
                        .workspace_picker_mut()
                        .open_description_editor(origin, workspace_id)
                {
                    self.state.workspace_picker.close_menu();
                }
                Ok(ApplicationTransition::Continue)
            }
            command @ (SemanticCommandId::WorkspaceDescriptionInsert
            | SemanticCommandId::WorkspaceDescriptionDeleteBackward
            | SemanticCommandId::WorkspaceDescriptionClear
            | SemanticCommandId::WorkspaceDescriptionSave
            | SemanticCommandId::WorkspaceDescriptionCancel) => {
                Ok(self.handle_workspace_description_command(command, invocation.subject))
            }
            command @ (SemanticCommandId::WorkspacePickerMenuPrevious
            | SemanticCommandId::WorkspacePickerMenuNext
            | SemanticCommandId::WorkspacePickerMenuSelect
            | SemanticCommandId::WorkspacePickerMenuClose) => {
                self.handle_workspace_picker_menu_command(command)
            }
            command @ (SemanticCommandId::SidebarPrevious
            | SemanticCommandId::SidebarNext
            | SemanticCommandId::SidebarAttach
            | SemanticCommandId::SidebarLeave) => self.handle_sidebar_command(command),
            command @ (SemanticCommandId::SidebarWiden
            | SemanticCommandId::SidebarNarrow
            | SemanticCommandId::SidebarWidthSet { .. }
            | SemanticCommandId::SidebarWidthReset) => {
                Ok(self.handle_sidebar_width_command(command))
            }
            command @ (SemanticCommandId::SidebarMenuPrevious
            | SemanticCommandId::SidebarMenuNext
            | SemanticCommandId::SidebarMenuSelect
            | SemanticCommandId::SidebarMenuClose) => self.handle_sidebar_menu_command(command),
            command @ (SemanticCommandId::AsideWiden
            | SemanticCommandId::AsideNarrow
            | SemanticCommandId::AsideWidthSet { .. }
            | SemanticCommandId::AsideWidthReset) => {
                let column = self.state.aside.column_mut();
                match command {
                    SemanticCommandId::AsideWiden => column.widen(),
                    SemanticCommandId::AsideNarrow => column.narrow(),
                    SemanticCommandId::AsideWidthSet { columns } => column.set_width(columns),
                    _ => {
                        let initial_width = self.state.model.settings().aside.initial_width;
                        self.state.aside.column_mut().set_width(initial_width);
                    }
                }
                Ok(ApplicationTransition::Continue)
            }
            // The browser's columns stand in the Sidebar's and the Aside's
            // place, and answer to their acts while they do.
            SemanticCommandId::AsideToggle if self.state.model.issues().is_open() => {
                self.toggle_issues_column(shaman_client_model::issues::IssuesFocus::Inspector);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::SidebarToggle if self.state.model.issues().is_open() => {
                self.toggle_issues_column(shaman_client_model::issues::IssuesFocus::Inbox);
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::AsideToggle => {
                // One of the two columns holds the keys at most, so an Aside
                // taking them takes them from the Sidebar.
                let present = self.state.aside_is_present();
                if self.state.aside.toggle(present) {
                    if self.state.sidebar.column().claims_keys() {
                        self.state
                            .sidebar
                            .hand_back_keys(self.state.model.sidebar());
                    }
                    // Row focus begins where the reader is, each time.
                    let entries = self.aside_focus_entries();
                    self.state.aside.seed_focus(&entries);
                }
                self.state.close_composer_mode();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::AsideLeave => {
                self.state.aside.hand_back_keys();
                Ok(ApplicationTransition::Continue)
            }
            // Row focus answers only while the Aside holds the keys.
            command @ (SemanticCommandId::AsidePrevious | SemanticCommandId::AsideNext) => {
                if self.state.aside.column().claims_keys() {
                    let entries = self.aside_focus_entries();
                    self.state
                        .aside
                        .move_focus(&entries, command == SemanticCommandId::AsideNext);
                }
                Ok(ApplicationTransition::Continue)
            }
            // Enter opens the focused entry through the invocation its row
            // stands for; the open Session's own entry stands for none.
            SemanticCommandId::AsideOpen => {
                if !self.state.aside.column().claims_keys() {
                    return Ok(ApplicationTransition::Continue);
                }
                let entries = self.aside_focus_entries();
                match self.state.aside.focused_invocation(&entries) {
                    Some(invocation) => self.invoke_semantic(invocation),
                    None => Ok(ApplicationTransition::Continue),
                }
            }
            SemanticCommandId::SidebarToggle => {
                let open = self.state.sidebar_highlight();
                self.state
                    .sidebar
                    .toggle(self.state.model.sidebar_mut(), open.as_ref());
                if self.state.sidebar.column().claims_keys() {
                    self.state.aside.hand_back_keys();
                }
                self.state.close_composer_mode();
                Ok(self.take_session_listing_transition())
            }
            SemanticCommandId::SidebarFocus => {
                if self.state.overlay_owns_input() {
                    return Ok(ApplicationTransition::Continue);
                }
                let open = self.state.sidebar_highlight();
                self.state
                    .sidebar
                    .focus(self.state.model.sidebar(), open.as_ref());
                if self.state.sidebar.column().claims_keys() {
                    self.state.aside.hand_back_keys();
                }
                self.state.close_composer_mode();
                Ok(self.take_session_listing_transition())
            }
            SemanticCommandId::RemoteRetry => Ok(match invocation.subject {
                SemanticSubject::Origin(outlook) => self.retry_origin(outlook),
                // Naming no Origin means the Unreachable one in view: the one
                // the Outlook is turned toward, or else the open Session's,
                // which is what a key press and the banner's own affordance
                // both mean by it.
                SemanticSubject::View => {
                    if self.refuse_if_unavailable(SemanticCommandId::RemoteRetry) {
                        return Ok(ApplicationTransition::Continue);
                    }
                    let origin = self
                        .state
                        .model
                        .remote_retry_origin()
                        .unwrap_or_else(|| self.state.model.outlook().clone());
                    self.retry_origin(origin)
                }
                SemanticSubject::ScreenPosition(_)
                | SemanticSubject::ComposerCursor(_)
                | SemanticSubject::Turn(_)
                | SemanticSubject::Session(_)
                | SemanticSubject::Approval(_)
                | SemanticSubject::Questionnaire(_)
                | SemanticSubject::Reference(_)
                | SemanticSubject::Hyperlink(_)
                | SemanticSubject::Attachment(_)
                | SemanticSubject::Diagram(_)
                | SemanticSubject::Workspace { .. }
                | SemanticSubject::Text(_)
                | SemanticSubject::Relay(_) => ApplicationTransition::Continue,
            }),
            // A command naming a Session takes that one away: the surface
            // that named it has already had the reader say it twice, which is
            // what asking again is for. Naming none means the row the session
            // picker is on when that picker is open, and otherwise the open
            // Session (checked through the shared availability function).
            SemanticCommandId::SessionDelete => {
                if let SemanticSubject::Session(session) = invocation.subject {
                    self.state
                        .sidebar
                        .begin_deletion(self.state.model.sidebar_mut(), session.clone());
                    return Ok(ApplicationTransition::DeleteSession(session));
                }
                if !self.state.session_picker.is_open()
                    && self.refuse_if_unavailable(SemanticCommandId::SessionDelete)
                {
                    return Ok(ApplicationTransition::Continue);
                }
                Ok(self.state.session_picker.begin_deletion().map_or(
                    ApplicationTransition::Continue,
                    ApplicationTransition::DeleteSession,
                ))
            }
            // The model takes these, handed to it above, as it says it does;
            // an exhaustive match names them once more.
            SemanticCommandId::TranscriptFoldsToggle
            | SemanticCommandId::TranscriptGroupsToggle
            | SemanticCommandId::TranscriptTurnsToggle
            | SemanticCommandId::TranscriptTurnToggle
            | SemanticCommandId::SessionCompact
            | SemanticCommandId::SessionMove
            | SemanticCommandId::SessionNew => Ok(self.take_session_command(invocation)),
            SemanticCommandId::SessionSidekick => Ok(self.resolve_sidekick_workspace()),
        }
    }

    /// Asks the Outlook's Server for its Sidekick Workspace, so the Landing
    /// opens there once it answers: a Session begun there is a Sidekick's,
    /// however it is begun, and each `/sidekick` begins a fresh one. The
    /// reader stays where they are until the answer arrives, and stays there
    /// told why if the Server refuses.
    fn resolve_sidekick_workspace(&mut self) -> ApplicationTransition {
        let request_id = self
            .state
            .begin_workspace_resolution(WorkspaceResolutionSurface::Sidekick);
        ApplicationTransition::ResolveSidekickWorkspace {
            outlook: self.state.model.outlook().clone(),
            request_id,
        }
    }

    fn approval_posture_transition(
        &self,
        request: Option<crate::protocol::UpdateApprovalPostureRequest>,
    ) -> ApplicationTransition {
        match (self.state.model.open().reference().cloned(), request) {
            (Some(session), Some(request)) => {
                ApplicationTransition::UpdateApprovalPosture { session, request }
            }
            _ => ApplicationTransition::Continue,
        }
    }

    /// Opens the Landing: a cleared composer standing ready for the first
    /// Prompt of a Session in the Workspace this client works in, carrying
    /// over whatever Agent was chosen for the Session being left.
    ///
    /// A Session open when it opens is left where it stands — still listed,
    /// and still working if it is mid-Turn. Only this client stops watching
    /// it, which is why nothing is asked before it happens.
    pub(super) fn open_landing(&mut self) -> ApplicationTransition {
        self.take_session_command(SemanticCommandId::SessionNew.into())
    }

    /// Handles the settings panel commands routed here; any other semantic
    /// command leaves the panel alone.
    ///
    /// An edit is write-through: the mutation goes out the moment the reader
    /// chooses, because a Setting is one value rather than a transaction, and
    /// the row moves when the refreshed snapshot comes back.
    fn handle_settings_panel_command(
        &mut self,
        command: SemanticCommandId,
    ) -> ApplicationTransition {
        let mutation = match command {
            SemanticCommandId::RemoteAccessOpen | SemanticCommandId::SettingsOpen => {
                self.state.settings_panel.open();
                if command == SemanticCommandId::RemoteAccessOpen {
                    self.state.settings_panel.show_remote_access();
                }
                self.state.close_composer_mode();
                None
            }
            // What an error's `Open Integrations settings` asks: the panel,
            // on this machine's GitHub hosts.
            SemanticCommandId::SettingsIntegrationsOpen => {
                self.state.settings_panel.open();
                self.state.settings_panel.show_integrations();
                self.state.close_composer_mode();
                None
            }
            SemanticCommandId::SettingsPrevious => {
                self.state
                    .settings_panel
                    .select_previous(&self.state.provider_inventory);
                None
            }
            SemanticCommandId::SettingsNext => {
                self.state
                    .settings_panel
                    .select_next(&self.state.provider_inventory);
                None
            }
            SemanticCommandId::SettingsTabPrevious => {
                let read = self.state.settings_panel.select_previous_tab(
                    self.state.model.settings(),
                    &self.state.provider_inventory,
                );
                return self.answer_availability_read(read);
            }
            SemanticCommandId::SettingsTabNext => {
                let read = self
                    .state
                    .settings_panel
                    .select_next_tab(self.state.model.settings(), &self.state.provider_inventory);
                return self.answer_availability_read(read);
            }
            SemanticCommandId::SettingsRowOpen => {
                // A row opening onto a choosing surface leaves the panel where
                // it is and shows that surface over it, so the reader lands
                // back on the same row once they have chosen.
                let surface = match self
                    .state
                    .settings_panel
                    .open_row(&self.state.provider_inventory)
                {
                    Some(RowOpened::Enable(mutation)) => {
                        return ApplicationTransition::mutate_setting(mutation);
                    }
                    Some(RowOpened::Choice(surface)) => Some(surface),
                    Some(RowOpened::Providers(action)) => {
                        return self.take_providers_action(action);
                    }
                    Some(RowOpened::SoftwareUpdate) => {
                        return self
                            .invoke_update_command(SemanticCommandId::UpdateOpen)
                            .unwrap_or(ApplicationTransition::Continue);
                    }
                    Some(RowOpened::Cycle) => {
                        return self
                            .state
                            .settings_panel
                            .cycle(self.state.model.settings(), &self.state.provider_inventory)
                            .map_or(
                                ApplicationTransition::Continue,
                                ApplicationTransition::mutate_setting,
                            );
                    }
                    Some(opened @ (RowOpened::Act { .. } | RowOpened::ReadRegistry(_))) => {
                        return self.carry_out_provider_act(opened);
                    }
                    Some(RowOpened::Edit {
                        provider,
                        definition,
                    }) => {
                        self.state.manual_form.open_editing(&provider, &definition);
                        None
                    }
                    Some(RowOpened::Recheck) => {
                        let read = self
                            .state
                            .settings_panel
                            .recheck(self.state.model.settings(), &self.state.provider_inventory);
                        return self.answer_availability_read(read);
                    }
                    None => None,
                };
                if let Some(surface) = surface {
                    match surface {
                        SettingChoiceSurface::AgentSelection { current, pin } => {
                            let pinned = current(self.state.model.settings());
                            let request = self.state.model_picker.open(
                                pinned.as_ref(),
                                None,
                                ModelPickerPurpose::Setting(pin),
                            );
                            return ApplicationTransition::ListModels(request);
                        }
                        SettingChoiceSurface::Numeric(choice) => {
                            self.state
                                .settings_panel
                                .open_numeric_editor(choice, self.state.model.settings());
                        }
                        SettingChoiceSurface::Theme { current, pin } => {
                            self.refresh_user_themes();
                            let current = current(self.state.model.settings());
                            self.state
                                .theme_picker
                                .open(&current, pin, &self.theme_catalog);
                            self.resolve_theme();
                        }
                        SettingChoiceSurface::TextList(choice) => {
                            self.state
                                .settings_panel
                                .open_list_editor(choice, self.state.model.settings());
                        }
                        SettingChoiceSurface::Text(choice) => {
                            self.state
                                .settings_panel
                                .open_text_editor(choice, self.state.model.settings());
                        }
                    }
                }
                None
            }
            SemanticCommandId::SettingsProviderLeave => {
                self.state.settings_panel.leave_provider();
                None
            }
            SemanticCommandId::SettingsValueCycle => self
                .state
                .settings_panel
                .cycle(self.state.model.settings(), &self.state.provider_inventory),
            SemanticCommandId::SettingsReset => self
                .state
                .settings_panel
                .reset(&self.state.provider_inventory),
            SemanticCommandId::SettingsClose => {
                self.state.settings_panel.close();
                None
            }
            SemanticCommandId::SettingsNumericInsert(digit) => {
                self.state.settings_panel.insert_numeric_digit(digit);
                None
            }
            SemanticCommandId::SettingsNumericDeleteBackward => {
                self.state.settings_panel.delete_numeric_backward();
                None
            }
            SemanticCommandId::SettingsNumericApply => {
                self.state.settings_panel.apply_numeric_edit()
            }
            SemanticCommandId::SettingsNumericCancel => {
                self.state.settings_panel.cancel_numeric_edit();
                None
            }
            SemanticCommandId::SettingsProvidersBrowseRegistry => {
                return self.take_providers_action(ProvidersAction::BrowseRegistry);
            }
            SemanticCommandId::SettingsProvidersAddManual => {
                return self.take_providers_action(ProvidersAction::AddManual);
            }
            SemanticCommandId::SettingsProvidersCheckUpdates => {
                return self.take_providers_action(ProvidersAction::CheckForUpdates);
            }
            SemanticCommandId::SettingsProviderUpdate => {
                return match self
                    .state
                    .settings_panel
                    .update_focused(&self.state.provider_inventory)
                {
                    Some(opened) => self.carry_out_provider_act(opened),
                    None => ApplicationTransition::Continue,
                };
            }
            SemanticCommandId::SettingsProviderUpdateCancel => {
                self.state
                    .settings_panel
                    .cancel_update(&self.state.provider_inventory);
                None
            }
            SemanticCommandId::SettingsProviderToggle => self
                .state
                .settings_panel
                .toggle_provider(self.state.model.settings(), &self.state.provider_inventory),
            SemanticCommandId::SettingsProvidersRecheck => {
                let read = self
                    .state
                    .settings_panel
                    .recheck(self.state.model.settings(), &self.state.provider_inventory);
                return self.answer_availability_read(read);
            }
            _ => None,
        };
        if matches!(
            mutation,
            Some(SettingMutation::ServingEnabled { value: Some(true) })
        ) {
            if self.state.needs_first_use_identity() {
                return self
                    .setup_identity(RequestingOverlay::Settings, IdentityUse::EnableServing);
            }
            return self.use_identity_again(IdentityUse::EnableServing);
        }
        mutation.map_or(
            ApplicationTransition::Continue,
            ApplicationTransition::mutate_setting,
        )
    }

    /// Handles the list editor's own commands, which edit the draft it holds
    /// until saving answers with the one mutation pinning the whole list.
    fn handle_list_editor_command(
        &mut self,
        command: SemanticCommandId,
        subject: SemanticSubject,
    ) -> ApplicationTransition {
        // The SSH aliases of a Forge Host are saved through the host, not a
        // Setting of their own.
        if self.edits_ssh_aliases() {
            match command {
                SemanticCommandId::SettingsListSave => {
                    self.save_ssh_aliases();
                    return ApplicationTransition::Continue;
                }
                SemanticCommandId::SettingsListCancel => {
                    self.cancel_ssh_aliases();
                    return ApplicationTransition::Continue;
                }
                _ => {}
            }
        }
        let panel = &mut self.state.settings_panel;
        match command {
            SemanticCommandId::SettingsListSave => {
                return panel.save_list_edit().map_or(
                    ApplicationTransition::Continue,
                    ApplicationTransition::mutate_setting,
                );
            }
            SemanticCommandId::SettingsListCancel => panel.cancel_list_edit(),
            // The panel's Settings are the Client's own Server's, whose
            // directories the browser lists however the Outlook is turned,
            // starting where `/browse` would there. It stands over the editor
            // until a choice or Esc hands the keys back to it.
            SemanticCommandId::SettingsListBrowse => {
                if panel
                    .edit_list()
                    .is_some_and(|editor| editor.names_directories())
                {
                    let root = self.state.browse_root(&Outlook::Local);
                    let ask = self.state.model.directory_browser_mut().open(
                        Outlook::Local,
                        root,
                        DirectoryBrowserProvenance::FromListEditor,
                    );
                    self.state.directory_browser.clear_pressed();
                    self.state.directory_browser.window.open();
                    return self.list_directory(ask);
                }
            }
            command => {
                if let Some(editor) = panel.edit_list() {
                    match (command, subject) {
                        (SemanticCommandId::SettingsListPrevious, _) => editor.select_previous(),
                        (SemanticCommandId::SettingsListNext, _) => editor.select_next(),
                        (SemanticCommandId::SettingsListInsert, SemanticSubject::Text(text)) => {
                            editor.insert(&text);
                        }
                        (SemanticCommandId::SettingsListDeleteBackward, _) => {
                            editor.delete_backward();
                        }
                        (SemanticCommandId::SettingsListRemove, _) => editor.remove(),
                        _ => {}
                    }
                }
            }
        }
        ApplicationTransition::Continue
    }

    /// Handles the text editor's own commands, which edit the draft it holds
    /// until saving answers with the one mutation pinning the whole text. One
    /// reaching it from beneath another surface changes nothing the reader
    /// cannot see.
    fn handle_text_editor_command(
        &mut self,
        command: SemanticCommandId,
        subject: SemanticSubject,
    ) -> ApplicationTransition {
        if !matches!(
            self.state.surface_above_interventions(),
            Some(SurfaceAboveInterventions::Selection(
                SelectionSurface::TextEditor
            ))
        ) {
            return ApplicationTransition::Continue;
        }
        let panel = &mut self.state.settings_panel;
        match command {
            SemanticCommandId::SettingsTextSave => {
                return panel.save_text_edit().map_or(
                    ApplicationTransition::Continue,
                    ApplicationTransition::mutate_setting,
                );
            }
            SemanticCommandId::SettingsTextCancel => panel.cancel_text_edit(),
            command => {
                if let Some(editor) = panel.edit_text() {
                    match (command, subject) {
                        (SemanticCommandId::SettingsTextInsert, SemanticSubject::Text(text)) => {
                            editor.insert(&text);
                        }
                        (SemanticCommandId::SettingsTextDeleteBackward, _) => {
                            editor.delete_backward();
                        }
                        (SemanticCommandId::SettingsTextDeleteForward, _) => {
                            editor.delete_forward();
                        }
                        (SemanticCommandId::SettingsTextLeft, _) => editor.step(CaretMove::Left),
                        (SemanticCommandId::SettingsTextRight, _) => editor.step(CaretMove::Right),
                        (SemanticCommandId::SettingsTextUp, _) => editor.step(CaretMove::Up),
                        (SemanticCommandId::SettingsTextDown, _) => editor.step(CaretMove::Down),
                        (SemanticCommandId::SettingsTextLineStart, _) => {
                            editor.step(CaretMove::LineStart);
                        }
                        (SemanticCommandId::SettingsTextLineEnd, _) => {
                            editor.step(CaretMove::LineEnd);
                        }
                        _ => {}
                    }
                }
            }
        }
        ApplicationTransition::Continue
    }

    /// Edits the draft of Onboarding's Workspace Roots step, or opens the
    /// Directory Browser over it, while the step holds the keys: an edit
    /// reaching it from beneath the browser, or with the step not on show,
    /// changes nothing the reader cannot see.
    fn handle_onboarding_roots_command(
        &mut self,
        command: SemanticCommandId,
        subject: SemanticSubject,
    ) -> ApplicationTransition {
        if !self.state.onboarding.shows_roots()
            || !matches!(
                self.state.surface_above_interventions(),
                Some(SurfaceAboveInterventions::Selection(
                    SelectionSurface::Onboarding
                ))
            )
        {
            return ApplicationTransition::Continue;
        }
        let edit = match (command, subject) {
            // The Roots are the Client's own Server's, whose directories the
            // browser lists however the Outlook is turned, starting where
            // `/browse` would there.
            (SemanticCommandId::OnboardingRootsBrowse, _) => {
                if !self.state.onboarding.browses_roots() {
                    return ApplicationTransition::Continue;
                }
                let root = self.state.browse_root(&Outlook::Local);
                let ask = self.state.model.directory_browser_mut().open(
                    Outlook::Local,
                    root,
                    DirectoryBrowserProvenance::FromOnboarding,
                );
                self.state.directory_browser.clear_pressed();
                self.state.directory_browser.window.open();
                return self.list_directory(ask);
            }
            (SemanticCommandId::OnboardingRootsPrevious, _) => RootsEdit::Previous,
            (SemanticCommandId::OnboardingRootsNext, _) => RootsEdit::Next,
            (SemanticCommandId::OnboardingRootsInsert, SemanticSubject::Text(text)) => {
                RootsEdit::Insert(text)
            }
            (SemanticCommandId::OnboardingRootsDeleteBackward, _) => RootsEdit::DeleteBackward,
            (SemanticCommandId::OnboardingRootsRemove, _) => RootsEdit::Remove,
            _ => return ApplicationTransition::Continue,
        };
        self.state.onboarding.edit_roots(edit);
        ApplicationTransition::Continue
    }

    /// Sends out the catalog listing an Availability read the panel has begun
    /// is waiting on, and reads the inventory afresh beside it. The request is
    /// minted through the Model picker, so the one listing answers every
    /// surface that reads the catalog rather than each of them asking the
    /// Providers separately.
    fn answer_availability_read(&mut self, read: AvailabilityRead) -> ApplicationTransition {
        match read {
            AvailabilityRead::Begun => {
                self.state.read_providers();
                let request = self.state.model_picker.begin_refresh();
                self.state.settings_panel.await_listing(request.clone());
                ApplicationTransition::ListModels(request)
            }
            AvailabilityRead::None => ApplicationTransition::Continue,
        }
    }

    /// Asks the Server for what an act on a Provider the panel took needs:
    /// the act itself, or the catalog an update reads first.
    fn carry_out_provider_act(&mut self, opened: RowOpened) -> ApplicationTransition {
        match opened {
            RowOpened::Act {
                request,
                provider,
                ask,
            } => ApplicationTransition::ManageProvider {
                request,
                provider,
                ask,
            },
            RowOpened::ReadRegistry(request) => ApplicationTransition::ReadAcpRegistry {
                request,
                refresh: false,
            },
            _ => ApplicationTransition::Continue,
        }
    }

    /// Opens the ACP Registry browser over Onboarding's Providers step, while
    /// it is on show.
    fn open_registry_browser_over_onboarding(&mut self) -> ApplicationTransition {
        if !self.state.onboarding.shows_providers() {
            return ApplicationTransition::Continue;
        }
        let request = self.state.registry_browser.open(BrowserOpening::Onboarding);
        ApplicationTransition::ReadAcpRegistry {
            request,
            refresh: false,
        }
    }

    /// Takes one of the ways to add or update Providers the Providers tab
    /// offers at its foot, which only that tab offers.
    fn take_providers_action(&mut self, action: ProvidersAction) -> ApplicationTransition {
        if !self.state.settings_panel.lists_providers() {
            return ApplicationTransition::Continue;
        }
        match action {
            ProvidersAction::BrowseRegistry => {
                let request = self.state.registry_browser.open(BrowserOpening::Settings);
                ApplicationTransition::ReadAcpRegistry {
                    request,
                    refresh: false,
                }
            }
            ProvidersAction::AddManual => {
                self.state.manual_form.open_new();
                ApplicationTransition::Continue
            }
            ProvidersAction::CheckForUpdates => {
                self.state.settings_panel.begin_update_check().map_or(
                    ApplicationTransition::Continue,
                    ApplicationTransition::CheckProviderUpdates,
                )
            }
        }
    }

    /// Hands what the Server made of an act on a Provider to whichever surface
    /// asked it, and reads the inventory afresh where it changed anything. An
    /// install from Onboarding that landed returns the reader to its
    /// Providers step and re-reads every Provider's Availability, the new one
    /// among them.
    fn settle_provider_act(
        &mut self,
        request: ProviderRequest,
        result: &std::result::Result<ProviderManaged, ProviderFailure>,
    ) -> ApplicationTransition {
        self.state
            .settings_panel
            .settle_act(request, result, &self.state.provider_inventory);
        if let Some(note) = self.state.manual_form.settle(request, result) {
            self.state.settings_panel.say(note);
        }
        let settled = self.state.registry_browser.settle(request, result);
        if result.is_ok() {
            self.state.read_providers();
        }
        if let Some((provider, failure)) = settled
            .as_ref()
            .and_then(|settled| settled.unseen_failure.as_ref())
        {
            let name = super::provider_management::provider_name(
                self.state.provider_inventory.latest(),
                provider,
            );
            self.state
                .application_notice
                .receive_install_failure(&name, failure);
        }
        // What the browser badges an install landing with is the catalog's to
        // say, read again.
        if settled
            .as_ref()
            .is_some_and(|settled| settled.landed && !settled.returns_to_onboarding)
            && let Some(request) = self.state.registry_browser.reread()
        {
            self.state
                .provider_asks
                .push(ApplicationTransition::ReadAcpRegistry {
                    request,
                    refresh: false,
                });
        }
        if settled.is_some_and(|settled| settled.returns_to_onboarding) {
            self.state.registry_browser.close();
            if let Some(recheck) = self
                .state
                .onboarding
                .begin_recheck(self.state.model_picker.pushes(&Outlook::Local))
            {
                return ApplicationTransition::RecheckProviders { recheck };
            }
        }
        ApplicationTransition::Continue
    }

    /// Handles the ACP Registry browser's own commands while it holds the
    /// keys.
    fn handle_registry_browser_command(
        &mut self,
        command: SemanticCommandId,
        subject: SemanticSubject,
    ) -> ApplicationTransition {
        let browser = &mut self.state.registry_browser;
        if !browser.is_open() {
            return ApplicationTransition::Continue;
        }
        match (command, subject) {
            (SemanticCommandId::RegistryBrowserPrevious, _) => browser.select_previous(),
            (SemanticCommandId::RegistryBrowserNext, _) => browser.select_next(),
            (SemanticCommandId::RegistryBrowserSearchInsert, SemanticSubject::Text(text)) => {
                browser.insert(&text);
            }
            (SemanticCommandId::RegistryBrowserSearchDeleteBackward, _) => {
                browser.delete_backward();
            }
            (SemanticCommandId::RegistryBrowserChannelCycle, _) => {
                browser.cycle_channel(self.state.provider_inventory.latest());
            }
            (SemanticCommandId::RegistryBrowserRefresh, _) => {
                if let Some(request) = browser.refresh() {
                    return ApplicationTransition::ReadAcpRegistry {
                        request,
                        refresh: true,
                    };
                }
            }
            (SemanticCommandId::RegistryBrowserInstall, _) => {
                if let InstallAsked::Ask {
                    request,
                    provider,
                    ask,
                } = browser.install(self.state.provider_inventory.latest())
                {
                    return ApplicationTransition::ManageProvider {
                        request,
                        provider,
                        ask,
                    };
                }
            }
            // Closing lets the Server finish whatever installs are running.
            (SemanticCommandId::RegistryBrowserClose, _) => browser.close(),
            (SemanticCommandId::RegistryBrowserInstallCancel, _) => browser.cancel_confirming(),
            _ => {}
        }
        ApplicationTransition::Continue
    }

    /// Handles the manual ACP form's own commands while it holds the keys.
    fn handle_manual_form_command(
        &mut self,
        command: SemanticCommandId,
        subject: SemanticSubject,
    ) -> ApplicationTransition {
        let form = &mut self.state.manual_form;
        if !form.is_open() {
            return ApplicationTransition::Continue;
        }
        let saved = match (command, subject) {
            (SemanticCommandId::ManualFormPrevious, _) => {
                form.select_previous();
                None
            }
            (SemanticCommandId::ManualFormNext, _) => {
                form.select_next();
                None
            }
            (SemanticCommandId::ManualFormInsert, SemanticSubject::Text(text)) => {
                form.insert(&text);
                None
            }
            (SemanticCommandId::ManualFormDeleteBackward, _) => {
                form.delete_backward();
                None
            }
            (SemanticCommandId::ManualFormRemoveRow, _) => {
                form.remove_row();
                None
            }
            (SemanticCommandId::ManualFormRevealToggle, _) => {
                form.toggle_reveal();
                None
            }
            (SemanticCommandId::ManualFormEnter, _) => {
                form.enter(self.state.provider_inventory.latest())
            }
            (SemanticCommandId::ManualFormSave, _) => {
                form.save(self.state.provider_inventory.latest())
            }
            (SemanticCommandId::ManualFormCancel, _) => {
                form.close();
                None
            }
            _ => None,
        };
        saved.map_or(ApplicationTransition::Continue, |saved| {
            ApplicationTransition::ManageProvider {
                request: saved.request,
                provider: saved.provider,
                ask: saved.ask,
            }
        })
    }

    fn close_icon_picker(&mut self) {
        if matches!(
            self.state.icon_picker.target(),
            Some(IconPickerTarget::Remote(_))
        ) {
            self.state.model.remote_editor().close();
        }
        self.state.icon_picker.close();
    }

    /// Handles the Icon Picker commands routed here. Guarded by `is_open`
    /// even though every route that reaches these commands already scopes
    /// them to the picker being open — `command_for_icon_picker_event` binds
    /// them nowhere else, and the Sidebar menu and header press only ever
    /// invoke [`SemanticCommandId::SessionIconChoose`], which opens it —
    /// because a handler answering for state it does not own is the kind of
    /// bug that survives every one of today's callers and bites the first
    /// one added tomorrow.
    fn handle_icon_picker_command(
        &mut self,
        command: SemanticCommandId,
        subject: SemanticSubject,
    ) -> ApplicationTransition {
        if !self.state.icon_picker.is_open() {
            return ApplicationTransition::Continue;
        }
        match command {
            SemanticCommandId::IconPickerLeft => self.state.icon_picker.move_left(),
            SemanticCommandId::IconPickerRight => self.state.icon_picker.move_right(),
            SemanticCommandId::IconPickerUp => self.state.icon_picker.move_up(),
            SemanticCommandId::IconPickerDown => self.state.icon_picker.move_down(),
            SemanticCommandId::IconPickerSearchInsert => {
                if let SemanticSubject::Text(text) = subject {
                    self.state.icon_picker.insert(&text);
                }
            }
            SemanticCommandId::IconPickerSearchDelete => self.state.icon_picker.delete_backward(),
            SemanticCommandId::IconPickerClose => self.close_icon_picker(),
            SemanticCommandId::IconPickerChoose => return self.choose_icon(),
            _ => {}
        }
        ApplicationTransition::Continue
    }

    /// Sets the Icon Picker's Icon to its focused glyph and closes it. There
    /// is no clear action: a query that offers nothing leaves nothing
    /// focused, and Enter there does nothing rather than emptying the
    /// target's Icon.
    fn choose_icon(&mut self) -> ApplicationTransition {
        let Some(target) = self.state.icon_picker.target().cloned() else {
            return ApplicationTransition::Continue;
        };
        let Some(icon) = self
            .state
            .icon_picker
            .focused_entry()
            .map(|entry| entry.name.to_owned())
        else {
            return ApplicationTransition::Continue;
        };
        self.state.icon_picker.close();
        // Left open as its Server came to allow no change, it changes nothing.
        let changed_on = match &target {
            IconPickerTarget::Session(session) => Some(session.origin.clone()),
            IconPickerTarget::Workspace { origin, .. } => Some(origin.clone()),
            IconPickerTarget::Remote(_) => None,
        };
        if changed_on.is_some_and(|origin| self.refuse_act_on(&origin)) {
            return ApplicationTransition::Continue;
        }
        match target {
            IconPickerTarget::Session(session) => {
                ApplicationTransition::SetSessionIcon { session, icon }
            }
            IconPickerTarget::Workspace {
                origin,
                workspace_id,
            } => ApplicationTransition::SetWorkspaceIcon {
                origin,
                workspace_id,
                icon,
            },
            IconPickerTarget::Remote(_) => {
                if self.state.model.remote_editor().draft().is_some() {
                    self.state.model.remote_editor().choose_icon(icon);
                    if !self.state.model.save_remote() {
                        let error = self
                            .state
                            .model
                            .access_reading()
                            .editor
                            .error()
                            .map(str::to_owned)
                            .unwrap_or_default();
                        self.state.model.remote_editor().close();
                        return self.state.refuse(&error);
                    }
                }
                self.state.model.remote_editor().close();
                ApplicationTransition::Continue
            }
        }
    }

    /// Handles the Model Options commands routed here; any other semantic
    /// command leaves the options editor alone.
    fn handle_model_options_command(
        &mut self,
        command: SemanticCommandId,
    ) -> Result<ApplicationTransition> {
        match command {
            SemanticCommandId::ModelOptions => return Ok(self.open_model_options()),
            SemanticCommandId::ModelOptionsPrevious => self.state.model_options.select_previous(),
            SemanticCommandId::ModelOptionsNext => self.state.model_options.select_next(),
            SemanticCommandId::ModelOptionsSelect => {
                if self.state.model_options.is_confirm_selected() {
                    return self.apply_model_options();
                }
                self.state
                    .model_options
                    .choose(self.state.model.model_picker());
            }
            SemanticCommandId::ModelOptionsCancel => self.state.model_options.close(),
            SemanticCommandId::ModelOptionsApply => return self.apply_model_options(),
            SemanticCommandId::ModelOptionReasoningCycle => {
                return self.cycle_model_reasoning_effort();
            }
            _ => {}
        }
        Ok(ApplicationTransition::Continue)
    }

    /// Opens the options editor for the current Model, refreshing the catalog
    /// first so the choices on screen are the ones the Provider still offers.
    fn open_model_options(&mut self) -> ApplicationTransition {
        self.state.pending_model_options = true;
        self.state.model.clear_composer_line();
        let request = self.state.model_picker.begin_refresh();
        self.reconcile_model_options(CatalogListing::InFlight);
        self.state.close_composer_mode();
        ApplicationTransition::ListModels(request)
    }

    fn apply_model_options(&mut self) -> Result<ApplicationTransition> {
        if self.state.model_options.is_choice_picker_open() {
            return Ok(ApplicationTransition::Continue);
        }
        let Some(selection) = self.state.model_options.apply() else {
            return Ok(ApplicationTransition::Continue);
        };
        let purpose = self.state.model_options.purpose();
        let owner = self.state.model_options.owner();
        self.state.model_options.close();
        // Options chosen for Onboarding's Derivation step answer it, which
        // waits on their pin landing before it moves on.
        if owner == ModelOptionsOwner::OnboardingDerivation
            && let ModelPickerPurpose::Setting(pin) = purpose
        {
            return Ok(self
                .state
                .onboarding
                .answer_derivation(pin(selection))
                .map_or(ApplicationTransition::Continue, |advance| {
                    self.follow_onboarding(advance)
                }));
        }
        self.apply_chosen_selection(selection, purpose)
    }

    /// What Onboarding's word on a step it was asked to confirm asks of the
    /// run loop: a pin sent under the request the flow awaits it by, the
    /// Model Options opened over the step, or the flow's own re-check.
    fn follow_onboarding(&mut self, advance: Advance) -> ApplicationTransition {
        match advance {
            Advance::Moved | Advance::Held => ApplicationTransition::Continue,
            Advance::Pinned { pin, request } => ApplicationTransition::MutateSetting {
                mutation: pin,
                request,
            },
            Advance::ChooseOptions {
                model,
                current,
                purpose,
            } => {
                self.state.model_options.open_for(
                    *model,
                    current.as_ref(),
                    purpose,
                    ModelOptionsOwner::OnboardingDerivation,
                );
                ApplicationTransition::Continue
            }
            Advance::Rechecking(recheck) => ApplicationTransition::RecheckProviders { recheck },
        }
    }

    fn apply_chosen_selection(
        &mut self,
        selection: AgentSelection,
        purpose: ModelPickerPurpose,
    ) -> Result<ApplicationTransition> {
        match purpose {
            ModelPickerPurpose::AgentSelection => self.apply_agent_selection(selection),
            ModelPickerPurpose::Setting(pin) => {
                Ok(ApplicationTransition::mutate_setting(pin(selection)))
            }
        }
    }

    /// Advances the current Model's reasoning effort one step, refreshing the
    /// catalog instead when no concrete Model is cached to cycle through.
    fn cycle_model_reasoning_effort(&mut self) -> Result<ApplicationTransition> {
        let current = self.state.agent_selection().cloned();
        let has_model = self
            .state
            .model_picker
            .cached_model_for_options(current.as_ref())
            .is_some();
        if self.refuse_if_unavailable(SemanticCommandId::ModelOptionReasoningCycle) {
            if !has_model && !self.state.model.open_session_is_subagent() {
                let request = self.state.model_picker.begin_refresh();
                return Ok(ApplicationTransition::ListModels(request));
            }
            return Ok(ApplicationTransition::Continue);
        }
        let Some(model) = self
            .state
            .model_picker
            .cached_model_for_options(current.as_ref())
        else {
            return Ok(ApplicationTransition::Continue);
        };
        match cycle_reasoning_effort(&model, current.as_ref()) {
            ReasoningCycle::Advanced(selection) => self.apply_agent_selection(selection),
            ReasoningCycle::Unavailable(message) => {
                self.state.model.say(message);
                Ok(ApplicationTransition::Continue)
            }
        }
    }

    /// Asks for `selection`, naming no mode where none may be chosen: one the
    /// Server's user chose would have the whole of it refused.
    fn apply_agent_selection(
        &mut self,
        mut selection: AgentSelection,
    ) -> Result<ApplicationTransition> {
        if let Some(model) = self
            .state
            .model_picker
            .cached_model(&selection.provider, &selection.model)
        {
            selection = self
                .state
                .model
                .model_picker()
                .without_refused_modes(selection, &model);
        }
        self.apply_to_model(ClientEvent::Reader(ReaderAct::ChooseAgentSelection(
            selection,
        )))
    }

    fn reconcile_model_options(&mut self, listing: CatalogListing) {
        // Options Onboarding opened over itself follow what it offers, which
        // refreshing it reconciles; the cache on screen may be a Remote's.
        if self.state.model_options.is_open()
            && self.state.model_options.owner() == ModelOptionsOwner::Standalone
        {
            let current_model = self
                .state
                .model_options
                .model()
                .map(|model| (model.provider.clone(), model.id.clone()));
            if let Some((provider, model)) = current_model {
                if let Some(refreshed) = self.state.model_picker.cached_model(&provider, &model) {
                    self.state.model_options.refresh(refreshed);
                } else if listing == CatalogListing::Complete {
                    self.state.model_options.mark_model_unavailable();
                }
            }
        }
        if !self.state.pending_model_options {
            return;
        }
        // The reader has gone on to choose the Model Options Onboarding opened
        // over itself since asking for the Agent's, so those asked for before
        // are not opened over them, taking what the reader chose with them.
        if self.state.model_options.owner() == ModelOptionsOwner::OnboardingDerivation {
            self.state.pending_model_options = false;
            return;
        }
        let current = self.state.agent_selection().cloned();
        let Some(model) = self
            .state
            .model_picker
            .cached_model_for_options(current.as_ref())
        else {
            if listing == CatalogListing::Complete {
                self.state.pending_model_options = false;
                self.state
                    .model
                    .say("No concrete model is available; use /models to choose one".to_owned());
            }
            return;
        };
        if model.options.is_empty() {
            if listing == CatalogListing::Complete {
                self.state.pending_model_options = false;
            }
            self.state.model.say(format!(
                "{} has no configurable options; use /models to choose another model",
                model.display_name
            ));
            return;
        }
        self.state.pending_model_options = false;
        self.state.model.clear_composer_line();
        self.state.model_options.open(model, current.as_ref());
    }

    fn edit_session_picker(&mut self, edit: impl FnOnce(&mut SessionPicker)) {
        if !self.state.session_picker.is_busy() {
            edit(&mut self.state.session_picker);
        }
    }

    pub fn render(&self, frame: &mut Frame<'_>) {
        render_with_slots(
            frame,
            &self.state,
            &self.slots,
            &self.theme,
            self.terminal_facts.truecolor,
        );
        super::event_loop::frame_backend::finish_frame(
            frame.buffer_mut(),
            // The Issues browser stands in the main view's place rather than
            // over it, so its links are the terminal's as a Transcript's are.
            (!self.state.overlay_owns_input()
                || self.state.issues_hold_keys() && self.state.model.issues().sheet().is_none())
                && !self.state.reconnect_overlay_visible()
                && self.state.active_selection_overlay_area().is_none(),
        );
    }

    /// Draws the composer's caret over a frame [`Self::render`] has drawn,
    /// where that frame placed one (ADR 0075). It is drawn apart from the
    /// frame, as the terminal's own cursor was: what a frame draws is a
    /// matter of the Application's state, and whether the caret is lit this
    /// instant is a matter of the clock alone.
    pub fn render_caret(&self, frame: &mut Frame<'_>) {
        self.state.caret.paint(
            frame.buffer_mut(),
            self.state.presentation_clock.now(),
            (&self.theme).into(),
        );
    }

    pub fn handle_terminal_event(&mut self, event: InputEvent) -> Result<ApplicationTransition> {
        Ok(self.take_terminal_event(event)?.transition)
    }

    /// Takes one terminal event the whole way, as the run loop takes every
    /// one: the Notice it dismisses, the command the active input mode makes
    /// of it, the armed removals any other key puts down — a key no mode has
    /// a use for included — and the transition that command asks for.
    pub fn take_terminal_event(&mut self, event: InputEvent) -> Result<TerminalEventTaken> {
        if let InputEvent::Mouse(mouse) = &event {
            let position = Position::new(mouse.column, mouse.row);
            let previous = self.state.last_pointer.replace(position);
            if mouse.kind == MouseEventKind::Moved {
                let changed = previous != Some(position)
                    && (self.point_at(position)
                        || self.state.can_hover_references()
                            && (self.state.reference_at(position).is_some()
                                || previous.is_some_and(|previous| {
                                    self.state.reference_at(previous).is_some()
                                })));
                return Ok(TerminalEventTaken {
                    changed,
                    transition: ApplicationTransition::Continue,
                });
            }
        }
        if let InputEvent::Resize(width, _) = &event {
            self.resize_issues(*width);
        }
        let mut changed = self.note_interaction(&event);
        let interaction = is_reader_interaction(&event);
        let now = self.state.presentation_clock.now();
        changed |= match &event {
            InputEvent::FocusGained => self.state.caret.set_window_focused(true, now),
            InputEvent::FocusLost => self.state.caret.set_window_focused(false, now),
            // The caret holds lit while the reader types, as a terminal's does.
            _ if interaction => self.state.caret.touch(now),
            _ => false,
        };
        let command = self.command_for_terminal_input(event);
        if interaction {
            changed |= self.settle_armed_removals(command.as_ref());
        }
        let Some(command) = command else {
            return Ok(TerminalEventTaken {
                changed,
                transition: ApplicationTransition::Continue,
            });
        };
        let transition = self.handle_event(ApplicationEvent::Command(command))?;
        Ok(TerminalEventTaken {
            changed: true,
            transition,
        })
    }

    /// Ending a Pairing is armed by one key and put down by every other, so an
    /// overlay never removes anything on a key the reader did not aim at it.
    /// The note a finished removal leaves goes the same way: the next key
    /// clears it. Answers whether anything was put down.
    fn settle_armed_removals(&mut self, command: Option<&CommandId>) -> bool {
        let aims = |aimed: SemanticCommandId| matches!(command, Some(CommandId::InvokeSemantic(id)) if *id == aimed);
        let mut changed = false;
        if !aims(SemanticCommandId::ConnectWithdrawOffer) {
            changed |= self.state.connect_overlay.withdrawing.take().is_some();
        }
        if !aims(SemanticCommandId::ConnectRemoveRemote)
            && !aims(SemanticCommandId::ConnectDeclineOffer)
        {
            changed |= self.state.connect_overlay.disarm_removal();
        }
        if !aims(SemanticCommandId::ServeEndInvite)
            && !aims(SemanticCommandId::ServeRemovePeer)
            && !aims(SemanticCommandId::ServeRemoveEveryPeer)
        {
            changed |= self.state.serve_overlay.disarm_removal();
        }
        if !aims(SemanticCommandId::RelayServeThroughToggle) {
            changed |= self.state.model.cancel_relay_serving();
        }
        if !aims(SemanticCommandId::RelayRemove) {
            changed |= self.state.model.cancel_relay_review();
            changed |= self.state.relay_overlay.clear_note();
        }
        changed |= self
            .state
            .with_serve_ways(ServeOverlay::put_down_relay_note);
        changed |= self.state.connect_overlay.put_down_relay_notes();
        changed
    }

    /// Records that the reader touched the terminal, whether or not the active
    /// input mode makes a command of it: an unbound key and a click on nothing
    /// are still interactions, and the Application's Notice is dismissed by any of
    /// them. A resize, a focus change, and the mouse merely passing over the
    /// window are the terminal's doing rather than the reader's, so they leave
    /// the Notice standing. Reports whether anything on screen changed, so a
    /// caller that draws on demand knows to redraw.
    pub fn note_interaction(&mut self, event: &InputEvent) -> bool {
        // A Notice stays beneath Onboarding, read once the flow has closed
        // rather than put away by the keys the flow takes.
        is_reader_interaction(event)
            && !self.state.onboarding.is_open()
            && self.state.application_notice.dismiss()
    }

    /// What the key on Configure Remote's option to pair back does as it stands:
    /// chooses it where it can be, and otherwise what puts that right, each a
    /// choice of its own made only on what the reader was shown of it.
    fn act_on_pair_back(&mut self) -> ApplicationTransition {
        let option = self.state.pair_back_option();
        let Some(choice) = self.state.connect_overlay.pair_back_with_keys() else {
            return ApplicationTransition::Continue;
        };
        let fix = match option {
            PairBackOption::Hidden => return ApplicationTransition::Continue,
            PairBackOption::Offerable => {
                choice.toggle(true);
                return ApplicationTransition::Continue;
            }
            PairBackOption::Withheld { fix, .. } => fix,
        };
        if choice.chosen() {
            choice.toggle(false);
            return ApplicationTransition::Continue;
        }
        let Some(fix) = fix else {
            return ApplicationTransition::Continue;
        };
        if fix.statement().is_some() && !self.state.connect_overlay.offers().statement_drawn() {
            return ApplicationTransition::Continue;
        }
        match fix {
            OfferFix::TurnServingOn => {
                if self.state.needs_first_use_identity() {
                    return self
                        .setup_identity(RequestingOverlay::Connect, IdentityUse::EnableServing);
                }
                self.state.model.review_serving(RequestingOverlay::Connect);
                ApplicationTransition::Continue
            }
            OfferFix::AtRelay { address, action } => match action {
                WayAction::BeginLogin | WayAction::ShowLogin => {
                    self.log_in_for(RelaySurface::Connect, Some(address))
                }
                WayAction::ServeThrough => {
                    self.serve_through_for(RelaySurface::Connect, Some(address))
                }
                WayAction::ToggleOffered | WayAction::RemoveExtra => {
                    ApplicationTransition::Continue
                }
            },
        }
    }

    /// Has the Relay list log in at the Relay at `address` for `surface`, where a
    /// row asks for that.
    fn log_in_for(
        &mut self,
        surface: RelaySurface,
        address: Option<String>,
    ) -> ApplicationTransition {
        if let Some(address) = &address
            && self.state.needs_first_use_identity()
            && self.state.relay_overlay.under_way(address).is_none()
        {
            let (overlay, resume) = match surface {
                RelaySurface::Serve => (
                    RequestingOverlay::Serve,
                    IdentityUse::LoginFromServe(address.clone()),
                ),
                RelaySurface::Connect => (
                    RequestingOverlay::Connect,
                    IdentityUse::LoginFromConnect(address.clone()),
                ),
            };
            return self.setup_identity(overlay, resume);
        }
        relay_login_transition(
            address.and_then(|address| self.state.relay_overlay.log_in_for(surface, &address)),
        )
    }

    /// Has the Relay list Serve through the Relay at `address` for `surface`,
    /// where a row asks for that.
    fn serve_through_for(
        &mut self,
        surface: RelaySurface,
        address: Option<String>,
    ) -> ApplicationTransition {
        serve_through_transition(address.and_then(|address| {
            self.state
                .relay_overlay
                .serve_through_for(surface, &address)
        }))
    }

    /// The offers to pair back whose Notice this Client has heard asked for
    /// since last asked, for the run loop to claim of the Server, answering each
    /// with [`ApplicationEvent::OfferNoticeClaimed`] — only once the last frame
    /// drawn could show a Notice, so a Client that cannot leaves it to one that
    /// can.
    pub fn take_offer_notice_claims(&mut self) -> Vec<uuid::Uuid> {
        if !self.state.notice_presentable.get() {
            return Vec::new();
        }
        self.state.offer_notices.take_claims()
    }

    /// The lapses of a Relay's Login whose Notice this Client has heard asked
    /// for since last asked, by the Relay and the lapse, for the run loop to
    /// claim of the Server, answering each with
    /// [`ApplicationEvent::RelayLoginNeededNoticeClaimed`] — only once the
    /// last frame drawn could show a Notice, so a Client that cannot leaves
    /// it to one that can.
    pub fn take_relay_notice_claims(&mut self) -> Vec<(String, uuid::Uuid)> {
        if !self.state.notice_presentable.get() {
            return Vec::new();
        }
        self.state.model.take_login_claims()
    }

    /// What the Client's own Server answering asked again of what its loss
    /// cut off, beside the transition the event answered: a Worktree
    /// preparation in progress, and the route whose attach it cut off. Each
    /// is asked once.
    pub fn take_asked_again(&mut self) -> Vec<ApplicationTransition> {
        std::mem::take(&mut self.state.asked_again)
    }

    /// What the surfaces presenting the Providers asked of the Client's own
    /// Server beside the transition the event answered: the inventory, read
    /// afresh. Each is asked once.
    pub fn take_provider_asks(&mut self) -> Vec<ApplicationTransition> {
        std::mem::take(&mut self.state.provider_asks)
    }

    /// Every Remote out of reach for want of a login at a Relay the Client
    /// has since heard is logged in at again, tried again at once — each
    /// once, and only while it still is out of reach.
    pub fn take_relay_retries(&mut self) -> Vec<ApplicationTransition> {
        let waiting = self.state.model.take_login_retries();
        waiting
            .into_iter()
            .map(|outlook| {
                ApplicationTransition::RetryCatalogOrigin(
                    self.state.model.sidebar_mut().retry_origin(outlook),
                )
            })
            .collect()
    }

    /// The resolution the Client's current Workspace follows the open
    /// Session's Move by, where a Move has been heard since last asked.
    pub fn take_move_follow(&mut self) -> ApplicationTransition {
        let Some(request) = self.state.move_follow.take() else {
            return ApplicationTransition::Continue;
        };
        if self
            .state
            .model
            .why_browsing_not_allowed(self.state.model.outlook())
            .is_some()
        {
            return ApplicationTransition::Continue;
        }
        let request_id = self
            .state
            .begin_workspace_resolution(WorkspaceResolutionSurface::Move);
        ApplicationTransition::ResolveWorkspace {
            outlook: self.state.model.outlook().clone(),
            surface: WorkspaceResolutionSurface::Move,
            request_id,
            request,
        }
    }

    /// The reading the Move picker needs where its Session has Moved beneath
    /// it, since the rows and the mark it drew say where it stood. Asked again
    /// rather than closed, so the reader keeps their place in the chain.
    pub fn take_move_picker_read(&mut self) -> ApplicationTransition {
        if !std::mem::take(&mut self.state.move_picker_stale) {
            return ApplicationTransition::Continue;
        }
        match self.state.model.worktree_picker().purpose() {
            Some(DestinationPurpose::Move { session }) => {
                let origin = session.origin.clone();
                self.state.model.worktree_picker_mut().await_move_reading();
                self.read_move_picker(origin)
            }
            _ => ApplicationTransition::Continue,
        }
    }

    /// The read the open Usage Metrics view needs once the Outlook has
    /// turned beneath it: its showing tab's, from the Server the Outlook now
    /// names, where it holds none from there nor awaits one.
    pub fn take_metrics_read_after_turn(&mut self) -> ApplicationTransition {
        if self.state.metrics_view.is_open() {
            self.read_metrics_tab_lacking()
        } else {
            ApplicationTransition::Continue
        }
    }

    /// Drains listing work queued by the independent Session surfaces. The
    /// Sidebar can first need Remote discovery; otherwise every queued
    /// per-Origin request is dispatched together without collapsing either
    /// surface's scope or catalog ownership.
    pub fn take_session_listing_transition(&mut self) -> ApplicationTransition {
        if let Some(request_id) = self
            .state
            .model
            .sidebar_mut()
            .take_everywhere_remote_request()
        {
            return ApplicationTransition::ListEverywhereRemotes(request_id);
        }
        let mut requests = self.state.model.sidebar_mut().take_listing_requests();
        requests.extend(self.state.session_picker.take_listing_requests());
        match requests {
            requests if requests.is_empty() => ApplicationTransition::Continue,
            mut requests if requests.len() == 1 => {
                ApplicationTransition::ListSessions(requests.pop().expect("one request"))
            }
            requests => ApplicationTransition::ReconcileCatalogOrigins {
                catalog_origins: self.state.catalog_origins(),
                requests,
            },
        }
    }

    pub(super) fn accepts_everywhere_remotes(&self, request: EverywhereListRequest) -> bool {
        match request.surface() {
            SessionListSurface::SessionPicker => self
                .state
                .session_picker
                .accepts_everywhere_remotes(request),
            SessionListSurface::Sidebar => self
                .state
                .model
                .sidebar()
                .accepts_everywhere_remotes(request),
            SessionListSurface::Notifications => false,
        }
    }

    /// Whether a listing the server answered with would move anything on
    /// screen. A caller that draws on demand asks this before handing the
    /// listing over: the Sidebar catches up with every session-catalog change,
    /// and most of them it has already taken in place, so most answers carry
    /// the listing already drawn — which an idle TUI must not pay a frame for
    /// (ADR 0007). Such an answer names the same Sessions the surface already
    /// holds, so nothing adopting it does besides replacing them — moving a
    /// selection, forgetting what a departed Session stood under — has
    /// anything to move either.
    pub fn listing_moves_the_frame(
        &self,
        request: &SessionListRequest,
        sessions: &[SessionListItem],
    ) -> bool {
        match request.surface() {
            SessionListSurface::SessionPicker => {
                self.state.session_picker.would_move(request, sessions)
            }
            SessionListSurface::Sidebar => self.state.model.sidebar().would_move(request, sessions),
            SessionListSurface::Notifications => false,
        }
    }

    /// Whether a reply the server sent answers the listing a surface is still
    /// waiting for. A straggler from a listing the reader has moved past lands
    /// nowhere, so it moves nothing on screen — a refusal included.
    pub fn awaits_listing(&self, request: &SessionListRequest) -> bool {
        match request.surface() {
            SessionListSurface::SessionPicker => self.state.session_picker.awaits_listing(request),
            SessionListSurface::Sidebar => self.state.model.sidebar().listing().awaits(request),
            SessionListSurface::Notifications => false,
        }
    }

    /// Whether a reply the server sent answers the Workspace listing the
    /// Workspace Picker is still waiting for, which it draws as loading until
    /// it lands — so an awaited reply always moves the frame, and a
    /// straggler never does.
    pub fn awaits_workspace_listing(&self, request: &WorkspaceListRequest) -> bool {
        self.state.model.workspace_picker().awaits_listing(request)
    }

    /// Translates a terminal event through the active input mode. `None` means
    /// the event changes nothing, so callers can skip redrawing.
    pub fn command_for_terminal_input(&self, event: InputEvent) -> Option<CommandId> {
        if self.state.model.update().applying_overlay().is_some()
            || self.state.reconnect_overlay_visible()
        {
            return super::keymap::command_for_blocking_overlay_event(event);
        }
        if self.state.connect_overlay.is_open()
            && self.state.model.access_reading().editor.draft().is_some()
        {
            return match event {
                InputEvent::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                    KeyCode::Esc => Some(CommandId::InvokeSemantic(
                        SemanticCommandId::RemoteEditCancel,
                    )),
                    KeyCode::Enter => {
                        Some(CommandId::InvokeSemantic(SemanticCommandId::RemoteEditSave))
                    }
                    KeyCode::Left | KeyCode::Right => {
                        Some(CommandId::InvokeSemantic(if key.code == KeyCode::Right {
                            SemanticCommandId::RemoteEditNextIcon
                        } else {
                            SemanticCommandId::RemoteEditPreviousIcon
                        }))
                    }
                    KeyCode::Backspace => Some(CommandId::InvokeSemantic(
                        SemanticCommandId::RemoteEditDelete,
                    )),
                    KeyCode::Char(ch)
                        if !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        Some(CommandId::InvokeSemanticText(
                            SemanticCommandId::RemoteEditInsert,
                            ch.to_string(),
                        ))
                    }
                    _ => None,
                },
                InputEvent::Paste(text) => Some(CommandId::InvokeSemanticText(
                    SemanticCommandId::RemoteEditInsert,
                    text,
                )),
                _ => None,
            };
        }
        if let InputEvent::Key(key) = &event
            && key.kind == KeyEventKind::Press
            && super::commands::is_palette_key(*key)
        {
            return Some(CommandId::InvokeSemantic(
                SemanticCommandId::CommandPaletteOpen,
            ));
        }
        if self.state.palette_visible() {
            return self.state.palette_input(event);
        }
        self.refresh_text_selection();
        if self.state.has_text_selection() {
            match &event {
                InputEvent::Key(key)
                    if key.kind != KeyEventKind::Release
                        && key.code == KeyCode::Char('c')
                        && key.modifiers == KeyModifiers::CONTROL =>
                {
                    return Some(CommandId::ClearOrExit);
                }
                InputEvent::Mouse(mouse)
                    if mouse.kind == MouseEventKind::Down(MouseButton::Right) =>
                {
                    return Some(CommandId::OpenContextMenuAt {
                        position: Position::new(mouse.column, mouse.row),
                    });
                }
                _ => {}
            }
        }
        if matches!(&event, InputEvent::Key(key) if key.code == KeyCode::Esc)
            && self.state.has_text_selection()
        {
            return Some(CommandId::InvokeSemantic(
                SemanticCommandId::TextSelectionClear,
            ));
        }
        if matches!(&event, InputEvent::Resize(..))
            && self
                .state
                .composers()
                .selection_range(self.state.composer_key())
                .is_none()
        {
            return Some(CommandId::InvokeSemantic(
                SemanticCommandId::TextSelectionClear,
            ));
        }
        if let InputEvent::Mouse(mouse) = &event {
            let position = Position::new(mouse.column, mouse.row);
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    return Some(CommandId::PressAt {
                        position,
                        modifiers: mouse.modifiers,
                    });
                }
                MouseEventKind::Drag(MouseButton::Left) => {
                    return Some(CommandId::DragAt { position });
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    return Some(CommandId::ReleaseAt { position });
                }
                _ => {}
            }
        }
        self.command_for_input_mode(event)
    }

    fn command_for_input_mode(&self, event: InputEvent) -> Option<CommandId> {
        if self
            .state
            .model
            .identity_step
            .is_open_for(RequestingOverlay::Settings)
        {
            return command_for_identity_step_event(event);
        }
        // Every surface that outranks the Intervention panels is asked here,
        // through the one reading self-presentation also consults, so a panel
        // never takes a key from something standing over it.
        match self.state.surface_above_interventions() {
            Some(SurfaceAboveInterventions::ApprovalPosture) => {
                return command_for_approval_posture_picker_event(event);
            }
            Some(SurfaceAboveInterventions::Selection(surface)) => match surface {
                SelectionSurface::RenameDialog => return command_for_rename_dialog_event(event),
                SelectionSurface::IdentityModal => return command_for_identity_modal_event(event),
                SelectionSurface::Icons => return command_for_icon_picker_event(event),
                SelectionSurface::Connect => {
                    if self
                        .state
                        .model
                        .identity_step
                        .is_open_for(RequestingOverlay::Pair)
                        || self
                            .state
                            .model
                            .identity_step
                            .is_open_for(RequestingOverlay::Connect)
                    {
                        return command_for_identity_step_event(event);
                    }
                    return command_for_connect_overlay_event(
                        event,
                        if self.state.model.invite_login_open()
                            || self.state.model.has_retarget_warning()
                        {
                            super::connect_overlay::ConnectInputMode::Login
                        } else {
                            self.state.connect_overlay.input_mode()
                        },
                        self.state.model.editing_invite_name(),
                    );
                }
                SelectionSurface::Serve => {
                    if self
                        .state
                        .model
                        .identity_step
                        .is_open_for(RequestingOverlay::Serve)
                    {
                        return command_for_identity_step_event(event);
                    }
                    return command_for_serve_overlay_event(
                        event,
                        self.state.serve_overlay.input_mode(self.state.serve_ways()),
                        self.state.serve_identity_keys(),
                    );
                }
                SelectionSurface::Relay => {
                    if self
                        .state
                        .model
                        .identity_step
                        .is_open_for(RequestingOverlay::Relay)
                    {
                        return command_for_identity_step_event(event);
                    }
                    return command_for_relay_overlay_event(
                        event,
                        self.state.relay_overlay.input_mode(),
                    );
                }
                SelectionSurface::Context => return command_for_context_overlay_event(event),
                SelectionSurface::Update => {
                    return super::keymap::command_for_update_event(
                        event,
                        self.state.update.confirming(),
                    );
                }
                SelectionSurface::Wsl => {
                    return super::wsl::command_for_wsl_event(event, self.state.model.wsl());
                }
                SelectionSurface::Work => {
                    if matches!(self.state.model.composer_mode(), ComposerMode::Leader) {
                        return command_for_leader_event(event);
                    }
                    return super::pull_requests::command_for_work_event(
                        event,
                        self.state.model.work(),
                        &self.state.work.targets,
                    );
                }
                SelectionSurface::Issues => {
                    if matches!(self.state.model.composer_mode(), ComposerMode::Leader) {
                        return super::issues::command_for_issues_leader_event(event);
                    }
                    return super::issues::command_for_issues_event(
                        event,
                        self.state.model.issues(),
                        &self.state.issues.targets,
                    );
                }
                SelectionSurface::Metrics => {
                    let view = &self.state.metrics_view;
                    let keys = MetricsKeys {
                        tab: view.tab(),
                        bucket_selected: view.selected_bucket().is_some(),
                        focused_row: view.focused_row(),
                        panel: view.insights().focused(),
                        panel_item: view.insights().selected_item(),
                    };
                    return command_for_metrics_view_event(event, keys, |position| {
                        view.target_at(position)
                    });
                }
                SelectionSurface::Themes => return command_for_theme_picker_event(event),
                SelectionSurface::Models => return command_for_model_picker_event(event),
                SelectionSurface::ModelOptions => return command_for_model_options_event(event),
                SelectionSurface::Onboarding => {
                    return self.state.onboarding.command_for_event(
                        event,
                        self.state.provider_inventory.latest(),
                        self.state.wsl_escape_hatch(),
                    );
                }
                SelectionSurface::NumericEditor => {
                    return command_for_numeric_editor_event(event);
                }
                SelectionSurface::ListEditor => return command_for_list_editor_event(event),
                SelectionSurface::TextEditor => return command_for_text_editor_event(event),
                SelectionSurface::Settings if self.state.settings_panel.shows_integrations() => {
                    return super::integrations::command_for_integrations_event(
                        event,
                        self.state.model.integrations(),
                        &self.state.integrations_targets,
                    );
                }
                SelectionSurface::Settings => {
                    return command_for_settings_panel_event(
                        event,
                        self.state.settings_panel.keys(),
                        self.state.platform,
                        self.state.settings_panel.lists_providers(),
                        self.state
                            .settings_panel
                            .software_update_focused(&self.state.provider_inventory),
                    );
                }
                SelectionSurface::RegistryBrowser => {
                    return command_for_registry_browser_event(event);
                }
                SelectionSurface::ManualForm => return command_for_manual_form_event(event),
                SelectionSurface::Worktrees => {
                    return super::keymap::command_for_worktree_picker_event(event);
                }
                SelectionSurface::DirectoryBrowser => {
                    return command_for_directory_browser_event(event);
                }
                SelectionSurface::WorkspaceDescriptionEditor => {
                    return command_for_workspace_description_editor_event(event);
                }
                SelectionSurface::WorkspacePickerMenu => {
                    return command_for_workspace_picker_menu_event(event);
                }
                SelectionSurface::Workspaces => {
                    return command_for_workspace_picker_event(event);
                }
                SelectionSurface::Sessions => return command_for_session_picker_event(event),
                SelectionSurface::SidebarMenu => return command_for_sidebar_menu_event(event),
                SelectionSurface::Subagents => return command_for_subagent_picker_event(event),
                SelectionSurface::ComposerMenu => return command_for_composer_menu_event(event),
                _ => {}
            },
            // The Sidebar comes after every overlay and before the composer's
            // own surfaces: it stands beside the main view rather than over
            // it, so an overlay a reader opened is still the newer surface and
            // owns the keys, while a completion list left standing over the
            // composer does not.
            Some(SurfaceAboveInterventions::Sidebar) => {
                if matches!(self.state.model.composer_mode(), ComposerMode::Leader) {
                    return command_for_leader_event(event);
                }
                return command_for_sidebar_event(
                    event,
                    self.state.sidebar.focused_shelf_expanded(),
                );
            }
            // The Aside ranks beside the Sidebar, and holds the keys only
            // while the Sidebar does not.
            Some(SurfaceAboveInterventions::Aside) => {
                if matches!(self.state.model.composer_mode(), ComposerMode::Leader) {
                    return command_for_leader_event(event);
                }
                return command_for_aside_event(event);
            }
            // Nothing stands over the panels here; they simply have nothing to
            // present, so the keys go on to the composer as they always would.
            Some(SurfaceAboveInterventions::UnanswerableOrigin) | None => {}
        }
        if self
            .state
            .approvals
            .is_open(self.state.model.open().reference())
        {
            if matches!(self.state.model.composer_mode(), ComposerMode::Leader) {
                return command_for_leader_event(event);
            }
            if let Some(command) = super::approval::key(&event) {
                return self.state.armed_against(command);
            }
            return match command_for_terminal_event(event) {
                Some(
                    command @ (CommandId::ScrollTranscriptPageUp
                    | CommandId::ScrollTranscriptPageDown
                    | CommandId::WheelAt { .. }
                    | CommandId::FollowLatest
                    | CommandId::BeginLeader
                    | CommandId::InvokeSemantic(_)
                    | CommandId::ClickAt { .. }
                    | CommandId::OpenContextMenuAt { .. }),
                ) => Some(command),
                _ => None,
            };
        }
        if self
            .state
            .questionnaires
            .is_open(self.state.model.open().reference())
        {
            if matches!(self.state.model.composer_mode(), ComposerMode::Leader) {
                return command_for_leader_event(event);
            }
            if let InputEvent::Paste(text) = &event {
                return self
                    .state
                    .armed_against(CommandId::QuestionnaireInsert(text.clone()));
            }
            if let Some(command) = super::questionnaire::key(&event) {
                return self.state.armed_against(command);
            }
            return match command_for_terminal_event(event) {
                Some(
                    command @ (CommandId::ScrollTranscriptPageUp
                    | CommandId::ScrollTranscriptPageDown
                    | CommandId::WheelAt { .. }
                    | CommandId::FollowLatest
                    | CommandId::BeginLeader
                    | CommandId::InvokeSemantic(_)
                    | CommandId::ClickAt { .. }
                    | CommandId::OpenContextMenuAt { .. }),
                ) => Some(command),
                _ => None,
            };
        }
        if self.state.composer_completion.is_visible()
            && !(self.state.composer_completion.enter_submits()
                && matches!(&event, InputEvent::Key(key) if key.code == KeyCode::Enter))
            && let Some(command) = command_for_completion_event(event.clone())
        {
            return Some(command);
        }
        // A Subagent's Session is read, never prompted, so its view keeps its
        // own key table: Escape leaves for the parent instead of arming an
        // interrupt, the reading keys stay, and the composer's keys — text,
        // history, submission — reach nothing.
        if self.state.model.is_subagent_session() {
            // A settled Subagent whose Watches outlive it is still stopped
            // from its own Session: Escape there arms stopping the Watches in
            // its subtree and none above it, and leaves the view once there
            // is nothing left to stop (ADR 0030). Nothing else in this view
            // is interrupted from here.
            let monitoring = self.state.model.interrupt_target() == Some(InterruptTarget::Watches);
            return match self.state.model.composer_mode() {
                ComposerMode::Leader => command_for_subagent_view_leader_event(event),
                ComposerMode::InterruptConfirmation { .. } if monitoring => {
                    command_for_interrupt_confirmation_event(event)
                }
                _ if monitoring => command_for_monitoring_subagent_view_event(event),
                _ => command_for_subagent_view_event(event),
            };
        }
        // A line standing in the composer's place takes the `/` a command
        // begins with, and no other text: what reads the Transcript, opens the
        // panes and follows the Leader goes on as it does over a composer.
        if self.state.read_only_line().is_some()
            && matches!(self.state.model.composer_mode(), ComposerMode::Draft)
        {
            return command_for_terminal_event(event).filter(reaches_past_the_composer);
        }
        match self.state.model.composer_mode() {
            ComposerMode::Draft => {
                if matches!(&event, InputEvent::Key(key)
                    if key.kind == KeyEventKind::Press
                        && key.code == KeyCode::Char('x')
                        && key.modifiers == KeyModifiers::CONTROL)
                    && self
                        .state
                        .composers()
                        .selection_range(self.state.composer_key())
                        .is_some()
                {
                    Some(CommandId::CutSelection)
                } else if matches!(&event, InputEvent::Key(key)
                    if key.kind == KeyEventKind::Press
                        && key.code == KeyCode::Char('d')
                        && key.modifiers == KeyModifiers::CONTROL)
                    && self.state.landing_begins_from_something()
                {
                    Some(CommandId::InvokeSemantic(
                        if self.state.model.landing().pull_request().is_some() {
                            SemanticCommandId::LandingPullRequestDetach
                        } else {
                            SemanticCommandId::LandingIssueDetach
                        },
                    ))
                } else {
                    command_for_terminal_event(event)
                }
            }
            ComposerMode::Leader => command_for_leader_event(event),
            ComposerMode::QueuedPrompts { .. } => command_for_queued_prompt_event(event),
            ComposerMode::InterruptConfirmation { .. } => {
                command_for_interrupt_confirmation_event(event)
            }
        }
    }

    pub(super) fn session_id(&self) -> Option<SessionId> {
        self.state.open_session()
    }

    pub(super) fn session_reference(&self) -> Option<SessionReference> {
        self.state.model.open().reference().cloned()
    }

    /// The Approval Posture the open Session was last seen under.
    pub(super) fn held_posture(&self) -> Option<crate::protocol::ApprovalPosture> {
        self.state.model.held_posture().cloned()
    }

    /// The Session the main view is on, open or on its way.
    #[cfg(test)]
    pub(super) fn session_route(&self) -> Option<SessionReference> {
        self.state.model.open().route().cloned()
    }

    /// The Title proposal the rename dialog still waits on, if any. Whatever
    /// closed the dialog or stopped the wait — Escape, a deleted Session, a
    /// new opening — the run loop abandons any other it holds.
    pub fn awaited_title_proposal(&self) -> Option<uuid::Uuid> {
        self.state.rename_dialog.derivation()
    }

    pub(super) fn outlook(&self) -> &Outlook {
        self.state.model.outlook()
    }

    pub(super) fn resolve_origin(&self, origin: &Outlook) -> Outlook {
        self.state.model.remotes().resolve_origin(origin)
    }

    pub(super) fn resolve_reference(&self, reference: &SessionReference) -> SessionReference {
        self.state.model.remotes().resolve_reference(reference)
    }

    /// The Session the per-tree subscription should be asked through, or
    /// `None` when the Aside has nothing to answer for. The run loop keeps
    /// one subscription open for as long as this names the same Session.
    /// Every entry the Aside's row focus can stand on for the open Session.
    fn aside_focus_entries(&self) -> Vec<super::aside::FocusEntry> {
        let Some(open) = self.state.model.open().route() else {
            return Vec::new();
        };
        self.state.aside.focus_entries(
            open,
            AsidePresentation {
                tree: self.state.model.subagent_tree(),
                theme: &self.theme,
                spinner_frame: self.state.spinner_frame,
                shimmer: &self.state.shimmer_clock,
                truecolor: self.terminal_facts.truecolor,
                now: self.state.presentation_clock.now(),
                session_now: self.state.session_now(),
                show_icons: self.state.settings().appearance.show_icons,
                catalog_names: self.state.model_picker.catalog_names(),
                places: self.state.places(),
            },
        )
    }

    pub(super) fn subagent_tree_request(&self) -> Option<SessionReference> {
        self.state.model.subagent_tree_request()
    }

    /// The moment the composer's caret next blinks, and `None` where the
    /// last frame placed none or it stands steady.
    pub(super) fn caret_blink_deadline(&self) -> Option<Instant> {
        self.state
            .caret
            .next_change(self.state.presentation_clock.now())
    }

    /// When the Aside's Subagents Section may next say Loading for a tree
    /// still arriving, while that moment is ahead: the one wakeup the run
    /// loop arms for it, so a quiet period passing redraws the frame.
    pub(super) fn subagent_tree_loading_deadline(&self) -> Option<Instant> {
        self.state.aside.loading_deadline(
            self.state.model.subagent_tree(),
            self.state.model.open().route(),
            self.state.presentation_clock.now(),
        )
    }

    pub(super) fn skill_catalog_request(&self) -> Option<SkillCatalogRequest> {
        self.state.skill_catalog_request()
    }

    pub(super) fn has_skill_catalog_for(&self, request: &SkillCatalogRequest) -> bool {
        self.state
            .skill_catalog
            .as_ref()
            .is_some_and(|(loaded, _)| loaded == request)
    }

    /// Every Origin still owed its grace period, which is what the runtime
    /// arms one timer apiece from.
    pub(super) fn origins_awaiting_reconnecting(&self) -> std::collections::BTreeSet<Outlook> {
        self.state.origins_awaiting_reconnecting()
    }

    pub(super) fn origins_awaiting_grace(&self) -> std::collections::BTreeSet<Outlook> {
        self.state.origins_awaiting_grace()
    }

    /// Ask the terminal for pointer motion when a list follows it or
    /// an issue or pull request can show more on hover.
    pub fn wants_pointer_motion(&self) -> bool {
        self.state.pointer_list().is_some() || self.state.can_hover_references()
    }

    /// Moves Row Focus onto the entry drawn under the pointer in the list the
    /// pointer drives, answering whether it moved.
    fn point_at(&mut self, position: Position) -> bool {
        if self.state.palette_visible() {
            return false;
        }
        match self.state.pointer_list() {
            Some(PointerList::Themes) => {
                let moved = self.state.theme_picker.point_at(position);
                if moved {
                    self.resolve_theme();
                }
                moved
            }
            Some(PointerList::Models) => self.state.model_picker.keys().point_at(position),
            Some(PointerList::Sessions) => self.state.session_picker.point_at(position),
            Some(PointerList::Completions) => self.state.composer_completion.point_at(position),
            Some(PointerList::ApprovalPosture) => {
                self.state.approval_posture_picker.point_at(position)
            }
            Some(PointerList::Worktrees) => self
                .state
                .worktree_picker
                .point_at(self.state.model.worktree_picker_mut(), position),
            Some(PointerList::ModelOptions) => self.state.model_options.point_at(position),
            Some(PointerList::Questionnaire) => {
                !self.state.intervention_is_arming() && self.state.questionnaires.point_at(position)
            }
            Some(PointerList::SidebarMenu) => self.state.sidebar.point_menu_at(position),
            Some(PointerList::WorkspacePickerMenu) => {
                self.state.workspace_picker.point_menu_at(position)
            }
            Some(PointerList::Workspaces) => self
                .state
                .workspace_picker
                .point_at(self.state.model.workspace_picker_mut(), position),
            Some(PointerList::Subagents) => self.state.subagent_picker.point_at(position),
            Some(PointerList::Icons) => self.state.icon_picker.point_at(position),
            Some(PointerList::DirectoryBrowser) => self
                .state
                .directory_browser
                .point_at(self.state.model.directory_browser_mut(), position),
            Some(PointerList::Settings) => self.state.settings_panel.point_at(
                position.x,
                position.y,
                &self.state.provider_inventory,
            ),
            Some(PointerList::ListEditor) => self
                .state
                .settings_panel
                .edit_list()
                .is_some_and(|editor| editor.point_at(position)),
            None => false,
        }
    }

    /// Answers a press on the list the pointer drives, where one stands and
    /// answers presses here: a press on an entry moves focus there and acts on
    /// it as Enter would — save in a list whose Enter is not about the entry,
    /// which the press only focuses or selects — and one anywhere else inside
    /// a list holding the pointer to its box moves nothing. `None` leaves the
    /// press to whatever else is drawn there.
    fn press_pointer_list(&mut self, position: Position) -> Option<Result<ApplicationTransition>> {
        let list = self
            .state
            .pointer_list()
            .filter(|list| list.answers_presses())?;
        self.point_at(position);
        let command = match list {
            PointerList::Themes => self
                .state
                .theme_picker
                .targets()
                .at(position)
                .map(|_| CommandId::SelectTheme),
            PointerList::Models => self
                .state
                .model_picker
                .list()
                .covers(position)
                .then_some(CommandId::SelectModel),
            PointerList::Sessions => self
                .state
                .session_picker
                .targets()
                .at(position)
                .map(|_| CommandId::SelectSession),
            PointerList::Completions => self
                .state
                .composer_completion
                .targets()
                .at(position)
                .map(|_| CommandId::ConfirmSelectedCompletion),
            PointerList::ApprovalPosture => self
                .state
                .approval_posture_picker
                .targets()
                .at(position)
                .map(|_| CommandId::InvokeSemantic(SemanticCommandId::ApprovalPostureSelect)),
            PointerList::Worktrees => self
                .state
                .worktree_picker
                .targets
                .at(position)
                .map(|_| CommandId::InvokeSemantic(SemanticCommandId::WorktreeSelect)),
            PointerList::ListEditor => None,
            PointerList::ModelOptions => self
                .state
                .model_options
                .targets()
                .at(position)
                .map(|_| CommandId::InvokeSemantic(SemanticCommandId::ModelOptionsSelect)),
            // A panel still presenting itself takes no press, as it takes no
            // key, so a reader mid-click answers nothing they have not read.
            PointerList::Questionnaire => self
                .state
                .questionnaires
                .covers(position)
                .then(|| {
                    self.state.armed_against(CommandId::InvokeSemantic(
                        SemanticCommandId::QuestionnaireSelect,
                    ))
                })
                .flatten(),
            PointerList::SidebarMenu
            | PointerList::WorkspacePickerMenu
            | PointerList::Workspaces
            | PointerList::Subagents
            | PointerList::Icons
            | PointerList::DirectoryBrowser
            | PointerList::Settings => None,
        };
        match command {
            Some(command) => Some(self.handle_command(command)),
            None => list
                .is_modal()
                .then_some(Ok(ApplicationTransition::Continue)),
        }
    }

    /// Whether anything on screen has live presentation, so the run loop
    /// ticks only while animation can be drawn and animation costs an idle
    /// TUI no wakeups.
    pub fn wants_spinner(&self) -> bool {
        // The updater checking, downloading or applying moves the footer's
        // indicator and the overlay an apply is watched through.
        self.state.model.update().animates()
            // A Provider's Availability being read is live work like any other, and
            // the row showing it animates only while the tick is armed.
            || self.state
            .settings_panel
            .is_reading(self.state.model.settings(), &self.state.provider_inventory)
            // So is an install from the ACP Registry, wearing a Spinner of its
            // own in the browser.
            || self.state.registry_browser.is_installing()
            // So is another Session's Turn, drawn in a Sidebar row whose
            // Working duration has to be seen rising.
            || self
                .state.sidebar.shows_live_work(self.state.model.sidebar(), self.state.sidebar_highlight().as_ref())
            // And live work in the Aside — a working Subagent, or a Working
            // top-level Session — whose Marker spins and whose time rises.
            || self.state.aside.shows_live_work()
            || self.state.session_animation_on_screen.get()
            // And a Title proposal being derived, said in the shimmer.
            || self
                .state
                .rename_dialog
                .view()
                .is_some_and(|dialog| dialog.deriving)
            || self
                .state
                .serve_overlay
                .interactive()
                .is_some_and(|session| session.has_live_countdown())
            || self
                .state
                .connect_overlay
                .interactive()
                .is_some_and(|session| session.has_live_countdown())
            || self.transcript_drag_scroll().is_some()
    }

    /// The owning `Uuid`s of any currently live interactive pairing sessions on
    /// `/serve` (`D`) and `/pair` (`L`), so the event loop drops any SSE stream
    /// whose UI has closed.
    pub(super) fn take_serving_standing_sync(&mut self) -> bool {
        let open = self.state.serve_overlay.is_open();
        let trigger = open && !self.state.serve_standing_synced;
        self.state.serve_standing_synced = open;
        trigger
    }

    fn expire_exchange(&mut self) {
        use crate::protocol::interactive_pairing::*;
        let now = self.state.interactive_now();
        if let Some(s) = self.state.serve_overlay.interactive_mut()
            && s.deadline().is_some_and(|end| now >= end)
        {
            s.interrupt(now, InteractiveDesktopCloseReason::TimedOut);
        }
        if let Some(s) = self.state.connect_overlay.interactive_mut()
            && s.deadline().is_some_and(|end| now >= end)
        {
            s.apply_state(
                InteractiveLaptopState::Closed {
                    reason: InteractiveLaptopCloseReason::TimedOut,
                },
                now,
            );
        }
    }
    pub(super) fn live_interactive_owners(&self) -> (Option<uuid::Uuid>, Option<uuid::Uuid>) {
        let desktop = self
            .state
            .serve_overlay
            .interactive()
            .filter(|session| session.is_live())
            .map(|session| session.owner_id());
        let laptop = self.state.connect_overlay.live_interactive_owner();
        (desktop, laptop)
    }

    /// Sets a deterministic clock instant for interactive pairing countdown
    /// rendering tests.
    pub fn set_interactive_now_for_tests(&mut self, now: std::time::Instant) {
        self.state.interactive_now_override = Some(now);
    }

    /// Advances presentation animation one frame. Called from the run loop's
    /// tick, which only exists while [`Self::wants_spinner`] holds.
    pub(super) fn advance_spinner(&mut self) {
        self.expire_exchange();
        self.refresh_text_selection();
        if let Some((_, rows)) = self.transcript_drag_scroll()
            && let Some(press) = &self.state.left_press
        {
            self.update_text_selection_drag(press.pointer, rows);
        }
        let moment = self.state.moment();
        self.state.apply_event(ClientEvent::Tick(moment));
        self.state.spinner_frame = self.state.spinner_frame.wrapping_add(1);
    }
}

/// What the TUI asks of a Server for what the model asks of one.
fn application_transition(transition: ClientTransition) -> ApplicationTransition {
    match transition {
        ClientTransition::Continue => ApplicationTransition::Continue,
        ClientTransition::AdmitPrompt { session, request } => {
            ApplicationTransition::AdmitPrompt { session, request }
        }
        ClientTransition::PrepareCheckout {
            attempt,
            prompt_id,
            request,
        } => ApplicationTransition::PrepareCheckout {
            attempt_id: preparation_attempt_id(attempt),
            prompt_id,
            request,
        },
        ClientTransition::CreateSession { request, .. } => {
            ApplicationTransition::CreateSession(request)
        }
        ClientTransition::PromotePrompt { session, prompt_id } => {
            ApplicationTransition::PromotePrompt { session, prompt_id }
        }
        ClientTransition::CancelPrompt { session, prompt_id } => {
            ApplicationTransition::CancelPrompt { session, prompt_id }
        }
        ClientTransition::InterruptSession { session } => {
            ApplicationTransition::InterruptSession { session }
        }
        ClientTransition::CompactSession { session, request } => {
            ApplicationTransition::CompactSession { session, request }
        }
        ClientTransition::MoveSession { session, request } => {
            ApplicationTransition::MoveSession { session, request }
        }
        ClientTransition::SettleSession { session, settled } => {
            ApplicationTransition::SettleSession { session, settled }
        }
        ClientTransition::ViewSession(session) => ApplicationTransition::ViewSession(session),
        ClientTransition::ConfirmLandingAgentSelection(selection) => {
            ApplicationTransition::ConfirmLandingAgentSelection(selection)
        }
        ClientTransition::UpdateAgentSelection { session, request } => {
            ApplicationTransition::UpdateAgentSelection { session, request }
        }
        ClientTransition::SubmitDecision {
            session,
            id,
            decision,
        } => ApplicationTransition::SubmitDecision {
            session,
            id,
            decision,
        },
        ClientTransition::SubmitQuestionnaire {
            session,
            id,
            submission,
        } => ApplicationTransition::SubmitQuestionnaire {
            session,
            id,
            submission,
        },
    }
}

/// The model's preparation attempt a Worktree task carries as `attempt`, a
/// UUID at the TUI's edge whose high half is empty, and `None` for any other,
/// which is no attempt this Client made.
pub(super) fn preparation_attempt(attempt: uuid::Uuid) -> Option<PreparationAttempt> {
    let (high, count) = attempt.as_u64_pair();
    (high == 0).then(|| PreparationAttempt::from_count(count))
}

/// The UUID the TUI carries the model's preparation attempt `attempt` as.
pub(super) fn preparation_attempt_id(attempt: PreparationAttempt) -> uuid::Uuid {
    uuid::Uuid::from_u64_pair(0, attempt.count())
}

/// The one reading of a Workspace directory: the canonical path, which is how
/// the server reads the Workspace it roots a Session at and the one it
/// narrows a listing by, so the client and the server never hold two
/// spellings of the same directory. A Workspace Shaman cannot read that way is
/// not a reason to refuse to work in it, so the path stands as given where
/// canonicalizing fails.
fn workspace_reading(workspace: &Path) -> PathBuf {
    dunce::canonicalize(workspace).unwrap_or_else(|_| workspace.to_owned())
}

/// What logging in at a Relay asks of the Client's own Server, where it asks
/// anything.
fn relay_login_transition(act: Option<RelayLoginAct>) -> ApplicationTransition {
    match act {
        Some(RelayLoginAct::Begin {
            request,
            address,
            afresh,
        }) => ApplicationTransition::BeginRelayLogin {
            request,
            address,
            afresh,
        },
        Some(RelayLoginAct::Follow(follow)) => {
            ApplicationTransition::FollowRelayLogins(vec![follow])
        }
        None => ApplicationTransition::Continue,
    }
}

/// What choosing whether a Relay is Served through asks of the Client's own
/// Server, where it asks anything.
fn serve_through_transition(
    choice: Option<(RelayRequest, shaman_client_model::relays::ServingReview)>,
) -> ApplicationTransition {
    choice.map_or(ApplicationTransition::Continue, |(request, review)| {
        ApplicationTransition::SetRelayServeThrough {
            request,
            address: review.address,
            serve_through: review.on,
            review: review.listing,
        }
    })
}

fn follow_relay_logins(follows: Vec<RelayLoginFollow>) -> ApplicationTransition {
    if follows.is_empty() {
        ApplicationTransition::Continue
    } else {
        ApplicationTransition::FollowRelayLogins(follows)
    }
}

/// Everything the Session owes its reader, in Transcript order across both
/// kinds. Each kind is read through its own module's pending reading, so
/// presentation, dismissal, and the notices above the composer never disagree
/// about what is still owed.
fn pending_interventions(snapshot: &SessionSnapshot) -> impl Iterator<Item = InterventionId> {
    let approvals: Vec<_> = super::approval::pending(snapshot)
        .filter_map(|activity| match activity {
            Activity::Approval { approval, .. } => Some(approval.id),
            _ => None,
        })
        .collect();
    let questionnaires: Vec<_> = super::questionnaire::pending(snapshot)
        .map(|questionnaire| questionnaire.id)
        .collect();
    snapshot
        .activities
        .iter()
        .filter_map(move |activity| match activity {
            Activity::Approval { approval, .. } if approvals.contains(&approval.id) => {
                Some(InterventionId::Approval(approval.id))
            }
            Activity::Questionnaire { questionnaire, .. }
                if questionnaires.contains(&questionnaire.id) =>
            {
                Some(InterventionId::Questionnaire(questionnaire.id))
            }
            _ => None,
        })
}

/// Whether `command` does anything where the composer takes only a command, and
/// none is begun: all but what writes, sends or walks its draft.
fn reaches_past_the_composer(command: &CommandId) -> bool {
    match command {
        CommandId::InsertText(text) => text == "/",
        CommandId::PasteText(_)
        | CommandId::InsertNewline
        | CommandId::SubmitSteer
        | CommandId::SubmitQueue
        | CommandId::HistoryPrevious
        | CommandId::InvokeSemantic(SemanticCommandId::ComposerClipboardPaste) => false,
        _ => true,
    }
}

/// Whether a command is one of the two that leave. They are answered even
/// under the whole-frame modal this machine's own Server's loss raises, so a
/// reader is never held inside a Client that cannot reach anything.
fn leaves_the_application(command: &CommandId) -> bool {
    matches!(
        command,
        CommandId::ClearOrExit | CommandId::InvokeSemantic(SemanticCommandId::ApplicationExit)
    )
}

/// Whether a terminal event is the reader acting rather than the terminal
/// reporting: a key press, a click, or a paste is theirs; a resize, a focus
/// change, and the mouse merely passing over the window are not.
fn is_reader_interaction(event: &InputEvent) -> bool {
    match event {
        InputEvent::Key(key) => key.kind == KeyEventKind::Press,
        InputEvent::Mouse(mouse) => !matches!(mouse.kind, MouseEventKind::Moved),
        InputEvent::Paste(_) => true,
        InputEvent::Resize(..) | InputEvent::FocusGained | InputEvent::FocusLost => false,
    }
}

impl TuiState {
    /// The list the pointer drives, which is whichever list the keys reach
    /// first, where that list follows the pointer at all.
    fn pointer_list(&self) -> Option<PointerList> {
        match self.surface_above_interventions() {
            Some(SurfaceAboveInterventions::Selection(surface)) => PointerList::over(surface),
            Some(SurfaceAboveInterventions::ApprovalPosture) => Some(PointerList::ApprovalPosture),
            Some(SurfaceAboveInterventions::Sidebar | SurfaceAboveInterventions::Aside) => None,
            Some(SurfaceAboveInterventions::UnanswerableOrigin) | None => {
                let session = self.model.open().reference();
                if self.approvals.is_open(session) {
                    None
                } else if self.questionnaires.is_open(session) {
                    Some(PointerList::Questionnaire)
                } else if self.composer_completion.is_visible() {
                    Some(PointerList::Completions)
                } else {
                    None
                }
            }
        }
    }

    /// Which surface above the Intervention panels owns the keys, if any.
    /// The routing in [`Application::command_for_input_mode`] and the
    /// self-presentation step read the ladder through this one answer, so
    /// "something else owns the keys" is said once.
    ///
    /// A completion list left standing over the composer is not one of them:
    /// it is the composer's own, and the panels outrank it.
    ///
    /// Held Interventions — the open Session's Origin Unreachable — answer
    /// last: nothing of the panels is presented, but a surface the reader
    /// opened over them, the `/relay` list a login-needed offer opens say,
    /// still owns its keys.
    fn surface_above_interventions(&self) -> Option<SurfaceAboveInterventions> {
        // The Usage Metrics view covers even the Approval Posture picker.
        if self.metrics_view.is_open() {
            return Some(SurfaceAboveInterventions::Selection(
                SelectionSurface::Metrics,
            ));
        }
        if self.approval_posture_picker.is_open() {
            return Some(SurfaceAboveInterventions::ApprovalPosture);
        }
        if let Some(surface) = self
            .top_selection_overlay()
            .filter(|surface| *surface != SelectionSurface::Completions)
        {
            return Some(SurfaceAboveInterventions::Selection(surface));
        }
        if self.sidebar_owns_input() {
            return Some(SurfaceAboveInterventions::Sidebar);
        }
        if self.aside_owns_input() {
            return Some(SurfaceAboveInterventions::Aside);
        }
        self.model
            .interventions_are_out_of_reach()
            .then_some(SurfaceAboveInterventions::UnanswerableOrigin)
    }

    /// Whether a panel that presented itself is still inside the moment it
    /// takes no key for.
    fn intervention_is_arming(&self) -> bool {
        self.intervention_armed_until
            .is_some_and(|until| self.presentation_clock.now() < until)
    }

    /// Drops a key the panel itself would act on while it is still arming, so
    /// a reader already mid-keystroke cannot answer something they have not
    /// read. Only what the panel would consume is dropped: Esc still puts it
    /// away, and everything the panel lets past — reading the Transcript, the
    /// Leader, the pointer — goes on reaching what it always did.
    fn armed_against(&self, command: CommandId) -> Option<CommandId> {
        let dismissal = matches!(
            command,
            CommandId::InvokeSemantic(
                SemanticCommandId::ApprovalHide | SemanticCommandId::QuestionnaireHide
            )
        );
        (dismissal || !self.intervention_is_arming()).then_some(command)
    }

    /// The open Session's oldest Intervention the reader has not dismissed,
    /// ready for its panel. Only the Session the reader has open answers
    /// here, whether it is a Subagent's or not: a Subagent's Interventions
    /// are its own Session's, so they present themselves once the reader is
    /// in it, and only mark the listing from anywhere else.
    fn next_intervention(&self) -> Option<PresentableIntervention> {
        let owner = self.model.open().reference()?;
        let snapshot = self.model.open().projection()?.snapshot();
        let dismissed = self.dismissed_interventions.get(owner);
        let next = pending_interventions(snapshot).find(|intervention| {
            if dismissed.is_some_and(|dismissed| dismissed.contains(intervention)) {
                return false;
            }
            match intervention {
                InterventionId::Approval(_) => true,
                // A Questionnaire another Client has taken off the catalog is
                // no longer one this Client can answer.
                InterventionId::Questionnaire(id) => self.questionnaires.available(owner, *id),
            }
        })?;
        Some(match next {
            InterventionId::Approval(id) => PresentableIntervention::Approval(id),
            InterventionId::Questionnaire(id) => PresentableIntervention::Questionnaire(
                super::questionnaire::pending(snapshot)
                    .find(|questionnaire| questionnaire.id == id)?
                    .clone(),
            ),
        })
    }

    /// Records every Intervention the open Session has pending right now as
    /// dismissed, which is what Esc means: not this one, but none of them —
    /// until one arrives the reader has not seen.
    fn dismiss_interventions(&mut self) {
        let Some(owner) = self.model.open().reference().cloned() else {
            return;
        };
        let Some(snapshot) = self
            .model
            .open()
            .projection()
            .map(SessionProjection::snapshot)
        else {
            return;
        };
        let pending: Vec<_> = pending_interventions(snapshot).collect();
        self.dismissed_interventions
            .entry(owner)
            .or_default()
            .extend(pending);
        self.intervention_armed_until = None;
    }

    /// Forgets what the open Session no longer owes. A dismissal stands for
    /// one Intervention, so it has nothing left to say once that Intervention
    /// is answered, withdrawn, or gone with its Turn.
    fn prune_dismissed_interventions(&mut self) {
        if self.dismissed_interventions.is_empty() {
            return;
        }
        let Some(owner) = self.model.open().reference().cloned() else {
            return;
        };
        let Some(snapshot) = self
            .model
            .open()
            .projection()
            .map(SessionProjection::snapshot)
        else {
            return;
        };
        let pending: HashSet<_> = pending_interventions(snapshot).collect();
        if let Some(dismissed) = self.dismissed_interventions.get_mut(&owner) {
            dismissed.retain(|intervention| pending.contains(intervention));
            if dismissed.is_empty() {
                self.dismissed_interventions.remove(&owner);
            }
        }
    }

    /// Forgets what the reader dismissed in the open Session. Asking for a
    /// panel by key, slash command, or click is asking for its Session's
    /// Interventions back.
    fn recall_dismissed_interventions(&mut self) {
        if let Some(owner) = self.model.open().reference() {
            self.dismissed_interventions.remove(owner);
        }
        self.intervention_armed_until = None;
    }

    /// Whether the open Session's Interventions are waiting out of sight
    /// because its Origin has stopped answering. A Decision taken now would go
    /// nowhere, so neither the panels nor the notices that name their keys
    /// have anything to say until the Remote answers.
    pub(super) fn interventions_are_held(&self) -> bool {
        self.model.interventions_are_held()
    }

    pub(super) fn pending_approvals(&self) -> impl Iterator<Item = &Activity> {
        self.model
            .open()
            .projection()
            .filter(|_| !self.model.interventions_are_out_of_reach())
            .into_iter()
            .flat_map(|session| super::approval::pending(session.snapshot()))
    }

    pub(super) fn open_approval(&self) -> Option<&Activity> {
        if !self.approvals.is_open(self.model.open().reference()) {
            return None;
        }
        let id = self.approvals.id()?;
        let snapshot = self.model.open().projection()?.snapshot();
        if !snapshot.pending_approvals.contains(&id) && !snapshot.submitting_approvals.contains(&id)
        {
            return None;
        }
        snapshot.activities.iter().find(
            |activity| matches!(activity, Activity::Approval { approval, .. } if approval.id == id),
        )
    }

    pub(super) fn pending_questionnaires(
        &self,
    ) -> impl Iterator<Item = &crate::protocol::Questionnaire> {
        self.model
            .open()
            .projection()
            .filter(|_| !self.model.interventions_are_out_of_reach())
            .into_iter()
            .flat_map(|session| {
                super::questionnaire::pending(session.snapshot()).filter(|q| {
                    self.model
                        .open()
                        .reference()
                        .is_some_and(|owner| self.questionnaires.available(owner, q.id))
                })
            })
    }

    pub(super) fn open_questionnaire(&self) -> Option<&crate::protocol::Questionnaire> {
        if !self.questionnaires.is_open(self.model.open().reference()) {
            return None;
        }
        let id = self.questionnaires.id()?;
        self.model
            .open()
            .projection()?
            .snapshot()
            .activities
            .iter()
            .find_map(|activity| match activity {
                Activity::Questionnaire {
                    questionnaire,
                    outcome,
                    ..
                } if questionnaire.id == id && outcome.is_live() => Some(questionnaire),
                _ => None,
            })
    }
}

use shaman_client_model::invite::Review;
