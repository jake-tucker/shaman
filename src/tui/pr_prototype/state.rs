//! In-memory state, fixtures, scenarios, stacked git action simulator, and PR checkout state
//! for the throwaway TUI Session PR workflows, status badges, Aside links, and PR watch UX
//! prototype (#1063).
//!
//! Plan: Three structurally different TUI layouts for in-Session PR status, linked PRs/Issues,
//! server-side PR watches, stacked git actions, and PR checkout, rendered against realistic
//! Shaman TUI chrome (Sidebar with Detailed/Balanced/Compact densities, 1-line Session header,
//! Transcript + live Composer, collapsible Aside, and Worktree selector):
//! - **A (Header Cluster & Overlays — Desktop C parity)**: Keeps the Aside completely untouched
//!   (`Subagents` and `Changes` only) and puts a conditional `#142 ● 👁 checks [+N]` Links/Watch
//!   pill + context-aware smart Git Action chip in the Session header beside `Checkout State`,
//!   opening keyboard-first overlays via `Ctrl+X K` / `Ctrl+X C` and slash commands.
//! - **B (Aside Links & Header Fallback)**: Adds a keyboard-navigable `Links` section inside the
//!   right Aside (`Subagents` → `Links` → `Changes` with `[c] Commit & PR` in `Changes`) for
//!   inline watch/until/checks/unlink actions via `Ctrl+X A`, promoting a compact header pill
//!   automatically whenever the Aside is hidden or collapses on narrow terminals (`< 118` cols).
//! - **C (Composer Git & PR Dock)**: Leaves both the Session header and Aside 100% pure, placing
//!   a 1-line interactive Git & PR dock right above the Composer that expands inline (without
//!   obscuring the transcript) into a Links & Watches drawer or a compact Git Actions drawer
//!   (with `z` to zoom into the full overlay).
//!
//! Run with: `cargo run -- prototype-pr` (optional `--variant A|B|C`, `--density detailed|balanced|compact`).
//! All state is strictly in-memory — no Server connection and no persistence.

use ratatui::layout::Rect;

use crate::{
    protocol::{AppearanceMode, SessionId},
    terminal::TerminalFacts,
    theme::Theme,
};

pub(super) const ASIDE_MIN_COLS: u16 = 118;
pub(super) const SIDEBAR_MIN_COLS: u16 = 88;
pub(super) const SIDEBAR_WIDTH: u16 = 31;
pub(super) const ASIDE_WIDTH: u16 = 34;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::tui) enum Variant {
    /// Variant A: Desktop #1061 Variant C parity — Aside untouched (`Subagents` + `Changes`),
    /// conditional header Links/Watch pill + smart Git Action chip beside Checkout State,
    /// keyboard-first Links & Stacked Git overlays.
    A,
    /// Variant B: TUI-native keyboard Aside — dedicated `Links` section inside Aside between
    /// `Subagents` and `Changes`, inline `w`/`u`/`e`/`o`/`x`/`a` row actions, `[c]` trigger in
    /// `Changes` header, automatic Header fallback chip when Aside is closed or `< 118` cols.
    B,
    /// Variant C: Composer Git & PR Dock — Session header and Aside stay 100% untouched; a
    /// 1-line dock above the Composer expands inline into a Links/Watch drawer or compact
    /// Stacked Git drawer without blocking the transcript above.
    C,
}

