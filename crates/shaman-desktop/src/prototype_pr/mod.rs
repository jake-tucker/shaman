//! THROWAWAY UI PROTOTYPE for #1061 — Desktop Session PR workflows, status badges, Aside links,
//! and PR watch UX.
//!
//! Four structurally different layouts for in-Session PR status, linked PRs/Issues, server-side
//! PR watches, stacked git actions, and PR checkout, rendered directly against Shaman's real
//! Session frame (Sidebar, Band, Transcript/Composer, Aside, Worktree Selector) and switchable
//! via a floating bottom bar and bare `←`/`→`:
//! - **A (T3 Thread Details)**: T3-inspired stacked Git actions split control at the top of the
//!   Aside, flat Pull requests rows with inline watch eye-toggles, flat Issues rows, then real
//!   Subagents, Changes, and Context.
//! - **B (Aside Links + Changes Header)**: Shaman-native cadence — real Context, unified `Links`
//!   section (PRs + Issues + inline `Watching · checks | merged` toggle + `+ Link`), real
//!   Subagents, and real Changes with a `Commit & PR ▾` split trigger right in the Changes header.
//! - **C (Band Action Bar & Popovers)**: Keeps the Aside completely untouched (Context, Subagents,
//!   Changes only) and places a compact `#142 ● 👁 checks ▾` Links/Watch popover + `Commit & PR ▾`
//!   split button right in the Band so closing the Aside loses zero visibility.
//! - **D (Composer Git Dock + Split Aside)**: Docks an interactive Git & PR action strip directly
//!   above the Composer (expanding into an inline stacked-action & hook-output tray with no modal
//!   blocking the Transcript), while the Aside splits `Pull requests` and `Issues` into separate
//!   titled sections.
//!
//! Compiled into debug/test builds only (`#[cfg(any(debug_assertions, test))]`). No Server calls,
//! no persistence — all mutations live in memory so every flow can be exercised live.

#![allow(dead_code)]

pub(crate) mod shared;
pub(crate) mod variants;

use std::collections::HashMap;

use rune::{El, Icon, Key as RuneKey, KeyEvent, TextEdit, Tx};
use rune_kit::Kit;
use shaman_protocol::{SessionId, SidebarRowDensity};

use crate::composer::bare;
use crate::theme::Styles;
use crate::window::Window;

// ---------------------------------------------------------------------------
// Crisp 16×16 stroke icons matching Rune's shell icon style
// ---------------------------------------------------------------------------

