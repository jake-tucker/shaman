//! In-memory state, fixtures, filtering, Saved Views, and modal states for the
//! throwaway TUI GitHub Issues browser prototype (#1062).
//!
//! Plan: Three structurally different TUI GitHub Issues browser variants
//! (A: 3-Column Sidebar Mode [Desktop parity], B: Full-Frame Workbench [Metrics/gh-dash drill-in],
//! C: SplitBox Overlay Sheet [modal over active Session]), embedded in realistic Shaman TUI
//! chrome and switchable via `←`/`→` or `1`/`2`/`3` (when not typing) and a floating bottom bar.
//!
//! Run with: `cargo run -- prototype-issues` (optional `--variant A|B|C`, `--session`).
//! All state is strictly in-memory — no Server connection and no persistence.

use ratatui::layout::Rect;

use crate::{protocol::AppearanceMode, terminal::TerminalFacts, theme::Theme};

pub(super) const CURRENT_USER: &str = "jake-tucker";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Variant {
    /// Variant A: Desktop #1060 parity in Shaman's real `SideColumn` chrome —
    /// Sidebar transforms into compact Issue Inbox, Main is full-width Issue Reader,
    /// Right Aside is Live Issue Inspector; drops Aside then Sidebar on narrow terminals.
    A,
    /// Variant B: Full-frame Workbench (Shaman `/metrics` + `gh dash` ergonomics) —
    /// top Saved Views tab strip + inline filter bar, full-width multi-column Inbox table,
    /// Enter drills into Full-Screen Reader + slim Metadata Rail (optional wide split toggle).
    B,
    /// Variant C: Anchored SplitBox Overlay Sheet (Shaman `/settings` & `/update` style) —
    /// dimmed active Session visible behind a centered 2-pane modal (Left Inbox + Right 3-tab
    /// Thread / Details & Links / Timeline) with dedicated Filter & Saved Views sub-modals.
    C,
}

