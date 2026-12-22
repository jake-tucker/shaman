//! Worktree Selector state: choosing an existing Worktree or asking Shaman to
//! create a new one, and previewing and confirming the removal of a linked
//! Worktree. These are Server readings, never local Git operations. Shared
//! between the TUI and the desktop app (ADR-0084).

use std::path::PathBuf;

use shaman_protocol::{
    CheckoutBranchOutcome, CheckoutId, CheckoutKind, CheckoutRemovalPreview, CheckoutRemovalTarget,
    CheckoutSummary, ExecutionDirectoryStatus, Origin, RemoveCheckoutRequest, RemoveCheckoutResult,
    ResolvedWorkspace, SourceControlAvailability, SourceControlCapability, WorkspacePaths,
};

use crate::{
    checkouts_and_paths::{
        CheckoutStateForm, CheckoutStateLabel, CheckoutStateReading, CheckoutsAndPaths,
    },
    destination::DestinationPurpose,
    landing::Landing,
};

/// Identity of one Worktree removal preview or removal request, told apart
/// from every other so stale answers land nowhere.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct CheckoutRemovalId(u64);

/// What a row stands for. The Worktree the reader is already in is one of the
/// Worktrees rather than an entry of its own, so choosing it is choosing a
/// Checkout like any other and the purpose decides it has nowhere to go.
#[derive(Clone, Debug)]
pub enum WorktreeChoice {
    Checkout(Box<CheckoutSummary>),
    New,
}

/// What choosing the row the reader is on does.
#[derive(Clone, Debug)]
pub enum WorktreePickerRow {
    Worktree(WorktreeChoice),
    /// Opens the checking out of a pull request to begin a Session on.
    PullRequest,
    /// Opens the Workspace Picker, in the Move picker.
    AnotherWorkspace,
    /// Opens the Directory Browser, in the Move picker.
    Browse,
}

/// What a Worktree removal command asks of the Landing's Server.
#[derive(Clone, Debug)]
pub enum WorktreeRemovalAsk {
    /// Inspect the linked Worktree and return its removal preview.
    Preview {
        request_id: CheckoutRemovalId,
        target: Box<CheckoutRemovalTarget>,
    },
    /// Carry out the confirmed removal of the previewed Worktree.
    Remove {
        request_id: CheckoutRemovalId,
        request: Box<RemoveCheckoutRequest>,
    },
}

/// One row of the Worktree Selector as a Client draws it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorktreeRowReading {
    New {
        available: bool,
        label: String,
    },
    PullRequest,
    Checkout {
        checkout_id: CheckoutId,
        current: bool,
        linked: bool,
        unavailable: bool,
        glyph: Option<char>,
        state: Option<CheckoutStateLabel>,
        location: String,
    },
    AnotherWorkspace,
    Browse,
}

/// The Worktree removal confirmation preview, projected into the lines and
/// action gates both Clients present.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckoutRemovalReading {
    pub heading: String,
    pub location: String,
    pub sessions: String,
    pub pending_moves: Option<String>,
    pub files: String,
    pub ignored_warning: Option<&'static str>,
    pub lock: Option<String>,
    pub submodules_warning: Option<&'static str>,
    pub branch: String,
    pub can_remove: bool,
    pub can_force_remove: bool,
    pub requires_force: bool,
    pub blocked: Option<&'static str>,
    pub removing: bool,
}

