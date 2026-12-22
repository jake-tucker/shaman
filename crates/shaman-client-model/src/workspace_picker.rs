//! Workspace Picker state: the Workspaces its Server lists from its Workspace
//! Registry, ordered for choosing and narrowed by what the reader types,
//! together with editing a Workspace's Description. Both Clients draw from this
//! state (ADR-0084).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use shaman_protocol::{
    MAX_WORKSPACE_DESCRIPTION_CHARS, Origin, RepositoryLocation, Workspace, WorkspaceDescription,
    WorkspaceId, WorkspaceListing, WorkspacePaths, WorkspaceUnavailability, description_too_long,
    one_line_description,
};

use crate::{
    destination::DestinationPurpose, landing::is_nowhere, matching::fuzzy_matches,
    workspaces::WorkspaceListRequest,
};

/// The Workspaces each Server lists from its Workspace Registry, as this client
/// last heard them: every one it has known, whether or not a Session works
/// there now, in the order it lists them — those its Sessions work in, most
/// recently worked in first, then the rest. The picker draws the Landing's
/// Server's. Each opening asks that Server again, and only the answer to the
/// latest request lands; each Server pushes its listing too, as it connects and
/// as what it lists moves (ADR 0052). Whichever reaches the client first, only
/// a listing no older than the one held lands, by the revision its Server gave
/// it.
#[derive(Clone, Debug)]
struct RegistryListing {
    /// The Server the Landing stands on, whose Workspaces the picker lists
    /// but for a Move.
    origin: Origin,
    /// The Workspace this client works in, which the picker offers whether
    /// or not its Server lists it, being where the reader's next Session
    /// will be.
    current_workspace: Workspace,
    /// While the picker is open for a Move, the Server of the Session Moved,
    /// which it lists instead, and the Workspace that Session works in.
    moving: Option<(Origin, Option<Workspace>)>,
    request_sequence: u64,
    /// The request whose reply the picker is waiting for. Any other reply is
    /// a straggler from an opening the reader has moved past.
    pending_request: Option<WorkspaceListRequest>,
    /// The newest listing heard from each Server, pushed or answering the
    /// picker, which the picker opens on at once and which each newer one
    /// replaces in place. A Server not yet heard from has none.
    heard: HashMap<Origin, WorkspaceListing>,
    /// Whether the picker waits on a listing with none of its Server's to
    /// draw meanwhile.
    loading: bool,
    error: Option<String>,
}

impl RegistryListing {
    fn new(current_workspace: Workspace) -> Self {
        Self {
            origin: Origin::Local,
            current_workspace,
            moving: None,
            request_sequence: 0,
            pending_request: None,
            heard: HashMap::new(),
            loading: false,
            error: None,
        }
    }

    /// The Server the picker lists.
    fn origin(&self) -> &Origin {
        self.moving
            .as_ref()
            .map_or(&self.origin, |(origin, _)| origin)
    }

    /// The Workspace marked as the one the reader is in.
    fn current(&self) -> Option<&Workspace> {
        match &self.moving {
            Some((_, workspace)) => workspace.as_ref(),
            None => Some(&self.current_workspace).filter(|current| !is_nowhere(current)),
        }
    }

    fn is_current(&self, workspace: &Workspace) -> bool {
        self.current()
            .is_some_and(|current| current.id == workspace.id)
    }

    fn refresh(&mut self) -> WorkspaceListRequest {
        self.request_sequence += 1;
        let request = WorkspaceListRequest::new(self.request_sequence, self.origin().clone());
        self.pending_request = Some(request.clone());
        self.loading = !self.heard.contains_key(self.origin());
        self.error = None;
        request
    }

    fn awaits(&self, request: &WorkspaceListRequest) -> bool {
        self.pending_request.as_ref() == Some(request)
    }

    fn load(&mut self, request: &WorkspaceListRequest, listing: WorkspaceListing) -> bool {
        if !self.awaits(request) {
            return false;
        }
        let newer = self
            .heard
            .get(request.origin())
            .is_none_or(|held| listing.revision.is_no_older_than(&held.revision));
        if newer {
            self.heard.insert(request.origin().clone(), listing);
        }
        self.loading = false;
        self.pending_request = None;
        true
    }

    fn hear(&mut self, origin: Origin, listing: WorkspaceListing) -> bool {
        let newer = self.heard.get(&origin).is_none_or(|held| {
            held.revision.run != listing.revision.run
                || listing.revision.is_no_older_than(&held.revision)
        });
        if !newer {
            return false;
        }
        let drawn = origin == *self.origin();
        self.heard.insert(origin, listing);
        if drawn {
            self.loading = false;
        }
        drawn
    }