pub(crate) static PR_ICON: Icon = Icon {
    name: "shaman-proto-pr",
    view: 16.0,
    body: r#"<circle cx="4.5" cy="3.75" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="4.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="11.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M4.5 5.25v5.5M8.5 3.75h1.5a1.5 1.5 0 0 1 1.5 1.5v5.5" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

pub(crate) static PR_MERGED_ICON: Icon = Icon {
    name: "shaman-proto-pr-merged",
    view: 16.0,
    body: r#"<circle cx="4.5" cy="3.75" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="4.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="11.5" cy="10.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M4.5 5.25v5.5M4.5 5.5c0 2.75 2 4.75 5.5 4.75" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

pub(crate) static PR_DRAFT_ICON: Icon = Icon {
    name: "shaman-proto-pr-draft",
    view: 16.0,
    body: r#"<circle cx="4.5" cy="3.75" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="4.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="11.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M4.5 5.25v5.5M11.5 5.5v1M11.5 8.2v1" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

pub(crate) static ISSUE_ICON: Icon = Icon {
    name: "shaman-proto-issue",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="5.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="8" cy="8" r="1.5" fill="currentColor"/>"#,
};

pub(crate) static EYE_ICON: Icon = Icon {
    name: "shaman-proto-eye",
    view: 16.0,
    body: r#"<path d="M1.75 8s2.25-4 6.25-4 6.25 4 6.25 4-2.25 4-6.25 4-6.25-4-6.25-4Z" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linejoin="round"/><circle cx="8" cy="8" r="1.75" fill="none" stroke="currentColor" stroke-width="1.25"/>"#,
};

pub(crate) static EYE_OFF_ICON: Icon = Icon {
    name: "shaman-proto-eye-off",
    view: 16.0,
    body: r#"<path d="M2.5 2.5l11 11M6.4 4.25A6.7 6.7 0 0 1 8 4c4 0 6.25 4 6.25 4a10.6 10.6 0 0 1-2.1 2.55M9.6 11.75A6.7 6.7 0 0 1 8 12c-4 0-6.25-4-6.25-4a10.6 10.6 0 0 1 2.15-2.6" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub(crate) static COMMIT_ICON: Icon = Icon {
    name: "shaman-proto-commit",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="2.25" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M1.75 8h4M10.25 8h4" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

pub(crate) static PUSH_ICON: Icon = Icon {
    name: "shaman-proto-push",
    view: 16.0,
    body: r#"<path d="M8 12.25V3.75M4.75 6.75L8 3.5l3.25 3.25M3 13.25h10" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub(crate) static BRANCH_ICON: Icon = Icon {
    name: "shaman-proto-branch",
    view: 16.0,
    body: r#"<circle cx="4.5" cy="3.75" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="4.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="11.5" cy="5.75" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M4.5 5.25v5.5M11.5 7.25c0 2.5-2.5 3.5-7 3.5" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

pub(crate) static LINK_ICON: Icon = Icon {
    name: "shaman-proto-link",
    view: 16.0,
    body: r#"<path d="M6.75 9.25l2.5-2.5M5.5 6.5L4.25 7.75a2.12 2.12 0 1 0 3 3L8.5 9.5M10.5 9.5l1.25-1.25a2.12 2.12 0 1 0-3-3L7.5 6.5" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

pub(crate) static EXTERNAL_ICON: Icon = Icon {
    name: "shaman-proto-external",
    view: 16.0,
    body: r#"<path d="M6.5 3.5H4a1.5 1.5 0 0 0-1.5 1.5v7A1.5 1.5 0 0 0 4 13.5h7a1.5 1.5 0 0 0 1.5-1.5V9.5M9.5 2.5h4v4M13.5 2.5l-6 6" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub(crate) static CHEVRON_DOWN_ICON: Icon = Icon {
    name: "shaman-proto-chevron-down",
    view: 16.0,
    body: r#"<path d="M4.5 6.25L8 9.75l3.5-3.5" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub(crate) static SPARKLE_ICON: Icon = Icon {
    name: "shaman-proto-sparkle",
    view: 16.0,
    body: r#"<path d="M8 2l1.4 4.1L13.5 7.5 9.4 8.9 8 13l-1.4-4.1L2.5 7.5l4.1-1.4L8 2Z" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round"/>"#,
};

pub(crate) static FORK_ICON: Icon = Icon {
    name: "shaman-proto-fork",
    view: 16.0,
    body: r#"<circle cx="4.5" cy="3.75" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="11.5" cy="3.75" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="8" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M4.5 5.25v1.5A1.75 1.75 0 0 0 6.25 8.5h3.5a1.75 1.75 0 0 0 1.75-1.75v-1.5M8 8.5v2.25" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

pub(crate) static CHECK_ICON: Icon = Icon {
    name: "shaman-proto-check",
    view: 16.0,
    body: r#"<path d="M3.5 8.5l3 3 6-6.5" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub(crate) static CLOSE_CIRCLE_ICON: Icon = Icon {
    name: "shaman-proto-close-circle",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="5.5" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M6 6l4 4M10 6l-4 4" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

pub(crate) static ALERT_ICON: Icon = Icon {
    name: "shaman-proto-alert",
    view: 16.0,
    body: r#"<path d="M8 2.5L14 13H2L8 2.5Z" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linejoin="round"/><path d="M8 6.5v3" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/><circle cx="8" cy="11.1" r="0.65" fill="currentColor"/>"#,
};

// ---------------------------------------------------------------------------
// Prototype variants
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum PrVariant {
    /// Variant A: T3 Thread Details style — Git actions split control at top of Aside, flat
    /// Pull requests rows with inline watch eye-toggle, flat Issues rows, then real Subagents,
    /// Changes, and Context.
    T3ThreadDetails,
    /// Variant B: Shaman-native Aside `Links` + `Changes` header trigger — Context, unified
    /// `Links` section (PRs + Issues + inline watch bar), Subagents, Changes with `Commit & PR ▾`
    /// in header, quiet Band chip + Aside-shut fallback.
    #[default]
    AsideLinksAndChangesHeader,
    /// Variant C: Band-first action bar & popovers — Aside stays 100% untouched (Context,
    /// Subagents, Changes only); Band hosts `#142 ● 👁 checks ▾` Links/Watch popover +
    /// `Commit, push & PR | ▾` split button.
    BandActionBarAndPopovers,
    /// Variant D: Composer Git dock + split Aside — expandable Git & PR action strip docked above
    /// the Composer (inline stacked-action & hook-output tray, zero modal), while Aside separates
    /// `Pull requests` and `Issues` into distinct titled sections.
    ComposerDockAndSplitAside,
}

impl PrVariant {
    pub(crate) const ALL: [Self; 4] = [
        Self::T3ThreadDetails,
        Self::AsideLinksAndChangesHeader,
        Self::BandActionBarAndPopovers,
        Self::ComposerDockAndSplitAside,
    ];

    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::T3ThreadDetails => "A",
            Self::AsideLinksAndChangesHeader => "B",
            Self::BandActionBarAndPopovers => "C",
            Self::ComposerDockAndSplitAside => "D",
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::T3ThreadDetails => "T3 Thread Details",
            Self::AsideLinksAndChangesHeader => "Aside Links + Changes Header",
            Self::BandActionBarAndPopovers => "Band Action Bar & Popovers",
            Self::ComposerDockAndSplitAside => "Composer Dock + Split Aside",
        }
    }

    pub(crate) fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|v| *v == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub(crate) fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|v| *v == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

// ---------------------------------------------------------------------------
// Domain models (in-memory throwaway fixtures matching #1049 & #1050)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PrState {
    Open,
    Draft,
    Merged,
    Closed,
}

impl PrState {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Draft => "Draft",
            Self::Merged => "Merged",
            Self::Closed => "Closed",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PrChecksState {
    Passing,
    Pending,
    Failing,
    None,
}

impl PrChecksState {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Passing => "Checks passing",
            Self::Pending => "Checks running",
            Self::Failing => "Checks failing",
            Self::None => "No checks",
        }
    }

    pub(crate) const fn short(self) -> &'static str {
        match self {
            Self::Passing => "6/6 passed",
            Self::Pending => "4/6 running",
            Self::Failing => "1 failed",
            Self::None => "No checks",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PrReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
    None,
}

impl PrReviewDecision {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Approved => "Approved",
            Self::ChangesRequested => "Changes requested",
            Self::ReviewRequired => "Review required",
            Self::None => "No review yet",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PrMergeability {
    Mergeable,
    Conflicting,
    BehindBase,
    Unknown,
}

impl PrMergeability {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Mergeable => "Clean",
            Self::Conflicting => "Conflicts",
            Self::BehindBase => "Behind main",
            Self::Unknown => "Checking",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PrWatchUntil {
    Checks,
    Merged,
}

impl PrWatchUntil {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Checks => "checks",
            Self::Merged => "merged",
        }
    }

    pub(crate) const fn toggle(self) -> Self {
        match self {
            Self::Checks => Self::Merged,
            Self::Merged => Self::Checks,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PrWatch {
    pub(crate) until: PrWatchUntil,
    /// True when the watch currently holds `Monitoring` standing (`checks_pending` or `until == Merged`).
    pub(crate) holding: bool,
    pub(crate) checks_pending: Option<bool>,
    pub(crate) holding_age: &'static str,
    pub(crate) last_checked: &'static str,
}

impl PrWatch {
    pub(crate) fn status_sentence(&self) -> String {
        if self.holding {
            format!(
                "Holding monitoring · until {} ({})",
                self.until.label(),
                self.holding_age
            )
        } else {
            format!(
                "Quiet background watch · until {} · last check {}",
                self.until.label(),
                self.last_checked
            )
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct LinkedPr {
    pub(crate) number: u32,
    pub(crate) repo: &'static str,
    pub(crate) title: &'static str,
    pub(crate) state: PrState,
    pub(crate) head_branch: &'static str,
    pub(crate) base_branch: &'static str,
    pub(crate) author: &'static str,
    pub(crate) checks: PrChecksState,
    pub(crate) review: PrReviewDecision,
    pub(crate) mergeability: PrMergeability,
    pub(crate) additions: u32,
    pub(crate) deletions: u32,
    pub(crate) changed_files: u32,
    pub(crate) source: &'static str,
    pub(crate) watch: Option<PrWatch>,
    pub(crate) expanded_checks: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct LinkedIssue {
    pub(crate) display_key: &'static str,
    pub(crate) repo: &'static str,
    pub(crate) title: &'static str,
    pub(crate) state_label: &'static str,
    pub(crate) is_open: bool,
    pub(crate) source: &'static str,
}

/// Compact per-Session Sidebar badge info mapped onto the real Sidebar rows.
#[derive(Clone, Debug)]
pub(crate) struct SidebarPrBadge {
    pub(crate) number: u32,
    pub(crate) title: &'static str,
    pub(crate) state: PrState,
    pub(crate) checks: PrChecksState,
    pub(crate) watch_until: Option<PrWatchUntil>,
    pub(crate) watch_holding: bool,
    pub(crate) ahead_commits: u32,
}

// ---------------------------------------------------------------------------
// Stacked git action state (#1049)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum StackedActionKind {
    Commit,
    Push,
    CreatePr,
    CommitPush,
    #[default]
    CommitPushPr,
}

impl StackedActionKind {
    pub(crate) const ALL: [Self; 5] = [
        Self::Commit,
        Self::Push,
        Self::CreatePr,
        Self::CommitPush,
        Self::CommitPushPr,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Commit => "Commit",
            Self::Push => "Push",
            Self::CreatePr => "Create PR",
            Self::CommitPush => "Commit & push",
            Self::CommitPushPr => "Commit, push & PR",
        }
    }

    pub(crate) const fn includes_commit(self) -> bool {
        matches!(self, Self::Commit | Self::CommitPush | Self::CommitPushPr)
    }

    pub(crate) const fn includes_push(self) -> bool {
        matches!(
            self,
            Self::Push | Self::CreatePr | Self::CommitPush | Self::CommitPushPr
        )
    }

    pub(crate) const fn includes_pr(self) -> bool {
        matches!(self, Self::CreatePr | Self::CommitPushPr)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PhaseState {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Skipped,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum RunLifecycle {
    #[default]
    Configuring,
    RunningHooks,
    FailedAtPush,
    Cancelled,
    Succeeded,
}

#[derive(Clone, Debug)]
pub(crate) struct WorkingTreeFile {
    pub(crate) path: &'static str,
    pub(crate) status: &'static str,
    pub(crate) added: u32,
    pub(crate) removed: u32,
    pub(crate) selected: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct StackedActionModal {
    pub(crate) open: bool,
    pub(crate) kind: StackedActionKind,
    pub(crate) feature_branch: bool,
    pub(crate) draft_pr: bool,
    pub(crate) base_branch: &'static str,
    pub(crate) select_specific_files: bool,
    pub(crate) files: Vec<WorkingTreeFile>,
    pub(crate) commit_subject: TextEdit,
    pub(crate) commit_body: TextEdit,
    pub(crate) pr_title: TextEdit,
    pub(crate) pr_body: TextEdit,
    pub(crate) errand_fallback_notice: bool,
    pub(crate) busy_worktree_session: bool,
    pub(crate) lifecycle: RunLifecycle,
    pub(crate) hook_log_lines: Vec<String>,
    pub(crate) commit_sha: Option<&'static str>,
    pub(crate) created_pr_number: Option<u32>,
}

impl Default for StackedActionModal {
    fn default() -> Self {
        Self::seeded()
    }
}

impl StackedActionModal {
    pub(crate) fn seeded() -> Self {
        Self {
            open: false,
            kind: StackedActionKind::CommitPushPr,
            feature_branch: false,
            draft_pr: false,
            base_branch: "main",
            select_specific_files: false,
            files: vec![
                WorkingTreeFile {
                    path: "src/forge/watches.rs",
                    status: "M",
                    added: 84,
                    removed: 19,
                    selected: true,
                },
                WorkingTreeFile {
                    path: "crates/shaman-protocol/src/watches.rs",
                    status: "M",
                    added: 31,
                    removed: 6,
                    selected: true,
                },
                WorkingTreeFile {
                    path: "crates/shaman-pairing-wire/pairing-wire.json",
                    status: "M",
                    added: 22,
                    removed: 11,
                    selected: true,
                },
                WorkingTreeFile {
                    path: "tests/pr_watch_sweep.rs",
                    status: "A",
                    added: 54,
                    removed: 0,
                    selected: false,
                },
            ],
            commit_subject: TextEdit::new(
                "feat(watches): poll server-run pull request watches without pinning providers",
            ),
            commit_body: TextEdit::new(
                "Adds durable session_pr_watches rows and 2-minute aliased fingerprint sweeps.",
            ),
            pr_title: TextEdit::new(
                "Server-run pull request watches and Monitoring reconciliation",
            ),
            pr_body: TextEdit::new(
                "## Summary\n- Add actorless PR watch sweeper backed by SQLite `session_pr_watches`\n- Gate Monitoring standing on `until: checks | merged`\n\n## Test plan\n- [x] `cargo nextest run pr_watch_sweep`",
            ),
            errand_fallback_notice: false,
            busy_worktree_session: false,
            lifecycle: RunLifecycle::Configuring,
            hook_log_lines: Vec::new(),
            commit_sha: None,
            created_pr_number: None,
        }
    }

    pub(crate) fn start_running(&mut self) {
        self.lifecycle = RunLifecycle::RunningHooks;
        self.commit_sha = None;
        self.created_pr_number = None;
        self.hook_log_lines = vec![
            "[phase] staging changes (git add -A)".to_owned(),
            "[hook:pre-commit] running cargo fmt --check".to_owned(),
            "[hook:pre-commit] running cargo clippy --workspace -- -D warnings".to_owned(),
            "[hook:pre-commit] ok (1.8s)".to_owned(),
            "[phase] commit 9a4f1c2 created on feat/github-pr-watches".to_owned(),
            "[hook:pre-push] running targeted pairing-wire schema check…".to_owned(),
        ];
        self.commit_sha = Some("9a4f1c2");
    }

    pub(crate) fn fail_at_push(&mut self) {
        self.lifecycle = RunLifecycle::FailedAtPush;
        self.commit_sha = Some("9a4f1c2");
        self.created_pr_number = None;
        self.hook_log_lines = vec![
            "[phase] commit 9a4f1c2 created on feat/github-pr-watches".to_owned(),
            "[hook:pre-push] running cargo nextest run -E 'test(pairing_wire)'".to_owned(),
            "[hook:pre-push] FAIL pairing_wire::fallbacks_match_schema (exit 1)".to_owned(),
            "[error] pre-push hook rejected push; commit 9a4f1c2 was kept (no rollback)".to_owned(),
        ];
    }

    pub(crate) fn retry_from_push(&mut self) {
        self.lifecycle = RunLifecycle::Succeeded;
        self.commit_sha = Some("9a4f1c2");
        self.created_pr_number = self.kind.includes_pr().then_some(164);
        self.hook_log_lines
            .push("[retry] retrying from phase: push".to_owned());
        self.hook_log_lines
            .push("[hook:pre-push] ok (1.2s)".to_owned());
        self.hook_log_lines
            .push("[phase] pushed feat/github-pr-watches → origin".to_owned());
        if self.kind.includes_pr() {
            self.hook_log_lines
                .push("[phase] created pull request #164 and linked to session".to_owned());
        }
    }

    pub(crate) fn cancel_run(&mut self) {
        self.lifecycle = RunLifecycle::Cancelled;
        self.hook_log_lines
            .push("[cancelled] stopped pre-push hook (SIGINT → child process group)".to_owned());
    }

    pub(crate) fn reset_to_config(&mut self) {
        self.lifecycle = RunLifecycle::Configuring;
        self.hook_log_lines.clear();
        self.commit_sha = None;
        self.created_pr_number = None;
    }

    pub(crate) fn phase_states(&self) -> Vec<(&'static str, PhaseState)> {
        let mut phases = Vec::new();
        if self.feature_branch && self.kind.includes_commit() {
            let st = match self.lifecycle {
                RunLifecycle::Configuring => PhaseState::Pending,
                _ => PhaseState::Succeeded,
            };
            phases.push(("Branch", st));
        }
        if self.kind.includes_commit() {
            let st = match self.lifecycle {
                RunLifecycle::Configuring => PhaseState::Pending,
                RunLifecycle::RunningHooks
                | RunLifecycle::FailedAtPush
                | RunLifecycle::Cancelled
                | RunLifecycle::Succeeded => PhaseState::Succeeded,
            };
            phases.push(("Commit", st));
        }
        if self.kind.includes_push() {
            let st = match self.lifecycle {
                RunLifecycle::Configuring => PhaseState::Pending,
                RunLifecycle::RunningHooks => PhaseState::Running,
                RunLifecycle::FailedAtPush => PhaseState::Failed,
                RunLifecycle::Cancelled => PhaseState::Cancelled,
                RunLifecycle::Succeeded => PhaseState::Succeeded,
            };
            phases.push(("Push", st));
        }
        if self.kind.includes_pr() {
            let st = match self.lifecycle {
                RunLifecycle::Configuring | RunLifecycle::RunningHooks => PhaseState::Pending,
                RunLifecycle::FailedAtPush | RunLifecycle::Cancelled => PhaseState::Skipped,
                RunLifecycle::Succeeded => PhaseState::Succeeded,
            };
            phases.push(("Create PR", st));
        }
        phases
    }
}

// ---------------------------------------------------------------------------
// PR checkout & Worktree Selector overlay (#1049)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CheckoutDestination {
    ReuseWorktree,
    NewManagedWorktree,
    LocalCheckout,
}

#[derive(Clone, Debug)]
pub(crate) struct PrCheckoutCandidate {
    pub(crate) number: u32,
    pub(crate) repo: &'static str,
    pub(crate) title: &'static str,
    pub(crate) state: PrState,
    pub(crate) head_branch: &'static str,
    pub(crate) base_branch: &'static str,
    pub(crate) author: &'static str,
    pub(crate) checks: PrChecksState,
    pub(crate) review: PrReviewDecision,
    pub(crate) is_fork: bool,
    pub(crate) fork_repo: Option<&'static str>,
    pub(crate) maintainer_can_modify: bool,
    pub(crate) existing_worktree: Option<&'static str>,
    pub(crate) new_worktree_path: &'static str,
    pub(crate) main_dirty: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct PrCheckoutModal {
    pub(crate) open: bool,
    pub(crate) reference_input: TextEdit,
    pub(crate) selected_idx: usize,
    pub(crate) destination: CheckoutDestination,
    pub(crate) candidates: Vec<PrCheckoutCandidate>,
}

impl Default for PrCheckoutModal {
    fn default() -> Self {
        Self::seeded()
    }
}

impl PrCheckoutModal {
    pub(crate) fn seeded() -> Self {
        let candidates = vec![
            PrCheckoutCandidate {
                number: 159,
                repo: "jake-tucker/shaman",
                title: "Fix outbound TLS proxy bypass on macOS for GHES hosts",
                state: PrState::Open,
                head_branch: "fix-tls-proxy",
                base_branch: "main",
                author: "mira-chen",
                checks: PrChecksState::Passing,
                review: PrReviewDecision::ReviewRequired,
                is_fork: true,
                fork_repo: Some("mira-chen/shaman"),
                maintainer_can_modify: true,
                existing_worktree: None,
                new_worktree_path: ".worktrees/pr-159-fix-tls-proxy",
                main_dirty: true,
            },
            PrCheckoutCandidate {
                number: 142,
                repo: "jake-tucker/shaman",
                title: "Server-run pull request watches and Monitoring reconciliation",
                state: PrState::Open,
                head_branch: "feat/github-pr-watches",
                base_branch: "main",
                author: "jake-tucker",
                checks: PrChecksState::Passing,
                review: PrReviewDecision::Approved,
                is_fork: false,
                fork_repo: None,
                maintainer_can_modify: true,
                existing_worktree: Some(".worktrees/pr-142-github-pr-watches"),
                new_worktree_path: ".worktrees/pr-142-github-pr-watches-2",
                main_dirty: true,
            },
            PrCheckoutCandidate {
                number: 161,
                repo: "jake-tucker/shaman",
                title: "Support custom SSH host aliases in remote URL parser",
                state: PrState::Draft,
                head_branch: "ssh-alias-parse",
                base_branch: "main",
                author: "dev-kaito",
                checks: PrChecksState::Failing,
                review: PrReviewDecision::None,
                is_fork: true,
                fork_repo: Some("dev-kaito/shaman"),
                maintainer_can_modify: false,
                existing_worktree: None,
                new_worktree_path: ".worktrees/pr-161-ssh-alias-parse",
                main_dirty: true,
            },
            PrCheckoutCandidate {
                number: 131,
                repo: "jake-tucker/shaman",
                title: "Add conditional ETag polling for GitHub REST checks",
                state: PrState::Merged,
                head_branch: "feat/etag-polling",
                base_branch: "main",
                author: "jake-tucker",
                checks: PrChecksState::Passing,
                review: PrReviewDecision::Approved,
                is_fork: false,
                fork_repo: None,
                maintainer_can_modify: true,
                existing_worktree: None,
                new_worktree_path: ".worktrees/pr-131-etag-polling",
                main_dirty: false,
            },
        ];
        Self {
            open: false,
            reference_input: TextEdit::new("#159"),
            selected_idx: 0,
            destination: CheckoutDestination::NewManagedWorktree,
            candidates,
        }
    }

    pub(crate) fn selected(&self) -> &PrCheckoutCandidate {
        &self.candidates[self
            .selected_idx
            .min(self.candidates.len().saturating_sub(1))]
    }

    pub(crate) fn pick_candidate(&mut self, idx: usize) {
        if let Some(c) = self.candidates.get(idx) {
            self.selected_idx = idx;
            self.reference_input = TextEdit::new(format!("#{}", c.number));
            self.destination = if c.existing_worktree.is_some() {
                CheckoutDestination::ReuseWorktree
            } else {
                CheckoutDestination::NewManagedWorktree
            };
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct LandingHandoff {
    pub(crate) pr_number: u32,
    pub(crate) pr_title: &'static str,
    pub(crate) pr_state: PrState,
    pub(crate) worktree_label: String,
    pub(crate) branch_label: String,
    pub(crate) is_fork: bool,
    pub(crate) push_note: &'static str,
    pub(crate) link_attached: bool,
    pub(crate) prompt: TextEdit,
}

// ---------------------------------------------------------------------------
// Root prototype state held on `Window`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct PrPrototype {
    pub(crate) active: bool,
    pub(crate) show_switcher: bool,
    pub(crate) variant: PrVariant,
    /// Open Session's linked pull requests.
    pub(crate) linked_prs: Vec<LinkedPr>,
    /// Open Session's linked issues.
    pub(crate) linked_issues: Vec<LinkedIssue>,
    /// Sidebar PR badges indexed by SessionId (populated when scene poses).
    pub(crate) sidebar_badges: HashMap<SessionId, SidebarPrBadge>,
    /// Working tree stats for the open Session.
    pub(crate) branch_name: &'static str,
    pub(crate) ahead_count: u32,
    pub(crate) behind_count: u32,
    pub(crate) additions: u32,
    pub(crate) deletions: u32,
    pub(crate) changed_files: u32,
    /// Popovers & overlays.
    pub(crate) band_links_popover: bool,
    pub(crate) band_action_menu: bool,
    pub(crate) changes_action_menu: bool,
    pub(crate) link_modal_open: bool,
    pub(crate) link_input: TextEdit,
    pub(crate) worktree_selector_open: bool,
    /// Variant D composer-top dock expansion.
    pub(crate) dock_expanded: bool,
    /// Stacked git actions modal/tray state.
    pub(crate) stacked: StackedActionModal,
    /// PR checkout modal state.
    pub(crate) checkout: PrCheckoutModal,
    /// Pre-populated Landing handoff preview (after confirming PR checkout).
    pub(crate) landing_handoff: Option<LandingHandoff>,
    /// Transient feedback toast/note at top of Main when an interactive action fires.
    pub(crate) status_note: Option<String>,
    /// Demo rate-limit SWR warning strip toggle.
    pub(crate) rate_limited_demo: bool,
}

impl Default for PrPrototype {
    fn default() -> Self {
        Self::seeded()
    }
}

impl PrPrototype {
    pub(crate) fn seeded() -> Self {
        Self {
            active: false,
            show_switcher: true,
            variant: PrVariant::AsideLinksAndChangesHeader,
            linked_prs: vec![
                LinkedPr {
                    number: 142,
                    repo: "jake-tucker/shaman",
                    title: "Server-run pull request watches and Monitoring reconciliation",
                    state: PrState::Open,
                    head_branch: "feat/github-pr-watches",
                    base_branch: "main",
                    author: "jake-tucker",
                    checks: PrChecksState::Pending,
                    review: PrReviewDecision::Approved,
                    mergeability: PrMergeability::Mergeable,
                    additions: 418,
                    deletions: 64,
                    changed_files: 11,
                    source: "created",
                    watch: Some(PrWatch {
                        until: PrWatchUntil::Checks,
                        holding: true,
                        checks_pending: Some(true),
                        holding_age: "3m",
                        last_checked: "18s ago",
                    }),
                    expanded_checks: false,
                },
                LinkedPr {
                    number: 139,
                    repo: "jake-tucker/shaman",
                    title: "Additive Pairing wire schema for forge and issue routes",
                    state: PrState::Open,
                    head_branch: "feat/pairing-forge-wire",
                    base_branch: "main",
                    author: "jake-tucker",
                    checks: PrChecksState::Failing,
                    review: PrReviewDecision::ChangesRequested,
                    mergeability: PrMergeability::BehindBase,
                    additions: 205,
                    deletions: 18,
                    changed_files: 6,
                    source: "manual",
                    watch: Some(PrWatch {
                        until: PrWatchUntil::Checks,
                        holding: false,
                        checks_pending: Some(false),
                        holding_age: "",
                        last_checked: "1m ago",
                    }),
                    expanded_checks: false,
                },
            ],
            linked_issues: vec![LinkedIssue {
                display_key: "#1050",
                repo: "jake-tucker/shaman",
                title: "Server-side PR watches and Watch/Monitoring reconciliation",
                state_label: "In progress",
                is_open: true,
                source: "created",
            }],
            sidebar_badges: HashMap::new(),
            branch_name: "feat/github-pr-watches",
            ahead_count: 2,
            behind_count: 0,
            additions: 191,
            deletions: 36,
            changed_files: 4,
            band_links_popover: false,
            band_action_menu: false,
            changes_action_menu: false,
            link_modal_open: false,
            link_input: TextEdit::new(""),
            worktree_selector_open: false,
            dock_expanded: false,
            stacked: StackedActionModal::seeded(),
            checkout: PrCheckoutModal::seeded(),
            landing_handoff: None,
            status_note: None,
            rate_limited_demo: false,
        }
    }

    pub(crate) fn primary_pr(&self) -> Option<&LinkedPr> {
        self.linked_prs.first()
    }

    pub(crate) fn close_popovers(&mut self) {
        self.band_links_popover = false;
        self.band_action_menu = false;
        self.changes_action_menu = false;
    }

    pub(crate) fn any_text_focused(&self) -> bool {
        self.stacked.commit_subject.focused
            || self.stacked.commit_body.focused
            || self.stacked.pr_title.focused
            || self.stacked.pr_body.focused
            || self.checkout.reference_input.focused
            || self.link_input.focused
            || self
                .landing_handoff
                .as_ref()
                .is_some_and(|h| h.prompt.focused)
    }

    pub(crate) fn open_stacked(&mut self, kind: StackedActionKind) {
        self.close_popovers();
        self.stacked.kind = kind;
        if self.variant == PrVariant::ComposerDockAndSplitAside {
            self.dock_expanded = true;
            self.stacked.open = false;
        } else {
            self.stacked.open = true;
        }
    }

    pub(crate) fn open_checkout(&mut self) {
        self.close_popovers();
        self.worktree_selector_open = false;
        self.checkout.open = true;
    }

    pub(crate) fn toggle_watch(&mut self, pr_number: u32) {
        if let Some(pr) = self.linked_prs.iter_mut().find(|p| p.number == pr_number) {
            if pr.watch.is_some() {
                pr.watch = None;
                self.status_note = Some(format!("Stopped watching pull request #{pr_number}."));
            } else {
                let pending = pr.checks == PrChecksState::Pending;
                pr.watch = Some(PrWatch {
                    until: PrWatchUntil::Checks,
                    holding: pending,
                    checks_pending: Some(pending),
                    holding_age: "now",
                    last_checked: "just now",
                });
                self.status_note = Some(format!(
                    "Watching pull request #{pr_number} until checks finish."
                ));
            }
        }
    }

    pub(crate) fn set_watch_until(&mut self, pr_number: u32, until: PrWatchUntil) {
        if let Some(pr) = self.linked_prs.iter_mut().find(|p| p.number == pr_number) {
            let pending = pr.checks == PrChecksState::Pending;
            let holding = until == PrWatchUntil::Merged || pending;
            pr.watch = Some(PrWatch {
                until,
                holding,
                checks_pending: Some(pending),
                holding_age: "now",
                last_checked: "just now",
            });
            self.status_note = Some(format!(
                "Updated pull request #{pr_number} watch to until {}.",
                until.label()
            ));
        }
    }

    pub(crate) fn unlink_pr(&mut self, pr_number: u32) {
        self.linked_prs.retain(|p| p.number != pr_number);
        self.status_note = Some(format!("Unlinked pull request #{pr_number}."));
    }

    pub(crate) fn unlink_issue(&mut self, key: &str) {
        self.linked_issues.retain(|i| i.display_key != key);
        self.status_note = Some(format!("Unlinked issue {key}."));
    }

    pub(crate) fn confirm_checkout(&mut self) {
        let c = self.checkout.selected().clone();
        let worktree_label = match self.checkout.destination {
            CheckoutDestination::ReuseWorktree => c
                .existing_worktree
                .unwrap_or(c.new_worktree_path)
                .to_owned(),
            CheckoutDestination::NewManagedWorktree => c.new_worktree_path.to_owned(),
            CheckoutDestination::LocalCheckout => "shaman (main worktree)".to_owned(),
        };
        let push_note = if c.is_fork {
            if c.maintainer_can_modify {
                "Fork PR · push enabled via maintainer_can_modify"
            } else {
                "Fork PR · read-only (fetch only)"
            }
        } else {
            "Managed worktree · base main"
        };
        self.landing_handoff = Some(LandingHandoff {
            pr_number: c.number,
            pr_title: c.title,
            pr_state: c.state,
            worktree_label,
            branch_label: c.head_branch.to_owned(),
            is_fork: c.is_fork,
            push_note,
            link_attached: true,
            prompt: TextEdit::new(""),
        });
        self.checkout.open = false;
    }
}

// ---------------------------------------------------------------------------
// Entry points wired into Window / Band / Aside / Sidebar / Chords
// ---------------------------------------------------------------------------

pub(crate) fn handle_key(window: &mut Window, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    if !window.pr_proto.active {
        return false;
    }
    if ev.key == RuneKey::Escape {
        if window.pr_proto.landing_handoff.is_some() {
            window.pr_proto.landing_handoff = None;
            return true;
        }
        if window.pr_proto.checkout.open {
            window.pr_proto.checkout.open = false;
            return true;
        }
        if window.pr_proto.worktree_selector_open {
            window.pr_proto.worktree_selector_open = false;
            return true;
        }
        if window.pr_proto.stacked.open {
            window.pr_proto.stacked.open = false;
            return true;
        }
        if window.pr_proto.link_modal_open {
            window.pr_proto.link_modal_open = false;
            return true;
        }
        if window.pr_proto.band_links_popover
            || window.pr_proto.band_action_menu
            || window.pr_proto.changes_action_menu
        {
            window.pr_proto.close_popovers();
            return true;
        }
    }
    if bare(ev.mods) && !window.pr_proto.any_text_focused() && !window.composer.focused {
        if ev.key == RuneKey::Right {
            window.pr_proto.close_popovers();
            window.pr_proto.variant = window.pr_proto.variant.next();
            return true;
        }
        if ev.key == RuneKey::Left {
            window.pr_proto.close_popovers();
            window.pr_proto.variant = window.pr_proto.variant.prev();
            return true;
        }
    }
    false
}

pub(crate) fn cycle_sidebar_density(window: &mut Window) {
    let next = match window.model.settings().sidebar.row_density {
        SidebarRowDensity::Detailed => SidebarRowDensity::Balanced,
        SidebarRowDensity::Balanced => SidebarRowDensity::Compact,
        SidebarRowDensity::Compact => SidebarRowDensity::Detailed,
    };
    window.sidebar.resting_on = None;
    let _ = window
        .model
        .apply(crate::fixtures::settings_event(move |s| {
            s.sidebar.row_density = next;
        }));
}

pub(crate) fn view_band_trailing(window: &Window, styles: &Styles) -> Vec<El> {
    variants::view_band_trailing(window, styles)
}

pub(crate) fn view_band_after_checkout(window: &Window, styles: &Styles) -> Option<El> {
    variants::view_band_after_checkout(window, styles)
}

pub(crate) fn view_main(window: &Window, styles: &Styles, real_main: El) -> El {
    variants::view_main(window, styles, real_main)
}

pub(crate) fn view_aside(window: &Window, styles: &Styles, real_aside: El) -> El {
    variants::view_aside(window, styles, real_aside)
}

pub(crate) fn view_overlay(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    if !window.pr_proto.active {
        return;
    }
    shared::view_popovers(window, styles, layer);
    shared::view_link_modal(window, styles, layer);
    shared::view_worktree_selector_modal(window, styles, layer);
    shared::view_checkout_modal(window, styles, layer);
    shared::view_stacked_modal(window, styles, layer);
    if window.pr_proto.show_switcher {
        shared::view_floating_switcher(window, &styles.kit, layer);
    }
}

pub(crate) fn view_sidebar_row_badge(
    window: &Window,
    session_id: SessionId,
    density: SidebarRowDensity,
    styles: &Styles,
) -> Option<El> {
    if !window.pr_proto.active {
        return None;
    }
    let badge = window.pr_proto.sidebar_badges.get(&session_id)?;
    Some(shared::sidebar_pr_badge(badge, density, styles))
}

pub(crate) fn view_sidebar_hover_card_pr(
    window: &Window,
    session_id: SessionId,
    styles: &Styles,
) -> Option<El> {
    if !window.pr_proto.active {
        return None;
    }
    let badge = window.pr_proto.sidebar_badges.get(&session_id)?;
    Some(shared::sidebar_hover_card_pr(badge, styles))
}

/// Helper for `aside.rs` so Variant B can place its compact `Commit & PR ▾` split trigger
/// directly inside the real Changes section header.
pub(crate) fn view_changes_header_action(window: &Window, kit: &Kit) -> Option<El> {
    if !window.pr_proto.active || window.pr_proto.variant != PrVariant::AsideLinksAndChangesHeader {
        return None;
    }
    Some(variants::changes_header_action(window, kit))
}