impl CheckoutRemovalReading {
    pub fn of(
        preview: &CheckoutRemovalPreview,
        origin: &Origin,
        paths: Option<&WorkspacePaths>,
        removing: bool,
    ) -> Self {
        let server = match origin {
            Origin::Local => "Local server",
            Origin::Remote(alias) => alias.as_str(),
        };
        let location = paths.map_or_else(
            || preview.target.checkout.root.to_string_lossy().into_owned(),
            |paths| paths.label(&preview.target.checkout.root),
        );
        let facts = &preview.inspection;
        let requires_force = facts.requires_force();
        let blocked = if preview.working_sessions != 0 {
            Some("Working sessions block removal")
        } else if preview.pending_moves != 0 {
            Some("A pending move blocks removal")
        } else {
            None
        };
        let unblocked = !removing && blocked.is_none();
        Self {
            heading: format!("Remove linked worktree on {server}?"),
            location,
            sessions: format!(
                "{} affected sessions on this server · {} working",
                preview.affected_sessions, preview.working_sessions
            ),
            pending_moves: (preview.pending_moves != 0).then(|| {
                format!(
                    "A pending move is bound here for {} of them; cancel or replace it with /move",
                    preview.pending_moves
                )
            }),
            files: format!(
                "Tracked changes: {} · untracked: {} · ignored: {}",
                facts.tracked.len(),
                facts.untracked.len(),
                facts.ignored.len()
            ),
            ignored_warning: (!facts.ignored.is_empty())
                .then_some("Ignored contents will also be deleted by ordinary removal"),
            lock: facts.lock.as_ref().map(|lock| format!("Locked: {lock}")),
            submodules_warning: (!facts.initialized_submodules.is_empty())
                .then_some("Initialized submodules will be removed"),
            branch: format!(
                "{}; session histories retained; uncommitted files cannot be recovered",
                match preview.branch_outcome {
                    CheckoutBranchOutcome::Deleted => "Branch will be deleted",
                    CheckoutBranchOutcome::Retained => "Branch retained",
                    CheckoutBranchOutcome::Unknown => "Branch outcome unknown",
                }
            ),
            can_remove: unblocked && !requires_force,
            can_force_remove: unblocked,
            requires_force,
            blocked,
            removing,
        }
    }
}

/// The Worktree Selector's model state, shared between the TUI and the desktop
/// app.
#[derive(Clone, Debug, Default)]
pub struct WorktreePicker {
    pub removal: Option<CheckoutRemovalPreview>,
    pub removal_request: Option<CheckoutRemovalId>,
    removal_sequence: u64,
    pub open: bool,
    purpose: Option<DestinationPurpose>,
    pub loading: bool,
    pub selected: usize,
    pub context: Option<ResolvedWorkspace>,
    pub error: Option<String>,
    stepped_aside: bool,
    /// Whether the Client has somewhere to check a pull request out from.
    checks_out_pull_requests: bool,
    asked_over: Option<Box<WorktreePicker>>,
}

impl WorktreePicker {
    pub fn open(&mut self, purpose: DestinationPurpose) {
        let sequence = self.removal_sequence;
        *self = Self {
            removal_sequence: sequence,
            open: true,
            purpose: Some(purpose),
            loading: true,
            ..Default::default()
        };
    }

    /// Offers to check a pull request out, beneath the new Worktree, where the
    /// picker chooses where the next Session begins.
    pub fn offer_pull_requests(&mut self) {
        self.checks_out_pull_requests = true;
    }

    /// Whether a row of it checks a pull request out: it is of a Repository,
    /// to begin a Session in.
    pub fn offers_pull_requests(&self) -> bool {
        self.checks_out_pull_requests
            && !self.is_moving()
            && self
                .context
                .as_ref()
                .is_some_and(|context| context.workspace.repository.is_some())
    }

    /// How many rows stand above the Worktrees there are.
    fn leading_rows(&self) -> usize {
        1 + usize::from(self.offers_pull_requests())
    }

    pub fn purpose(&self) -> Option<&DestinationPurpose> {
        self.purpose.as_ref()
    }

