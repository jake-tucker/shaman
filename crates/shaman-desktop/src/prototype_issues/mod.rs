//! THROWAWAY UI PROTOTYPE for #1060 — Desktop GitHub Issues browser UX.
//!
//! Four structurally different layouts for browsing, filtering, reading, creating, and linking
//! GitHub Issues inside `shaman-desktop`, switchable via a floating bottom bar and bare `←`/`→`:
//! - **A (T3 split canvas)**: Sessions stay in Sidebar; Main hosts T3's grouped-by-tracker inbox
//!   with a tabbed right-hand slide-over detail drawer.
//! - **B (Workbench split)**: Metrics-style 3-pane split — Sessions in Sidebar, Views/Workspaces
//!   rail + inbox (or full-width reader) in Main, Live Issue Inspector + Session actions in Aside.
//! - **C (Sidebar mode switcher)**: Sidebar flips between `Sessions | Issues` so the Sidebar itself
//!   becomes the Issue Inbox, Main is the full-width Issue Reader, and Aside holds metadata/links.
//! - **D (Overlay sheet)**: Active Session stays live beneath; a `1080×740` master-detail Issues
//!   modal sheet floats over a scrim with one-click "Link to current session" & "Start new session".
//!
//! Compiled into debug/test builds only (`#[cfg(any(debug_assertions, test))]`). No Server calls,
//! no persistence — all mutations live in memory so every flow can be exercised live.

pub(crate) mod shared;
pub(crate) mod variants;

use std::collections::{HashMap, HashSet};

use rune::{El, Icon, Key as RuneKey, KeyEvent, TextEdit, Tx};
use rune_kit::{IconButton, IconButtonVariant, Kit};

use crate::composer::bare;
use crate::theme::Styles;
use crate::window::Window;

/// Element key for the Sidebar footer Issues toggle button (Variants A, B, D).
pub(crate) const ISSUES_BUTTON_KEY: &str = "sidebar-issues";

/// Issue circle-dot icon drawn in the Sidebar footer beside Settings & Metrics.
pub(crate) static ISSUES_ICON: Icon = Icon {
    name: "shaman-issues",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="5.75" fill="none" stroke="currentColor" stroke-width="1.3"/><circle cx="8" cy="8" r="1.6" fill="currentColor"/>"#,
};

/// Pull request merge-branch icon.
pub(crate) static PR_ICON: Icon = Icon {
    name: "shaman-pr",
    view: 16.0,
    body: r#"<circle cx="4.5" cy="3.75" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="4.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="11.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M4.5 5.25v5.5M8.5 3.75h1.5a1.5 1.5 0 0 1 1.5 1.5v5.5" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

/// External link icon.
pub(crate) static EXTERNAL_ICON: Icon = Icon {
    name: "shaman-external",
    view: 16.0,
    body: r#"<path d="M6.5 3.5H4a1.5 1.5 0 0 0-1.5 1.5v7A1.5 1.5 0 0 0 4 13.5h7a1.5 1.5 0 0 0 1.5-1.5V9.5M9.5 2.5h4v4M13.5 2.5l-6 6" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Refresh icon.
pub(crate) static REFRESH_ICON: Icon = Icon {
    name: "shaman-proto-refresh",
    view: 16.0,
    body: r#"<path d="M13 8a5 5 0 1 1-1.35-3.42M13 3.25v2.6h-2.6" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Link / chain icon for Session-to-Issue links.
pub(crate) static LINK_ICON: Icon = Icon {
    name: "shaman-link",
    view: 16.0,
    body: r#"<path d="M6.75 9.25l2.5-2.5M5.5 6.5L4.25 7.75a2.12 2.12 0 1 0 3 3L8.5 9.5M10.5 9.5l1.25-1.25a2.12 2.12 0 1 0-3-3L7.5 6.5" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

/// Tag / label icon.
pub(crate) static TAG_ICON: Icon = Icon {
    name: "shaman-tag",
    view: 16.0,
    body: r#"<path d="M2.5 8.2V3.5a1 1 0 0 1 1-1h4.7l5.3 5.3a1 1 0 0 1 0 1.4l-4.3 4.3a1 1 0 0 1-1.4 0L2.5 8.2Z" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linejoin="round"/><circle cx="5.75" cy="5.75" r="0.9" fill="currentColor"/>"#,
};

/// Spark / worktree / session start icon.
pub(crate) static PLAY_ICON: Icon = Icon {
    name: "shaman-start-session",
    view: 16.0,
    body: r#"<path d="M5 3.5l8 4.5-8 4.5V3.5Z" fill="currentColor"/>"#,
};

/// Edit pencil icon.
pub(crate) static EDIT_ICON: Icon = Icon {
    name: "shaman-edit",
    view: 16.0,
    body: r#"<path d="M11.2 2.8a1.4 1.4 0 0 1 2 2l-7.2 7.2-2.7.7.7-2.7 7.2-7.2Z" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linejoin="round"/>"#,
};

/// Image / screenshot icon.
pub(crate) static IMAGE_ICON: Icon = Icon {
    name: "shaman-image",
    view: 16.0,
    body: r#"<rect x="2.25" y="3" width="11.5" height="10" rx="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="5.75" cy="6.25" r="1" fill="currentColor"/><path d="M3 11.5l3.2-3 2.4 2.2 1.8-1.6L13 11.5" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round"/>"#,
};

/// Lock / read-only icon.
pub(crate) static LOCK_ICON: Icon = Icon {
    name: "shaman-lock",
    view: 16.0,
    body: r#"<rect x="3.5" y="7.25" width="9" height="6.25" rx="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M5.5 7.25V5.5a2.5 2.5 0 0 1 5 0v1.75" fill="none" stroke="currentColor" stroke-width="1.25"/>"#,
};

/// The four structurally different prototype variants.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum IssuesVariant {
    /// Variant A: T3-inspired grouped inbox in Main + tabbed right slide-over detail drawer.
    #[default]
    T3SplitCanvas,
    /// Variant B: Shaman Metrics-style 3-pane workbench (Sidebar=Sessions, Main=Views rail + inbox
    /// or full-width reader, Aside=Live Issue Inspector & Session actions).
    WorkbenchSplit,
    /// Variant C: Sidebar `Sessions | Issues` mode switcher (Sidebar becomes the Issue Inbox,
    /// Main is the full-width Issue Reader, Aside holds metadata & Session links).
    SidebarModeSwitcher,
    /// Variant D: Settings/DiffSheet-style floating `1080×740` master-detail modal sheet over the
    /// active Session.
    OverlaySheet,
}

impl IssuesVariant {
    pub(crate) const ALL: [Self; 4] = [
        Self::T3SplitCanvas,
        Self::WorkbenchSplit,
        Self::SidebarModeSwitcher,
        Self::OverlaySheet,
    ];

    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::T3SplitCanvas => "A",
            Self::WorkbenchSplit => "B",
            Self::SidebarModeSwitcher => "C",
            Self::OverlaySheet => "D",
        }
    }

    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::T3SplitCanvas => "T3 split canvas",
            Self::WorkbenchSplit => "Workbench split (Metrics-style)",
            Self::SidebarModeSwitcher => "Sidebar inbox + footer toggle",
            Self::OverlaySheet => "Overlay sheet",
        }
    }

    pub(crate) fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|&v| v == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    pub(crate) fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&v| v == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }
}

/// Simulated live/degraded states (per #1052 error-guidance rules).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum DegradedScenario {
    #[default]
    Normal,
    /// Non-blocking rate-limit strip with countdown while SWR cached list/detail stays readable.
    RateLimitedSwr,
    /// Paired Remote (`studio`) is unauthenticated on GitHub while local issues stay readable.
    UnauthRemote,
}

impl DegradedScenario {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::RateLimitedSwr => "Rate-limited (SWR)",
            Self::UnauthRemote => "Unauth remote",
        }
    }

    pub(crate) const fn next(self) -> Self {
        match self {
            Self::Normal => Self::RateLimitedSwr,
            Self::RateLimitedSwr => Self::UnauthRemote,
            Self::UnauthRemote => Self::Normal,
        }
    }
}