    fn fail(&mut self, request: &WorkspaceListRequest, error: String) {
        if !self.awaits(request) {
            return;
        }
        self.loading = false;
        self.error = Some(error);
        self.pending_request = None;
    }

    fn clear(&mut self) {
        self.loading = false;
        self.error = None;
        self.pending_request = None;
        self.moving = None;
    }

    fn held(&self, origin: &Origin) -> &[Workspace] {
        self.heard
            .get(origin)
            .map_or(&[], |listing| listing.workspaces.as_slice())
    }

    fn copies_mut<'a>(
        &'a mut self,
        origin: &Origin,
        workspace_id: &'a WorkspaceId,
    ) -> impl Iterator<Item = &'a mut Workspace> {
        let current = (origin == &self.origin).then_some(&mut self.current_workspace);
        self.heard
            .get_mut(origin)
            .into_iter()
            .flat_map(|listing| listing.workspaces.iter_mut())
            .chain(current)
            .filter(move |workspace| &workspace.id == workspace_id)
    }

    fn workspaces(&self) -> Vec<Workspace> {
        let mut workspaces = self.held(self.origin()).to_vec();
        if let Some(current) = self.current()
            && !workspaces.iter().any(|listed| listed.id == current.id)
        {
            workspaces.push(current.clone());
        }
        workspaces
    }
}

/// What a Workspace Picker row offers, which is how the picker holds the row
/// the reader is on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkspaceOffer {
    /// The Browse row, which opens the Directory Browser.
    Browse,
    /// A Workspace row, by the Workspace's own identity.
    Workspace(WorkspaceId),
}

/// What choosing the row the reader is on does.
#[derive(Clone, Debug)]
pub enum WorkspacePickerChoice {
    /// Opens the Directory Browser, from the Browse row.
    Browse,
    /// Lands in the Workspace the row names.
    Workspace(Workspace),
    /// Opens nothing, the Workspace the row names being one its Server
    /// cannot read now, and says why.
    Refused(String),
}

/// One row of the picker as a Client draws it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspacePickerRow {
    pub selected: bool,
    pub kind: WorkspacePickerRowKind,
}

/// What a row stands for, which decides how it is drawn and what choosing it
/// does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkspacePickerRowKind {
    /// The picker's way out to a directory it does not list, standing above
    /// the Workspace rows while no query is typed.
    Browse,
    Workspace(WorkspaceRow),
}

/// What a Workspace row draws of the Workspace it names, and what a press on
/// it acts on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceRow {
    /// The Workspace by the name a row gives it, which is the directory a
    /// reader thinks of the work as being in.
    pub name: String,
    /// The Workspace's presented root in its Server's syntax (e.g. `~/work`
    /// or `Sidekick`).
    pub label: String,
    /// Where it stands, spelled in full, so two Workspaces named alike stay
    /// told apart.
    pub path: PathBuf,
    /// Whether this is the Workspace the client is working in, which is the
    /// one the picker stands first among its Workspaces.
    pub current: bool,
    /// Whether this Workspace is a bare Repository, which has no main working
    /// copy of its own.
    pub bare: bool,
    /// The Workspace's Icon, resolved to a glyph already, where the listing
    /// carries one. `None` draws the plain folder glyph in its place (or the
    /// robot glyph for the Sidekick Workspace).
    pub icon: Option<char>,
    /// The Workspace's own identity.
    pub workspace_id: WorkspaceId,
    /// The Origin this Workspace stands on.
    pub origin: Origin,
    /// The Workspace's Description, as the listing carries it — `None` for
    /// one with none.
    pub description: Option<String>,
    /// Why the Workspace cannot be opened now, as its Server listed it —
    /// `None` for one that can be — which marks its row, and which choosing
    /// it is refused with.
    pub unavailable: Option<WorkspaceUnavailability>,
}

/// The Description a reader is writing for one Workspace.
#[derive(Clone, Debug)]
struct DescriptionEditor {
    origin: Origin,
    workspace_id: WorkspaceId,
    path: PathBuf,
    name: String,
    /// What it was opened with: the Description the Workspace carried.
    opened_with: String,
    text: String,
    saving: bool,
    error: Option<String>,
}

impl DescriptionEditor {
    fn is_for(&self, origin: &Origin, workspace_id: &WorkspaceId) -> bool {
        &self.origin == origin && &self.workspace_id == workspace_id
    }

    /// Whether the reader has changed what it was opened with.
    fn is_written_in(&self) -> bool {
        one_line_description(&self.text) != one_line_description(&self.opened_with)
    }
}

/// The Description editor as a Client draws it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DescriptionEditorView<'a> {
    /// The Server whose Workspace it describes.
    pub origin: &'a Origin,
    pub name: &'a str,
    pub text: &'a str,
    /// How long the Description is as it will be kept, which is what the
    /// limit is measured against.
    pub kept_chars: usize,
    pub saving: bool,
    pub error: Option<&'a str>,
}