impl Variant {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::A => "A (3-Col Sidebar Mode)",
            Self::B => "B (Full-Frame Workbench)",
            Self::C => "C (SplitBox Overlay Sheet)",
        }
    }

    pub(super) fn short_desc(self) -> &'static str {
        match self {
            Self::A => "Desktop parity: Sidebar Inbox + Main Reader + Aside Inspector",
            Self::B => "Metrics-style: Saved View tabs + table inbox ↔ full-screen detail",
            Self::C => "Overlay sheet over Session: Left Inbox + tabbed Detail/Meta/Timeline",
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
pub(super) enum HostSurface {
    Issues,
    Session,
    Landing,
}

impl HostSurface {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Issues => "Issues",
            Self::Session => "Session",
            Self::Landing => "Landing",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WidthSim {
    Full,
    Cols120,
    Cols96,
    Cols80,
}

impl WidthSim {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Full => "Full",
            Self::Cols120 => "120c",
            Self::Cols96 => "96c",
            Self::Cols80 => "80c",
        }
    }

    pub(super) fn max_cols(self) -> Option<u16> {
        match self {
            Self::Full => None,
            Self::Cols120 => Some(120),
            Self::Cols96 => Some(96),
            Self::Cols80 => Some(80),
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::Full => Self::Cols120,
            Self::Cols120 => Self::Cols96,
            Self::Cols96 => Self::Cols80,
            Self::Cols80 => Self::Full,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DegradedScenario {
    Normal,
    RateLimitedSwr,
    UnauthRemote,
    NotConfigured,
}

impl DegradedScenario {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::RateLimitedSwr => "Rate-limited (SWR)",
            Self::UnauthRemote => "Unauth remote",
            Self::NotConfigured => "Not configured",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::Normal => Self::RateLimitedSwr,
            Self::RateLimitedSwr => Self::UnauthRemote,
            Self::UnauthRemote => Self::NotConfigured,
            Self::NotConfigured => Self::Normal,
        }
    }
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
pub(super) enum FocusPane {
    Inbox,
    Reader,
    Inspector,
}

impl FocusPane {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Inbox => "Inbox",
            Self::Reader => "Reader",
            Self::Inspector => "Inspector",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum VariantCTab {
    Thread,
    Details,
    Timeline,
}

impl VariantCTab {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Thread => "1 Thread",
            Self::Details => "2 Details & links",
            Self::Timeline => "3 Timeline",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BuiltInPreset {
    AllOpen,
    AssignedToMe,
    CreatedByMe,
}

impl BuiltInPreset {
    pub(super) const ALL: [Self; 3] = [Self::AllOpen, Self::AssignedToMe, Self::CreatedByMe];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::AllOpen => "All open",
            Self::AssignedToMe => "Assigned to me",
            Self::CreatedByMe => "Created by me",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ActiveView {
    BuiltIn(BuiltInPreset),
    Saved(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum IssueStateFilter {
    Open,
    Closed,
    All,
}

impl IssueStateFilter {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Closed => "Closed",
            Self::All => "All",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::Open => Self::Closed,
            Self::Closed => Self::All,
            Self::All => Self::Open,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum InvolvementFilter {
    Everyone,
    Assigned,
    Authored,
    Mentioned,
}

impl InvolvementFilter {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Everyone => "Everyone",
            Self::Assigned => "Assigned to me",
            Self::Authored => "Created by me",
            Self::Mentioned => "Mentioning me",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::Everyone => Self::Assigned,
            Self::Assigned => Self::Authored,
            Self::Authored => Self::Mentioned,
            Self::Mentioned => Self::Everyone,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SortOrder {
    Updated,
    Created,
}

impl SortOrder {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Updated => "Recently updated",
            Self::Created => "Newest",
        }
    }

    pub(super) fn toggle(self) -> Self {
        match self {
            Self::Updated => Self::Created,
            Self::Created => Self::Updated,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum OriginFilter {
    Everywhere,
    Local,
    Studio,
}

impl OriginFilter {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Everywhere => "Everywhere",
            Self::Local => "This machine",
            Self::Studio => "studio",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::Everywhere => Self::Local,
            Self::Local => Self::Studio,
            Self::Studio => Self::Everywhere,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum StateCategory {
    Open,
    InProgress,
    Closed,
}

#[derive(Clone, Debug)]
pub(super) struct StateOption {
    pub(super) name: &'static str,
    pub(super) category: StateCategory,
    pub(super) is_planning_status: bool,
}

pub(super) fn states_for_issue(supports_planning_statuses: bool) -> Vec<StateOption> {
    if supports_planning_statuses {
        vec![
            StateOption {
                name: "Open",
                category: StateCategory::Open,
                is_planning_status: false,
            },
            StateOption {
                name: "Ready",
                category: StateCategory::Open,
                is_planning_status: true,
            },
            StateOption {
                name: "In progress",
                category: StateCategory::InProgress,
                is_planning_status: true,
            },
            StateOption {
                name: "In review",
                category: StateCategory::InProgress,
                is_planning_status: true,
            },
            StateOption {
                name: "Done",
                category: StateCategory::Closed,
                is_planning_status: true,
            },
            StateOption {
                name: "Closed",
                category: StateCategory::Closed,
                is_planning_status: false,
            },
        ]
    } else {
        vec![
            StateOption {
                name: "Open",
                category: StateCategory::Open,
                is_planning_status: false,
            },
            StateOption {
                name: "Closed",
                category: StateCategory::Closed,
                is_planning_status: false,
            },
        ]
    }
}

#[derive(Clone, Debug)]
pub(super) struct MockReaction {
    pub(super) emoji: &'static str,
    pub(super) count: u32,
    pub(super) viewer_reacted: bool,
}

#[derive(Clone, Debug)]
pub(super) struct MockComment {
    pub(super) author: String,
    pub(super) created_at: String,
    pub(super) body: String,
    pub(super) media_link: Option<MockMediaLink>,
    pub(super) reactions: Vec<MockReaction>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TimelineKind {
    Closed,
    Reopened,
    Labeled,
    Unlabeled,
    Assigned,
    Unassigned,
    Renamed,
    Referenced,
    StateChanged,
}

impl TimelineKind {
    pub(super) fn tag(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Reopened => "reopened",
            Self::Labeled => "labeled",
            Self::Unlabeled => "unlabeled",
            Self::Assigned => "assigned",
            Self::Unassigned => "unassigned",
            Self::Renamed => "renamed",
            Self::Referenced => "referenced",
            Self::StateChanged => "state_changed",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct MockTimelineEvent {
    pub(super) kind: TimelineKind,
    pub(super) actor: &'static str,
    pub(super) summary: &'static str,
    pub(super) age: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PrState {
    Open,
    Merged,
    Draft,
}

#[derive(Clone, Debug)]
pub(super) struct MockLinkedPr {
    pub(super) number: u32,
    pub(super) title: &'static str,
    pub(super) state: PrState,
    pub(super) closes_issue: bool,
    pub(super) checks_summary: &'static str,
}

#[derive(Clone, Debug)]
pub(super) struct MockLinkedSession {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) origin: String,
    pub(super) standing: &'static str,
    pub(super) source: &'static str,
}

#[derive(Clone, Debug)]
pub(super) struct MockMediaLink {
    pub(super) alt: String,
    pub(super) url: String,
    pub(super) size_label: String,
}

#[derive(Clone, Debug)]
pub(super) struct MockIssue {
    pub(super) id: String,
    pub(super) display_key: String,
    pub(super) tracker_host: String,
    pub(super) scope: String,
    pub(super) workspace_id: Option<String>,
    pub(super) workspace_name: String,
    pub(super) origin: String,
    pub(super) writable: bool,
    pub(super) supports_planning_statuses: bool,
    pub(super) title: String,
    pub(super) state_name: String,
    pub(super) state_category: StateCategory,
    pub(super) author: String,
    pub(super) assignees: Vec<String>,
    pub(super) mentioned_me: bool,
    pub(super) labels: Vec<String>,
    pub(super) updated_label: String,
    pub(super) created_order: u32,
    pub(super) updated_order: u32,
    pub(super) body: String,
    pub(super) media_links: Vec<MockMediaLink>,
    pub(super) reactions: Vec<MockReaction>,
    pub(super) comments: Vec<MockComment>,
    pub(super) older_comments: Vec<MockComment>,
    pub(super) timeline: Vec<MockTimelineEvent>,
    pub(super) linked_prs: Vec<MockLinkedPr>,
    pub(super) linked_sessions: Vec<MockLinkedSession>,
}

#[derive(Clone, Debug)]
pub(super) struct MockWorkspaceScope {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) origin: String,
    pub(super) host: String,
    pub(super) scope: String,
    pub(super) has_issues_enabled: bool,
}

#[derive(Clone, Debug)]
pub(super) struct MockSavedView {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) state: IssueStateFilter,
    pub(super) involvement: InvolvementFilter,
    pub(super) label_filter: Option<String>,
    pub(super) assignee_filter: Option<String>,
    pub(super) origin: OriginFilter,
    pub(super) hide_workspaces: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TemplateKind {
    YamlForm,
    Markdown,
    ExternalContactLink,
    Blank,
}

#[derive(Clone, Debug)]
pub(super) struct MockTemplate {
    pub(super) name: &'static str,
    pub(super) description: &'static str,
    pub(super) kind: TemplateKind,
    pub(super) default_labels: &'static [&'static str],
    pub(super) body_draft: &'static str,
    pub(super) external_url: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub(super) struct MockSessionSummary {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) workspace: String,
    pub(super) origin: String,
    pub(super) standing: &'static str,
}

#[derive(Clone, Debug)]
pub(super) enum Overlay {
    Filter {
        cursor: usize,
    },
    SavedViews {
        cursor: usize,
        naming: Option<SavedViewEditMode>,
    },
    StatePicker {
        cursor: usize,
    },
    LabelPicker {
        cursor: usize,
    },
    AssigneePicker {
        cursor: usize,
    },
    LinkSession {
        cursor: usize,
    },
    ReactionPicker {
        cursor: usize,
    },
    EditIssue {
        title: String,
        body: String,
        editing_body: bool,
    },
    CommentComposer {
        draft: String,
    },
    CreateIssue(CreateIssueState),
    StartSession(StartSessionState),
    Help,
}

#[derive(Clone, Debug)]
pub(super) struct SavedViewEditMode {
    pub(super) editing_id: Option<String>,
    pub(super) name: String,
}

#[derive(Clone, Debug)]
pub(super) struct CreateIssueState {
    pub(super) step_picker: bool,
    pub(super) workspace_idx: usize,
    pub(super) template_idx: usize,
    pub(super) chosen_template: String,
    pub(super) title: String,
    pub(super) body: String,
    pub(super) labels: Vec<String>,
    pub(super) assignees: Vec<String>,
    pub(super) auto_link_active_session: bool,
    pub(super) field_cursor: usize,
    pub(super) external_notice: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct StartSessionState {
    pub(super) issue_id: String,
    pub(super) issue_key: String,
    pub(super) issue_title: String,
    pub(super) resolved_workspace: Option<String>,
    pub(super) workspace_picker_idx: usize,
    pub(super) new_managed_worktree: bool,
    pub(super) prompt: String,
    pub(super) cursor: usize,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(super) enum ClickAction {
    // Prototype switcher
    VariantPrev,
    VariantNext,
    ScenarioNext,
    WidthNext,
    SurfaceToggle,
    ThemeNext,
    ToggleHelp,
    // Navigation & entry
    OpenIssues,
    BackToSessions,
    SelectIssue(String),
    Focus(FocusPane),
    ToggleWorkbenchDrill(bool),
    ToggleWorkbenchWideSplit,
    SelectVariantCTab(VariantCTab),
    // Filters & views
    FocusSearch,
    ClearSearch,
    ApplyBuiltIn(BuiltInPreset),
    ApplySavedView(String),
    CycleOrigin,
    CycleState,
    CycleInvolvement,
    ToggleSort,
    OpenFilterOverlay,
    OpenSavedViewsOverlay,
    LoadMoreIssues,
    RefreshIssues,
    // Detail & mutations
    OpenCreateIssue,
    OpenStatePicker,
    OpenLabelPicker,
    OpenAssigneePicker,
    OpenLinkSession,
    OpenReactionPicker,
    OpenEditIssue,
    OpenCommentComposer,
    StartSessionForSelected,
    LoadOlderComments,
    ToggleTimeline,
    ToggleReaction(usize),
    OpenMediaLink(String),
    OpenOnGitHub,
    JumpToSession(String),
    UnlinkSession(String),
}

pub(super) const ALL_LABELS: [&str; 7] = [
    "architecture",
    "issues",
    "bug",
    "tui",
    "backend",
    "priority:high",
    "enhancement",
];

pub(super) const ALL_ASSIGNEES: [&str; 4] = ["jake-tucker", "mchen", "sara-k", "alex-r"];

pub(super) struct ProtoState {
    pub(super) variant: Variant,
    pub(super) surface: HostSurface,
    pub(super) width_sim: WidthSim,
    pub(super) scenario: DegradedScenario,
    pub(super) theme_preset: ThemePreset,

    // Leader key state (`Ctrl+X` followed by `i`, `b`, `a`, etc.)
    pub(super) leader_pending: bool,

    // Session / Landing chrome state
    pub(super) active_session_id: String,
    pub(super) active_session_title: String,
    pub(super) composer_draft: String,
    pub(super) session_sidebar_open: bool,
    pub(super) session_aside_open: bool,

    // Issues mode layout state
    pub(super) focus: FocusPane,
    pub(super) issues_sidebar_open: bool,
    pub(super) issues_aside_open: bool,
    /// Variant B: false = full-width inbox table, true = drilled-in detail reader.
    pub(super) workbench_in_detail: bool,
    /// Variant B: optional wide split toggle (`W`) when terminal >= 120 cols.
    pub(super) workbench_wide_split: bool,
    /// Variant B: toggle slim metadata rail (`i`).
    pub(super) workbench_show_meta_rail: bool,
    /// Variant C: active right-pane tab.
    pub(super) variant_c_tab: VariantCTab,
    /// Variant A/C narrow mode: false = inbox list, true = detail reader.
    pub(super) narrow_in_detail: bool,

    // Search, filters, Saved Views, pagination
    pub(super) search_query: String,
    pub(super) search_focused: bool,
    pub(super) active_view: ActiveView,
    pub(super) state_filter: IssueStateFilter,
    pub(super) involvement_filter: InvolvementFilter,
    pub(super) label_filter: Option<String>,
    pub(super) assignee_filter: Option<String>,
    pub(super) origin_filter: OriginFilter,
    pub(super) sort_order: SortOrder,
    pub(super) hide_workspaces: Vec<String>,
    pub(super) loaded_extra_page: bool,

    // Reader view state
    pub(super) selected_issue_id: String,
    pub(super) detail_scroll: u16,
    pub(super) show_timeline: bool,

    // Data
    pub(super) workspaces: Vec<MockWorkspaceScope>,
    pub(super) saved_views: Vec<MockSavedView>,
    pub(super) templates: Vec<MockTemplate>,
    pub(super) sessions: Vec<MockSessionSummary>,
    pub(super) issues: Vec<MockIssue>,
    pub(super) extra_page_issues: Vec<MockIssue>,
    pub(super) next_issue_number: u32,

    // Active modal overlay & status toast
    pub(super) overlay: Option<Overlay>,
    pub(super) toast: Option<(String, u8)>,
    pub(super) hits: Vec<(Rect, ClickAction)>,
}

impl ProtoState {
    pub(super) fn new(variant: Variant, start_in_session: bool) -> Self {
        let issues = seed_issues();
        let selected_issue_id = issues[0].id.clone();
        Self {
            variant,
            surface: if start_in_session {
                HostSurface::Session
            } else {
                HostSurface::Issues
            },
            width_sim: WidthSim::Full,
            scenario: DegradedScenario::Normal,
            theme_preset: ThemePreset::Dark,
            leader_pending: false,
            active_session_id: "sess-1".to_owned(),
            active_session_title: "TUI GitHub Issues browser".to_owned(),
            composer_draft: String::new(),
            session_sidebar_open: true,
            session_aside_open: true,
            focus: FocusPane::Inbox,
            issues_sidebar_open: true,
            issues_aside_open: true,
            workbench_in_detail: false,
            workbench_wide_split: false,
            workbench_show_meta_rail: true,
            variant_c_tab: VariantCTab::Thread,
            narrow_in_detail: false,
            search_query: String::new(),
            search_focused: false,
            active_view: ActiveView::BuiltIn(BuiltInPreset::AllOpen),
            state_filter: IssueStateFilter::Open,
            involvement_filter: InvolvementFilter::Everyone,
            label_filter: None,
            assignee_filter: None,
            origin_filter: OriginFilter::Everywhere,
            sort_order: SortOrder::Updated,
            hide_workspaces: Vec::new(),
            loaded_extra_page: false,
            selected_issue_id,
            detail_scroll: 0,
            show_timeline: true,
            workspaces: seed_workspaces(),
            saved_views: seed_saved_views(),
            templates: seed_templates(),
            sessions: seed_sessions(),
            issues,
            extra_page_issues: seed_extra_page_issues(),
            next_issue_number: 1064,
            overlay: None,
            toast: None,
            hits: Vec::new(),
        }
    }

    pub(super) fn record_hit(&mut self, rect: Rect, action: ClickAction) {
        self.hits.push((rect, action));
    }

    pub(super) fn hit_at(&self, col: u16, row: u16) -> Option<ClickAction> {
        self.hits
            .iter()
            .rev()
            .find(|(rect, _)| {
                col >= rect.x
                    && col < rect.x.saturating_add(rect.width)
                    && row >= rect.y
                    && row < rect.y.saturating_add(rect.height)
            })
            .map(|(_, act)| act.clone())
    }

    pub(super) fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), 32));
    }

    pub(super) fn on_tick(&mut self) {
        if let Some((_, ttl)) = &mut self.toast {
            if *ttl <= 1 {
                self.toast = None;
            } else {
                *ttl -= 1;
            }
        }
    }

    pub(super) fn active_filter_count(&self) -> usize {
        let mut n = 0;
        if self.state_filter != IssueStateFilter::Open {
            n += 1;
        }
        if self.involvement_filter != InvolvementFilter::Everyone {
            n += 1;
        }
        if self.label_filter.is_some() {
            n += 1;
        }
        if self.assignee_filter.is_some() {
            n += 1;
        }
        if self.sort_order != SortOrder::Updated {
            n += 1;
        }
        n += self.hide_workspaces.len();
        n
    }

    pub(super) fn active_view_label(&self) -> String {
        match &self.active_view {
            ActiveView::BuiltIn(p) => p.label().to_owned(),
            ActiveView::Saved(id) => self
                .saved_views
                .iter()
                .find(|v| &v.id == id)
                .map(|v| v.name.clone())
                .unwrap_or_else(|| "Custom".to_owned()),
        }
    }

    pub(super) fn apply_built_in(&mut self, preset: BuiltInPreset) {
        self.active_view = ActiveView::BuiltIn(preset);
        self.state_filter = IssueStateFilter::Open;
        self.label_filter = None;
        self.assignee_filter = None;
        self.hide_workspaces.clear();
        self.involvement_filter = match preset {
            BuiltInPreset::AllOpen => InvolvementFilter::Everyone,
            BuiltInPreset::AssignedToMe => InvolvementFilter::Assigned,
            BuiltInPreset::CreatedByMe => InvolvementFilter::Authored,
        };
        self.ensure_valid_selection();
        self.set_toast(format!("View: {}", preset.label()));
    }

    pub(super) fn apply_saved_view(&mut self, id: &str) {
        if let Some(view) = self.saved_views.iter().find(|v| v.id == id).cloned() {
            self.active_view = ActiveView::Saved(view.id);
            self.state_filter = view.state;
            self.involvement_filter = view.involvement;
            self.label_filter = view.label_filter;
            self.assignee_filter = view.assignee_filter;
            self.origin_filter = view.origin;
            self.hide_workspaces = view.hide_workspaces;
            self.ensure_valid_selection();
            self.set_toast(format!("Saved view: {}", view.name));
        }
    }

    pub(super) fn cycle_view(&mut self, forward: bool) {
        let mut all_views: Vec<ActiveView> = BuiltInPreset::ALL
            .into_iter()
            .map(ActiveView::BuiltIn)
            .collect();
        for sv in &self.saved_views {
            all_views.push(ActiveView::Saved(sv.id.clone()));
        }
        let pos = all_views
            .iter()
            .position(|v| v == &self.active_view)
            .unwrap_or(0);
        let next = if forward {
            (pos + 1) % all_views.len()
        } else {
            (pos + all_views.len() - 1) % all_views.len()
        };
        match all_views[next].clone() {
            ActiveView::BuiltIn(p) => self.apply_built_in(p),
            ActiveView::Saved(id) => self.apply_saved_view(&id),
        }
    }

    pub(super) fn filtered_issues(&self) -> Vec<&MockIssue> {
        if self.scenario == DegradedScenario::NotConfigured {
            return Vec::new();
        }
        let q = self.search_query.trim().to_ascii_lowercase();
        let mut list: Vec<&MockIssue> = self
            .issues
            .iter()
            .filter(|issue| {
                // Unauth remote hides studio issues while keeping local readable
                if self.scenario == DegradedScenario::UnauthRemote && issue.origin == "studio" {
                    return false;
                }
                // Origin filter
                match self.origin_filter {
                    OriginFilter::Everywhere => {}
                    OriginFilter::Local if issue.origin != "This machine" => return false,
                    OriginFilter::Studio if issue.origin != "studio" => return false,
                    _ => {}
                }
                // State filter
                match self.state_filter {
                    IssueStateFilter::Open if issue.state_category == StateCategory::Closed => {
                        return false;
                    }
                    IssueStateFilter::Closed if issue.state_category != StateCategory::Closed => {
                        return false;
                    }
                    _ => {}
                }
                // Involvement filter
                match self.involvement_filter {
                    InvolvementFilter::Everyone => {}
                    InvolvementFilter::Assigned
                        if !issue.assignees.iter().any(|a| a == CURRENT_USER) =>
                    {
                        return false;
                    }
                    InvolvementFilter::Authored if issue.author != CURRENT_USER => return false,
                    InvolvementFilter::Mentioned if !issue.mentioned_me => return false,
                    _ => {}
                }
                // Label filter
                if let Some(lbl) = &self.label_filter
                    && !issue.labels.iter().any(|l| l == lbl)
                {
                    return false;
                }
                // Assignee filter
                if let Some(assignee) = &self.assignee_filter
                    && !issue.assignees.iter().any(|a| a == assignee)
                {
                    return false;
                }
                // Exclusion-based hide_workspaces
                if let Some(ws_id) = &issue.workspace_id
                    && self.hide_workspaces.iter().any(|h| h == ws_id)
                {
                    return false;
                }
                // Search query
                if !q.is_empty() {
                    let hay = format!(
                        "{} {} {} {} {}",
                        issue.display_key,
                        issue.scope,
                        issue.title,
                        issue.labels.join(" "),
                        issue.workspace_name
                    )
                    .to_ascii_lowercase();
                    if !hay.contains(&q) {
                        return false;
                    }
                }
                true
            })
            .collect();

        match self.sort_order {
            SortOrder::Updated => list.sort_by_key(|i| i.updated_order),
            SortOrder::Created => list.sort_by_key(|i| i.created_order),
        }
        list
    }

    pub(super) fn selected_issue(&self) -> Option<&MockIssue> {
        let visible = self.filtered_issues();
        visible
            .iter()
            .copied()
            .find(|i| i.id == self.selected_issue_id)
            .or_else(|| visible.first().copied())
    }

    pub(super) fn selected_issue_mut(&mut self) -> Option<&mut MockIssue> {
        let id = self.selected_issue()?.id.clone();
        self.issues.iter_mut().find(|i| i.id == id)
    }

    pub(super) fn ensure_valid_selection(&mut self) {
        let visible_ids: Vec<String> = self
            .filtered_issues()
            .into_iter()
            .map(|i| i.id.clone())
            .collect();
        if !visible_ids.iter().any(|id| id == &self.selected_issue_id) {
            if let Some(first) = visible_ids.first() {
                self.selected_issue_id = first.clone();
                self.detail_scroll = 0;
            }
        }
    }

    pub(super) fn move_selection(&mut self, delta: isize) {
        let visible: Vec<String> = self
            .filtered_issues()
            .into_iter()
            .map(|i| i.id.clone())
            .collect();
        if visible.is_empty() {
            return;
        }
        let cur = visible
            .iter()
            .position(|id| id == &self.selected_issue_id)
            .unwrap_or(0);
        let next = (cur as isize + delta).clamp(0, (visible.len() - 1) as isize) as usize;
        if visible[next] != self.selected_issue_id {
            self.selected_issue_id = visible[next].clone();
            self.detail_scroll = 0;
        }
    }

    pub(super) fn load_more(&mut self) {
        if self.loaded_extra_page {
            self.set_toast("All pages loaded");
            return;
        }
        self.loaded_extra_page = true;
        let extra = std::mem::take(&mut self.extra_page_issues);
        let count = extra.len();
        self.issues.extend(extra);
        self.set_toast(format!("Loaded {count} more issues"));
    }

    pub(super) fn open_create_issue(&mut self) {
        self.overlay = Some(Overlay::CreateIssue(CreateIssueState {
            step_picker: true,
            workspace_idx: 0,
            template_idx: 0,
            chosen_template: String::new(),
            title: String::new(),
            body: String::new(),
            labels: Vec::new(),
            assignees: vec![CURRENT_USER.to_owned()],
            auto_link_active_session: true,
            field_cursor: 0,
            external_notice: None,
        }));
    }

    pub(super) fn open_start_session(&mut self) {
        let Some(issue) = self.selected_issue().cloned() else {
            return;
        };
        let resolved_workspace = if issue.workspace_id.is_some() {
            Some(format!("{} ({})", issue.workspace_name, issue.origin))
        } else {
            None
        };
        self.overlay = Some(Overlay::StartSession(StartSessionState {
            issue_id: issue.id,
            issue_key: issue.display_key.clone(),
            issue_title: issue.title.clone(),
            resolved_workspace,
            workspace_picker_idx: 0,
            new_managed_worktree: true,
            prompt: String::new(),
            cursor: 0,
        }));
    }
}

fn seed_workspaces() -> Vec<MockWorkspaceScope> {
    vec![
        MockWorkspaceScope {
            id: "ws-shaman".to_owned(),
            name: "shaman".to_owned(),
            origin: "This machine".to_owned(),
            host: "github.com".to_owned(),
            scope: "jake-tucker/shaman".to_owned(),
            has_issues_enabled: true,
        },
        MockWorkspaceScope {
            id: "ws-billing".to_owned(),
            name: "billing-api".to_owned(),
            origin: "studio".to_owned(),
            host: "ghe.acme.internal".to_owned(),
            scope: "acme/billing-api".to_owned(),
            has_issues_enabled: true,
        },
        MockWorkspaceScope {
            id: "ws-ratatui-fork".to_owned(),
            name: "ratatui-fork".to_owned(),
            origin: "This machine".to_owned(),
            host: "github.com".to_owned(),
            scope: "jake-tucker/ratatui".to_owned(),
            has_issues_enabled: false,
        },
    ]
}

fn seed_saved_views() -> Vec<MockSavedView> {
    vec![
        MockSavedView {
            id: "sv-triage".to_owned(),
            name: "My triage".to_owned(),
            state: IssueStateFilter::Open,
            involvement: InvolvementFilter::Assigned,
            label_filter: None,
            assignee_filter: None,
            origin: OriginFilter::Everywhere,
            hide_workspaces: Vec::new(),
        },
        MockSavedView {
            id: "sv-studio".to_owned(),
            name: "Studio GHES".to_owned(),
            state: IssueStateFilter::Open,
            involvement: InvolvementFilter::Everyone,
            label_filter: None,
            assignee_filter: None,
            origin: OriginFilter::Studio,
            hide_workspaces: Vec::new(),
        },
    ]
}

fn seed_templates() -> Vec<MockTemplate> {
    vec![
        MockTemplate {
            name: "Bug report",
            description: "YAML form (.github/ISSUE_TEMPLATE/bug.yml) · flattened to Markdown",
            kind: TemplateKind::YamlForm,
            default_labels: &["bug", "tui"],
            body_draft: "### What happened?\n\n### Steps to reproduce\n1. \n2. \n\n### Environment\n- OS: macOS\n- Shaman build: dev",
            external_url: None,
        },
        MockTemplate {
            name: "Feature proposal",
            description: "Markdown template (.github/ISSUE_TEMPLATE/feature.md)",
            kind: TemplateKind::Markdown,
            default_labels: &["enhancement"],
            body_draft: "## Summary\n\n## Motivation\n\n## Proposed UX",
            external_url: None,
        },
        MockTemplate {
            name: "Security advisory",
            description: "config.yml contact_links · opens private GitHub advisory form",
            kind: TemplateKind::ExternalContactLink,
            default_labels: &[],
            body_draft: "",
            external_url: Some("https://github.com/jake-tucker/shaman/security/advisories/new"),
        },
        MockTemplate {
            name: "Blank issue",
            description: "Start from an empty draft",
            kind: TemplateKind::Blank,
            default_labels: &[],
            body_draft: "",
            external_url: None,
        },
    ]
}

fn seed_sessions() -> Vec<MockSessionSummary> {
    vec![
        MockSessionSummary {
            id: "sess-1".to_owned(),
            title: "TUI GitHub Issues browser".to_owned(),
            workspace: "shaman".to_owned(),
            origin: "This machine".to_owned(),
            standing: "Idle",
        },
        MockSessionSummary {
            id: "sess-2".to_owned(),
            title: "Issue tracker SQLite schema".to_owned(),
            workspace: "shaman".to_owned(),
            origin: "This machine".to_owned(),
            standing: "Settled",
        },
        MockSessionSummary {
            id: "sess-3".to_owned(),
            title: "Billing webhook retry timeout".to_owned(),
            workspace: "billing-api".to_owned(),
            origin: "studio".to_owned(),
            standing: "Monitoring",
        },
    ]
}

fn seed_issues() -> Vec<MockIssue> {
    vec![
        MockIssue {
            id: "iss-1048".to_owned(),
            display_key: "#1048".to_owned(),
            tracker_host: "github.com".to_owned(),
            scope: "jake-tucker/shaman".to_owned(),
            workspace_id: Some("ws-shaman".to_owned()),
            workspace_name: "shaman".to_owned(),
            origin: "This machine".to_owned(),
            writable: true,
            supports_planning_statuses: true,
            title: "Jira-ready issue tracker abstraction and GitHub Issues backend".to_owned(),
            state_name: "In progress".to_owned(),
            state_category: StateCategory::InProgress,
            author: "jake-tucker".to_owned(),
            assignees: vec!["jake-tucker".to_owned()],
            mentioned_me: true,
            labels: vec!["architecture".to_owned(), "issues".to_owned()],
            updated_label: "12m ago".to_owned(),
            created_order: 2,
            updated_order: 1,
            body: concat!(
                "Design the generic Issue Tracker domain model and SQLite schema so GitHub ships first ",
                "while Jira plugs in later without breaking the Pairing wire.\n\n",
                "## Key constraints\n",
                "- String `scope`, `key`, and `display_key` across all routes\n",
                "- Per-issue `states[]` mutated by name (`planningStatuses` on github.com, Open/Closed on GHES)\n",
                "- Move-invariant `session_issue_links` projected onto `SessionSummary`\n\n",
                "```rust\n",
                "pub struct IssueLinkSnapshot {\n",
                "    pub scope: String,\n",
                "    pub display_key: String,\n",
                "}\n",
                "```"
            )
            .to_owned(),
            media_links: vec![MockMediaLink {
                alt: "issue-tracker-erd.png".to_owned(),
                url: "https://github.com/user-attachments/assets/issue-tracker-erd.png".to_owned(),
                size_label: "418 KiB · OSC-8 link".to_owned(),
            }],
            reactions: vec![
                MockReaction {
                    emoji: "👍",
                    count: 3,
                    viewer_reacted: true,
                },
                MockReaction {
                    emoji: "🚀",
                    count: 2,
                    viewer_reacted: false,
                },
                MockReaction {
                    emoji: "👀",
                    count: 1,
                    viewer_reacted: false,
                },
            ],
            comments: vec![
                MockComment {
                    author: "mchen".to_owned(),
                    created_at: "2h ago".to_owned(),
                    body: "Confirmed GHES 3.13 returns GraphQL unknown-field on `planningStatuses` — 10m negative cache per host avoids repeated probes.".to_owned(),
                    media_link: Some(MockMediaLink {
                        alt: "ghes-graphql-trace.png".to_owned(),
                        url: "https://github.com/user-attachments/assets/ghes-graphql-trace.png".to_owned(),
                        size_label: "182 KiB · OSC-8 link".to_owned(),
                    }),
                    reactions: vec![MockReaction {
                        emoji: "👍",
                        count: 2,
                        viewer_reacted: false,
                    }],
                },
                MockComment {
                    author: "jake-tucker".to_owned(),
                    created_at: "14m ago".to_owned(),
                    body: "Great catch — keeping `states[]` normalized with `is_planning_status` so TUI & Desktop pickers adapt automatically.".to_owned(),
                    media_link: None,
                    reactions: vec![MockReaction {
                        emoji: "🚀",
                        count: 1,
                        viewer_reacted: true,
                    }],
                },
            ],
            older_comments: vec![
                MockComment {
                    author: "sara-k".to_owned(),
                    created_at: "2d ago".to_owned(),
                    body: "Should `Saved Views` store `hide_workspaces` as `(origin, workspace_id)` pairs so multi-Origin Everywhere views stay portable?".to_owned(),
                    media_link: None,
                    reactions: vec![],
                },
                MockComment {
                    author: "jake-tucker".to_owned(),
                    created_at: "1d ago".to_owned(),
                    body: "Yes! Persisting `(origin, workspace_id)` exclusions in `issue_saved_views` covers both local and paired Remote scopes.".to_owned(),
                    media_link: None,
                    reactions: vec![MockReaction {
                        emoji: "👍",
                        count: 1,
                        viewer_reacted: true,
                    }],
                },
            ],
            timeline: vec![
                MockTimelineEvent { kind: TimelineKind::Labeled, actor: "jake-tucker", summary: "added architecture, issues", age: "2d" },
                MockTimelineEvent { kind: TimelineKind::Assigned, actor: "jake-tucker", summary: "self-assigned", age: "2d" },
                MockTimelineEvent { kind: TimelineKind::Renamed, actor: "jake-tucker", summary: "refined title for Jira readiness", age: "1d" },
                MockTimelineEvent { kind: TimelineKind::Unlabeled, actor: "mchen", summary: "removed needs-triage", age: "1d" },
                MockTimelineEvent { kind: TimelineKind::Unassigned, actor: "sara-k", summary: "unassigned sara-k", age: "20h" },
                MockTimelineEvent { kind: TimelineKind::StateChanged, actor: "jake-tucker", summary: "moved Ready → In progress", age: "6h" },
                MockTimelineEvent { kind: TimelineKind::Referenced, actor: "jake-tucker", summary: "referenced in PR #1058", age: "3h" },
                MockTimelineEvent { kind: TimelineKind::Closed, actor: "mchen", summary: "closed briefly during split", age: "2h" },
                MockTimelineEvent { kind: TimelineKind::Reopened, actor: "mchen", summary: "reopened to track TUI contract", age: "2h" },
            ],
            linked_prs: vec![
                MockLinkedPr {
                    number: 1058,
                    title: "feat(issues): add IssueTracker trait & GitHub GraphQL backend",
                    state: PrState::Open,
                    closes_issue: true,
                    checks_summary: "✓ 6/6",
                },
                MockLinkedPr {
                    number: 1041,
                    title: "chore(wire): add IssueErrorKind ADR-0078 fallbacks",
                    state: PrState::Merged,
                    closes_issue: false,
                    checks_summary: "merged",
                },
            ],
            linked_sessions: vec![
                MockLinkedSession {
                    id: "sess-1".to_owned(),
                    title: "TUI GitHub Issues browser".to_owned(),
                    origin: "This machine".to_owned(),
                    standing: "Idle",
                    source: "manual",
                },
                MockLinkedSession {
                    id: "sess-2".to_owned(),
                    title: "Issue tracker SQLite schema".to_owned(),
                    origin: "This machine".to_owned(),
                    standing: "Settled",
                    source: "created",
                },
            ],
        },
        MockIssue {
            id: "iss-1055".to_owned(),
            display_key: "#1055".to_owned(),
            tracker_host: "github.com".to_owned(),
            scope: "jake-tucker/shaman".to_owned(),
            workspace_id: Some("ws-shaman".to_owned()),
            workspace_name: "shaman".to_owned(),
            origin: "This machine".to_owned(),
            writable: true,
            supports_planning_statuses: true,
            title: "Narrow terminal sidebar collapse clips status badge at 84 cols".to_owned(),
            state_name: "Ready".to_owned(),
            state_category: StateCategory::Open,
            author: "sara-k".to_owned(),
            assignees: vec!["jake-tucker".to_owned()],
            mentioned_me: false,
            labels: vec!["bug".to_owned(), "tui".to_owned()],
            updated_label: "47m ago".to_owned(),
            created_order: 1,
            updated_order: 2,
            body: "When resizing below 88 columns while the Aside is open, `SideColumn::lay_out` drops Aside cleanly, but the right-aligned badge overlaps the last glyph of the title.\n\nExpected: truncate title gracefully before reserving badge cells.".to_owned(),
            media_links: vec![MockMediaLink {
                alt: "sidebar-overlap-84cols.png".to_owned(),
                url: "https://github.com/user-attachments/assets/sidebar-overlap-84cols.png".to_owned(),
                size_label: "94 KiB · OSC-8 link".to_owned(),
            }],
            reactions: vec![MockReaction {
                emoji: "👀",
                count: 2,
                viewer_reacted: true,
            }],
            comments: vec![MockComment {
                author: "jake-tucker".to_owned(),
                created_at: "35m ago".to_owned(),
                body: "Reproduced at 84×28; fixing via `unicode_width` truncation helper.".to_owned(),
                media_link: None,
                reactions: vec![],
            }],
            older_comments: vec![],
            timeline: vec![MockTimelineEvent {
                kind: TimelineKind::Labeled,
                actor: "sara-k",
                summary: "added bug, tui",
                age: "1h",
            }],
            linked_prs: vec![MockLinkedPr {
                number: 1059,
                title: "fix(tui): reserve badge width before title truncation",
                state: PrState::Draft,
                closes_issue: true,
                checks_summary: "◐ 2/4",
            }],
            linked_sessions: vec![],
        },
        MockIssue {
            id: "iss-412".to_owned(),
            display_key: "#412".to_owned(),
            tracker_host: "ghe.acme.internal".to_owned(),
            scope: "acme/billing-api".to_owned(),
            workspace_id: Some("ws-billing".to_owned()),
            workspace_name: "billing-api".to_owned(),
            origin: "studio".to_owned(),
            writable: true,
            supports_planning_statuses: false,
            title: "Idempotency key race on concurrent invoice webhook retries".to_owned(),
            state_name: "Open".to_owned(),
            state_category: StateCategory::Open,
            author: "mchen".to_owned(),
            assignees: vec!["mchen".to_owned()],
            mentioned_me: true,
            labels: vec!["backend".to_owned(), "priority:high".to_owned()],
            updated_label: "2h ago".to_owned(),
            created_order: 3,
            updated_order: 3,
            body: "Hosted on self-hosted GHES (`ghe.acme.internal`) via paired Remote `studio`.\n\nTwo Stripe retries arriving within 15ms both pass the SELECT check before either commits the idempotency row. Switch to `INSERT ... ON CONFLICT DO NOTHING RETURNING`.".to_owned(),
            media_links: vec![],
            reactions: vec![MockReaction {
                emoji: "🔥",
                count: 1,
                viewer_reacted: false,
            }],
            comments: vec![MockComment {
                author: "mchen".to_owned(),
                created_at: "2h ago".to_owned(),
                body: "@jake-tucker can you verify this doesn't affect the replay worker on `studio`?".to_owned(),
                media_link: None,
                reactions: vec![],
            }],
            older_comments: vec![],
            timeline: vec![
                MockTimelineEvent { kind: TimelineKind::Assigned, actor: "mchen", summary: "assigned mchen", age: "3h" },
                MockTimelineEvent { kind: TimelineKind::Labeled, actor: "mchen", summary: "added backend, priority:high", age: "3h" },
            ],
            linked_prs: vec![MockLinkedPr {
                number: 418,
                title: "fix(billing): atomic idempotency insert",
                state: PrState::Open,
                closes_issue: true,
                checks_summary: "✕ 1 failed",
            }],
            linked_sessions: vec![MockLinkedSession {
                id: "sess-3".to_owned(),
                title: "Billing webhook retry timeout".to_owned(),
                origin: "studio".to_owned(),
                standing: "Monitoring",
                source: "agent",
            }],
        },
        MockIssue {
            id: "iss-1842".to_owned(),
            display_key: "#1842".to_owned(),
            tracker_host: "github.com".to_owned(),
            scope: "upstream/ratatui".to_owned(),
            workspace_id: None,
            workspace_name: "external".to_owned(),
            origin: "This machine".to_owned(),
            writable: false,
            supports_planning_statuses: false,
            title: "Preserve OSC-8 hyperlink boundaries across wide East Asian graphemes".to_owned(),
            state_name: "Open".to_owned(),
            state_category: StateCategory::Open,
            author: "alex-r".to_owned(),
            assignees: vec![],
            mentioned_me: false,
            labels: vec!["enhancement".to_owned()],
            updated_label: "1d ago".to_owned(),
            created_order: 4,
            updated_order: 4,
            body: "Outside local workspaces — opened via URL resolution or cross-repo reference.\n\nPer #1048 and #1052, outside-Workspace issues are readable using lent credentials, wear a quiet read-only badge, and omit all mutation controls (edit, state, labels, assignees, commenting).\n\nStarting a session from this issue prompts the Workspace picker because `upstream/ratatui` is not cloned locally.".to_owned(),
            media_links: vec![],
            reactions: vec![MockReaction {
                emoji: "👍",
                count: 14,
                viewer_reacted: false,
            }],
            comments: vec![MockComment {
                author: "alex-r".to_owned(),
                created_at: "1d ago".to_owned(),
                body: "Minimal repro attached in the upstream discussion.".to_owned(),
                media_link: None,
                reactions: vec![],
            }],
            older_comments: vec![],
            timeline: vec![],
            linked_prs: vec![],
            linked_sessions: vec![],
        },
        MockIssue {
            id: "iss-1039".to_owned(),
            display_key: "#1039".to_owned(),
            tracker_host: "github.com".to_owned(),
            scope: "jake-tucker/shaman".to_owned(),
            workspace_id: Some("ws-shaman".to_owned()),
            workspace_name: "shaman".to_owned(),
            origin: "This machine".to_owned(),
            writable: true,
            supports_planning_statuses: true,
            title: "Add shaman wsl command group for headless bootstrap".to_owned(),
            state_name: "Done".to_owned(),
            state_category: StateCategory::Closed,
            author: "jake-tucker".to_owned(),
            assignees: vec!["jake-tucker".to_owned()],
            mentioned_me: false,
            labels: vec!["backend".to_owned()],
            updated_label: "3d ago".to_owned(),
            created_order: 5,
            updated_order: 5,
            body: "Shipped `shaman wsl status|setup|remove` CLI surface and wired TUI `/wsl` flow.".to_owned(),
            media_links: vec![],
            reactions: vec![MockReaction {
                emoji: "🎉",
                count: 4,
                viewer_reacted: true,
            }],
            comments: vec![],
            older_comments: vec![],
            timeline: vec![MockTimelineEvent {
                kind: TimelineKind::Closed,
                actor: "jake-tucker",
                summary: "closed via PR #1040",
                age: "3d",
            }],
            linked_prs: vec![],
            linked_sessions: vec![],
        },
    ]
}

fn seed_extra_page_issues() -> Vec<MockIssue> {
    vec![
        MockIssue {
            id: "iss-398".to_owned(),
            display_key: "#398".to_owned(),
            tracker_host: "ghe.acme.internal".to_owned(),
            scope: "acme/billing-api".to_owned(),
            workspace_id: Some("ws-billing".to_owned()),
            workspace_name: "billing-api".to_owned(),
            origin: "studio".to_owned(),
            writable: true,
            supports_planning_statuses: false,
            title: "Expose OpenTelemetry spans for ledger settlement batch".to_owned(),
            state_name: "Open".to_owned(),
            state_category: StateCategory::Open,
            author: "sara-k".to_owned(),
            assignees: vec!["sara-k".to_owned()],
            mentioned_me: false,
            labels: vec!["backend".to_owned(), "enhancement".to_owned()],
            updated_label: "4d ago".to_owned(),
            created_order: 6,
            updated_order: 6,
            body: "Loaded from page 2 via `Load more` cursor pagination (per-scope cursor map)."
                .to_owned(),
            media_links: vec![],
            reactions: vec![],
            comments: vec![],
            older_comments: vec![],
            timeline: vec![],
            linked_prs: vec![],
            linked_sessions: vec![],
        },
        MockIssue {
            id: "iss-1031".to_owned(),
            display_key: "#1031".to_owned(),
            tracker_host: "github.com".to_owned(),
            scope: "jake-tucker/shaman".to_owned(),
            workspace_id: Some("ws-shaman".to_owned()),
            workspace_name: "shaman".to_owned(),
            origin: "This machine".to_owned(),
            writable: true,
            supports_planning_statuses: true,
            title: "Support custom writing style instructions in Errand prompts".to_owned(),
            state_name: "Open".to_owned(),
            state_category: StateCategory::Open,
            author: "jake-tucker".to_owned(),
            assignees: vec!["jake-tucker".to_owned()],
            mentioned_me: false,
            labels: vec!["enhancement".to_owned()],
            updated_label: "5d ago".to_owned(),
            created_order: 7,
            updated_order: 7,
            body: "Loaded from page 2 via `Load more` cursor pagination.".to_owned(),
            media_links: vec![],
            reactions: vec![],
            comments: vec![],
            older_comments: vec![],
            timeline: vec![],
            linked_prs: vec![],
            linked_sessions: vec![],
        },
    ]
}