/// Filter presets and user-created Saved Views.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ActiveView {
    /// Non-persisted built-in preset (`shaman-client-model`).
    BuiltIn(BuiltInPreset),
    /// Server-persisted user `Saved View` (`issue_saved_views`).
    Saved(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BuiltInPreset {
    AssignedToMe,
    CreatedByMe,
    AllOpen,
}

impl BuiltInPreset {
    pub(crate) const ALL: [Self; 3] = [Self::AllOpen, Self::AssignedToMe, Self::CreatedByMe];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::AllOpen => "All open",
            Self::AssignedToMe => "Assigned to me",
            Self::CreatedByMe => "Created by me",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum IssueStateFilter {
    #[default]
    Open,
    Closed,
    All,
}

impl IssueStateFilter {
    pub(crate) const ALL: [Self; 3] = [Self::Open, Self::Closed, Self::All];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Closed => "Closed",
            Self::All => "All",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum InvolvementFilter {
    #[default]
    Everyone,
    Assigned,
    Authored,
    Mentioned,
}

impl InvolvementFilter {
    pub(crate) const ALL: [Self; 4] = [
        Self::Everyone,
        Self::Assigned,
        Self::Authored,
        Self::Mentioned,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Everyone => "Everyone",
            Self::Assigned => "Assigned to me",
            Self::Authored => "Created by me",
            Self::Mentioned => "Mentioning me",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SortOrder {
    #[default]
    Updated,
    Created,
}

impl SortOrder {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Updated => "Recently updated",
            Self::Created => "Newest",
        }
    }

    pub(crate) const fn toggle(self) -> Self {
        match self {
            Self::Updated => Self::Created,
            Self::Created => Self::Updated,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum OriginFilter {
    #[default]
    Everywhere,
    Local,
    Studio,
}

impl OriginFilter {
    pub(crate) const ALL: [Self; 3] = [Self::Everywhere, Self::Local, Self::Studio];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Everywhere => "Everywhere",
            Self::Local => "This machine",
            Self::Studio => "studio",
        }
    }
}

/// Jira-ready workflow state category (per #1048).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StateCategory {
    Open,
    InProgress,
    Closed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MockStateOption {
    pub(crate) name: String,
    pub(crate) category: StateCategory,
    /// True for best-effort `github.com` planning statuses (`Ready`, `In progress`, `In review`).
    pub(crate) is_planning_status: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct MockLabel {
    pub(crate) name: String,
    pub(crate) color_index: usize,
    pub(crate) description: String,
}

#[derive(Clone, Debug)]
pub(crate) struct MockReaction {
    pub(crate) emoji: &'static str,
    pub(crate) count: u32,
    pub(crate) viewer_reacted: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct MockComment {
    pub(crate) id: String,
    pub(crate) author: String,
    pub(crate) created_at: String,
    pub(crate) body: String,
    pub(crate) reactions: Vec<MockReaction>,
}

/// Normalized timeline event kinds (all 9 per #1048).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MockEventKind {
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

impl MockEventKind {
    pub(crate) const fn tag(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Reopened => "reopened",
            Self::Labeled => "labeled",
            Self::Unlabeled => "unlabeled",
            Self::Assigned => "assigned",
            Self::Unassigned => "unassigned",
            Self::Renamed => "renamed",
            Self::Referenced => "referenced",
            Self::StateChanged => "state",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct MockTimelineEvent {
    pub(crate) kind: MockEventKind,
    pub(crate) actor: String,
    pub(crate) summary: String,
    pub(crate) when: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MockPrState {
    Open,
    Merged,
    Draft,
}

#[derive(Clone, Debug)]
pub(crate) struct MockLinkedPr {
    pub(crate) number: u32,
    pub(crate) title: String,
    pub(crate) state: MockPrState,
    pub(crate) closes_issue: bool,
    pub(crate) checks_summary: String,
}

#[derive(Clone, Debug)]
pub(crate) struct MockLinkedSession {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) origin: String,
    pub(crate) standing: &'static str,
    pub(crate) source: &'static str,
}

#[derive(Clone, Debug)]
pub(crate) struct MockInlineMedia {
    pub(crate) filename: String,
    pub(crate) caption: String,
    pub(crate) host_note: String,
    pub(crate) size_label: String,
}

#[derive(Clone, Debug)]
pub(crate) struct MockIssue {
    pub(crate) id: String,
    pub(crate) display_key: String,
    pub(crate) tracker_host: String,
    pub(crate) scope: String,
    pub(crate) workspace_id: Option<String>,
    pub(crate) workspace_name: String,
    pub(crate) origin: String,
    pub(crate) writable: bool,
    pub(crate) supports_planning_statuses: bool,
    pub(crate) title: String,
    pub(crate) state_name: String,
    pub(crate) state_category: StateCategory,
    pub(crate) author: String,
    pub(crate) assignees: Vec<String>,
    pub(crate) mentioned_me: bool,
    pub(crate) labels: Vec<String>,
    pub(crate) updated_label: String,
    pub(crate) created_order: u32,
    pub(crate) updated_order: u32,
    pub(crate) body: String,
    pub(crate) inline_media: Option<MockInlineMedia>,
    pub(crate) reactions: Vec<MockReaction>,
    pub(crate) comments: Vec<MockComment>,
    pub(crate) older_comments: Vec<MockComment>,
    pub(crate) timeline: Vec<MockTimelineEvent>,
    pub(crate) linked_prs: Vec<MockLinkedPr>,
    pub(crate) linked_sessions: Vec<MockLinkedSession>,
}

#[derive(Clone, Debug)]
pub(crate) struct MockWorkspaceScope {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) origin: String,
    pub(crate) host: String,
    pub(crate) scope: String,
    pub(crate) has_issues_enabled: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct MockSavedView {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) state: IssueStateFilter,
    pub(crate) involvement: InvolvementFilter,
    pub(crate) label_filter: Option<String>,
    pub(crate) hide_workspaces: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TemplateKind {
    YamlForm,
    Markdown,
    ExternalContactLink,
    Blank,
}

#[derive(Clone, Debug)]
pub(crate) struct MockTemplate {
    pub(crate) id: &'static str,
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    pub(crate) kind: TemplateKind,
    pub(crate) default_labels: Vec<&'static str>,
    pub(crate) body_draft: &'static str,
    pub(crate) external_url: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub(crate) struct CreateIssueDraft {
    pub(crate) step_template_picker: bool,
    pub(crate) workspace_id: String,
    pub(crate) chosen_template_name: String,
    pub(crate) title: TextEdit,
    pub(crate) body: TextEdit,
    pub(crate) labels: Vec<String>,
    pub(crate) assignees: Vec<String>,
    pub(crate) link_to_active_session: bool,
    pub(crate) external_notice: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct StartSessionPreview {
    pub(crate) issue_id: String,
    pub(crate) workspace_name: String,
    pub(crate) origin: String,
    pub(crate) needs_workspace_picker: bool,
    pub(crate) new_managed_worktree: bool,
    pub(crate) prompt: TextEdit,
    pub(crate) launched_toast: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DetailPopover {
    State,
    Labels,
    Assignees,
    LinkSession,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SidebarMode {
    Sessions,
    Issues,
}

/// Throwaway in-memory state held on [`Window`] while prototyping #1060.
pub(crate) struct IssuesPrototype {
    pub(crate) active: bool,
    pub(crate) variant: IssuesVariant,
    pub(crate) show_switcher: bool,
    pub(crate) scenario: DegradedScenario,

    // Navigation / layout state shared across variants
    pub(crate) sidebar_mode: SidebarMode,
    /// In Variant B (Workbench split), whether Main is currently reading an issue full-width
    /// (`true`) or browsing the inbox table (`false`).
    pub(crate) workbench_reading_detail: bool,
    /// In Variant A (T3 split canvas), whether the right tabbed detail drawer is open.
    pub(crate) t3_drawer_open: bool,
    /// In Variant A, open issue tabs (matching T3's `RightPanelTabs`).
    pub(crate) t3_open_tabs: Vec<String>,
    /// In Variant D narrow mode (<760pt), whether the sheet is drilled into detail.
    pub(crate) sheet_mobile_detail: bool,

    // Filters, search & Saved Views
    pub(crate) search: TextEdit,
    pub(crate) active_view: ActiveView,
    pub(crate) state_filter: IssueStateFilter,
    pub(crate) involvement_filter: InvolvementFilter,
    pub(crate) sort_order: SortOrder,
    pub(crate) origin_filter: OriginFilter,
    pub(crate) label_filter: Option<String>,
    pub(crate) host_filter: Option<String>,
    pub(crate) hide_workspaces: HashSet<String>,
    pub(crate) filters_popover_open: bool,
    pub(crate) saved_views_popover_open: bool,
    pub(crate) creating_saved_view: bool,
    pub(crate) new_view_name: TextEdit,
    pub(crate) saved_views: Vec<MockSavedView>,

    // Data & pagination
    pub(crate) scopes: Vec<MockWorkspaceScope>,
    pub(crate) available_labels: Vec<MockLabel>,
    pub(crate) available_assignees: Vec<String>,
    pub(crate) available_sessions: Vec<MockLinkedSession>,
    pub(crate) templates: Vec<MockTemplate>,
    pub(crate) issues: Vec<MockIssue>,
    pub(crate) extra_page_issues: Vec<MockIssue>,
    pub(crate) loaded_more: bool,
    pub(crate) selected_issue_id: String,

    // Detail view interactions
    pub(crate) show_timeline: bool,
    pub(crate) open_popover: Option<DetailPopover>,
    pub(crate) editing: bool,
    pub(crate) edit_title: TextEdit,
    pub(crate) edit_body: TextEdit,
    pub(crate) comment_draft: TextEdit,
    pub(crate) zoomed_media: Option<(String, MockInlineMedia)>,
    pub(crate) zoom_scale_pct: u32,

    // Creation & Session handoff overlays
    pub(crate) create_draft: Option<CreateIssueDraft>,
    pub(crate) start_session: Option<StartSessionPreview>,
    /// Ephemeral inline status toast (e.g. "Linked #1048 to Fix rate-limit retry").
    pub(crate) status_toast: Option<String>,
    /// Monotonic counter for newly created mock issues/comments.
    pub(crate) next_seq: u32,
}

impl Default for IssuesPrototype {
    fn default() -> Self {
        Self {
            active: false,
            variant: IssuesVariant::default(),
            show_switcher: false,
            scenario: DegradedScenario::Normal,
            sidebar_mode: SidebarMode::Issues,
            workbench_reading_detail: false,
            t3_drawer_open: true,
            t3_open_tabs: Vec::new(),
            sheet_mobile_detail: false,
            search: TextEdit::new(""),
            active_view: ActiveView::BuiltIn(BuiltInPreset::AllOpen),
            state_filter: IssueStateFilter::Open,
            involvement_filter: InvolvementFilter::Everyone,
            sort_order: SortOrder::Updated,
            origin_filter: OriginFilter::Everywhere,
            label_filter: None,
            host_filter: None,
            hide_workspaces: HashSet::new(),
            filters_popover_open: false,
            saved_views_popover_open: false,
            creating_saved_view: false,
            new_view_name: TextEdit::new(""),
            saved_views: Vec::new(),
            scopes: Vec::new(),
            available_labels: Vec::new(),
            available_assignees: Vec::new(),
            available_sessions: Vec::new(),
            templates: Vec::new(),
            issues: Vec::new(),
            extra_page_issues: Vec::new(),
            loaded_more: false,
            selected_issue_id: String::new(),
            show_timeline: true,
            open_popover: None,
            editing: false,
            edit_title: TextEdit::new(""),
            edit_body: TextEdit::new(""),
            comment_draft: TextEdit::new(""),
            zoomed_media: None,
            zoom_scale_pct: 100,
            create_draft: None,
            start_session: None,
            status_toast: None,
            next_seq: 1100,
        }
    }
}

impl IssuesPrototype {
    /// Seeds rich, realistic multi-Origin / multi-Workspace GitHub Issues data.
    pub(crate) fn pose(&mut self, variant: IssuesVariant, show_switcher: bool) {
        *self = Self::default();
        self.active = true;
        self.variant = variant;
        self.show_switcher = show_switcher;
        self.sidebar_mode = SidebarMode::Issues;
        self.t3_drawer_open = true;

        self.scopes = vec![
            MockWorkspaceScope {
                id: "ws-shaman".into(),
                name: "shaman".into(),
                origin: "This machine".into(),
                host: "github.com".into(),
                scope: "jake-tucker/shaman".into(),
                has_issues_enabled: true,
            },
            MockWorkspaceScope {
                id: "ws-rune".into(),
                name: "rune-widgets".into(),
                origin: "This machine".into(),
                host: "github.com".into(),
                scope: "jake-tucker/rune-widgets".into(),
                has_issues_enabled: true,
            },
            MockWorkspaceScope {
                id: "ws-billing".into(),
                name: "billing-service".into(),
                origin: "This machine".into(),
                host: "ghe.acme.dev".into(),
                scope: "acme/billing-service".into(),
                has_issues_enabled: true,
            },
            MockWorkspaceScope {
                id: "ws-ios".into(),
                name: "shaman-ios".into(),
                origin: "studio".into(),
                host: "github.com".into(),
                scope: "jake-tucker/shaman-ios".into(),
                has_issues_enabled: true,
            },
            MockWorkspaceScope {
                id: "ws-fork".into(),
                name: "ratatui-fork".into(),
                origin: "This machine".into(),
                host: "github.com".into(),
                scope: "jake-tucker/ratatui".into(),
                has_issues_enabled: false,
            },
        ];

        self.available_labels = vec![
            MockLabel {
                name: "bug".into(),
                color_index: 0,
                description: "Something isn't working".into(),
            },
            MockLabel {
                name: "enhancement".into(),
                color_index: 1,
                description: "New feature or request".into(),
            },
            MockLabel {
                name: "priority:high".into(),
                color_index: 2,
                description: "Release blocker or urgent fix".into(),
            },
            MockLabel {
                name: "desktop".into(),
                color_index: 3,
                description: "Rune desktop app".into(),
            },
            MockLabel {
                name: "pairing-wire".into(),
                color_index: 4,
                description: "ADR-0078 additive Pairing protocol".into(),
            },
            MockLabel {
                name: "github".into(),
                color_index: 5,
                description: "Forge transport & Issues".into(),
            },
        ];

        self.available_assignees = vec![
            "jake-tucker".into(),
            "maya-chen".into(),
            "devon-patel".into(),
            "sam-rivera".into(),
        ];

        self.available_sessions = vec![
            MockLinkedSession {
                id: "sess-1".into(),
                title: "Wire GitHub ETag rate-limit cache".into(),
                origin: "This machine".into(),
                standing: "Working",
                source: "created",
            },
            MockLinkedSession {
                id: "sess-2".into(),
                title: "Refactor Settings Integrations sheet".into(),
                origin: "This machine".into(),
                standing: "Idle",
                source: "manual",
            },
            MockLinkedSession {
                id: "sess-3".into(),
                title: "Investigate studio iOS reconnect".into(),
                origin: "studio".into(),
                standing: "Idle",
                source: "agent",
            },
        ];

        self.saved_views = vec![
            MockSavedView {
                id: "view-triage".into(),
                name: "Shaman triage".into(),
                state: IssueStateFilter::Open,
                involvement: InvolvementFilter::Everyone,
                label_filter: None,
                hide_workspaces: vec!["ws-billing".into()],
            },
            MockSavedView {
                id: "view-blockers".into(),
                name: "Release blockers".into(),
                state: IssueStateFilter::Open,
                involvement: InvolvementFilter::Everyone,
                label_filter: Some("priority:high".into()),
                hide_workspaces: vec![],
            },
        ];

        self.templates = vec![
            MockTemplate {
                id: "tpl-bug",
                name: "Bug report",
                description: "YAML form flattened to Markdown — reproduction steps, logs, OS.",
                kind: TemplateKind::YamlForm,
                default_labels: vec!["bug"],
                body_draft: "### What happened?\n\nDescribe the unexpected behavior.\n\n### Steps to reproduce\n\n1. \n2. \n\n### Environment\n\n- OS: macOS 15\n- Channel: debug\n",
                external_url: None,
            },
            MockTemplate {
                id: "tpl-feature",
                name: "Feature request",
                description: "Markdown template — problem statement and proposed workflow.",
                kind: TemplateKind::Markdown,
                default_labels: vec!["enhancement"],
                body_draft: "## Problem\n\nWhat workflow is blocked or awkward today?\n\n## Proposed direction\n\n- \n",
                external_url: None,
            },
            MockTemplate {
                id: "tpl-security",
                name: "Security vulnerability",
                description: "External contact link from config.yml — opens private advisory form.",
                kind: TemplateKind::ExternalContactLink,
                default_labels: vec![],
                body_draft: "",
                external_url: Some("https://github.com/jake-tucker/shaman/security/advisories/new"),
            },
            MockTemplate {
                id: "tpl-blank",
                name: "Blank issue",
                description: "Start from an empty title and Markdown body.",
                kind: TemplateKind::Blank,
                default_labels: vec![],
                body_draft: "",
                external_url: None,
            },
        ];

        self.issues = vec![
            MockIssue {
                id: "iss-1048".into(),
                display_key: "#1048".into(),
                tracker_host: "github.com".into(),
                scope: "jake-tucker/shaman".into(),
                workspace_id: Some("ws-shaman".into()),
                workspace_name: "shaman".into(),
                origin: "This machine".into(),
                writable: true,
                supports_planning_statuses: true,
                title: "Preserve ETag 304 cache across batched GraphQL issue sweeps".into(),
                state_name: "In progress".into(),
                state_category: StateCategory::InProgress,
                author: "jake-tucker".into(),
                assignees: vec!["jake-tucker".into(), "maya-chen".into()],
                mentioned_me: true,
                labels: vec!["github".into(), "priority:high".into(), "pairing-wire".into()],
                updated_label: "12m ago".into(),
                created_order: 6,
                updated_order: 6,
                body: "### Context\n\nWhen the inbox polls across **4 Workspaces** in `Everywhere` mode, conditional `If-None-Match` headers must hold per-scope cursors without burning primary GraphQL quota.\n\n```rust\nlet reserve = (limit as f32 * 0.10).ceil() as u32;\nassert!(remaining >= reserve, \"keep 10% interactive reserve\");\n```\n\n- [x] Batch up to 50 same-host repos per GraphQL search chunk\n- [x] Return opaque `BTreeMap<String, String>` cursors per `(host, batch)`\n- [ ] Surface non-blocking rate-limit countdown while keeping SWR list visible\n".into(),
                inline_media: Some(MockInlineMedia {
                    filename: "rate-limit-trace.png".into(),
                    caption: "Private GitHub screenshot — GraphQL quota curve under 4-workspace sweep".into(),
                    host_note: "Proxied via /v1/forge/media · 64 MiB LRU".into(),
                    size_label: "148 KiB · PNG".into(),
                }),
                reactions: vec![
                    MockReaction { emoji: "👍", count: 4, viewer_reacted: true },
                    MockReaction { emoji: "🚀", count: 2, viewer_reacted: false },
                    MockReaction { emoji: "👀", count: 1, viewer_reacted: false },
                ],
                comments: vec![
                    MockComment {
                        id: "c-4".into(),
                        author: "maya-chen".into(),
                        created_at: "28m ago".into(),
                        body: "Confirmed that `304 Not Modified` responses from REST check-runs keep our remaining quota flat at `4,820 / 5,000`. Ready for the UI countdown banner pass.".into(),
                        reactions: vec![
                            MockReaction { emoji: "👍", count: 2, viewer_reacted: false },
                        ],
                    },
                    MockComment {
                        id: "c-5".into(),
                        author: "jake-tucker".into(),
                        created_at: "12m ago".into(),
                        body: "Great — let's make sure outside-Workspace links also lend the host token read-only without mutating the cached scope map.".into(),
                        reactions: vec![
                            MockReaction { emoji: "❤️", count: 1, viewer_reacted: true },
                        ],
                    },
                ],
                older_comments: vec![
                    MockComment {
                        id: "c-1".into(),
                        author: "devon-patel".into(),
                        created_at: "2d ago".into(),
                        body: "Initial trace showed 14 separate GraphQL queries when switching from `This machine` to `Everywhere`.".into(),
                        reactions: vec![],
                    },
                    MockComment {
                        id: "c-2".into(),
                        author: "jake-tucker".into(),
                        created_at: "1d ago".into(),
                        body: "Aliased batching collapsed that to 1 GraphQL call per 50-repo chunk — huge win.".into(),
                        reactions: vec![
                            MockReaction { emoji: "🚀", count: 3, viewer_reacted: true },
                        ],
                    },
                ],
                timeline: vec![
                    MockTimelineEvent {
                        kind: MockEventKind::Labeled,
                        actor: "jake-tucker".into(),
                        summary: "added labels github, priority:high".into(),
                        when: "2d ago".into(),
                    },
                    MockTimelineEvent {
                        kind: MockEventKind::Assigned,
                        actor: "jake-tucker".into(),
                        summary: "assigned jake-tucker and maya-chen".into(),
                        when: "2d ago".into(),
                    },
                    MockTimelineEvent {
                        kind: MockEventKind::Renamed,
                        actor: "jake-tucker".into(),
                        summary: "renamed from \"ETag cache for issue search\"".into(),
                        when: "1d ago".into(),
                    },
                    MockTimelineEvent {
                        kind: MockEventKind::StateChanged,
                        actor: "maya-chen".into(),
                        summary: "moved status Open → In progress".into(),
                        when: "6h ago".into(),
                    },
                    MockTimelineEvent {
                        kind: MockEventKind::Referenced,
                        actor: "maya-chen".into(),
                        summary: "referenced in PR #1074 (forge rate-limit batcher)".into(),
                        when: "35m ago".into(),
                    },
                ],
                linked_prs: vec![
                    MockLinkedPr {
                        number: 1074,
                        title: "feat(forge): aliased GraphQL batching + 10% reserve".into(),
                        state: MockPrState::Open,
                        closes_issue: true,
                        checks_summary: "7/7 checks passed".into(),
                    },
                    MockLinkedPr {
                        number: 1069,
                        title: "docs(adr): Pairing wire additive IssueErrorKind".into(),
                        state: MockPrState::Merged,
                        closes_issue: false,
                        checks_summary: "Merged yesterday".into(),
                    },
                ],
                linked_sessions: vec![MockLinkedSession {
                    id: "sess-1".into(),
                    title: "Wire GitHub ETag rate-limit cache".into(),
                    origin: "This machine".into(),
                    standing: "Working",
                    source: "created",
                }],
            },
            MockIssue {
                id: "iss-1054".into(),
                display_key: "#1054".into(),
                tracker_host: "github.com".into(),
                scope: "jake-tucker/shaman".into(),
                workspace_id: Some("ws-shaman".into()),
                workspace_name: "shaman".into(),
                origin: "This machine".into(),
                writable: true,
                supports_planning_statuses: true,
                title: "Desktop ImageZoom should reset pan offset when opening private GitHub media".into(),
                state_name: "Ready".into(),
                state_category: StateCategory::Open,
                author: "maya-chen".into(),
                assignees: vec!["jake-tucker".into()],
                mentioned_me: true,
                labels: vec!["bug".into(), "desktop".into()],
                updated_label: "47m ago".into(),
                created_order: 5,
                updated_order: 5,
                body: "Opening a second private GitHub screenshot in `ImageZoom` keeps the previous pan coordinates if the first image was zoomed past `150%`.\n\nExpected: every zoom lightbox open starts centered at `100%` fit.".into(),
                inline_media: None,
                reactions: vec![MockReaction { emoji: "👀", count: 2, viewer_reacted: false }],
                comments: vec![MockComment {
                    id: "c-20".into(),
                    author: "maya-chen".into(),
                    created_at: "47m ago".into(),
                    body: "Reproduces on both macOS Metal and Linux Vulkan debug builds.".into(),
                    reactions: vec![],
                }],
                older_comments: vec![],
                timeline: vec![
                    MockTimelineEvent {
                        kind: MockEventKind::Labeled,
                        actor: "maya-chen".into(),
                        summary: "added labels bug, desktop".into(),
                        when: "3h ago".into(),
                    },
                    MockTimelineEvent {
                        kind: MockEventKind::StateChanged,
                        actor: "jake-tucker".into(),
                        summary: "moved status Open → Ready".into(),
                        when: "1h ago".into(),
                    },
                ],
                linked_prs: vec![],
                linked_sessions: vec![],
            },
            MockIssue {
                id: "iss-218".into(),
                display_key: "#218".into(),
                tracker_host: "github.com".into(),
                scope: "jake-tucker/shaman-ios".into(),
                workspace_id: Some("ws-ios".into()),
                workspace_name: "shaman-ios".into(),
                origin: "studio".into(),
                writable: true,
                supports_planning_statuses: true,
                title: "Show linked issue pill on paired Session summary rows".into(),
                state_name: "In review".into(),
                state_category: StateCategory::InProgress,
                author: "jake-tucker".into(),
                assignees: vec!["sam-rivera".into()],
                mentioned_me: false,
                labels: vec!["enhancement".into(), "pairing-wire".into()],
                updated_label: "2h ago".into(),
                created_order: 4,
                updated_order: 4,
                body: "Project `SessionSummary.linked_issues` (`#[serde(default)]`) so paired thin clients display issue keys without blocking session listing.".into(),
                inline_media: None,
                reactions: vec![MockReaction { emoji: "👍", count: 3, viewer_reacted: false }],
                comments: vec![],
                older_comments: vec![],
                timeline: vec![
                    MockTimelineEvent {
                        kind: MockEventKind::Unlabeled,
                        actor: "sam-rivera".into(),
                        summary: "removed label needs-triage".into(),
                        when: "5h ago".into(),
                    },
                    MockTimelineEvent {
                        kind: MockEventKind::Unassigned,
                        actor: "jake-tucker".into(),
                        summary: "unassigned devon-patel".into(),
                        when: "4h ago".into(),
                    },
                ],
                linked_prs: vec![MockLinkedPr {
                    number: 94,
                    title: "feat(thin-client): decode additive linked_issues".into(),
                    state: MockPrState::Draft,
                    closes_issue: true,
                    checks_summary: "2 checks running".into(),
                }],
                linked_sessions: vec![MockLinkedSession {
                    id: "sess-3".into(),
                    title: "Investigate studio iOS reconnect".into(),
                    origin: "studio".into(),
                    standing: "Idle",
                    source: "agent",
                }],
            },
            MockIssue {
                id: "iss-89".into(),
                display_key: "#89".into(),
                tracker_host: "ghe.acme.dev".into(),
                scope: "acme/billing-service".into(),
                workspace_id: Some("ws-billing".into()),
                workspace_name: "billing-service".into(),
                origin: "This machine".into(),
                writable: true,
                supports_planning_statuses: false,
                title: "GHES 3.14 webhook retry jitter drifts past idempotency window".into(),
                state_name: "Open".into(),
                state_category: StateCategory::Open,
                author: "devon-patel".into(),
                assignees: vec!["jake-tucker".into()],
                mentioned_me: true,
                labels: vec!["bug".into(), "priority:high".into()],
                updated_label: "4h ago".into(),
                created_order: 3,
                updated_order: 3,
                body: "Self-hosted GitHub Enterprise (`ghe.acme.dev`) does not expose `planningStatuses` — the state picker falls back cleanly to standard `Open`, `Completed`, `Not planned`, and `Duplicate`.\n\nWebhook backoff currently uses unbounded exponential delay and misses the 15-minute idempotency window.".into(),
                inline_media: None,
                reactions: vec![],
                comments: vec![MockComment {
                    id: "c-30".into(),
                    author: "devon-patel".into(),
                    created_at: "4h ago".into(),
                    body: "Capping jitter at 90s fixes all failing invoice replay tests.".into(),
                    reactions: vec![],
                }],
                older_comments: vec![],
                timeline: vec![
                    MockTimelineEvent {
                        kind: MockEventKind::Closed,
                        actor: "devon-patel".into(),
                        summary: "closed as completed".into(),
                        when: "3d ago".into(),
                    },
                    MockTimelineEvent {
                        kind: MockEventKind::Reopened,
                        actor: "jake-tucker".into(),
                        summary: "reopened after regression on staging".into(),
                        when: "1d ago".into(),
                    },
                ],
                linked_prs: vec![],
                linked_sessions: vec![],
            },
            MockIssue {
                id: "iss-412".into(),
                display_key: "#412".into(),
                tracker_host: "github.com".into(),
                scope: "anomalyco/rune".into(),
                workspace_id: None,
                workspace_name: "outside local workspaces".into(),
                origin: "This machine".into(),
                writable: false,
                supports_planning_statuses: false,
                title: "Allow Markdown links to opt out of Tab focus order".into(),
                state_name: "Open".into(),
                state_category: StateCategory::Open,
                author: "jake-tucker".into(),
                assignees: vec![],
                mentioned_me: false,
                labels: vec!["enhancement".into()],
                updated_label: "1d ago".into(),
                created_order: 2,
                updated_order: 2,
                body: "Opened via direct GitHub URL (`anomalyco/rune#412`) using credential lending from `github.com`.\n\nBecause `anomalyco/rune` is not cloned as a local Workspace, Shaman presents this issue strictly **read-only**: Edit, State, Labels, Assignees, Reactions, and Commenting are disabled while reading and linking to a local Session remain available.".into(),
                inline_media: None,
                reactions: vec![MockReaction { emoji: "👍", count: 7, viewer_reacted: false }],
                comments: vec![MockComment {
                    id: "c-40".into(),
                    author: "rune-maintainer".into(),
                    created_at: "1d ago".into(),
                    body: "Tracked for the next accessibility milestone — `Markdown::tab_links(false)` looks clean.".into(),
                    reactions: vec![],
                }],
                older_comments: vec![],
                timeline: vec![MockTimelineEvent {
                    kind: MockEventKind::Referenced,
                    actor: "jake-tucker".into(),
                    summary: "referenced in jake-tucker/shaman#1046".into(),
                    when: "1d ago".into(),
                }],
                linked_prs: vec![],
                linked_sessions: vec![],
            },
            MockIssue {
                id: "iss-991".into(),
                display_key: "#991".into(),
                tracker_host: "github.com".into(),
                scope: "jake-tucker/rune-widgets".into(),
                workspace_id: Some("ws-rune".into()),
                workspace_name: "rune-widgets".into(),
                origin: "This machine".into(),
                writable: true,
                supports_planning_statuses: true,
                title: "Popover anchor flips upward when near window bottom edge".into(),
                state_name: "Completed".into(),
                state_category: StateCategory::Closed,
                author: "jake-tucker".into(),
                assignees: vec!["jake-tucker".into()],
                mentioned_me: false,
                labels: vec!["desktop".into()],
                updated_label: "3d ago".into(),
                created_order: 1,
                updated_order: 1,
                body: "Fixed popover collision clamping against viewport bottom bounds.".into(),
                inline_media: None,
                reactions: vec![MockReaction { emoji: "🚀", count: 1, viewer_reacted: true }],
                comments: vec![],
                older_comments: vec![],
                timeline: vec![MockTimelineEvent {
                    kind: MockEventKind::Closed,
                    actor: "jake-tucker".into(),
                    summary: "closed as completed".into(),
                    when: "3d ago".into(),
                }],
                linked_prs: vec![MockLinkedPr {
                    number: 55,
                    title: "fix(popover): flip upward near viewport edge".into(),
                    state: MockPrState::Merged,
                    closes_issue: true,
                    checks_summary: "Merged 3d ago".into(),
                }],
                linked_sessions: vec![],
            },
        ];

        self.extra_page_issues = vec![
            MockIssue {
                id: "iss-1031".into(),
                display_key: "#1031".into(),
                tracker_host: "github.com".into(),
                scope: "jake-tucker/shaman".into(),
                workspace_id: Some("ws-shaman".into()),
                workspace_name: "shaman".into(),
                origin: "This machine".into(),
                writable: true,
                supports_planning_statuses: true,
                title: "Add `gh < 2.81` upgrade hint in Integrations host detail".into(),
                state_name: "Open".into(),
                state_category: StateCategory::Open,
                author: "maya-chen".into(),
                assignees: vec![],
                mentioned_me: false,
                labels: vec!["github".into(), "desktop".into()],
                updated_label: "5d ago".into(),
                created_order: 0,
                updated_order: 0,
                body: "Surface a quiet inline note when the detected `gh` binary is older than `2.81.0`.".into(),
                inline_media: None,
                reactions: vec![],
                comments: vec![],
                older_comments: vec![],
                timeline: vec![],
                linked_prs: vec![],
                linked_sessions: vec![],
            },
            MockIssue {
                id: "iss-84".into(),
                display_key: "#84".into(),
                tracker_host: "ghe.acme.dev".into(),
                scope: "acme/billing-service".into(),
                workspace_id: Some("ws-billing".into()),
                workspace_name: "billing-service".into(),
                origin: "This machine".into(),
                writable: true,
                supports_planning_statuses: false,
                title: "Document SSH alias mapping for ghe.acme.dev bastion".into(),
                state_name: "Open".into(),
                state_category: StateCategory::Open,
                author: "devon-patel".into(),
                assignees: vec!["devon-patel".into()],
                mentioned_me: false,
                labels: vec!["github".into()],
                updated_label: "6d ago".into(),
                created_order: 0,
                updated_order: 0,
                body: "Map `git@ghe-bastion:acme/billing-service.git` to `ghe.acme.dev` via `sshAliases`.".into(),
                inline_media: None,
                reactions: vec![],
                comments: vec![],
                older_comments: vec![],
                timeline: vec![],
                linked_prs: vec![],
                linked_sessions: vec![],
            },
        ];

        self.selected_issue_id = "iss-1048".into();
        self.t3_open_tabs = vec!["iss-1048".into(), "iss-1054".into()];
    }

    pub(crate) fn is_canvas(&self) -> bool {
        self.active
            && (matches!(
                self.variant,
                IssuesVariant::T3SplitCanvas | IssuesVariant::WorkbenchSplit
            ) || (self.variant == IssuesVariant::SidebarModeSwitcher
                && self.sidebar_mode == SidebarMode::Issues))
    }

    pub(crate) fn is_sidebar_mode_switcher(&self) -> bool {
        self.active
            && self.variant == IssuesVariant::SidebarModeSwitcher
            && self.sidebar_mode == SidebarMode::Issues
    }

    pub(crate) fn is_workbench_aside(&self) -> bool {
        self.active
            && (self.variant == IssuesVariant::WorkbenchSplit
                || (self.variant == IssuesVariant::SidebarModeSwitcher
                    && self.sidebar_mode == SidebarMode::Issues))
    }

    pub(crate) fn is_overlay_sheet(&self) -> bool {
        self.active && self.variant == IssuesVariant::OverlaySheet
    }

    pub(crate) fn has_focused_text_input(&self) -> bool {
        self.search.focused
            || self.new_view_name.focused
            || self.edit_title.focused
            || self.edit_body.focused
            || self.comment_draft.focused
            || self
                .create_draft
                .as_ref()
                .is_some_and(|d| d.title.focused || d.body.focused)
            || self
                .start_session
                .as_ref()
                .is_some_and(|s| s.prompt.focused)
    }

    pub(crate) fn selected_issue(&self) -> Option<&MockIssue> {
        self.issues
            .iter()
            .find(|i| i.id == self.selected_issue_id)
            .or_else(|| self.issues.first())
    }

    pub(crate) fn selected_issue_mut(&mut self) -> Option<&mut MockIssue> {
        let id = self.selected_issue_id.clone();
        self.issues.iter_mut().find(|i| i.id == id)
    }

    pub(crate) fn select_issue(&mut self, id: String) {
        self.selected_issue_id = id.clone();
        self.editing = false;
        self.open_popover = None;
        self.status_toast = None;
        if self.variant == IssuesVariant::T3SplitCanvas {
            self.t3_drawer_open = true;
            if !self.t3_open_tabs.contains(&id) {
                self.t3_open_tabs.push(id);
            }
        }
        if self.variant == IssuesVariant::WorkbenchSplit {
            self.workbench_reading_detail = true;
        }
        if self.variant == IssuesVariant::OverlaySheet {
            self.sheet_mobile_detail = true;
        }
    }

    pub(crate) fn apply_builtin(&mut self, preset: BuiltInPreset) {
        self.active_view = ActiveView::BuiltIn(preset);
        self.state_filter = IssueStateFilter::Open;
        self.label_filter = None;
        self.hide_workspaces.clear();
        self.involvement_filter = match preset {
            BuiltInPreset::AllOpen => InvolvementFilter::Everyone,
            BuiltInPreset::AssignedToMe => InvolvementFilter::Assigned,
            BuiltInPreset::CreatedByMe => InvolvementFilter::Authored,
        };
        self.saved_views_popover_open = false;
    }

    pub(crate) fn apply_saved_view(&mut self, view_id: &str) {
        if let Some(view) = self.saved_views.iter().find(|v| v.id == view_id).cloned() {
            self.active_view = ActiveView::Saved(view.id);
            self.state_filter = view.state;
            self.involvement_filter = view.involvement;
            self.label_filter = view.label_filter;
            self.hide_workspaces = view.hide_workspaces.into_iter().collect();
            self.saved_views_popover_open = false;
        }
    }

    pub(crate) fn save_current_view(&mut self) {
        let name = self.new_view_name.text.trim().to_owned();
        if name.is_empty() {
            return;
        }
        self.next_seq += 1;
        let id = format!("view-{}", self.next_seq);
        let saved = MockSavedView {
            id: id.clone(),
            name: name.clone(),
            state: self.state_filter,
            involvement: self.involvement_filter,
            label_filter: self.label_filter.clone(),
            hide_workspaces: self.hide_workspaces.iter().cloned().collect(),
        };
        self.saved_views.push(saved);
        self.active_view = ActiveView::Saved(id);
        self.new_view_name = TextEdit::new("");
        self.creating_saved_view = false;
        self.status_toast = Some(format!("Saved view \"{name}\""));
    }

    pub(crate) fn delete_saved_view(&mut self, view_id: &str) {
        self.saved_views.retain(|v| v.id != view_id);
        if matches!(&self.active_view, ActiveView::Saved(id) if id == view_id) {
            self.active_view = ActiveView::BuiltIn(BuiltInPreset::AllOpen);
        }
    }

    pub(crate) fn toggle_hide_workspace(&mut self, ws_id: &str) {
        if !self.hide_workspaces.remove(ws_id) {
            self.hide_workspaces.insert(ws_id.to_owned());
        }
    }

    pub(crate) fn filtered_issues(&self) -> Vec<&MockIssue> {
        let q = self.search.text.trim().to_lowercase();
        let mut out: Vec<&MockIssue> = self
            .issues
            .iter()
            .filter(|issue| {
                // Unauth Remote hides studio issues so inline Remote guidance shows where they live.
                if self.scenario == DegradedScenario::UnauthRemote && issue.origin == "studio" {
                    return false;
                }
                match self.origin_filter {
                    OriginFilter::Everywhere => {}
                    OriginFilter::Local if issue.origin != "This machine" => return false,
                    OriginFilter::Studio if issue.origin != "studio" => return false,
                    _ => {}
                }
                if let Some(ws) = &issue.workspace_id
                    && self.hide_workspaces.contains(ws)
                {
                    return false;
                }
                if let Some(host) = &self.host_filter
                    && !issue.tracker_host.eq_ignore_ascii_case(host)
                {
                    return false;
                }
                match self.state_filter {
                    IssueStateFilter::Open if issue.state_category == StateCategory::Closed => {
                        return false;
                    }
                    IssueStateFilter::Closed if issue.state_category != StateCategory::Closed => {
                        return false;
                    }
                    _ => {}
                }
                match self.involvement_filter {
                    InvolvementFilter::Everyone => {}
                    InvolvementFilter::Assigned
                        if !issue.assignees.iter().any(|a| a == "jake-tucker") =>
                    {
                        return false;
                    }
                    InvolvementFilter::Authored if issue.author != "jake-tucker" => return false,
                    InvolvementFilter::Mentioned if !issue.mentioned_me => return false,
                    _ => {}
                }
                if let Some(lbl) = &self.label_filter
                    && !issue.labels.iter().any(|l| l == lbl)
                {
                    return false;
                }
                if !q.is_empty() {
                    let hit = issue.title.to_lowercase().contains(&q)
                        || issue.display_key.to_lowercase().contains(&q)
                        || issue.scope.to_lowercase().contains(&q)
                        || issue.body.to_lowercase().contains(&q)
                        || issue.labels.iter().any(|l| l.to_lowercase().contains(&q));
                    if !hit {
                        return false;
                    }
                }
                true
            })
            .collect();

        match self.sort_order {
            SortOrder::Updated => out.sort_by_key(|a| std::cmp::Reverse(a.updated_order)),
            SortOrder::Created => out.sort_by_key(|a| std::cmp::Reverse(a.created_order)),
        }
        out
    }

    pub(crate) fn state_options_for(issue: &MockIssue) -> Vec<MockStateOption> {
        let mut opts = Vec::new();
        if issue.supports_planning_statuses {
            opts.push(MockStateOption {
                name: "Ready".into(),
                category: StateCategory::Open,
                is_planning_status: true,
            });
            opts.push(MockStateOption {
                name: "In progress".into(),
                category: StateCategory::InProgress,
                is_planning_status: true,
            });
            opts.push(MockStateOption {
                name: "In review".into(),
                category: StateCategory::InProgress,
                is_planning_status: true,
            });
        }
        opts.push(MockStateOption {
            name: "Open".into(),
            category: StateCategory::Open,
            is_planning_status: false,
        });
        opts.push(MockStateOption {
            name: "Completed".into(),
            category: StateCategory::Closed,
            is_planning_status: false,
        });
        opts.push(MockStateOption {
            name: "Not planned".into(),
            category: StateCategory::Closed,
            is_planning_status: false,
        });
        opts.push(MockStateOption {
            name: "Duplicate".into(),
            category: StateCategory::Closed,
            is_planning_status: false,
        });
        opts
    }

    pub(crate) fn set_selected_state(&mut self, name: String, category: StateCategory) {
        if let Some(issue) = self.selected_issue_mut() {
            if !issue.writable {
                return;
            }
            let prev = issue.state_name.clone();
            issue.state_name = name.clone();
            issue.state_category = category;
            issue.timeline.push(MockTimelineEvent {
                kind: if category == StateCategory::Closed {
                    MockEventKind::Closed
                } else {
                    MockEventKind::StateChanged
                },
                actor: "jake-tucker".into(),
                summary: format!("moved status {prev} → {name}"),
                when: "just now".into(),
            });
        }
        self.open_popover = None;
    }

    pub(crate) fn toggle_selected_label(&mut self, label: String) {
        if let Some(issue) = self.selected_issue_mut() {
            if !issue.writable {
                return;
            }
            if let Some(pos) = issue.labels.iter().position(|l| l == &label) {
                issue.labels.remove(pos);
                issue.timeline.push(MockTimelineEvent {
                    kind: MockEventKind::Unlabeled,
                    actor: "jake-tucker".into(),
                    summary: format!("removed label {label}"),
                    when: "just now".into(),
                });
            } else {
                issue.labels.push(label.clone());
                issue.timeline.push(MockTimelineEvent {
                    kind: MockEventKind::Labeled,
                    actor: "jake-tucker".into(),
                    summary: format!("added label {label}"),
                    when: "just now".into(),
                });
            }
        }
    }

    pub(crate) fn toggle_selected_assignee(&mut self, user: String) {
        if let Some(issue) = self.selected_issue_mut() {
            if !issue.writable {
                return;
            }
            if let Some(pos) = issue.assignees.iter().position(|a| a == &user) {
                issue.assignees.remove(pos);
                issue.timeline.push(MockTimelineEvent {
                    kind: MockEventKind::Unassigned,
                    actor: "jake-tucker".into(),
                    summary: format!("unassigned {user}"),
                    when: "just now".into(),
                });
            } else {
                issue.assignees.push(user.clone());
                issue.timeline.push(MockTimelineEvent {
                    kind: MockEventKind::Assigned,
                    actor: "jake-tucker".into(),
                    summary: format!("assigned {user}"),
                    when: "just now".into(),
                });
            }
        }
    }

    pub(crate) fn toggle_issue_reaction(&mut self, emoji: &'static str) {
        if let Some(issue) = self.selected_issue_mut() {
            if !issue.writable {
                return;
            }
            if let Some(r) = issue.reactions.iter_mut().find(|r| r.emoji == emoji) {
                if r.viewer_reacted {
                    r.viewer_reacted = false;
                    r.count = r.count.saturating_sub(1);
                } else {
                    r.viewer_reacted = true;
                    r.count += 1;
                }
                issue.reactions.retain(|r| r.count > 0);
            } else {
                issue.reactions.push(MockReaction {
                    emoji,
                    count: 1,
                    viewer_reacted: true,
                });
            }
        }
    }

    pub(crate) fn toggle_comment_reaction(&mut self, comment_id: &str, emoji: &'static str) {
        if let Some(issue) = self.selected_issue_mut() {
            if !issue.writable {
                return;
            }
            if let Some(comment) = issue.comments.iter_mut().find(|c| c.id == comment_id) {
                if let Some(r) = comment.reactions.iter_mut().find(|r| r.emoji == emoji) {
                    if r.viewer_reacted {
                        r.viewer_reacted = false;
                        r.count = r.count.saturating_sub(1);
                    } else {
                        r.viewer_reacted = true;
                        r.count += 1;
                    }
                    comment.reactions.retain(|r| r.count > 0);
                } else {
                    comment.reactions.push(MockReaction {
                        emoji,
                        count: 1,
                        viewer_reacted: true,
                    });
                }
            }
        }
    }

    pub(crate) fn load_older_comments(&mut self) {
        if let Some(issue) = self.selected_issue_mut()
            && !issue.older_comments.is_empty()
        {
            let mut older = std::mem::take(&mut issue.older_comments);
            older.append(&mut issue.comments);
            issue.comments = older;
        }
    }

    pub(crate) fn submit_comment(&mut self) {
        let body = self.comment_draft.text.trim().to_owned();
        if body.is_empty() {
            return;
        }
        self.next_seq += 1;
        let id = format!("c-{}", self.next_seq);
        if let Some(issue) = self.selected_issue_mut()
            && issue.writable
        {
            issue.comments.push(MockComment {
                id,
                author: "jake-tucker".into(),
                created_at: "just now".into(),
                body,
                reactions: vec![],
            });
            self.comment_draft = TextEdit::new("");
            self.status_toast = Some("Comment posted".into());
        }
    }

    pub(crate) fn begin_edit(&mut self) {
        if let Some(issue) = self.selected_issue().cloned()
            && issue.writable
        {
            self.edit_title = TextEdit::new(&issue.title);
            self.edit_body = TextEdit::new(&issue.body);
            self.editing = true;
        }
    }

    pub(crate) fn save_edit(&mut self) {
        let title = self.edit_title.text.trim().to_owned();
        let body = self.edit_body.text.clone();
        if title.is_empty() {
            return;
        }
        if let Some(issue) = self.selected_issue_mut()
            && issue.writable
        {
            if issue.title != title {
                let old = issue.title.clone();
                issue.title = title;
                issue.timeline.push(MockTimelineEvent {
                    kind: MockEventKind::Renamed,
                    actor: "jake-tucker".into(),
                    summary: format!("renamed from \"{old}\""),
                    when: "just now".into(),
                });
            }
            issue.body = body;
            self.editing = false;
            self.status_toast = Some("Issue updated".into());
        }
    }

    pub(crate) fn toggle_link_session(&mut self, sess_id: &str) {
        let Some(candidate) = self
            .available_sessions
            .iter()
            .find(|s| s.id == sess_id)
            .cloned()
        else {
            return;
        };
        let mut toast = None;
        if let Some(issue) = self.selected_issue_mut() {
            if let Some(pos) = issue.linked_sessions.iter().position(|s| s.id == sess_id) {
                issue.linked_sessions.remove(pos);
                toast = Some(format!(
                    "Unlinked {} from {}",
                    issue.display_key, candidate.title
                ));
            } else {
                issue.linked_sessions.push(MockLinkedSession {
                    source: "manual",
                    ..candidate.clone()
                });
                toast = Some(format!(
                    "Linked {} to {}",
                    issue.display_key, candidate.title
                ));
            }
        }
        self.status_toast = toast;
    }

    pub(crate) fn open_create_issue(&mut self) {
        self.open_popover = None;
        self.create_draft = Some(CreateIssueDraft {
            step_template_picker: true,
            workspace_id: "ws-shaman".into(),
            chosen_template_name: "Blank issue".into(),
            title: TextEdit::new(""),
            body: TextEdit::new(""),
            labels: Vec::new(),
            assignees: vec!["jake-tucker".into()],
            link_to_active_session: true,
            external_notice: None,
        });
    }

    pub(crate) fn pick_template(&mut self, tpl_id: &str) {
        let Some(tpl) = self.templates.iter().find(|t| t.id == tpl_id).cloned() else {
            return;
        };
        if let Some(draft) = self.create_draft.as_mut() {
            if tpl.kind == TemplateKind::ExternalContactLink {
                draft.external_notice = Some(format!(
                    "External template — opens {} in your system browser.",
                    tpl.external_url.unwrap_or("https://github.com")
                ));
                return;
            }
            draft.external_notice = None;
            draft.chosen_template_name = tpl.name.to_owned();
            draft.body = TextEdit::new(tpl.body_draft);
            draft.labels = tpl.default_labels.iter().map(|s| (*s).to_owned()).collect();
            draft.step_template_picker = false;
        }
    }

    pub(crate) fn submit_create_issue(&mut self) {
        let Some(draft) = self.create_draft.clone() else {
            return;
        };
        let title = draft.title.text.trim().to_owned();
        if title.is_empty() {
            return;
        }
        let scope = self
            .scopes
            .iter()
            .find(|s| s.id == draft.workspace_id)
            .cloned()
            .unwrap_or_else(|| self.scopes[0].clone());
        self.next_seq += 1;
        let num = self.next_seq;
        let id = format!("iss-{num}");
        let linked_sessions = if draft.link_to_active_session {
            vec![MockLinkedSession {
                id: "sess-1".into(),
                title: "Wire GitHub ETag rate-limit cache".into(),
                origin: "This machine".into(),
                standing: "Working",
                source: "created",
            }]
        } else {
            vec![]
        };
        let created = MockIssue {
            id: id.clone(),
            display_key: format!("#{num}"),
            tracker_host: scope.host.clone(),
            scope: scope.scope.clone(),
            workspace_id: Some(scope.id.clone()),
            workspace_name: scope.name.clone(),
            origin: scope.origin.clone(),
            writable: true,
            supports_planning_statuses: scope.host == "github.com",
            title,
            state_name: "Open".into(),
            state_category: StateCategory::Open,
            author: "jake-tucker".into(),
            assignees: draft.assignees,
            mentioned_me: false,
            labels: draft.labels,
            updated_label: "just now".into(),
            created_order: num,
            updated_order: num,
            body: if draft.body.text.trim().is_empty() {
                "_No description provided._".into()
            } else {
                draft.body.text.clone()
            },
            inline_media: None,
            reactions: vec![],
            comments: vec![],
            older_comments: vec![],
            timeline: vec![MockTimelineEvent {
                kind: MockEventKind::StateChanged,
                actor: "jake-tucker".into(),
                summary: "created issue via Shaman".into(),
                when: "just now".into(),
            }],
            linked_prs: vec![],
            linked_sessions,
        };
        self.issues.insert(0, created);
        self.create_draft = None;
        self.select_issue(id);
        self.status_toast = Some(format!("Created #{num} in {}", scope.scope));
    }

    pub(crate) fn open_start_session(&mut self, issue_id: &str) {
        let Some(issue) = self.issues.iter().find(|i| i.id == issue_id).cloned() else {
            return;
        };
        self.open_popover = None;
        self.start_session = Some(StartSessionPreview {
            issue_id: issue.id,
            workspace_name: if issue.workspace_id.is_some() {
                issue.workspace_name
            } else {
                "shaman (pick a local workspace)".into()
            },
            origin: issue.origin,
            needs_workspace_picker: issue.workspace_id.is_none(),
            new_managed_worktree: true,
            prompt: TextEdit::new(""),
            launched_toast: None,
        });
    }

    pub(crate) fn load_more_issues(&mut self) {
        if self.loaded_more {
            return;
        }
        let extra = std::mem::take(&mut self.extra_page_issues);
        self.issues.extend(extra);
        self.loaded_more = true;
    }

    pub(crate) fn step_selection(&mut self, delta: isize) {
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
            .unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, (visible.len() - 1) as isize) as usize;
        self.selected_issue_id = visible[next].clone();
        if self.variant == IssuesVariant::T3SplitCanvas {
            self.t3_drawer_open = true;
            if !self.t3_open_tabs.contains(&self.selected_issue_id) {
                self.t3_open_tabs.push(self.selected_issue_id.clone());
            }
        }
    }

    pub(crate) fn label_color_index(&self, name: &str) -> usize {
        self.available_labels
            .iter()
            .find(|l| l.name == name)
            .map_or(3, |l| l.color_index)
    }

    pub(crate) fn grouped_tracker_counts(&self) -> HashMap<String, usize> {
        let mut counts = HashMap::new();
        for scope in &self.scopes {
            if !self.hide_workspaces.contains(&scope.id) {
                *counts.entry(scope.host.clone()).or_insert(0) += 1;
            }
        }
        counts
    }
}

/// Sidebar footer icon button shown beside Settings & Metrics.
pub(crate) fn sidebar_button(window: &Window, kit: &Kit) -> Option<El> {
    if !window.issues_proto.active {
        return None;
    }
    let in_issues = window.issues_proto.sidebar_mode == SidebarMode::Issues;
    Some(
        IconButton::new(&ISSUES_ICON)
            .variant(if in_issues {
                IconButtonVariant::Neutral
            } else {
                IconButtonVariant::GhostMuted
            })
            .label("Issues")
            .expanded(in_issues)
            .on_press(|w: &mut Window| {
                if w.issues_proto.variant == IssuesVariant::SidebarModeSwitcher {
                    w.issues_proto.sidebar_mode = match w.issues_proto.sidebar_mode {
                        SidebarMode::Issues => SidebarMode::Sessions,
                        SidebarMode::Sessions => SidebarMode::Issues,
                    };
                } else if w.issues_proto.variant == IssuesVariant::OverlaySheet {
                    w.issues_proto.active = !w.issues_proto.active;
                } else {
                    w.issues_proto.workbench_reading_detail = false;
                }
            })
            .build(kit)
            .key(ISSUES_BUTTON_KEY)
            .help(if in_issues {
                "Back to sessions"
            } else {
                "Issues"
            })
            .preserve_focus_on_press(true),
    )
}

/// Switches the active prototype variant and keeps Shaman's native Aside synced (closed in
/// Variant A where T3's tabbed drawer lives inside Main; open in B/C/D).
pub(crate) fn set_variant(window: &mut Window, variant: IssuesVariant) {
    window.issues_proto.variant = variant;
    window.issues_proto.sidebar_mode = SidebarMode::Issues;
    window.issues_proto.open_popover = None;
    window
        .panes
        .aside
        .set_open(!matches!(variant, IssuesVariant::T3SplitCanvas));
}

/// Handles keyboard shortcuts while the prototype is active (`←`/`→` cycle variants, `↑`/`↓` step
/// issues, `Esc` closes popovers/modals/zoom). Never hijacks keys while any text input is focused.
pub(crate) fn handle_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !window.issues_proto.active {
        return false;
    }
    if !bare(ev.mods) {
        return false;
    }
    if ev.key == RuneKey::Escape {
        if window.issues_proto.zoomed_media.is_some() {
            window.issues_proto.zoomed_media = None;
            return true;
        }
        if window.issues_proto.create_draft.is_some() {
            window.issues_proto.create_draft = None;
            return true;
        }
        if window.issues_proto.start_session.is_some() {
            window.issues_proto.start_session = None;
            return true;
        }
        if window.issues_proto.open_popover.is_some()
            || window.issues_proto.filters_popover_open
            || window.issues_proto.saved_views_popover_open
        {
            window.issues_proto.open_popover = None;
            window.issues_proto.filters_popover_open = false;
            window.issues_proto.saved_views_popover_open = false;
            return true;
        }
        if window.issues_proto.editing {
            window.issues_proto.editing = false;
            return true;
        }
        return false;
    }

    // Never steal arrow keys when any text editor holds focus.
    if window.issues_proto.has_focused_text_input()
        || window.sidebar.search.focused
        || window.composer.focused
    {
        return false;
    }

    match ev.key {
        RuneKey::Left => {
            if !tx.key_repeat() {
                let next = window.issues_proto.variant.prev();
                set_variant(window, next);
            }
            true
        }
        RuneKey::Right => {
            if !tx.key_repeat() {
                let next = window.issues_proto.variant.next();
                set_variant(window, next);
            }
            true
        }
        RuneKey::Up => {
            window.issues_proto.step_selection(-1);
            true
        }
        RuneKey::Down => {
            window.issues_proto.step_selection(1);
            true
        }
        _ => false,
    }
}

/// Dispatches the Main pane for Variants A, B, and C.
pub(crate) fn view_main(window: &Window, styles: &Styles) -> El {
    match window.issues_proto.variant {
        IssuesVariant::T3SplitCanvas => variants::view_t3_split_canvas(window, styles),
        IssuesVariant::WorkbenchSplit => variants::view_workbench_main(window, styles),
        IssuesVariant::SidebarModeSwitcher => variants::view_sidebar_mode_main(window, styles),
        IssuesVariant::OverlaySheet => {
            unreachable!("OverlaySheet keeps the active Session in main")
        }
    }
}

/// Dispatches the Sidebar pane for Variant C (`Sessions | Issues` mode switcher).
pub(crate) fn view_sidebar(window: &Window, styles: &Styles, layer: &mut Vec<El>) -> El {
    variants::view_sidebar_mode_sidebar(window, styles, layer)
}

/// Dispatches the right Aside pane for Variants B and C.
pub(crate) fn view_aside(window: &Window, styles: &Styles) -> El {
    variants::view_inspector_aside(window, styles)
}

/// Pushes Variant D's modal sheet, shared modals (`+ New issue`, `Start a session`, `ImageZoom`),
/// and the floating bottom variant-switcher bar into `layer`.
pub(crate) fn view_overlay(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    if !window.issues_proto.active {
        return;
    }
    if window.issues_proto.is_overlay_sheet() {
        variants::view_overlay_sheet(window, styles, layer);
    }
    shared::view_create_modal(window, styles, layer);
    shared::view_start_session_modal(window, styles, layer);
    shared::view_image_zoom(window, styles, layer);
    if window.issues_proto.show_switcher {
        shared::view_floating_switcher(window, &styles.kit, layer);
    }
}