/// A Description the reader saved, bound for its Workspace's own Origin.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DescriptionEdit {
    pub origin: Origin,
    pub workspace_id: WorkspaceId,
    pub path: PathBuf,
    pub text: String,
}

/// The Workspace Picker's model state, shared between the TUI and the desktop
/// app.
#[derive(Clone, Debug)]
pub struct WorkspacePicker {
    paths: Option<WorkspacePaths>,
    open: bool,
    purpose: Option<DestinationPurpose>,
    listing: RegistryListing,
    query: String,
    selected: Option<WorkspaceOffer>,
    stepped_aside: bool,
    refusal: Option<String>,
    description_editor: Option<DescriptionEditor>,
    submitted_description: Option<DescriptionEditor>,
}

impl WorkspacePicker {
    pub fn new(current_workspace: impl Into<Workspace>) -> Self {
        Self {
            paths: None,
            open: false,
            purpose: None,
            listing: RegistryListing::new(current_workspace.into()),
            query: String::new(),
            selected: None,
            stepped_aside: false,
            refusal: None,
            description_editor: None,
            submitted_description: None,
        }
    }

    /// Opens the picker on the Workspaces last heard from the Server `purpose`
    /// chooses on, the Session's it Moves or else the Landing's, the reader on
    /// the Workspace they are in, and asks that Server for them afresh. Where
    /// nothing was heard from it yet it loads, and no row is the reader's until
    /// a listing lands. `moving_from` is the Workspace the Session Moved works
    /// in, for a Move.
    pub(crate) fn open(
        &mut self,
        purpose: DestinationPurpose,
        moving_from: Option<Workspace>,
    ) -> WorkspaceListRequest {
        self.listing.moving = match &purpose {
            DestinationPurpose::Move { session } => Some((session.origin.clone(), moving_from)),
            DestinationPurpose::Landing(_) => None,
        };
        self.open = true;
        self.purpose = Some(purpose);
        self.stepped_aside = false;
        self.refusal = None;
        self.query.clear();
        self.selected = None;
        self.description_editor = None;
        self.submitted_description = None;
        let request = self.listing.refresh();
        if !self.listing.loading {
            self.keep_selection_offered();
        }
        request
    }

    pub fn close(&mut self) {
        self.open = false;
        self.purpose = None;
        self.stepped_aside = false;
        self.refusal = None;
        self.query.clear();
        self.selected = None;
        self.description_editor = None;
        self.submitted_description = None;
        self.listing.clear();
    }

    /// Stands the picker aside for what the reader went on to from it: it
    /// draws nothing and takes no keys, but keeps everything the reader left
    /// it with for [`Self::step_back`].
    pub fn step_aside(&mut self) {
        if !self.open {
            return;
        }
        self.open = false;
        self.stepped_aside = true;
        self.refusal = None;
    }

    /// Brings back a picker standing aside, as the reader left it; one that
    /// has since closed stays closed.
    pub fn step_back(&mut self) {
        if std::mem::take(&mut self.stepped_aside) {
            self.open = true;
        }
    }

    pub const fn is_open(&self) -> bool {
        self.open
    }

    pub const fn is_stepped_aside(&self) -> bool {
        self.stepped_aside
    }

    pub fn purpose(&self) -> Option<&DestinationPurpose> {
        self.purpose.as_ref()
    }

    pub fn origin(&self) -> &Origin {
        self.listing.origin()
    }

    pub fn is_loading(&self) -> bool {
        self.listing.loading
    }