    /// Re-keys the picker's purpose (and any stacked Move question) when
    /// Remotes are renamed.
    pub fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        if let Some(purpose) = &mut self.purpose {
            purpose.rename_origins(renames);
        }
        if let Some(asked_over) = &mut self.asked_over {
            asked_over.rename_origins(renames);
        }
    }

    pub fn close(&mut self) {
        let sequence = self.removal_sequence;
        *self = Self {
            removal_sequence: sequence,
            ..Default::default()
        };
    }

    /// Stands the picker aside for the picker a row of it opened: it draws
    /// nothing and takes no keys, but keeps the rows and the one the reader
    /// was on for [`Self::step_back`].
    pub fn step_aside(&mut self) {
        if self.open {
            self.open = false;
            self.stepped_aside = true;
            self.error = None;
        }
    }

    /// Brings back a picker standing aside, as the reader left it; one that
    /// has since closed stays closed.
    pub fn step_back(&mut self) {
        if std::mem::take(&mut self.stepped_aside) {
            self.open = true;
        }
    }

    /// Asks which Worktree of the bare Repository `context` reads, over the
    /// Move picker standing aside, since a Session never lands on a bare root.
    pub fn ask_which(&mut self, purpose: DestinationPurpose, context: ResolvedWorkspace) {
        let sequence = self.removal_sequence;
        let beneath = std::mem::take(self);
        *self = Self {
            removal_sequence: sequence,
            open: true,
            purpose: Some(purpose),
            context: Some(context),
            asked_over: Some(Box::new(beneath)),
            ..Default::default()
        };
    }

    pub const fn asks_which(&self) -> bool {
        self.asked_over.is_some()
    }

    pub fn withdraw_question(&mut self) -> bool {
        match self.asked_over.take() {
            Some(mut beneath) => {
                beneath.removal_sequence = self.removal_sequence;
                *self = *beneath;
                true
            }
            None => false,
        }
    }

    pub fn load(&mut self, context: ResolvedWorkspace) {
        self.context = Some(context);
        self.loading = false;
        self.error = None;
    }

    pub fn fail(&mut self, error: String) {
        self.loading = false;
        self.error = Some(error);
    }

    pub fn await_move_reading(&mut self) {
        if let Some(beneath) = &mut self.asked_over {
            return beneath.await_move_reading();
        }
        self.loading = true;
    }

    pub fn take_move_reading(&mut self, reading: Result<ResolvedWorkspace, String>) {
        if let Some(beneath) = &mut self.asked_over {
            return beneath.take_move_reading(reading);
        }
        let rows = self.row_count();
        match reading {
            Ok(context) => self.load(context),
            Err(error) => {
                self.context = None;
                self.fail(error);
            }
        }
        if self.row_count() != rows {
            self.selected = 0;
        }
    }

    pub fn refuse(&mut self, refusal: String) {
        self.error = Some(refusal);
    }

    pub fn move_by(&mut self, delta: isize) {
        if self.loading || self.removal.is_some() {
            return;
        }
        let count = self.row_count();
        if count == 0 {
            return;
        }
        self.selected = (self.selected as isize + delta).rem_euclid(count as isize) as usize;
    }

    /// Selects the row at `index` where it is in range and the picker is not
    /// loading or showing a removal confirmation.
    pub fn select_index(&mut self, index: usize) -> bool {
        if self.loading || self.removal.is_some() || index >= self.row_count() {
            return false;
        }
        self.selected = index;
        true
    }

    pub fn row_count(&self) -> usize {
        self.worktree_rows() + if self.offers_elsewhere() { 2 } else { 0 }
    }

    fn worktree_rows(&self) -> usize {
        if !self.offers_worktrees() {
            return 0;
        }
        self.context
            .as_ref()
            .map_or(1, |context| context.checkouts.len() + self.leading_rows())
    }

    pub fn is_moving(&self) -> bool {
        self.purpose
            .as_ref()
            .is_some_and(DestinationPurpose::is_move)
    }

    pub fn offers_worktrees(&self) -> bool {
        !self.is_moving()
            || self
                .context
                .as_ref()
                .is_some_and(|context| context.workspace.repository.is_some())
    }

    pub fn offers_elsewhere(&self) -> bool {
        self.is_moving() && !self.asks_which()
    }

    pub fn offers_removal(&self) -> bool {
        !self.is_moving()
    }

    pub fn selected_row(&self) -> Option<WorktreePickerRow> {
        if self.loading {
            return None;
        }
        match self.selected.checked_sub(self.worktree_rows()) {
            None if self.selected == 1 && self.offers_pull_requests() => {
                Some(WorktreePickerRow::PullRequest)
            }
            None => self.choice().map(WorktreePickerRow::Worktree),
            Some(0) if self.offers_elsewhere() => Some(WorktreePickerRow::AnotherWorkspace),
            Some(1) if self.offers_elsewhere() => Some(WorktreePickerRow::Browse),
            Some(_) => None,
        }
    }

    pub fn choice(&self) -> Option<WorktreeChoice> {
        if self.loading {
            return None;
        }
        let context = self.context.as_ref()?;
        if self.selected == 0 {
            Some(WorktreeChoice::New)
        } else {
            context
                .checkouts
                .get(self.selected.checked_sub(self.leading_rows())?)
                .map(|checkout| WorktreeChoice::Checkout(Box::new(checkout.clone())))
        }
    }

    pub fn refusal(&self, choice: &WorktreeChoice) -> Option<String> {
        match choice {
            WorktreeChoice::New => match self
                .context
                .as_ref()
                .and_then(|context| context.workspace.repository.as_ref())
                .map(|repository| &repository.capabilities.create_checkout)
            {
                Some(SourceControlCapability::Unsupported { reason }) => Some(reason.clone()),
                Some(_) => None,
                None => Some("A repository is required".to_owned()),
            },
            WorktreeChoice::Checkout(checkout) => match &checkout.availability {
                SourceControlAvailability::Unavailable { reason } => Some(reason.clone()),
                _ => None,
            },
        }
    }

    pub fn repository_directory(&self) -> Option<PathBuf> {
        let context = self.context.as_ref()?;
        Some(
            context
                .execution_directory
                .as_ref()
                .map_or_else(|| context.workspace.path.clone(), |dir| dir.path.clone()),
        )
    }

    pub fn current_checkout(&self) -> Option<&CheckoutId> {
        self.context
            .as_ref()?
            .checkout
            .as_ref()
            .map(|checkout| &checkout.id)
    }

    pub fn current_status(&self) -> &str {
        match self
            .context
            .as_ref()
            .map(|context| &context.execution_status)
        {
            Some(ExecutionDirectoryStatus::Unavailable { .. }) => " · unavailable",
            Some(ExecutionDirectoryStatus::RequiresWorkingCopy) => " · choose a working copy",
            _ => "",
        }
    }

    /// The heading naming the current location above the list (or the question
    /// for a bare Repository in a Move).
    pub fn current_heading(&self, origin: &Origin, known: &CheckoutsAndPaths) -> Option<String> {
        let context = self.context.as_ref()?;
        let presentation = context
            .workspace
            .repository
            .as_ref()
            .map(|repository| repository.presentation_path());
        if self.asks_which() {
            Some(format!(
                "Which worktree of {}?",
                known.workspace_name(origin, &context.workspace.path)
            ))
        } else {
            let current = context
                .execution_directory
                .as_ref()
                .map(|directory| known.worktree_location(origin, &directory.path, presentation))
                .unwrap_or_else(|| "No working copy selected".to_owned());
            Some(format!("Current: {current}{}", self.current_status()))
        }
    }

    /// Every row the selector presents, in order.
    pub fn rows(&self, origin: &Origin, known: &CheckoutsAndPaths) -> Vec<WorktreeRowReading> {
        let mut rows = Vec::new();
        if let Some(context) = &self.context
            && self.offers_worktrees()
        {
            let presentation = context
                .workspace
                .repository
                .as_ref()
                .map(|repository| repository.presentation_path());
            let reason = context
                .workspace
                .repository
                .as_ref()
                .map(|r| &r.capabilities.create_checkout);
            let (available, label) = match reason {
                Some(SourceControlCapability::Available) => (true, "New worktree".to_owned()),
                Some(SourceControlCapability::Unsupported { reason }) => {
                    (false, format!("New worktree unavailable · {reason}"))
                }
                None => (false, "New worktree unavailable · no repository".to_owned()),
                Some(SourceControlCapability::Unknown) => {
                    (false, "New worktree unavailable".to_owned())
                }
            };
            rows.push(WorktreeRowReading::New { available, label });
            if self.offers_pull_requests() {
                rows.push(WorktreeRowReading::PullRequest);
            }
            for checkout in &context.checkouts {
                let current = self.current_checkout() == Some(&checkout.association.id);
                let location =
                    known.worktree_location(origin, &checkout.association.root, presentation);
                let reading = CheckoutStateReading::of(checkout);
                let state = reading
                    .map(|reading| CheckoutStateLabel::spell(reading, CheckoutStateForm::Choosing));
                let glyph = reading.and_then(CheckoutStateReading::glyph);
                let unavailable = matches!(
                    checkout.availability,
                    SourceControlAvailability::Unavailable { .. }
                );
                rows.push(WorktreeRowReading::Checkout {
                    checkout_id: checkout.association.id.clone(),
                    current,
                    linked: checkout.association.kind == CheckoutKind::Linked,
                    unavailable,
                    glyph,
                    state,
                    location,
                });
            }
        }
        if self.offers_elsewhere() {
            rows.push(WorktreeRowReading::AnotherWorkspace);
            rows.push(WorktreeRowReading::Browse);
        }
        rows
    }

    fn next_removal_id(&mut self) -> CheckoutRemovalId {
        self.removal_sequence = self.removal_sequence.wrapping_add(1);
        CheckoutRemovalId(self.removal_sequence)
    }

    /// Initiates a removal preview for the selected linked Worktree, or
    /// carries out the confirmed removal when a preview is already open.
    /// `force_requires_hint` names the distinct force action in the refusal
    /// message when force is needed (the TUI prints `(F)`).
    pub fn request_removal(&mut self, force: bool, force_hint: &str) -> Option<WorktreeRemovalAsk> {
        if self.loading || !self.offers_removal() {
            return None;
        }
        if let Some(preview) = self.removal.clone() {
            if preview.working_sessions != 0 {
                self.error = Some("A session is working on this server; removal is blocked".into());
                return None;
            }
            if preview.pending_moves != 0 {
                self.error = Some(
                    "A pending move is bound here, so removal is blocked; cancel or replace it \
                     with /move"
                        .into(),
                );
                return None;
            }
            if preview.inspection.requires_force() && !force {
                self.error = Some(format!(
                    "These conditions require the distinct Force remove action{force_hint}"
                ));
                return None;
            }
            let request_id = self.next_removal_id();
            self.loading = true;
            self.removal_request = Some(request_id);
            return Some(WorktreeRemovalAsk::Remove {
                request_id,
                request: Box::new(RemoveCheckoutRequest { preview, force }),
            });
        }
        if force {
            return None;
        }
        self.request_preview_for_selected()
    }

    /// Asks the Server for a removal preview of the currently selected linked
    /// Worktree, setting an error if the selected row is not a linked Worktree.
    pub fn request_preview_for_selected(&mut self) -> Option<WorktreeRemovalAsk> {
        if self.loading || !self.offers_removal() || self.removal.is_some() {
            return None;
        }
        let checkout = match self.choice() {
            Some(WorktreeChoice::Checkout(c)) => Some(c.association),
            _ => None,
        };
        if let Some(checkout) = checkout
            && checkout.kind == CheckoutKind::Linked
            && let Some(repository) = self
                .context
                .as_ref()
                .and_then(|c| c.workspace.repository.as_deref().cloned())
        {
            let request_id = self.next_removal_id();
            self.loading = true;
            self.removal_request = Some(request_id);
            self.error = None;
            return Some(WorktreeRemovalAsk::Preview {
                request_id,
                target: Box::new(CheckoutRemovalTarget {
                    repository,
                    checkout,
                }),
            });
        }
        self.error = Some("Main checkout cannot be removed. Select a linked worktree".into());
        None
    }

    /// Cancels a removal preview or pending preview request, returning `true`
    /// when it absorbed the Esc/Cancel (including while a confirmed removal is
    /// in flight, which stays open until it finishes). Returns `false` when no
    /// removal state was active, so the caller should close the picker.
    pub fn cancel_removal(&mut self) -> bool {
        if self.removal.is_some() && self.loading {
            return true;
        }
        if self.removal.take().is_some() || self.removal_request.take().is_some() {
            self.removal_request = None;
            self.loading = false;
            self.error = None;
            return true;
        }
        false
    }

    /// Applies the Server's answer to a removal preview or removal request,
    /// marking the Landing unavailable if the removed Worktree held it.
    pub fn take_removal_result(
        &mut self,
        request_id: CheckoutRemovalId,
        result: Result<RemoveCheckoutResult, String>,
        landing: &mut Landing,
        origin: &Origin,
    ) -> bool {
        if self.removal_request != Some(request_id) {
            return false;
        }
        self.removal_request = None;
        self.loading = false;
        match result {
            Ok(result) if result.removed => {
                let checkout = &result.preview.target.checkout;
                let status = ExecutionDirectoryStatus::Unavailable {
                    reason: "Worktree removed; prompt a retained session to recover it".into(),
                };
                landing.mark_removed(
                    origin,
                    origin,
                    &checkout.repository.workspace_id(),
                    &checkout.root,
                    &status,
                );
                if let Some(context) = &mut self.context {
                    if context
                        .checkout
                        .as_ref()
                        .is_some_and(|current| current.id == checkout.id)
                    {
                        context.execution_status = status;
                    }
                    for reading in &mut context.checkouts {
                        if reading.association.id == result.preview.target.checkout.id {
                            reading.revision = None;
                            reading.availability = SourceControlAvailability::Unavailable {
                                reason: "Worktree removed; prompt a retained session to recover it"
                                    .into(),
                            };
                        }
                    }
                }
                self.removal = None;
                self.error = Some(
                    match result.preview.branch_outcome {
                        CheckoutBranchOutcome::Deleted => {
                            "Worktree removed. Branch deleted; session histories retained"
                        }
                        CheckoutBranchOutcome::Retained => {
                            "Worktree removed. Branch retained; session histories retained"
                        }
                        CheckoutBranchOutcome::Unknown => {
                            "Worktree removed; session histories retained"
                        }
                    }
                    .into(),
                );
            }
            Ok(result) => {
                self.removal = Some(result.preview);
                self.error = result.error;
            }
            Err(error) => self.error = Some(error),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shaman_protocol::{
        CheckoutAssociation, CheckoutRemovalInspection, Repository, RepositoryId,
        RepositoryLocation, SessionId, SessionReference, SourceControlCapabilities, Workspace,
    };
    use std::path::Path;

    fn root(name: &str) -> PathBuf {
        if cfg!(windows) {
            Path::new(r"C:\repository").join(name)
        } else {
            Path::new("/repository").join(name)
        }
    }

    fn loaded() -> WorktreePicker {
        let repository = RepositoryId::from_metadata("git", &root("main"));
        let checkouts = ["main", "linked"]
            .into_iter()
            .map(|name| CheckoutSummary {
                association: CheckoutAssociation {
                    recovery_revision: None,
                    reclaim: None,
                    id: CheckoutId::from_root(&repository, &root(name)),
                    repository: repository.clone(),
                    root: root(name),
                    kind: if name == "main" {
                        CheckoutKind::Main
                    } else {
                        CheckoutKind::Linked
                    },
                },
                revision: None,
                availability: SourceControlAvailability::Available,
            })
            .collect::<Vec<_>>();
        let mut workspace = Workspace::directory(root("main"));
        workspace.repository = Some(Box::new(Repository {
            id: repository,
            system: "git".to_owned(),
            metadata_directory: root("main").join(".git"),
            location: RepositoryLocation::Main { root: root("main") },
            availability: SourceControlAvailability::Available,
            capabilities: SourceControlCapabilities::discovery_only(),
            origin_url: None,
        }));
        let mut picker = WorktreePicker::default();
        picker.open(DestinationPurpose::Landing(
            crate::landing::LandedBy::Choice,
        ));
        picker.load(ResolvedWorkspace {
            execution_status: ExecutionDirectoryStatus::Available,
            workspace,
            execution_directory: None,
            checkout: Some(checkouts[1].association.clone()),
            checkouts,
        });
        picker
    }

    #[test]
    fn a_pull_request_is_offered_beneath_the_new_worktree_where_its_client_asks_for_it() {
        let mut picker = loaded();
        assert!(!picker.offers_pull_requests());
        picker.offer_pull_requests();
        assert_eq!(picker.row_count(), 4);
        picker.move_by(1);
        assert!(matches!(
            picker.selected_row(),
            Some(WorktreePickerRow::PullRequest)
        ));
        assert!(picker.choice().is_none(), "it is no worktree to choose");
        picker.move_by(1);
        assert!(matches!(
            picker.choice(),
            Some(WorktreeChoice::Checkout(c)) if c.association.root == root("main")
        ));
        picker.move_by(2);
        assert_eq!(picker.selected, 0);

        // Outside source control there is nothing to check one out of.
        picker.context.as_mut().unwrap().workspace.repository = None;
        assert!(!picker.offers_pull_requests());
        // And a Session on its way elsewhere is not begun.
        let mut moving = loaded();
        moving.purpose = Some(DestinationPurpose::Move {
            session: SessionReference::new(Origin::Local, SessionId::new()),
        });
        moving.offer_pull_requests();
        assert!(!moving.offers_pull_requests());
    }

    #[test]
    fn the_new_worktree_row_leads_and_moving_wraps_around_it() {
        let mut picker = loaded();
        assert_eq!(picker.selected, 0);
        assert!(matches!(picker.choice(), Some(WorktreeChoice::New)));
        picker.move_by(1);
        assert!(matches!(
            picker.choice(),
            Some(WorktreeChoice::Checkout(c)) if c.association.root == root("main")
        ));
        picker.move_by(1);
        assert!(matches!(
            picker.choice(),
            Some(WorktreeChoice::Checkout(c)) if c.association.root == root("linked")
        ));
        picker.move_by(1);
        assert_eq!(picker.selected, 0);
        picker.move_by(-1);
        assert_eq!(picker.selected, 2);
    }

    #[test]
    fn removal_preview_and_force_gate_follow_inspection_facts() {
        let mut picker = loaded();
        // Main checkout cannot be removed.
        picker.select_index(1);
        assert!(picker.request_removal(false, "").is_none());
        assert!(picker.error.as_deref().unwrap().contains("Main checkout"));

        // Linked worktree asks for a preview.
        picker.select_index(2);
        let Some(WorktreeRemovalAsk::Preview { request_id, target }) =
            picker.request_removal(false, "")
        else {
            panic!("expected preview ask");
        };
        let mut landing = Landing::at(root("linked"));
        let checkout_summary = CheckoutSummary {
            association: target.checkout.clone(),
            revision: None,
            availability: SourceControlAvailability::Available,
        };
        let preview = CheckoutRemovalPreview {
            target: *target,
            affected_sessions: 2,
            working_sessions: 0,
            pending_moves: 0,
            inspection: CheckoutRemovalInspection {
                checkout: checkout_summary,
                tracked: vec!["src/lib.rs".to_owned()],
                untracked: vec!["notes.txt".to_owned()],
                ignored: vec!["target".to_owned()],
                lock: Some("pinned".to_owned()),
                initialized_submodules: Vec::new(),
            },
            branch_outcome: CheckoutBranchOutcome::Retained,
        };
        assert!(picker.take_removal_result(
            request_id,
            Ok(RemoveCheckoutResult {
                preview: preview.clone(),
                removed: false,
                error: None,
            }),
            &mut landing,
            &Origin::Local,
        ));
        let reading = CheckoutRemovalReading::of(&preview, &Origin::Local, None, false);
        assert!(reading.requires_force);
        assert!(!reading.can_remove);
        assert!(reading.can_force_remove);
        assert_eq!(
            reading.files,
            "Tracked changes: 1 · untracked: 1 · ignored: 1"
        );
        assert_eq!(reading.lock.as_deref(), Some("Locked: pinned"));
        assert!(reading.branch.starts_with("Branch retained"));

        // Ordinary remove is refused; force remove proceeds.
        assert!(picker.request_removal(false, "").is_none());
        let Some(WorktreeRemovalAsk::Remove { request, .. }) = picker.request_removal(true, "")
        else {
            panic!("expected force remove ask");
        };
        assert!(request.force);
    }

    #[test]
    fn a_question_with_no_worktrees_offers_nothing_to_walk() {
        let mut picker = WorktreePicker::default();
        let purpose = DestinationPurpose::Move {
            session: SessionReference::new(Origin::Local, SessionId::new()),
        };
        picker.ask_which(
            purpose,
            ResolvedWorkspace {
                execution_status: ExecutionDirectoryStatus::RequiresWorkingCopy,
                workspace: Workspace::directory(root("plain")),
                execution_directory: None,
                checkout: None,
                checkouts: Vec::new(),
            },
        );
        picker.move_by(1);
        assert_eq!(picker.selected, 0);
        assert!(picker.selected_row().is_none());
    }
}