impl Variant {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::A => "A (Header & Overlays)",
            Self::B => "B (Aside Links + Fallback)",
            Self::C => "C (Composer Dock)",
        }
    }

    pub(super) fn short_desc(self) -> &'static str {
        match self {
            Self::A => "Desktop C parity: Aside untouched, header pills + overlays",
            Self::B => "Keyboard Aside Links section + automatic header fallback",
            Self::C => "Pure header & Aside; 1-line Composer dock + inline drawers",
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
pub(in crate::tui) enum SidebarDensity {
    Detailed,
    Balanced,
    Compact,
}

impl SidebarDensity {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Detailed => "Detailed",
            Self::Balanced => "Balanced",
            Self::Compact => "Compact",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::Detailed => Self::Balanced,
            Self::Balanced => Self::Compact,
            Self::Compact => Self::Detailed,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WidthSim {
    Full,
    Cols130,
    Cols105,
    Cols84,
}

impl WidthSim {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Full => "Full",
            Self::Cols130 => "130c",
            Self::Cols105 => "105c",
            Self::Cols84 => "84c",
        }
    }

    pub(super) fn max_cols(self) -> Option<u16> {
        match self {
            Self::Full => None,
            Self::Cols130 => Some(130),
            Self::Cols105 => Some(105),
            Self::Cols84 => Some(84),
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::Full => Self::Cols130,
            Self::Cols130 => Self::Cols105,
            Self::Cols105 => Self::Cols84,
            Self::Cols84 => Self::Full,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::tui) enum ThemePreset {
    Configured,
    Dark,
    Light,
    System,
}

impl ThemePreset {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Configured => "Your theme",
            Self::Dark => "TokyoNight",
            Self::Light => "Catppuccin Lt",
            Self::System => "System",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::Configured => Self::Dark,
            Self::Dark => Self::Light,
            Self::Light => Self::System,
            Self::System => Self::Configured,
        }
    }

    pub(super) fn resolve(self, configured: &Theme) -> Theme {
        let mut facts = TerminalFacts::default();
        facts.truecolor = true;
        match self {
            Self::Configured => *configured,
            Self::Dark => Theme::resolve("tokyonight", AppearanceMode::Dark, &facts)
                .unwrap_or_else(|_| Theme::system()),
            Self::Light => Theme::resolve("catppuccin", AppearanceMode::Light, &facts)
                .unwrap_or_else(|_| Theme::system()),
            Self::System => Theme::system(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Scenario {
    /// Dirty worktree, linked PR #142 (running CI), holding PR watch (`until: checks`, 2m), + linked Issue #1050.
    ActivePrHolding,
    /// Clean worktree, 2 unpushed commits, PR #142 passed CI, quiet background watch (`until: merged`, 4m ago).
    QuietWatchAhead,
    /// Dirty worktree, no linked PR yet (shows `↑2` local commits & smart `Commit, push & PR`), 1 linked Issue #1048.
    NoPrDirty,
    /// Another session in the same worktree is `Working` — blocks `commit`/`feature_branch`, allows `push`/`create_pr`.
    SharedCheckoutBusy,
    /// Pre-push hook fails after `Commit ✓` succeeds + Errand fallback notice — exercises no-rollback retry.
    HookFailFallback,
    /// Settled session with merged PR #138 (violet badge, watch ended).
    MergedSettled,
}

impl Scenario {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::ActivePrHolding => "Holding watch",
            Self::QuietWatchAhead => "Quiet + ahead",
            Self::NoPrDirty => "No PR (dirty)",
            Self::SharedCheckoutBusy => "Busy worktree",
            Self::HookFailFallback => "Hook fail + fallback",
            Self::MergedSettled => "Merged + settled",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::ActivePrHolding => Self::QuietWatchAhead,
            Self::QuietWatchAhead => Self::NoPrDirty,
            Self::NoPrDirty => Self::SharedCheckoutBusy,
            Self::SharedCheckoutBusy => Self::HookFailFallback,
            Self::HookFailFallback => Self::MergedSettled,
            Self::MergedSettled => Self::ActivePrHolding,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum HostView {
    Session,
    Landing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FocusPane {
    Composer,
    Sidebar,
    Aside,
    Dock,
}

impl FocusPane {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Composer => "Composer",
            Self::Sidebar => "Sidebar",
            Self::Aside => "Aside",
            Self::Dock => "Dock",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::tui) enum DockDrawer {
    Collapsed,
    Links,
    GitActions,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::tui) enum PrState {
    Open,
    Draft,
    Merged,
    Closed,
}

impl PrState {
    pub(super) fn glyph(self) -> &'static str {
        match self {
            Self::Open => "●",
            Self::Draft => "◌",
            Self::Merged => "◈",
            Self::Closed => "✕",
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Draft => "Draft",
            Self::Merged => "Merged",
            Self::Closed => "Closed",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::tui) enum CiState {
    Passing,
    Running,
    Failing,
    None,
}

impl CiState {
    pub(super) fn glyph(self, tick: usize) -> &'static str {
        const SPINNER: [&str; 4] = ["⠋", "⠙", "⠸", "⠴"];
        match self {
            Self::Passing => "✓",
            Self::Running => SPINNER[tick % SPINNER.len()],
            Self::Failing => "✗",
            Self::None => "·",
        }
    }

    pub(super) fn summary_word(self) -> &'static str {
        match self {
            Self::Passing => "passing",
            Self::Running => "running",
            Self::Failing => "failing",
            Self::None => "no checks",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WatchUntil {
    Checks,
    Merged,
}

impl WatchUntil {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Checks => "checks",
            Self::Merged => "merged",
        }
    }

    pub(super) fn toggle(self) -> Self {
        match self {
            Self::Checks => Self::Merged,
            Self::Merged => Self::Checks,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct WatchState {
    pub(super) active: bool,
    pub(super) until: WatchUntil,
    /// True when the watch is currently holding the session in `Monitoring`.
    pub(super) holding: bool,
    pub(super) age_label: String,
    pub(super) last_checked: String,
}

#[derive(Clone, Debug)]
pub(super) struct CiCheckRow {
    pub(super) name: String,
    pub(super) state: CiState,
    pub(super) detail: String,
}

#[derive(Clone, Debug)]
pub(super) struct LinkedPr {
    pub(super) number: u32,
    pub(super) title: String,
    pub(super) repo: String,
    pub(super) head: String,
    pub(super) base: String,
    pub(super) state: PrState,
    pub(super) ci: CiState,
    pub(super) review_summary: String,
    pub(super) mergeable_summary: String,
    pub(super) checks: Vec<CiCheckRow>,
    pub(super) checks_expanded: bool,
    pub(super) watch: WatchState,
    pub(super) source: &'static str,
}

#[derive(Clone, Debug)]
pub(super) struct LinkedIssue {
    pub(super) key: String,
    pub(super) title: String,
    pub(super) state: String,
    pub(super) repo: String,
    pub(super) source: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SessionActivity {
    Idle,
    Working,
    Monitoring,
    Settled,
}

#[derive(Clone, Debug)]
pub(in crate::tui) struct SidebarSession {
    pub(in crate::tui) session_id: SessionId,
    pub(super) id: &'static str,
    pub(super) title: String,
    pub(super) workspace: String,
    pub(super) branch: String,
    pub(super) age: String,
    pub(super) activity: SessionActivity,
    pub(super) pr_number: Option<u32>,
    pub(super) pr_title: Option<String>,
    pub(super) pr_state: Option<PrState>,
    pub(super) pr_ci: CiState,
    pub(super) watch_active: bool,
    pub(super) watch_holding: bool,
    pub(super) watch_until: WatchUntil,
    pub(super) unpushed_commits: u8,
    pub(super) dirty_files: u8,
}

#[derive(Clone, Debug)]
pub(super) struct SubagentEntry {
    pub(super) name: String,
    pub(super) role: String,
    pub(super) working: bool,
    pub(super) elapsed: String,
}

#[derive(Clone, Debug)]
pub(super) struct ChangedFile {
    pub(super) path: String,
    pub(super) status: &'static str,
    pub(super) insertions: u16,
    pub(super) deletions: u16,
    pub(super) selected: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GitActionKind {
    Commit,
    Push,
    CreatePr,
    CommitPush,
    CommitPushPr,
}

impl GitActionKind {
    pub(super) const ALL: [Self; 5] = [
        Self::Commit,
        Self::Push,
        Self::CreatePr,
        Self::CommitPush,
        Self::CommitPushPr,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Commit => "Commit",
            Self::Push => "Push",
            Self::CreatePr => "Create PR",
            Self::CommitPush => "Commit & push",
            Self::CommitPushPr => "Commit, push & PR",
        }
    }

    pub(super) fn short_label(self) -> &'static str {
        match self {
            Self::Commit => "Commit",
            Self::Push => "Push",
            Self::CreatePr => "Create PR",
            Self::CommitPush => "Commit & push",
            Self::CommitPushPr => "Commit, push & PR",
        }
    }

    pub(super) fn includes_commit(self) -> bool {
        matches!(self, Self::Commit | Self::CommitPush | Self::CommitPushPr)
    }

    pub(super) fn includes_push(self) -> bool {
        matches!(self, Self::Push | Self::CommitPush | Self::CommitPushPr)
    }

    pub(super) fn includes_pr(self) -> bool {
        matches!(self, Self::CreatePr | Self::CommitPushPr)
    }

    pub(super) fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|a| *a == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub(super) fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|a| *a == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PhaseName {
    Branch,
    Commit,
    Push,
    CreatePr,
}

impl PhaseName {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Branch => "Branch",
            Self::Commit => "Commit",
            Self::Push => "Push",
            Self::CreatePr => "Create PR",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PhaseStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug)]
pub(super) struct ActionPhase {
    pub(super) name: PhaseName,
    pub(super) status: PhaseStatus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GitRunState {
    Configure,
    Running,
    Failed { failed_phase: PhaseName },
    Cancelled,
    Succeeded,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GitEditField {
    None,
    CommitSubject,
    CommitBody,
    PrTitle,
    PrBody,
}

#[derive(Clone, Debug)]
pub(super) struct StackedGitState {
    pub(super) action: GitActionKind,
    pub(super) feature_branch: bool,
    pub(super) feature_branch_name: String,
    pub(super) draft_pr: bool,
    pub(super) base_branches: Vec<&'static str>,
    pub(super) base_branch_idx: usize,
    pub(super) select_files_mode: bool,
    pub(super) file_cursor: usize,
    pub(super) commit_subject: String,
    pub(super) commit_body: String,
    pub(super) pr_title: String,
    pub(super) pr_body: String,
    pub(super) writing_style: &'static str,
    pub(super) pr_template_detected: bool,
    pub(super) errand_fallback_notice: Option<String>,
    pub(super) editing: GitEditField,
    pub(super) run_state: GitRunState,
    pub(super) phases: Vec<ActionPhase>,
    pub(super) active_phase_idx: usize,
    pub(super) step_ticks: u16,
    pub(super) simulate_push_hook_failure: bool,
    pub(super) hook_output: Vec<String>,
    pub(super) hook_scroll: usize,
}

impl StackedGitState {
    pub(super) fn new(action: GitActionKind, simulate_fail: bool, errand_fallback: bool) -> Self {
        let (commit_subject, commit_body, pr_title, pr_body, notice) = if errand_fallback {
            (
                "chore: update src/tui/render.rs and 2 files".to_owned(),
                String::new(),
                "feat/pr-watches: 3 files changed".to_owned(),
                "## Summary\n\n- Update session PR status rendering and watch actions.\n".to_owned(),
                Some(
                    "Errand copy generation timed out — filled with deterministic fallback. Press r to regenerate or edit below."
                        .to_owned(),
                ),
            )
        } else {
            (
                "feat(tui): render compact PR badges and watch status in session chrome"
                    .to_owned(),
                "Adds width-safe PR status pills across Detailed, Balanced, and Compact\nsidebar rows and wires watch/unwatch toggles."
                    .to_owned(),
                "feat(tui): session PR workflows, status badges, and watch controls".to_owned(),
                "## Summary\n- Show compact PR & CI status across sidebar densities\n- Add server-side PR watch controls (checks | merged)\n- Wire stacked git actions with live hook streaming\n\n## Test plan\n- [ ] Verify narrow collapse at 105c and 84c\n- [ ] Verify pre-push hook retry without rollback"
                    .to_owned(),
                None,
            )
        };

        Self {
            action,
            feature_branch: false,
            feature_branch_name: "feat/tui-pr-workflows".to_owned(),
            draft_pr: false,
            base_branches: vec!["main", "release/0.9", "feat/forge-transport"],
            base_branch_idx: 0,
            select_files_mode: false,
            file_cursor: 0,
            commit_subject,
            commit_body,
            pr_title,
            pr_body,
            writing_style: "Conventional Commits",
            pr_template_detected: true,
            errand_fallback_notice: notice,
            editing: GitEditField::None,
            run_state: GitRunState::Configure,
            phases: Vec::new(),
            active_phase_idx: 0,
            step_ticks: 0,
            simulate_push_hook_failure: simulate_fail,
            hook_output: Vec::new(),
            hook_scroll: 0,
        }
    }

    pub(super) fn base_branch(&self) -> &'static str {
        self.base_branches[self.base_branch_idx % self.base_branches.len()]
    }

    pub(super) fn planned_phases(&self) -> Vec<PhaseName> {
        let mut p = Vec::new();
        if self.feature_branch {
            p.push(PhaseName::Branch);
        }
        if self.action.includes_commit() {
            p.push(PhaseName::Commit);
        }
        if self.action.includes_push() {
            p.push(PhaseName::Push);
        }
        if self.action.includes_pr() {
            p.push(PhaseName::CreatePr);
        }
        p
    }

    pub(super) fn start_run(&mut self, from_phase: Option<PhaseName>) {
        if let Some(resume) = from_phase {
            // Keep already-succeeded phases intact (no rollback per #1049)!
            if let Some(idx) = self.phases.iter().position(|p| p.name == resume) {
                for p in &mut self.phases[idx..] {
                    p.status = PhaseStatus::Pending;
                }
                self.phases[idx].status = PhaseStatus::Running;
                self.active_phase_idx = idx;
                self.step_ticks = 0;
                self.run_state = GitRunState::Running;
                self.simulate_push_hook_failure = false; // Retry succeeds cleanly.
                self.hook_output
                    .push(format!("--- retrying from {} (previous phases preserved) ---", resume.label()));
                self.hook_scroll = self.hook_output.len().saturating_sub(1);
                return;
            }
        }

        let phases: Vec<ActionPhase> = self
            .planned_phases()
            .into_iter()
            .enumerate()
            .map(|(i, name)| ActionPhase {
                name,
                status: if i == 0 {
                    PhaseStatus::Running
                } else {
                    PhaseStatus::Pending
                },
            })
            .collect();
        self.phases = phases;
        self.active_phase_idx = 0;
        self.step_ticks = 0;
        self.hook_output.clear();
        self.hook_scroll = 0;
        if self.phases.is_empty() {
            self.run_state = GitRunState::Succeeded;
        } else {
            self.run_state = GitRunState::Running;
            let first = self.phases[0].name.label();
            self.hook_output.push(format!("==> phase: {first}"));
        }
    }

    pub(super) fn regenerate_copy(&mut self) {
        self.errand_fallback_notice = None;
        self.commit_subject =
            "feat(tui): add session PR status pills, watch controls, and stacked git actions"
                .to_owned();
        self.commit_body =
            "Generated by errand (Conventional Commits) from 3 staged files.".to_owned();
        self.pr_title = "feat(tui): session PR status, links, watches, and git actions".to_owned();
        self.pr_body = "## Summary\n- Add terminal-width-safe PR status pills across sidebar densities\n- Wire server-side PR watch toggles (checks | merged)\n- Stream stacked git action phases and hook output live\n\n## Template\nPopulated from .github/PULL_REQUEST_TEMPLATE.md"
            .to_owned();
    }
}

#[derive(Clone, Debug)]
pub(super) struct CheckoutCandidate {
    pub(super) number: u32,
    pub(super) title: String,
    pub(super) author: String,
    pub(super) state: PrState,
    pub(super) head: String,
    pub(super) base: String,
    pub(super) ci: CiState,
    pub(super) is_fork: bool,
    pub(super) fork_owner: Option<String>,
    pub(super) maintainer_can_modify: bool,
    pub(super) existing_worktree: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CheckoutDestination {
    ReuseManagedWorktree,
    NewManagedWorktree,
    LocalCheckout,
}

#[derive(Clone, Debug)]
pub(super) struct CheckoutPrState {
    pub(super) input: String,
    pub(super) resolved: Option<CheckoutCandidate>,
    pub(super) destination: CheckoutDestination,
    pub(super) local_dirty: bool,
}

impl CheckoutPrState {
    pub(super) fn new(initial_ref: &str, local_dirty: bool) -> Self {
        let mut s = Self {
            input: initial_ref.to_owned(),
            resolved: None,
            destination: CheckoutDestination::NewManagedWorktree,
            local_dirty,
        };
        s.resolve_input();
        s
    }

    pub(super) fn resolve_input(&mut self) {
        let digits: String = self.input.chars().filter(|c| c.is_ascii_digit()).collect();
        let num = digits.parse::<u32>().ok();
        self.resolved = match num {
            Some(159) | None if self.input.trim().is_empty() || num == Some(159) => {
                Some(CheckoutCandidate {
                    number: 159,
                    title: "fix(pairing): preserve x-unknown-kinds fallback for forge errors"
                        .to_owned(),
                    author: "jake-tucker".to_owned(),
                    state: PrState::Open,
                    head: "fix/pairing-forge-fallback".to_owned(),
                    base: "main".to_owned(),
                    ci: CiState::Passing,
                    is_fork: false,
                    fork_owner: None,
                    maintainer_can_modify: true,
                    existing_worktree: Some("~/.shaman/worktrees/shaman/pr-159".to_owned()),
                })
            }
            Some(164) => Some(CheckoutCandidate {
                number: 164,
                title: "feat(tui): support OSC-8 hyperlinks in issue comments".to_owned(),
                author: "maya-chen".to_owned(),
                state: PrState::Open,
                head: "maya-chen:feat/osc8-comments".to_owned(),
                base: "main".to_owned(),
                ci: CiState::Running,
                is_fork: true,
                fork_owner: Some("maya-chen/shaman".to_owned()),
                maintainer_can_modify: true,
                existing_worktree: None,
            }),
            Some(171) => Some(CheckoutCandidate {
                number: 171,
                title: "docs(adr): clarify GitHub Enterprise Server planning status fallback"
                    .to_owned(),
                author: "external-contrib".to_owned(),
                state: PrState::Draft,
                head: "external-contrib:docs/ghes-status".to_owned(),
                base: "main".to_owned(),
                ci: CiState::Failing,
                is_fork: true,
                fork_owner: Some("external-contrib/shaman".to_owned()),
                maintainer_can_modify: false,
                existing_worktree: None,
            }),
            Some(n) => Some(CheckoutCandidate {
                number: n,
                title: format!("feat(forge): pull request #{n} resolved via GitHub"),
                author: "jake-tucker".to_owned(),
                state: PrState::Open,
                head: format!("feat/pr-{n}"),
                base: "main".to_owned(),
                ci: CiState::Passing,
                is_fork: false,
                fork_owner: None,
                maintainer_can_modify: true,
                existing_worktree: None,
            }),
            None => None,
        };

        if let Some(ref cand) = self.resolved {
            if cand.existing_worktree.is_some() {
                self.destination = CheckoutDestination::ReuseManagedWorktree;
            } else if self.destination == CheckoutDestination::ReuseManagedWorktree {
                self.destination = CheckoutDestination::NewManagedWorktree;
            }
        }
    }

    pub(super) fn cycle_destination(&mut self) {
        let has_reuse = self
            .resolved
            .as_ref()
            .and_then(|c| c.existing_worktree.as_ref())
            .is_some();
        self.destination = match self.destination {
            CheckoutDestination::ReuseManagedWorktree => CheckoutDestination::NewManagedWorktree,
            CheckoutDestination::NewManagedWorktree => CheckoutDestination::LocalCheckout,
            CheckoutDestination::LocalCheckout => {
                if has_reuse {
                    CheckoutDestination::ReuseManagedWorktree
                } else {
                    CheckoutDestination::NewManagedWorktree
                }
            }
        };
    }
}

#[derive(Clone, Debug)]
pub(super) struct WorktreeSelectorState {
    pub(super) selected: usize,
    pub(super) entries: Vec<WorktreeRow>,
}

#[derive(Clone, Debug)]
pub(super) enum WorktreeRow {
    Current { branch: String, path: String },
    Managed { branch: String, path: String, dirty: bool },
    NewWorktree,
    CheckoutPr,
}

impl WorktreeSelectorState {
    pub(super) fn new(current_branch: &str) -> Self {
        Self {
            selected: 0,
            entries: vec![
                WorktreeRow::Current {
                    branch: current_branch.to_owned(),
                    path: "~/Projects/shaman".to_owned(),
                },
                WorktreeRow::Managed {
                    branch: "fix/pairing-forge-fallback".to_owned(),
                    path: "~/.shaman/worktrees/shaman/pr-159".to_owned(),
                    dirty: false,
                },
                WorktreeRow::Managed {
                    branch: "feat/github-rate-limit".to_owned(),
                    path: "~/.shaman/worktrees/shaman/rate-limit".to_owned(),
                    dirty: true,
                },
                WorktreeRow::NewWorktree,
                WorktreeRow::CheckoutPr,
            ],
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct LandingState {
    pub(super) workspace: String,
    pub(super) worktree_path: String,
    pub(super) branch: String,
    pub(super) pending_pr_number: Option<u32>,
    pub(super) pending_pr_title: String,
    pub(super) fork_note: Option<String>,
    pub(super) prompt: String,
}

#[derive(Clone, Debug)]
pub(super) struct LinkInputState {
    pub(super) input: String,
    pub(super) kind_is_pr: bool,
}

#[derive(Clone, Debug)]
pub(super) enum Overlay {
    Links,
    GitActions,
    WorktreeSelector(WorktreeSelectorState),
    CheckoutPr(CheckoutPrState),
    LinkInput(LinkInputState),
    Help,
}

#[derive(Clone, Debug)]
pub(in crate::tui) enum ClickAction {
    VariantPrev,
    VariantNext,
    DensityNext,
    ScenarioNext,
    WidthNext,
    ThemeNext,
    ToggleHelp,
    SelectSidebarSession(usize),
    OpenLinks,
    OpenGitActions,
    OpenWorktreeSelector,
    OpenCheckoutPr,
    OpenLinkInput,
    ToggleWatch(usize),
    ToggleWatchUntil(usize),
    ToggleChecks(usize),
    UnlinkPr(usize),
    UnlinkIssue(usize),
    SelectGitTab(GitActionKind),
    ToggleFeatureBranch,
    ToggleDraftPr,
    CycleBaseBranch,
    ToggleFileScope,
    ToggleFileSelection(usize),
    RegenerateCopy,
    RunGitAction,
    CancelGitAction,
    RetryGitAction,
    ToggleDockLinks,
    ToggleDockGit,
    CloseOverlay,
    FocusAsideRow(usize),
    DetachLandingPr,
    SubmitLanding,
}

#[derive(Clone, Debug)]
pub(super) struct HitTarget {
    pub(super) area: Rect,
    pub(super) action: ClickAction,
}

#[derive(Clone, Debug)]
pub(in crate::tui) struct ProtoState {
    pub(in crate::tui) variant: Variant,
    pub(in crate::tui) density: SidebarDensity,
    pub(super) width_sim: WidthSim,
    pub(super) theme_preset: ThemePreset,
    pub(super) scenario: Scenario,
    pub(super) host_view: HostView,
    pub(super) focus: FocusPane,
    pub(super) sidebar_open: bool,
    pub(super) aside_open: bool,
    pub(in crate::tui) dock_drawer: DockDrawer,
    pub(super) leader_pending: bool,
    pub(in crate::tui) tick: usize,

    pub(in crate::tui) sessions: Vec<SidebarSession>,
    pub(in crate::tui) active_session_idx: usize,
    pub(super) sidebar_cursor: usize,

    pub(in crate::tui) linked_prs: Vec<LinkedPr>,
    pub(in crate::tui) linked_issues: Vec<LinkedIssue>,
    pub(super) links_cursor: usize,

    pub(super) subagents: Vec<SubagentEntry>,
    pub(super) changed_files: Vec<ChangedFile>,
    pub(in crate::tui) aside_cursor: usize,

    pub(super) busy_sibling_session: Option<String>,
    pub(super) unpushed_commits: u8,
    pub(super) composer_input: String,

    pub(in crate::tui) git_state: StackedGitState,
    pub(in crate::tui) overlay: Option<Overlay>,
    pub(in crate::tui) landing: Option<LandingState>,

    pub(super) toast: Option<(String, u8)>,
    pub(in crate::tui) hits: Vec<HitTarget>,
}

impl ProtoState {
    pub(super) fn new(variant: Variant, density: SidebarDensity) -> Self {
        let mut s = Self {
            variant,
            density,
            width_sim: WidthSim::Full,
            theme_preset: ThemePreset::Configured,
            scenario: Scenario::ActivePrHolding,
            host_view: HostView::Session,
            focus: FocusPane::Composer,
            sidebar_open: true,
            aside_open: true,
            dock_drawer: DockDrawer::Collapsed,
            leader_pending: false,
            tick: 0,
            sessions: Vec::new(),
            active_session_idx: 0,
            sidebar_cursor: 0,
            linked_prs: Vec::new(),
            linked_issues: Vec::new(),
            links_cursor: 0,
            subagents: Vec::new(),
            changed_files: Vec::new(),
            aside_cursor: 0,
            busy_sibling_session: None,
            unpushed_commits: 0,
            composer_input: String::new(),
            git_state: StackedGitState::new(GitActionKind::CommitPush, false, false),
            overlay: None,
            landing: None,
            toast: None,
            hits: Vec::new(),
        };
        s.apply_scenario(Scenario::ActivePrHolding);
        s
    }

    pub(in crate::tui) fn record_hit(&mut self, area: Rect, action: ClickAction) {
        if area.width > 0 && area.height > 0 {
            self.hits.push(HitTarget { area, action });
        }
    }

    pub(super) fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), 32));
    }

    pub(super) fn active_session(&self) -> &SidebarSession {
        &self.sessions[self.active_session_idx.min(self.sessions.len().saturating_sub(1))]
    }

    pub(super) fn active_session_mut(&mut self) -> &mut SidebarSession {
        let idx = self
            .active_session_idx
            .min(self.sessions.len().saturating_sub(1));
        &mut self.sessions[idx]
    }

    pub(super) fn dirty_count(&self) -> usize {
        self.changed_files.len()
    }

    /// Context-aware smart primary Git action (matching Desktop #1061 / T3).
    pub(super) fn smart_git_action(&self) -> GitActionKind {
        let has_open_pr = self
            .linked_prs
            .iter()
            .any(|p| matches!(p.state, PrState::Open | PrState::Draft));
        let dirty = self.dirty_count() > 0;
        if dirty && has_open_pr {
            GitActionKind::CommitPush
        } else if dirty && !has_open_pr {
            GitActionKind::CommitPushPr
        } else if !dirty && self.unpushed_commits > 0 {
            GitActionKind::Push
        } else if !has_open_pr {
            GitActionKind::CreatePr
        } else {
            GitActionKind::CommitPush
        }
    }

    pub(super) fn primary_pr(&self) -> Option<&LinkedPr> {
        self.linked_prs.first()
    }

    pub(super) fn total_links_count(&self) -> usize {
        self.linked_prs.len() + self.linked_issues.len()
    }

    pub(super) fn is_holding_monitoring(&self) -> bool {
        self.linked_prs
            .iter()
            .any(|p| p.watch.active && p.watch.holding)
    }

    pub(super) fn sync_active_session_badge(&mut self) {
        let primary = self.linked_prs.first().cloned();
        let unpushed = self.unpushed_commits;
        let dirty = self.changed_files.len() as u8;
        let holding = self.is_holding_monitoring();
        let sess = self.active_session_mut();
        sess.unpushed_commits = unpushed;
        sess.dirty_files = dirty;
        if let Some(pr) = primary {
            sess.pr_number = Some(pr.number);
            sess.pr_title = Some(pr.title);
            sess.pr_state = Some(pr.state);
            sess.pr_ci = pr.ci;
            sess.watch_active = pr.watch.active;
            sess.watch_holding = pr.watch.active && pr.watch.holding;
            sess.watch_until = pr.watch.until;
            if sess.activity != SessionActivity::Settled {
                sess.activity = if holding {
                    SessionActivity::Monitoring
                } else {
                    SessionActivity::Idle
                };
            }
        } else {
            sess.pr_number = None;
            sess.pr_title = None;
            sess.pr_state = None;
            sess.pr_ci = CiState::None;
            sess.watch_active = false;
            sess.watch_holding = false;
            if sess.activity == SessionActivity::Monitoring {
                sess.activity = SessionActivity::Idle;
            }
        }
    }

    pub(in crate::tui) fn session_by_id(&self, id: SessionId) -> Option<&SidebarSession> {
        self.sessions.iter().find(|s| s.session_id == id)
    }

    pub(super) fn apply_scenario(&mut self, scenario: Scenario) {
        self.scenario = scenario;
        self.host_view = HostView::Session;
        self.overlay = None;
        self.dock_drawer = DockDrawer::Collapsed;
        self.links_cursor = 0;
        self.aside_cursor = 0;
        self.busy_sibling_session = None;

        let sid = |n: u128| {
            SessionId::from_uuid(uuid::Uuid::from_u128(
                0x1063_0000_0000_0000_0000_0000_0000_0000 + n,
            ))
        };

        // Baseline rich Sidebar roster showing all densities & badge shapes at once.
        self.sessions = vec![
            SidebarSession {
                session_id: sid(1),
                id: "s-active",
                title: "Session PR workflows & watch UX".to_owned(),
                workspace: "shaman".to_owned(),
                branch: "feat/tui-pr-workflows".to_owned(),
                age: "2m".to_owned(),
                activity: SessionActivity::Monitoring,
                pr_number: Some(142),
                pr_title: Some("feat(tui): session PR workflows & watches".to_owned()),
                pr_state: Some(PrState::Open),
                pr_ci: CiState::Running,
                watch_active: true,
                watch_holding: true,
                watch_until: WatchUntil::Checks,
                unpushed_commits: 1,
                dirty_files: 3,
            },
            SidebarSession {
                session_id: sid(2),
                id: "s-quiet",
                title: "GitHub ETag conditional polling".to_owned(),
                workspace: "shaman".to_owned(),
                branch: "feat/github-etag-cache".to_owned(),
                age: "14m".to_owned(),
                activity: SessionActivity::Idle,
                pr_number: Some(149),
                pr_title: Some("feat(forge): 304 conditional ETag cache".to_owned()),
                pr_state: Some(PrState::Open),
                pr_ci: CiState::Passing,
                watch_active: true,
                watch_holding: false,
                watch_until: WatchUntil::Merged,
                unpushed_commits: 0,
                dirty_files: 0,
            },
            SidebarSession {
                session_id: sid(3),
                id: "s-draft",
                title: "Jira-ready issue tracker schema".to_owned(),
                workspace: "shaman".to_owned(),
                branch: "feat/issue-tracker-core".to_owned(),
                age: "38m".to_owned(),
                activity: SessionActivity::Working,
                pr_number: Some(151),
                pr_title: Some("wip(issues): tracker trait & sqlite links".to_owned()),
                pr_state: Some(PrState::Draft),
                pr_ci: CiState::Failing,
                watch_active: false,
                watch_holding: false,
                watch_until: WatchUntil::Checks,
                unpushed_commits: 0,
                dirty_files: 2,
            },
            SidebarSession {
                session_id: sid(4),
                id: "s-unlinked",
                title: "Audit rate-limit backoff jitter".to_owned(),
                workspace: "shaman".to_owned(),
                branch: "fix/backoff-jitter".to_owned(),
                age: "1h".to_owned(),
                activity: SessionActivity::Idle,
                pr_number: None,
                pr_title: None,
                pr_state: None,
                pr_ci: CiState::None,
                watch_active: false,
                watch_holding: false,
                watch_until: WatchUntil::Checks,
                unpushed_commits: 2,
                dirty_files: 3,
            },
            SidebarSession {
                session_id: sid(5),
                id: "s-settled-1",
                title: "Broker forge tool annotations".to_owned(),
                workspace: "shaman".to_owned(),
                branch: "feat/broker-forge-tools".to_owned(),
                age: "3h".to_owned(),
                activity: SessionActivity::Settled,
                pr_number: Some(138),
                pr_title: Some("feat(broker): PR, CI, and issue tools".to_owned()),
                pr_state: Some(PrState::Merged),
                pr_ci: CiState::Passing,
                watch_active: false,
                watch_holding: false,
                watch_until: WatchUntil::Checks,
                unpushed_commits: 0,
                dirty_files: 0,
            },
            SidebarSession {
                session_id: sid(6),
                id: "s-settled-2",
                title: "Fix WSL2 route classification".to_owned(),
                workspace: "shaman".to_owned(),
                branch: "fix/wsl-admin-routes".to_owned(),
                age: "1d".to_owned(),
                activity: SessionActivity::Settled,
                pr_number: Some(131),
                pr_title: Some("fix(wsl): classify /v1/wsl as administration".to_owned()),
                pr_state: Some(PrState::Closed),
                pr_ci: CiState::None,
                watch_active: false,
                watch_holding: false,
                watch_until: WatchUntil::Checks,
                unpushed_commits: 0,
                dirty_files: 0,
            },
        ];

        self.subagents = vec![
            SubagentEntry {
                name: "Codebase researcher".to_owned(),
                role: "inspect aside.rs & sidebar.rs".to_owned(),
                working: false,
                elapsed: "42s".to_owned(),
            },
            SubagentEntry {
                name: "Wire verifier".to_owned(),
                role: "check pairing-wire.json schema".to_owned(),
                working: true,
                elapsed: "18s".to_owned(),
            },
        ];

        self.changed_files = vec![
            ChangedFile {
                path: "src/tui/sidebar.rs".to_owned(),
                status: "M",
                insertions: 64,
                deletions: 12,
                selected: true,
            },
            ChangedFile {
                path: "src/tui/render.rs".to_owned(),
                status: "M",
                insertions: 48,
                deletions: 9,
                selected: true,
            },
            ChangedFile {
                path: "crates/shaman-client-model/src/pr.rs".to_owned(),
                status: "A",
                insertions: 185,
                deletions: 0,
                selected: false,
            },
        ];

        self.active_session_idx = 0;
        self.sidebar_cursor = 0;

        match scenario {
            Scenario::ActivePrHolding => {
                self.unpushed_commits = 1;
                self.linked_prs = vec![LinkedPr {
                    number: 142,
                    title: "feat(tui): session PR workflows, status badges, and watches".to_owned(),
                    repo: "jake-tucker/shaman".to_owned(),
                    head: "feat/tui-pr-workflows".to_owned(),
                    base: "main".to_owned(),
                    state: PrState::Open,
                    ci: CiState::Running,
                    review_summary: "1 approval · review clean".to_owned(),
                    mergeable_summary: "Mergeable · up to date".to_owned(),
                    checks: vec![
                        CiCheckRow {
                            name: "cargo clippy (macos-arm64)".to_owned(),
                            state: CiState::Passing,
                            detail: "1m 42s".to_owned(),
                        },
                        CiCheckRow {
                            name: "cargo nextest (ubuntu-latest)".to_owned(),
                            state: CiState::Running,
                            detail: "running 2m 11s".to_owned(),
                        },
                        CiCheckRow {
                            name: "pairing-wire schema check".to_owned(),
                            state: CiState::Passing,
                            detail: "28s".to_owned(),
                        },
                    ],
                    checks_expanded: true,
                    watch: WatchState {
                        active: true,
                        until: WatchUntil::Checks,
                        holding: true,
                        age_label: "2m".to_owned(),
                        last_checked: "12s ago".to_owned(),
                    },
                    source: "created",
                }];
                self.linked_issues = vec![LinkedIssue {
                    key: "#1050".to_owned(),
                    title: "Decide server-side PR watches and Watch/Monitoring reconciliation"
                        .to_owned(),
                    state: "In progress".to_owned(),
                    repo: "jake-tucker/shaman".to_owned(),
                    source: "manual",
                }];
                self.git_state = StackedGitState::new(GitActionKind::CommitPush, false, false);
            }
            Scenario::QuietWatchAhead => {
                self.changed_files.clear();
                self.unpushed_commits = 2;
                self.linked_prs = vec![LinkedPr {
                    number: 142,
                    title: "feat(tui): session PR workflows, status badges, and watches".to_owned(),
                    repo: "jake-tucker/shaman".to_owned(),
                    head: "feat/tui-pr-workflows".to_owned(),
                    base: "main".to_owned(),
                    state: PrState::Open,
                    ci: CiState::Passing,
                    review_summary: "Approved by jake-tucker".to_owned(),
                    mergeable_summary: "Ready to merge".to_owned(),
                    checks: vec![
                        CiCheckRow {
                            name: "cargo clippy (all targets)".to_owned(),
                            state: CiState::Passing,
                            detail: "1m 38s".to_owned(),
                        },
                        CiCheckRow {
                            name: "cargo nextest (3 platforms)".to_owned(),
                            state: CiState::Passing,
                            detail: "3m 19s".to_owned(),
                        },
                    ],
                    checks_expanded: false,
                    watch: WatchState {
                        active: true,
                        until: WatchUntil::Merged,
                        holding: false,
                        age_label: "14m".to_owned(),
                        last_checked: "4m ago".to_owned(),
                    },
                    source: "created",
                }];
                self.linked_issues.clear();
                self.git_state = StackedGitState::new(GitActionKind::Push, false, false);
            }
            Scenario::NoPrDirty => {
                self.unpushed_commits = 2;
                self.linked_prs.clear();
                self.linked_issues = vec![LinkedIssue {
                    key: "#1048".to_owned(),
                    title: "Jira-ready Issue Tracker domain model and GitHub backend".to_owned(),
                    state: "Open".to_owned(),
                    repo: "jake-tucker/shaman".to_owned(),
                    source: "created",
                }];
                self.git_state = StackedGitState::new(GitActionKind::CommitPushPr, false, false);
            }
            Scenario::SharedCheckoutBusy => {
                self.unpushed_commits = 1;
                self.busy_sibling_session = Some("Audit rate-limit backoff jitter".to_owned());
                self.sessions[3].activity = SessionActivity::Working;
                self.linked_prs = vec![LinkedPr {
                    number: 142,
                    title: "feat(tui): session PR workflows, status badges, and watches".to_owned(),
                    repo: "jake-tucker/shaman".to_owned(),
                    head: "feat/tui-pr-workflows".to_owned(),
                    base: "main".to_owned(),
                    state: PrState::Open,
                    ci: CiState::Passing,
                    review_summary: "Review requested".to_owned(),
                    mergeable_summary: "Mergeable".to_owned(),
                    checks: vec![CiCheckRow {
                        name: "cargo nextest".to_owned(),
                        state: CiState::Passing,
                        detail: "2m 04s".to_owned(),
                    }],
                    checks_expanded: false,
                    watch: WatchState {
                        active: false,
                        until: WatchUntil::Checks,
                        holding: false,
                        age_label: "0m".to_owned(),
                        last_checked: "just now".to_owned(),
                    },
                    source: "manual",
                }];
                self.linked_issues.clear();
                self.git_state = StackedGitState::new(GitActionKind::CommitPush, false, false);
                self.overlay = Some(Overlay::GitActions);
            }
            Scenario::HookFailFallback => {
                self.unpushed_commits = 0;
                self.linked_prs.clear();
                self.linked_issues.clear();
                self.git_state = StackedGitState::new(GitActionKind::CommitPushPr, true, true);
                self.overlay = Some(Overlay::GitActions);
            }
            Scenario::MergedSettled => {
                self.changed_files.clear();
                self.unpushed_commits = 0;
                self.active_session_idx = 4;
                self.sidebar_cursor = 4;
                self.linked_prs = vec![LinkedPr {
                    number: 138,
                    title: "feat(broker): PR, CI, and issue Broker tools".to_owned(),
                    repo: "jake-tucker/shaman".to_owned(),
                    head: "feat/broker-forge-tools".to_owned(),
                    base: "main".to_owned(),
                    state: PrState::Merged,
                    ci: CiState::Passing,
                    review_summary: "Merged by jake-tucker · 3h ago".to_owned(),
                    mergeable_summary: "Branch shipped by merged PR".to_owned(),
                    checks: vec![CiCheckRow {
                        name: "all checks (6/6)".to_owned(),
                        state: CiState::Passing,
                        detail: "4m 10s".to_owned(),
                    }],
                    checks_expanded: false,
                    watch: WatchState {
                        active: false,
                        until: WatchUntil::Merged,
                        holding: false,
                        age_label: "ended".to_owned(),
                        last_checked: "3h ago".to_owned(),
                    },
                    source: "created",
                }];
                self.linked_issues = vec![LinkedIssue {
                    key: "#1051".to_owned(),
                    title: "Broker PR, CI, and Issue tool contract".to_owned(),
                    state: "Closed".to_owned(),
                    repo: "jake-tucker/shaman".to_owned(),
                    source: "agent",
                }];
                self.git_state = StackedGitState::new(GitActionKind::Push, false, false);
            }
        }

        self.sync_active_session_badge();
    }

    pub(super) fn tick_advance(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        if let Some((_, ttl)) = &mut self.toast {
            if *ttl == 0 {
                self.toast = None;
            } else {
                *ttl -= 1;
            }
        }

        if self.git_state.run_state == GitRunState::Running {
            self.advance_git_action_tick();
        }
    }

    fn advance_git_action_tick(&mut self) {
        self.git_state.step_ticks += 1;
        let idx = self.git_state.active_phase_idx;
        if idx >= self.git_state.phases.len() {
            self.git_state.run_state = GitRunState::Succeeded;
            return;
        }
        let phase = self.git_state.phases[idx].name;
        let t = self.git_state.step_ticks;

        match phase {
            PhaseName::Branch => {
                if t == 2 {
                    let b = self.git_state.feature_branch_name.clone();
                    self.git_state
                        .hook_output
                        .push(format!("git checkout -b {b}"));
                } else if t >= 6 {
                    self.git_state.phases[idx].status = PhaseStatus::Succeeded;
                    let b = self.git_state.feature_branch_name.clone();
                    self.active_session_mut().branch = b;
                    self.advance_to_next_phase();
                }
            }
            PhaseName::Commit => {
                if t == 2 {
                    if self.git_state.select_files_mode {
                        let count = self.changed_files.iter().filter(|f| f.selected).count();
                        self.git_state.hook_output.push(format!(
                            "staging {count} selected file(s) via isolated temp GIT_INDEX_FILE..."
                        ));
                    } else {
                        self.git_state
                            .hook_output
                            .push("git add -A (3 files)".to_owned());
                    }
                } else if t == 5 {
                    self.git_state
                        .hook_output
                        .push("[pre-commit] running cargo fmt --check...".to_owned());
                } else if t == 9 {
                    self.git_state
                        .hook_output
                        .push("[pre-commit] formatting ok (0.4s)".to_owned());
                } else if t >= 12 {
                    self.git_state
                        .hook_output
                        .push("[feat/tui-pr-workflows 9c4e21a] committed cleanly".to_owned());
                    self.git_state.phases[idx].status = PhaseStatus::Succeeded;
                    if self.git_state.select_files_mode {
                        self.changed_files.retain(|f| !f.selected);
                    } else {
                        self.changed_files.clear();
                    }
                    self.unpushed_commits = self.unpushed_commits.saturating_add(1);
                    self.sync_active_session_badge();
                    self.advance_to_next_phase();
                }
            }
            PhaseName::Push => {
                if t == 2 {
                    self.git_state
                        .hook_output
                        .push("[pre-push] running cargo clippy --all-targets...".to_owned());
                } else if t == 7 {
                    self.git_state
                        .hook_output
                        .push("[pre-push] checking shaman-pairing-wire schema...".to_owned());
                } else if t == 11 && self.git_state.simulate_push_hook_failure {
                    self.git_state.hook_output.push(
                        "[pre-push] error: clippy warning in src/tui/render.rs:412 (unused mut)"
                            .to_owned(),
                    );
                    self.git_state.hook_output.push(
                        "error: failed to push some refs (hook exited 1) — earlier phases kept intact"
                            .to_owned(),
                    );
                    self.git_state.phases[idx].status = PhaseStatus::Failed;
                    self.git_state.run_state = GitRunState::Failed {
                        failed_phase: PhaseName::Push,
                    };
                    self.set_toast("Push hook failed — press r to retry from Push (commit kept)");
                } else if t >= 14 {
                    self.git_state
                        .hook_output
                        .push("To github.com:jake-tucker/shaman.git".to_owned());
                    self.git_state
                        .hook_output
                        .push("   4a81f02..9c4e21a  feat/tui-pr-workflows -> feat/tui-pr-workflows".to_owned());
                    self.git_state.phases[idx].status = PhaseStatus::Succeeded;
                    self.unpushed_commits = 0;
                    self.sync_active_session_badge();
                    self.advance_to_next_phase();
                }
            }
            PhaseName::CreatePr => {
                if t == 3 {
                    let draft = if self.git_state.draft_pr {
                        " (draft)"
                    } else {
                        ""
                    };
                    self.git_state.hook_output.push(format!(
                        "POST /repos/jake-tucker/shaman/pulls -> base:{}{draft}",
                        self.git_state.base_branch()
                    ));
                } else if t >= 9 {
                    self.git_state
                        .hook_output
                        .push("Created PR #175 and auto-linked to this session (source: created)".to_owned());
                    self.git_state.phases[idx].status = PhaseStatus::Succeeded;
                    if !self.linked_prs.iter().any(|p| p.number == 175) {
                        self.linked_prs.insert(
                            0,
                            LinkedPr {
                                number: 175,
                                title: self.git_state.pr_title.clone(),
                                repo: "jake-tucker/shaman".to_owned(),
                                head: self.active_session().branch.clone(),
                                base: self.git_state.base_branch().to_owned(),
                                state: if self.git_state.draft_pr {
                                    PrState::Draft
                                } else {
                                    PrState::Open
                                },
                                ci: CiState::Running,
                                review_summary: "Review pending".to_owned(),
                                mergeable_summary: "Mergeable".to_owned(),
                                checks: vec![CiCheckRow {
                                    name: "CI checks starting".to_owned(),
                                    state: CiState::Running,
                                    detail: "queued".to_owned(),
                                }],
                                checks_expanded: false,
                                watch: WatchState {
                                    active: false,
                                    until: WatchUntil::Checks,
                                    holding: false,
                                    age_label: "0m".to_owned(),
                                    last_checked: "just now".to_owned(),
                                },
                                source: "created",
                            },
                        );
                    }
                    self.sync_active_session_badge();
                    self.advance_to_next_phase();
                }
            }
        }
        self.git_state.hook_scroll = self.git_state.hook_output.len().saturating_sub(1);
    }

    fn advance_to_next_phase(&mut self) {
        let next = self.git_state.active_phase_idx + 1;
        if next >= self.git_state.phases.len() {
            self.git_state.run_state = GitRunState::Succeeded;
            self.set_toast(format!("{} completed", self.git_state.action.label()));
        } else {
            self.git_state.active_phase_idx = next;
            self.git_state.step_ticks = 0;
            self.git_state.phases[next].status = PhaseStatus::Running;
            let label = self.git_state.phases[next].name.label();
            self.git_state
                .hook_output
                .push(format!("==> phase: {label}"));
        }
    }

    pub(super) fn cancel_git_action(&mut self) {
        if self.git_state.run_state == GitRunState::Running {
            let idx = self.git_state.active_phase_idx;
            if let Some(p) = self.git_state.phases.get_mut(idx) {
                p.status = PhaseStatus::Cancelled;
            }
            self.git_state
                .hook_output
                .push("cancelled by user (SIGINT sent to hook process group)".to_owned());
            self.git_state.run_state = GitRunState::Cancelled;
            self.set_toast("Git action cancelled — completed phases left intact");
        }
    }

    pub(super) fn toggle_watch(&mut self, pr_idx: usize) {
        let Some(pr) = self.linked_prs.get_mut(pr_idx) else {
            return;
        };
        if matches!(pr.state, PrState::Merged | PrState::Closed) {
            let msg = format!(
                "PR #{} is already {}",
                pr.number,
                pr.state.label().to_lowercase()
            );
            self.set_toast(msg);
            return;
        }
        pr.watch.active = !pr.watch.active;
        if pr.watch.active {
            pr.watch.holding = pr.ci == CiState::Running || pr.watch.until == WatchUntil::Checks;
            pr.watch.age_label = "0m".to_owned();
            pr.watch.last_checked = "just now".to_owned();
            let msg = format!(
                "Watching PR #{} until {} ({})",
                pr.number,
                pr.watch.until.label(),
                if pr.watch.holding {
                    "holding monitoring"
                } else {
                    "quiet background"
                }
            );
            self.sync_active_session_badge();
            self.set_toast(msg);
        } else {
            pr.watch.holding = false;
            let num = pr.number;
            self.sync_active_session_badge();
            self.set_toast(format!("Stopped watching PR #{num}"));
        }
    }

    pub(super) fn toggle_watch_until(&mut self, pr_idx: usize) {
        let Some(pr) = self.linked_prs.get_mut(pr_idx) else {
            return;
        };
        pr.watch.until = pr.watch.until.toggle();
        if pr.watch.active {
            // Watching `checks` holds Monitoring while checks run; watching `merged` after checks pass is quiet.
            pr.watch.holding = match pr.watch.until {
                WatchUntil::Checks => true,
                WatchUntil::Merged => pr.ci == CiState::Running,
            };
        }
        let msg = format!(
            "PR #{} watch target -> until: {}",
            pr.number,
            pr.watch.until.label()
        );
        self.sync_active_session_badge();
        self.set_toast(msg);
    }

    pub(super) fn is_commit_blocked_by_sibling(&self) -> Option<&str> {
        if self.git_state.action.includes_commit() || self.git_state.feature_branch {
            self.busy_sibling_session.as_deref()
        } else {
            None
        }
    }

    pub(super) fn open_git_actions(&mut self, preset: Option<GitActionKind>) {
        let action = preset.unwrap_or_else(|| self.smart_git_action());
        if self.git_state.run_state != GitRunState::Running {
            let sim_fail = self.scenario == Scenario::HookFailFallback;
            let fallback = self.scenario == Scenario::HookFailFallback;
            self.git_state = StackedGitState::new(action, sim_fail, fallback);
        } else {
            self.git_state.action = action;
        }
        if self.variant == Variant::C && self.overlay.is_none() {
            self.dock_drawer = DockDrawer::GitActions;
            self.focus = FocusPane::Dock;
        } else {
            self.overlay = Some(Overlay::GitActions);
        }
    }

    pub(super) fn open_links_surface(&mut self, effective_cols: u16) {
        let aside_visible = self.aside_open && effective_cols >= ASIDE_MIN_COLS;
        match self.variant {
            Variant::A => {
                self.overlay = Some(Overlay::Links);
            }
            Variant::B => {
                if aside_visible {
                    self.focus = FocusPane::Aside;
                    // Jump cursor to the first Links row in Aside.
                    self.aside_cursor = self.subagents.len();
                    self.set_toast("Focused Aside links (w: watch · u: until · e: checks · a: link)");
                } else {
                    self.overlay = Some(Overlay::Links);
                }
            }
            Variant::C => {
                if self.dock_drawer == DockDrawer::Links {
                    self.dock_drawer = DockDrawer::Collapsed;
                    self.focus = FocusPane::Composer;
                } else {
                    self.dock_drawer = DockDrawer::Links;
                    self.focus = FocusPane::Dock;
                }
            }
        }
    }
}