    pub fn error(&self) -> Option<&str> {
        self.listing.error.as_deref()
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn refusal(&self) -> Option<&str> {
        self.refusal.as_deref()
    }

    pub fn refuse(&mut self, refusal: String) {
        self.refusal = Some(refusal);
    }

    pub fn clear_refusal(&mut self) {
        self.refusal = None;
    }

    /// The row currently selected, by what it offers.
    pub fn selected(&self) -> Option<&WorkspaceOffer> {
        self.selected.as_ref()
    }

    /// Selects `offer` where it is currently offered, answering whether it was.
    pub fn select_offer(&mut self, offer: WorkspaceOffer) -> bool {
        if !self.offers().contains(&offer) {
            return false;
        }
        self.selected = Some(offer);
        true
    }

    /// Selects the Browse row where it is currently offered.
    pub fn select_browse(&mut self) -> bool {
        self.select_offer(WorkspaceOffer::Browse)
    }

    /// Selects the Workspace `workspace_id` where it is currently offered.
    pub fn select_workspace(&mut self, workspace_id: &WorkspaceId) -> bool {
        self.select_offer(WorkspaceOffer::Workspace(workspace_id.clone()))
    }

    /// Takes what the reader typed into the query, and leaves them on a
    /// Workspace the narrowed list still offers.
    pub fn insert(&mut self, text: &str) {
        self.query.push_str(text);
        self.keep_selection_offered();
    }

    /// Gives the last character of the query back, widening the list again.
    pub fn delete_backward(&mut self) {
        self.query.pop();
        self.keep_selection_offered();
    }

    /// Sets the whole search query from a toolkit's text field, leaving the
    /// reader on a Workspace the narrowed list still offers.
    pub fn set_query(&mut self, query: &str) {
        if self.query == query {
            return;
        }
        self.query.clear();
        self.query.push_str(query);
        self.refusal = None;
        self.keep_selection_offered();
    }

    pub fn adopt_workspace(&mut self, workspace: impl Into<Workspace>) {
        self.listing.current_workspace = workspace.into();
    }

    pub fn adopt_workspace_paths(&mut self, paths: WorkspacePaths) {
        self.paths = Some(paths);
        self.keep_selection_offered();
    }

    fn name(&self, path: &Path) -> String {
        self.paths().name(path)
    }

    fn paths(&self) -> WorkspacePaths {
        let origin = self.listing.origin();
        self.paths
            .clone()
            .filter(|_| *origin == self.listing.origin)
            .or_else(|| {
                self.listing
                    .heard
                    .get(origin)
                    .map(|listing| listing.workspace_paths.clone())
            })
            .unwrap_or_default()
    }

    pub fn adopt_origin(&mut self, origin: Origin) {
        self.paths = None;
        self.listing.origin = origin;
        if self.listing.moving.is_none() {
            self.close();
        }
    }

    /// Re-keys the picker's Origin, purpose, cached Workspace listings, and
    /// Description editor in one atomic pass when Remotes are renamed.
    pub fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        renames.apply_origin(&mut self.listing.origin);
        if let Some((origin, _)) = &mut self.listing.moving {
            renames.apply_origin(origin);
        }
        renames.rekey_origin_map(&mut self.listing.heard);
        if let Some(purpose) = &mut self.purpose {
            purpose.rename_origins(renames);
        }
        if let Some(editor) = &mut self.description_editor {
            renames.apply_origin(&mut editor.origin);
        }
    }

    /// Drops cached Workspace listings held for a removed Remote.
    pub fn forget_origin(&mut self, origin: &Origin) {
        self.listing.heard.remove(origin);
    }

    pub fn load(&mut self, request: &WorkspaceListRequest, listing: WorkspaceListing) {
        let paths = listing.workspace_paths.clone();
        if !self.listing.load(request, listing) {
            return;
        }
        if *request.origin() == self.listing.origin && paths != WorkspacePaths::default() {
            self.paths = Some(paths);
        }
        self.keep_selection_offered();
    }

    pub fn hear(&mut self, origin: Origin, listing: WorkspaceListing) {
        let of_landing = origin == self.listing.origin;
        let paths = listing.workspace_paths.clone();
        let drawn = self.listing.hear(origin, listing);
        if of_landing && paths != WorkspacePaths::default() {
            self.paths = Some(paths);
        }
        if drawn && (self.open || self.stepped_aside) {
            self.keep_selection_offered();
        }
    }

    pub fn fail_listing(&mut self, request: &WorkspaceListRequest, error: String) {
        self.listing.fail(request, error);
    }

    pub fn set_workspace_icon_origin(
        &mut self,
        origin: Origin,
        workspace_id: &WorkspaceId,
        icon: Option<String>,
    ) {
        for workspace in self.listing.copies_mut(&origin, workspace_id) {
            workspace.icon = icon.clone();
        }
    }

    pub fn set_workspace_description_origin(
        &mut self,
        origin: Origin,
        workspace_id: &WorkspaceId,
        description: Option<WorkspaceDescription>,
    ) {
        for workspace in self.listing.copies_mut(&origin, workspace_id) {
            workspace.description = description.clone();
        }
    }

    /// The Workspaces `origin`'s Server lists, in the order it lists them,
    /// once it has.
    pub fn heard(&self, origin: &Origin) -> Option<&[Workspace]> {
        let listing = self.listing.heard.get(origin)?;
        Some(&listing.workspaces)
    }

    pub fn listed_workspaces(&self, origin: &Origin) -> Vec<Workspace> {
        self.listing.held(origin).to_vec()
    }

    pub fn awaits_listing(&self, request: &WorkspaceListRequest) -> bool {
        self.listing.awaits(request)
    }

    pub fn offer_selected(&self) -> Option<WorkspacePickerChoice> {
        match self.selected.as_ref()? {
            WorkspaceOffer::Browse => self
                .offers_browse()
                .then_some(WorkspacePickerChoice::Browse),
            WorkspaceOffer::Workspace(_) => {
                let workspace = self.selected_workspace()?;
                Some(match workspace.unavailable {
                    Some(why) => WorkspacePickerChoice::Refused(format!(
                        "{}, so {} cannot be opened",
                        why.reason(),
                        self.paths().workspace_name(&workspace)
                    )),
                    None => WorkspacePickerChoice::Workspace(workspace),
                })
            }
        }
    }

    pub fn browse_is_selected(&self) -> bool {
        self.offers_browse() && self.selected == Some(WorkspaceOffer::Browse)
    }

    pub fn select_previous(&mut self) {
        self.move_selection(-1);
    }

    pub fn select_next(&mut self) {
        self.move_selection(1);
    }

    pub fn page_previous(&mut self) {
        self.move_selection(-10);
    }

    pub fn page_next(&mut self) {
        self.move_selection(10);
    }

    /// All rows currently on offer, top to bottom.
    pub fn rows(&self) -> Vec<WorkspacePickerRow> {
        let origin = self.listing.origin().clone();
        let paths = self.paths();
        let browse = self.offers_browse().then(|| WorkspacePickerRow {
            selected: self.selected == Some(WorkspaceOffer::Browse),
            kind: WorkspacePickerRowKind::Browse,
        });
        let selected_workspace = match &self.selected {
            Some(WorkspaceOffer::Workspace(selected)) => Some(selected),
            _ => None,
        };
        let workspaces = self.offered().into_iter().map(|workspace| {
            let bare = workspace.repository.as_ref().is_some_and(|repository| {
                matches!(repository.location, RepositoryLocation::Bare { .. })
            });
            let icon = workspace
                .icon
                .as_deref()
                .and_then(shaman_icons::glyph)
                .or_else(|| {
                    paths
                        .is_sidekick_workspace(&workspace.path)
                        .then(|| shaman_icons::glyph(shaman_icons::SIDEKICK_ICON))
                        .flatten()
                });
            let label = paths.label(&workspace.path);
            let name = paths.workspace_name(&workspace);
            WorkspacePickerRow {
                selected: selected_workspace == Some(&workspace.id),
                kind: WorkspacePickerRowKind::Workspace(WorkspaceRow {
                    name,
                    label,
                    current: self.listing.is_current(&workspace),
                    bare,
                    icon,
                    path: workspace.path,
                    workspace_id: workspace.id,
                    origin: origin.clone(),
                    description: workspace.description.map(|description| description.text),
                    unavailable: workspace.unavailable,
                }),
            }
        });
        browse.into_iter().chain(workspaces).collect()
    }

    pub fn selected_description(&self) -> Option<String> {
        self.selected_workspace()?
            .description
            .map(|description| description.text)
    }

    pub fn selected_target(&self) -> Option<(Origin, WorkspaceId)> {
        let workspace = self.selected_workspace()?;
        Some((self.listing.origin().clone(), workspace.id))
    }

    fn selected_workspace(&self) -> Option<Workspace> {
        let Some(WorkspaceOffer::Workspace(selected)) = &self.selected else {
            return None;
        };
        self.offered()
            .into_iter()
            .find(|workspace| &workspace.id == selected)
    }

    fn offered(&self) -> Vec<Workspace> {
        let paths = self.paths();
        let mut offered = self
            .listing
            .workspaces()
            .into_iter()
            .filter(|path| {
                self.listing.is_current(path) || !paths.is_sidekick_workspace(&path.path)
            })
            .filter(|path| fuzzy_matches(&self.query, &self.name(&path.path)))
            .collect::<Vec<_>>();
        offered.sort_by_key(|path| !self.listing.is_current(path));
        offered
    }

    fn offers_browse(&self) -> bool {
        self.query.is_empty()
    }

    fn offers(&self) -> Vec<WorkspaceOffer> {
        self.offers_browse()
            .then_some(WorkspaceOffer::Browse)
            .into_iter()
            .chain(
                self.offered()
                    .into_iter()
                    .map(|workspace| WorkspaceOffer::Workspace(workspace.id)),
            )
            .collect()
    }

    fn move_selection(&mut self, distance: isize) {
        let mut offers = self.offers();
        if offers.is_empty() {
            self.selected = None;
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|selected| offers.iter().position(|offer| offer == selected))
            .unwrap_or(0);
        let length = offers.len() as isize;
        let next = (current as isize + distance).rem_euclid(length) as usize;
        self.selected = Some(offers.swap_remove(next));
    }

    fn keep_selection_offered(&mut self) {
        let offers = self.offers();
        if self
            .selected
            .as_ref()
            .is_some_and(|selected| offers.contains(selected))
        {
            return;
        }
        self.selected = offers
            .into_iter()
            .find(|offer| matches!(offer, WorkspaceOffer::Workspace(_)));
    }

    /// Opens the Description editor over one Workspace the picker offers,
    /// seeded with the Description it carries.
    pub fn open_description_editor(&mut self, origin: Origin, workspace_id: WorkspaceId) -> bool {
        if !self.open {
            return false;
        }
        let Some(workspace) = self
            .offered()
            .into_iter()
            .find(|workspace| workspace.id == workspace_id)
        else {
            return false;
        };
        let carried = workspace
            .description
            .map(|description| description.text)
            .unwrap_or_default();
        self.description_editor = Some(DescriptionEditor {
            origin,
            workspace_id,
            name: self.name(&workspace.path),
            path: workspace.path,
            opened_with: carried.clone(),
            text: carried,
            saving: false,
            error: None,
        });
        true
    }

    pub fn description_editor_is_open(&self) -> bool {
        self.description_editor.is_some()
    }

    pub fn description_editor(&self) -> Option<DescriptionEditorView<'_>> {
        self.description_editor
            .as_ref()
            .map(|editor| DescriptionEditorView {
                origin: &editor.origin,
                name: &editor.name,
                text: &editor.text,
                kept_chars: one_line_description(&editor.text).chars().count(),
                saving: editor.saving,
                error: editor.error.as_deref(),
            })
    }

    fn writable_description(&mut self) -> Option<&mut DescriptionEditor> {
        self.description_editor
            .as_mut()
            .filter(|editor| !editor.saving)
    }

    pub fn insert_description(&mut self, text: &str) {
        let Some(editor) = self.writable_description() else {
            return;
        };
        editor.error = None;
        editor.text.extend(sanitize_description_chars(text));
    }

    pub fn delete_description_backward(&mut self) {
        if let Some(editor) = self.writable_description() {
            editor.error = None;
            editor.text.pop();
        }
    }

    /// Replaces the Description editor's text from a toolkit's text field,
    /// sanitising line breaks and control characters as [`Self::insert_description`]
    /// does.
    pub fn set_description_text(&mut self, text: &str) {
        let Some(editor) = self.writable_description() else {
            return;
        };
        let sanitized: String = sanitize_description_chars(text).collect();
        if editor.text == sanitized {
            return;
        }
        editor.error = None;
        editor.text = sanitized;
    }

    pub fn clear_description(&mut self) {
        if let Some(editor) = self.writable_description() {
            editor.error = None;
            editor.text.clear();
        }
    }

    pub fn save_description(&mut self) -> Option<DescriptionEdit> {
        let editor = self.writable_description()?;
        let text = one_line_description(&editor.text);
        let kept_chars = text.chars().count();
        if kept_chars > MAX_WORKSPACE_DESCRIPTION_CHARS {
            editor.error = Some(description_too_long(kept_chars));
            return None;
        }
        editor.saving = true;
        editor.error = None;
        let edit = DescriptionEdit {
            origin: editor.origin.clone(),
            workspace_id: editor.workspace_id.clone(),
            path: editor.path.clone(),
            text,
        };
        self.submitted_description = self.description_editor.clone();
        Some(edit)
    }

    pub fn description_saved(&mut self, origin: &Origin, workspace_id: &WorkspaceId) {
        if self
            .submitted_description
            .as_ref()
            .is_some_and(|submitted| submitted.is_for(origin, workspace_id))
        {
            self.submitted_description = None;
        }
        if self
            .description_editor
            .as_ref()
            .is_some_and(|editor| editor.saving && editor.is_for(origin, workspace_id))
        {
            self.description_editor = None;
        }
    }

    pub fn description_save_failed(
        &mut self,
        origin: &Origin,
        workspace_id: &WorkspaceId,
        error: String,
    ) -> bool {
        let submitted = self
            .submitted_description
            .take_if(|submitted| submitted.is_for(origin, workspace_id));
        if let Some(editor) = self
            .description_editor
            .as_mut()
            .filter(|editor| editor.saving && editor.is_for(origin, workspace_id))
        {
            editor.saving = false;
            editor.error = Some(error);
            return true;
        }
        match submitted {
            Some(mut draft) if self.open && self.description_editor.is_none() => {
                draft.saving = false;
                draft.error = Some(error);
                self.description_editor = Some(draft);
                true
            }
            _ => false,
        }
    }

    pub fn cancel_description(&mut self) {
        self.description_editor = None;
    }

    /// Closes the Description editor over a Workspace of `origin`, which takes
    /// no Description from this side any longer, where nothing was written in
    /// it. What was written stays for the reader to copy, or to save once it
    /// may be, and one on its way is settled by its answer.
    pub fn let_go_of_description_on(&mut self, origin: &Origin) -> bool {
        self.description_editor
            .take_if(|editor| &editor.origin == origin && !editor.saving && !editor.is_written_in())
            .is_some()
    }
}

fn sanitize_description_chars(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars()
        .map(|character| {
            if character.is_whitespace() {
                ' '
            } else {
                character
            }
        })
        .filter(|character| !character.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;
    use shaman_protocol::{
        PathStyle, Repository, RepositoryId, SourceControlAvailability, SourceControlCapabilities,
        WorkspaceListingRevision,
    };

    fn root(name: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!(r"C:\Users\someone\{name}"))
        } else {
            PathBuf::from(format!("/Users/someone/{name}"))
        }
    }

    fn bare_workspace(path: PathBuf) -> Workspace {
        let mut ws = Workspace::directory(path.clone());
        ws.repository = Some(Box::new(Repository {
            id: RepositoryId("bare-repo".to_owned()),
            system: "git".to_owned(),
            metadata_directory: path.clone(),
            location: RepositoryLocation::Bare { root: path },
            availability: SourceControlAvailability::Available,
            capabilities: SourceControlCapabilities::discovery_only(),
            origin_url: None,
        }));
        ws.source_control = SourceControlAvailability::Available;
        ws
    }

    #[test]
    fn rows_stand_browse_first_while_query_empty_with_current_workspace_selected_and_bare_and_unavailable_marked()
     {
        let current = Workspace::directory(root("alpha"));
        let bare = bare_workspace(root("bare.git"));
        let mut unavailable = Workspace::directory(root("missing"));
        unavailable.unavailable = Some(WorkspaceUnavailability::Gone);

        let mut picker = WorkspacePicker::new(current.clone());
        let paths = WorkspacePaths {
            home: Some(if cfg!(windows) {
                r"C:\Users\someone".to_owned()
            } else {
                "/Users/someone".to_owned()
            }),
            style: if cfg!(windows) {
                PathStyle::Windows
            } else {
                PathStyle::Unix
            },
            sidekick_workspace: None,
        };
        picker.adopt_workspace_paths(paths.clone());
        let req = picker.open(
            DestinationPurpose::Landing(crate::landing::LandedBy::Choice),
            None,
        );
        assert!(picker.is_loading());
        picker.load(
            &req,
            WorkspaceListing {
                revision: WorkspaceListingRevision {
                    run: Default::default(),
                    changes: 0,
                },
                workspace_paths: paths,
                workspaces: vec![bare.clone(), current.clone(), unavailable.clone()],
            },
        );
        assert!(!picker.is_loading());
        let rows = picker.rows();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].kind, WorkspacePickerRowKind::Browse);
        assert!(
            !rows[0].selected,
            "current Workspace is selected, not Browse"
        );
        let WorkspacePickerRowKind::Workspace(first) = &rows[1].kind else {
            panic!("first Workspace row");
        };
        assert_eq!(first.name, "alpha");
        assert!(first.current);
        assert!(!first.bare);
        assert!(rows[1].selected);

        let WorkspacePickerRowKind::Workspace(second) = &rows[2].kind else {
            panic!("second Workspace row");
        };
        assert_eq!(second.name, "bare.git");
        assert!(second.bare);

        let WorkspacePickerRowKind::Workspace(third) = &rows[3].kind else {
            panic!("third Workspace row");
        };
        assert!(third.unavailable.is_some());

        // Choosing an unavailable Workspace is refused with its reason.
        assert!(picker.select_workspace(&unavailable.id));
        match picker.offer_selected() {
            Some(WorkspacePickerChoice::Refused(reason)) => {
                assert!(
                    reason.contains(WorkspaceUnavailability::Gone.reason()),
                    "{reason}"
                );
            }
            other => panic!("expected refusal, got {other:?}"),
        }

        // Typing a query hides the Browse row and narrows the Workspaces.
        picker.set_query("bare");
        let narrowed = picker.rows();
        assert_eq!(narrowed.len(), 1);
        assert!(matches!(
            &narrowed[0].kind,
            WorkspacePickerRowKind::Workspace(row) if row.bare
        ));
    }

    #[test]
    fn description_editor_validates_saves_and_recovers_on_failure() {
        let current = Workspace::directory(root("alpha"));
        let mut picker = WorkspacePicker::new(current.clone());
        let req = picker.open(
            DestinationPurpose::Landing(crate::landing::LandedBy::Choice),
            None,
        );
        picker.load(
            &req,
            WorkspaceListing {
                revision: WorkspaceListingRevision {
                    run: Default::default(),
                    changes: 0,
                },
                workspace_paths: WorkspacePaths::default(),
                workspaces: vec![current.clone()],
            },
        );
        assert!(picker.open_description_editor(Origin::Local, current.id.clone()));
        picker.set_description_text("Core desktop\nworkspace");
        let edit = picker.save_description().expect("saves within limit");
        assert_eq!(edit.text, "Core desktop workspace");
        assert!(picker.description_editor().unwrap().saving);

        // Failure gives back the draft with the error.
        assert!(picker.description_save_failed(
            &Origin::Local,
            &current.id,
            "disk full".to_owned()
        ));
        let view = picker.description_editor().unwrap();
        assert!(!view.saving);
        assert_eq!(view.error, Some("disk full"));
        assert_eq!(view.text, "Core desktop workspace");

        // Saving again and succeeding closes the editor.
        assert!(picker.save_description().is_some());
        picker.description_saved(&Origin::Local, &current.id);
        assert!(!picker.description_editor_is_open());
    }

    #[test]
    fn load_adopts_listing_workspace_paths_for_presented_roots_cross_os_remotes_and_sidekick_icon()
    {
        let win_paths = WorkspacePaths {
            home: Some(r"C:\Users\jake".to_owned()),
            style: shaman_protocol::PathStyle::Windows,
            sidekick_workspace: Some(r"C:\Users\jake\.shaman\sidekick".to_owned()),
        };
        let current = Workspace::directory(PathBuf::from(r"C:\Users\jake\.shaman\sidekick"));
        let project = Workspace::directory(PathBuf::from(r"C:\Users\jake\work\shaman"));
        let mut picker = WorkspacePicker::new(current.clone());
        picker.adopt_origin(Origin::Remote("winbox".to_owned()));
        let req = picker.open(
            DestinationPurpose::Landing(crate::landing::LandedBy::Choice),
            None,
        );
        picker.load(
            &req,
            WorkspaceListing {
                revision: WorkspaceListingRevision {
                    run: Default::default(),
                    changes: 1,
                },
                workspace_paths: win_paths,
                workspaces: vec![current, project],
            },
        );
        let rows = picker.rows();
        // Row 0 is Browse, row 1 is current (Sidekick with robot glyph), row 2 is Windows project with ~\work\shaman.
        let WorkspacePickerRowKind::Workspace(first) = &rows[1].kind else {
            panic!("expected current Sidekick workspace first");
        };
        assert_eq!(first.name, "Sidekick");
        assert_eq!(first.label, "Sidekick");
        assert_eq!(
            first.icon,
            shaman_icons::glyph(shaman_icons::SIDEKICK_ICON),
            "Sidekick workspace carries its robot glyph"
        );

        let WorkspacePickerRowKind::Workspace(second) = &rows[2].kind else {
            panic!("expected Windows remote project second");
        };
        assert_eq!(second.name, "shaman");
        assert_eq!(second.label, r"~\work\shaman");
    }

    #[test]
    fn rename_origins_and_forget_origin_rekey_picker_state_atomically() {
        let mut picker = WorkspacePicker::new(Workspace::directory(root("work")));
        let old = Origin::Remote("studio".to_owned());
        let renamed = Origin::Remote("lab".to_owned());
        let removed = Origin::Remote("oldbox".to_owned());
        picker.adopt_origin(old.clone());
        let req = picker.open(
            DestinationPurpose::Landing(crate::landing::LandedBy::Choice),
            None,
        );
        let ws = Workspace::directory(root("work"));
        picker.load(
            &req,
            WorkspaceListing {
                revision: WorkspaceListingRevision {
                    run: Default::default(),
                    changes: 1,
                },
                workspace_paths: WorkspacePaths::default(),
                workspaces: vec![ws.clone()],
            },
        );
        picker.hear(
            removed.clone(),
            WorkspaceListing {
                revision: WorkspaceListingRevision {
                    run: Default::default(),
                    changes: 1,
                },
                workspace_paths: WorkspacePaths::default(),
                workspaces: vec![Workspace::directory(root("gone"))],
            },
        );
        assert!(picker.open_description_editor(old.clone(), ws.id.clone()));

        let renames =
            crate::remotes::RemoteRenames::from_renamed(&[crate::remotes::RemoteRenamed {
                from: "studio".to_owned(),
                to: "lab".to_owned(),
            }]);
        picker.rename_origins(&renames);
        assert_eq!(picker.origin(), &renamed);
        assert_eq!(
            picker.selected_target().map(|(o, _)| o),
            Some(renamed.clone())
        );
        assert_eq!(
            picker.save_description().map(|edit| edit.origin),
            Some(renamed.clone())
        );

        picker.forget_origin(&removed);
        picker.adopt_origin(removed.clone());
        assert!(picker.listed_workspaces(&removed).is_empty());
    }
}
