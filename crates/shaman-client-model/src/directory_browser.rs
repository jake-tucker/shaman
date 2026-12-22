//! Directory Browser state: the tree of one Server's directories a Client
//! chooses a directory from — the Landing's, to work in, or the Client's own,
//! for a Setting naming directories there — read one directory at a time as the
//! reader opens it, and never from the Client's own disk. Shared between the
//! TUI and the desktop app (ADR-0084).

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use shaman_protocol::{
    DRIVE_LIST, DirectoryListing, DirectorySourceControl, ListDirectoryRequest, Origin, PathStyle,
    ResolveWorkspaceRequest,
};

use crate::destination::DestinationPurpose;

/// One listing request the Directory Browser sent the Server it browses, told
/// apart from every other so its answer reaches only the opening that asked
/// for it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DirectoryListingId(u64);

/// One listing the browser wants from the Server it browses: the identity its
/// answer will carry, and the directory it names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectoryListingAsk {
    pub listing_id: DirectoryListingId,
    pub request: ListDirectoryRequest,
}

/// Where the browser was opened from, which is where Esc takes the reader,
/// and so what a choice is for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DirectoryBrowserProvenance {
    /// Opened by `/browse`, its chord, or a Landing reading, so Esc closes it
    /// outright and a choice concludes as the purpose says.
    Standalone(DestinationPurpose),
    /// Opened from the Workspace Picker, by its Browse row or its key, so Esc
    /// goes back to the picker as the reader left it, and a choice closes
    /// the picker as well as the browser and concludes as the purpose the
    /// picker was opened for says.
    FromWorkspacePicker(DestinationPurpose),
    /// Opened from a row of the Move picker, so Esc goes back to that row, and
    /// a choice closes the picker as well as the browser and concludes as its
    /// purpose says.
    FromMovePicker(DestinationPurpose),
    /// Opened from the settings panel's editor of a list of directories.
    FromListEditor,
    /// Opened from Onboarding's Workspace Roots step.
    FromOnboarding,
}

impl DirectoryBrowserProvenance {
    /// What a choice concludes by, where a choice is somewhere to go.
    pub const fn purpose(&self) -> Option<&DestinationPurpose> {
        match self {
            Self::Standalone(purpose)
            | Self::FromWorkspacePicker(purpose)
            | Self::FromMovePicker(purpose) => Some(purpose),
            Self::FromListEditor | Self::FromOnboarding => None,
        }
    }
}

/// Where a row stands in the tree: the directories from the root down to it,
/// each by the path the Server spelled it at.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct RowKey(Vec<PathBuf>);

impl RowKey {
    pub fn root(directory: PathBuf) -> Self {
        Self(vec![directory])
    }

    fn child(&self, directory: &Path) -> Self {
        let mut chain = self.0.clone();
        chain.push(directory.to_owned());
        Self(chain)
    }

    /// The directory the row stands for, by the Server's own path, which is
    /// what a listing of it asks for.
    pub fn directory(&self) -> &Path {
        self.0.last().map_or(Path::new(""), PathBuf::as_path)
    }

    pub fn is_root(&self) -> bool {
        self.0.len() == 1
    }

    pub fn depth_len(&self) -> usize {
        self.0.len()
    }
}

/// A directory the reader chose in the browser.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChosenDirectory {
    /// The directory chosen, by the Server's own path.
    pub path: PathBuf,
    /// The Landing's Execution Directory as the browser opened, which the
    /// listings it asked for were read from.
    base: PathBuf,
}

impl ChosenDirectory {
    /// The Workspace resolution that lands the reader in the directory chosen.
    pub fn into_workspace_resolution(self) -> ResolveWorkspaceRequest {
        ResolveWorkspaceRequest {
            checkout_id: None,
            remembered_execution_directory: None,
            workspace_id: None,
            base: Some(self.base),
            path: self.path,
        }
    }
}

/// What one listing the browser awaits was asked for.
#[derive(Clone, Debug)]
enum Asked {
    Directory(PathBuf),
    Root(String),
}

/// What the Server has said of one directory's children.
#[derive(Clone, Debug)]
enum DirectoryEntries {
    Loading,
    Listed(DirectoryListing),
    Refused(String),
}

/// One row of the tree as a Client draws it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectoryBrowserRow {
    /// How deep beneath the root the row stands; the root is at 0.
    pub depth: usize,
    pub kind: DirectoryBrowserRowKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DirectoryBrowserRowKind {
    /// A directory the reader may stand on, open or closed.
    Directory {
        /// `None` for the root, which the Client names in the Server's own
        /// path syntax; every other row goes by the name the Server listed.
        name: Option<String>,
        key: RowKey,
        opened: bool,
        focused: bool,
        source_control: Option<DirectorySourceControl>,
    },
    /// Beneath an open directory still being read.
    Loading,
    /// Beneath an open directory the Server refused to read, saying why.
    Refused(String),
}

impl DirectoryBrowserRowKind {
    pub const fn is_directory(&self) -> bool {
        matches!(self, Self::Directory { .. })
    }
}

/// The Directory Browser's model state, shared between the TUI and the desktop
/// app.
#[derive(Clone, Debug, Default)]
pub struct DirectoryBrowser {
    provenance: Option<DirectoryBrowserProvenance>,
    server: Origin,
    field: String,
    leading: String,
    resolved: HashMap<String, PathBuf>,
    filter: String,
    field_refusal: Option<String>,
    root: PathBuf,
    base: PathBuf,
    tree: HashMap<PathBuf, DirectoryEntries>,
    opened: HashSet<RowKey>,
    focused: RowKey,
    entering: Option<RowKey>,
    awaiting: HashMap<DirectoryListingId, Asked>,
    refusal: Option<String>,
    shows_hidden: bool,
    sequence: u64,
}

impl DirectoryBrowser {
    /// Opens the browser afresh on `server`'s directories, rooted at
    /// `execution_directory` with the root open and focused, and asks for the
    /// root's children.
    pub fn open(
        &mut self,
        server: Origin,
        execution_directory: PathBuf,
        provenance: DirectoryBrowserProvenance,
    ) -> DirectoryListingAsk {
        self.close();
        self.provenance = Some(provenance);
        self.server = server;
        self.base.clone_from(&execution_directory);
        self.field = self.beneath(&execution_directory.to_string_lossy());
        self.leading = self.field_leading().to_owned();
        for spelling in [String::new(), self.leading.clone()] {
            self.resolved.insert(spelling, execution_directory.clone());
        }
        self.root.clone_from(&execution_directory);
        self.focus(RowKey::root(execution_directory));
        self.open_row(self.focused.clone())
            .expect("a fresh tree has listed nothing yet")
    }

    /// Closes the browser and forgets its tree, answering where it was opened
    /// from.
    pub fn close(&mut self) -> Option<DirectoryBrowserProvenance> {
        self.resolved.clear();
        self.filter.clear();
        self.field_refusal = None;
        self.tree.clear();
        self.opened.clear();
        self.entering = None;
        self.awaiting.clear();
        self.refusal = None;
        self.provenance.take()
    }

    pub const fn is_open(&self) -> bool {
        self.provenance.is_some()
    }

    pub fn provenance(&self) -> Option<&DirectoryBrowserProvenance> {
        self.provenance.as_ref()
    }

    pub fn purpose(&self) -> Option<&DestinationPurpose> {
        self.provenance
            .as_ref()
            .and_then(DirectoryBrowserProvenance::purpose)
    }

    pub fn server(&self) -> &Origin {
        &self.server
    }

    /// Re-keys the browser's Server and provenance when Remotes are renamed.
    pub fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        renames.apply_origin(&mut self.server);
        if let Some(provenance) = &mut self.provenance {
            match provenance {
                DirectoryBrowserProvenance::Standalone(purpose)
                | DirectoryBrowserProvenance::FromWorkspacePicker(purpose)
                | DirectoryBrowserProvenance::FromMovePicker(purpose) => {
                    purpose.rename_origins(renames);
                }
                DirectoryBrowserProvenance::FromListEditor
                | DirectoryBrowserProvenance::FromOnboarding => {}
            }
        }
    }

    pub fn field(&self) -> &str {
        &self.field
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn focused(&self) -> &RowKey {
        &self.focused
    }

    pub fn shows_hidden(&self) -> bool {
        self.shows_hidden
    }

    pub fn stands_on_drive_list(&self) -> bool {
        is_drive_list(&self.root)
    }

    /// The focused directory, or `None` when focus stands on the Windows
    /// drive list, which is no directory to start in.
    pub fn focused_directory(&self) -> Option<&Path> {
        let path = self.focused.directory();
        (!is_drive_list(path)).then_some(path)
    }

    /// Whether the root directory has a parent the tree can step up to.
    pub fn can_go_up(&self) -> bool {
        matches!(
            self.tree.get(&self.root),
            Some(DirectoryEntries::Listed(DirectoryListing {
                parent: Some(_),
                ..
            }))
        )
    }

    pub fn root_refusal(&self) -> Option<&str> {
        self.field_refusal
            .as_deref()
            .or_else(|| match self.tree.get(&self.root) {
                Some(DirectoryEntries::Refused(reason)) => Some(reason),
                _ => None,
            })
    }

    pub fn root_is_loading(&self) -> bool {
        self.awaiting
            .values()
            .any(|asked| matches!(asked, Asked::Root(_)))
    }

    pub fn refusal(&self) -> Option<&str> {
        self.refusal.as_deref()
    }

    pub fn refuse(&mut self, refusal: String) {
        self.refusal = Some(refusal);
    }

    pub fn select_previous(&mut self) {
        self.move_focus(-1);
    }

    pub fn select_next(&mut self) {
        self.move_focus(1);
    }

    /// Moves focus onto `key` if it is currently drawn, answering whether
    /// focus moved.
    pub fn focus_row(&mut self, key: RowKey) -> bool {
        if !self.is_open() || !self.directories().contains(&key) {
            return false;
        }
        let moved = self.focused != key;
        self.focus(key);
        moved
    }

    /// Focuses `key` and opens or closes it, as a pointer press on a row does.
    pub fn toggle_row(&mut self, key: RowKey) -> Option<DirectoryListingAsk> {
        if !self.is_open() || !self.directories().contains(&key) {
            return None;
        }
        self.focus(key);
        self.toggle_focused()
    }

    /// Focuses `key` and chooses it, as a double press on a row does.
    pub fn choose_row(
        &mut self,
        key: RowKey,
    ) -> Option<(DirectoryBrowserProvenance, ChosenDirectory)> {
        if !self.is_open() || !self.directories().contains(&key) {
            return None;
        }
        self.focus(key);
        self.choose_focused()
    }

    /// Opens the focused row where it is closed and closes it where it is
    /// open, answering the listing opening it asks for.
    pub fn toggle_focused(&mut self) -> Option<DirectoryListingAsk> {
        self.entering = None;
        if self.opened.remove(&self.focused) {
            return None;
        }
        self.open_focused().0
    }

    /// Opens the focused row, answering the listing that asks for and whether
    /// opening it re-rooted the tree (as opening a Windows drive does).
    pub fn open_focused(&mut self) -> (Option<DirectoryListingAsk>, bool) {
        if self.stands_on_drive_list() && self.focused.0.len() == 2 {
            let drive = self.focused.clone();
            let ask = self.root_at_drive(drive.directory().to_owned());
            return (ask, true);
        }
        (self.open_row(self.focused.clone()), false)
    }

    /// Opens the focused row and steps focus onto the first child drawn
    /// beneath it.
    pub fn enter_focused(&mut self) -> Option<DirectoryListingAsk> {
        let (ask, _) = self.open_focused();
        let row = self.focused.clone();
        if matches!(
            self.tree.get(row.directory()),
            Some(DirectoryEntries::Loading)
        ) {
            self.entering = Some(row);
        } else {
            self.step_into(&row);
        }
        ask
    }

    /// Steps focus onto the focused row's parent, closing nothing. On the root
    /// it stands the tree on the root's parent.
    pub fn focus_parent(&mut self) -> Option<DirectoryListingAsk> {
        if !self.focused.is_root() {
            let mut parent = self.focused.clone();
            parent.0.pop();
            self.focus(parent);
            return None;
        }
        self.go_up()
    }

    /// Stands the tree on the root's parent, as the Server named it, with
    /// focus on that parent and the former root open or closed beneath it as
    /// it stood. A root without a parent stands where it is.
    pub fn go_up(&mut self) -> Option<DirectoryListingAsk> {
        let Some(DirectoryEntries::Listed(DirectoryListing {
            parent: Some(parent),
            ..
        })) = self.tree.get(&self.root)
        else {
            return None;
        };
        let parent = parent.clone();
        self.root.clone_from(&parent);
        self.field = self.beneath(&parent.to_string_lossy());
        self.leading_changed();
        self.resolved.insert(self.leading.clone(), parent.clone());
        self.filter.clear();
        let beneath_parent = |row: RowKey| RowKey([vec![parent.clone()], row.0].concat());
        self.opened = std::mem::take(&mut self.opened)
            .into_iter()
            .map(beneath_parent)
            .collect();
        self.focus(RowKey::root(parent.clone()));
        self.open_row(RowKey::root(parent))
    }

    pub fn type_into_field(&mut self, text: &str) -> Option<DirectoryListingAsk> {
        let typed = text
            .chars()
            .filter(|character| !character.is_control())
            .collect::<String>();
        if typed.is_empty() {
            return None;
        }
        self.field.push_str(&typed);
        self.follow_field()
    }

    pub fn delete_from_field(&mut self) -> Option<DirectoryListingAsk> {
        self.field.pop()?;
        self.follow_field()
    }

    /// Replaces the path field with `text` (control characters stripped), as a
    /// toolkit's text field reports edits, and follows the root it now names.
    pub fn set_field(&mut self, text: &str) -> Option<DirectoryListingAsk> {
        let cleaned = text
            .chars()
            .filter(|character| !character.is_control())
            .collect::<String>();
        if cleaned == self.field {
            return None;
        }
        self.field = cleaned;
        self.refusal = None;
        self.follow_field()
    }

    /// Completes the path field to the focused row and a separator, answering
    /// whether the field changed and any listing the new root asks for.
    pub fn complete_field_checked(&mut self) -> (bool, Option<DirectoryListingAsk>) {
        let Some(names) = self.names_beneath_root(&self.focused) else {
            return (false, None);
        };
        let mut field = if self.known_directory(&self.leading).as_ref() == Some(&self.root) {
            self.leading.clone()
        } else {
            self.root.to_string_lossy().into_owned()
        };
        for name in names {
            field = self.beneath(&field);
            field.push_str(&name);
        }
        if !field.is_empty() {
            field = self.beneath(&field);
        }
        if field == self.field {
            return (false, None);
        }
        self.field = field;
        (true, self.follow_field())
    }

    pub fn complete_field(&mut self) -> Option<DirectoryListingAsk> {
        self.complete_field_checked().1
    }

    pub fn choose_focused(&mut self) -> Option<(DirectoryBrowserProvenance, ChosenDirectory)> {
        let path = self.focused.directory().to_owned();
        if is_drive_list(&path) {
            return None;
        }
        let base = self.base.clone();
        Some((self.close()?, ChosenDirectory { path, base }))
    }

    pub fn focused_is_bare(&self) -> bool {
        self.rows().iter().any(|row| {
            matches!(
                &row.kind,
                DirectoryBrowserRowKind::Directory {
                    focused: true,
                    source_control: Some(DirectorySourceControl::BareRepository),
                    ..
                }
            )
        })
    }

    pub fn focused_resolution(&self) -> ResolveWorkspaceRequest {
        ChosenDirectory {
            path: self.focused.directory().to_owned(),
            base: self.base.clone(),
        }
        .into_workspace_resolution()
    }

    pub fn opened_from_list_editor(&self) -> bool {
        self.provenance == Some(DirectoryBrowserProvenance::FromListEditor)
    }

    pub fn opened_from_onboarding(&self) -> bool {
        self.provenance == Some(DirectoryBrowserProvenance::FromOnboarding)
    }

    pub fn toggle_hidden(&mut self) {
        let drawn = self.directories();
        self.shows_hidden = !self.shows_hidden;
        let remaining = self.directories().into_iter().collect::<HashSet<_>>();
        if !remaining.contains(&self.focused) {
            let focus = drawn
                .iter()
                .position(|key| *key == self.focused)
                .unwrap_or_default();
            let nearest = drawn[..focus]
                .iter()
                .rev()
                .find(|key| remaining.contains(key))
                .cloned()
                .unwrap_or_else(|| RowKey::root(self.root.clone()));
            self.focus(nearest);
        }
    }

    /// Takes the Server's answer to `listing_id`, where it is one this
    /// opening still awaits, answering the listing it leads to asking for.
    pub fn load(
        &mut self,
        listing_id: DirectoryListingId,
        result: Result<DirectoryListing, String>,
    ) -> Option<DirectoryListingAsk> {
        let asked = self.awaiting.remove(&listing_id)?;
        match (asked, result) {
            (Asked::Directory(directory), Ok(listing)) => {
                let root = listing.root.clone();
                self.adopt(Some(&directory), listing);
                let entering = self.entering_listed(&directory);
                let listed = if directory == self.root {
                    let listed = (root != self.root).then(|| self.reroot(root)).flatten();
                    self.settle_focus();
                    listed
                } else {
                    None
                };
                let entering = entering.map(|row| {
                    if row.is_root() {
                        RowKey::root(self.root.clone())
                    } else {
                        row
                    }
                });
                if let Some(row) = entering.filter(|row| *row == self.focused) {
                    self.step_into(&row);
                }
                listed
            }
            (Asked::Directory(directory), Err(reason)) => {
                self.tree
                    .insert(directory.clone(), DirectoryEntries::Refused(reason));
                self.entering_listed(&directory);
                None
            }
            (Asked::Root(spelling), Ok(listing)) => {
                let root = listing.root.clone();
                self.resolved.insert(spelling.clone(), root.clone());
                self.adopt(None, listing);
                let filter = self.name_after(&spelling);
                self.stand_on(root, filter)
            }
            (Asked::Root(spelling), Err(reason)) => {
                self.field_refusal.get_or_insert(reason);
                self.walk_back(&spelling)
            }
        }
    }

    /// The tree projected from what the Server has said: the root first, then
    /// every open row's children beneath it, depth first.
    pub fn rows(&self) -> Vec<DirectoryBrowserRow> {
        let root = RowKey::root(self.root.clone());
        let read = match self.tree.get(root.directory()) {
            Some(DirectoryEntries::Listed(listing)) => Some(&listing.source_control),
            _ => None,
        };
        let mut rows = vec![self.directory_row(0, None, read, root.clone())];
        self.push_children(&root, 1, &mut rows);
        rows
    }

    /// The directories drawn, in the order the tree draws them.
    pub fn directories(&self) -> Vec<RowKey> {
        self.rows()
            .into_iter()
            .filter_map(|row| match row.kind {
                DirectoryBrowserRowKind::Directory { key, .. } => Some(key),
                _ => None,
            })
            .collect()
    }

    fn open_row(&mut self, row: RowKey) -> Option<DirectoryListingAsk> {
        let directory = row.directory().to_owned();
        self.opened.insert(row);
        if matches!(
            self.tree.get(&directory),
            Some(DirectoryEntries::Listed(_) | DirectoryEntries::Loading)
        ) {
            return None;
        }
        self.tree
            .insert(directory.clone(), DirectoryEntries::Loading);
        Some(self.ask(Asked::Directory(directory)))
    }

    fn ask(&mut self, asked: Asked) -> DirectoryListingAsk {
        self.sequence = self.sequence.wrapping_add(1);
        let listing_id = DirectoryListingId(self.sequence);
        let path = match &asked {
            Asked::Directory(directory) => directory.clone(),
            Asked::Root(leading) => PathBuf::from(leading),
        };
        self.awaiting.insert(listing_id, asked);
        DirectoryListingAsk {
            listing_id,
            request: ListDirectoryRequest {
                path,
                base: Some(self.base.clone()),
            },
        }
    }

    fn root_at_drive(&mut self, drive: PathBuf) -> Option<DirectoryListingAsk> {
        self.field = self.beneath(&drive.to_string_lossy());
        self.resolved.entry(spelling(&drive)).or_insert(drive);
        self.follow_field()
    }

    fn follow_field(&mut self) -> Option<DirectoryListingAsk> {
        let changed = self.field_leading() != self.leading;
        if changed {
            self.leading_changed();
        }
        match self.known_directory(&self.leading) {
            Some(root) => {
                let filter = self.name_after(&self.leading);
                self.stand_on(root, filter)
            }
            None if changed => Some(self.ask(Asked::Root(self.leading.clone()))),
            None => None,
        }
    }

    fn leading_changed(&mut self) {
        self.leading = self.field_leading().to_owned();
        self.field_refusal = None;
        self.awaiting
            .retain(|_, asked| !matches!(asked, Asked::Root(_)));
    }

    fn walk_back(&mut self, refused: &str) -> Option<DirectoryListingAsk> {
        let Some(shorter) = self.shorter(refused).map(str::to_owned) else {
            self.filter.clear();
            self.settle_focus();
            return None;
        };
        match self.known_directory(&shorter) {
            Some(directory) => {
                let filter = self.name_after(&shorter);
                self.stand_on(directory, filter)
            }
            None => Some(self.ask(Asked::Root(shorter))),
        }
    }

    fn stand_on(&mut self, root: PathBuf, filter: String) -> Option<DirectoryListingAsk> {
        let listed = (root != self.root).then(|| self.reroot(root)).flatten();
        self.filter = filter;
        self.settle_focus();
        listed
    }

    fn reroot(&mut self, root: PathBuf) -> Option<DirectoryListingAsk> {
        let beneath_root = |row: &RowKey| {
            let at = row
                .0
                .iter()
                .position(|directory| self.resolve(directory) == root)?;
            Some(RowKey(
                [vec![root.clone()], row.0[at + 1..].to_vec()].concat(),
            ))
        };
        let opened = self.opened.iter().filter_map(beneath_root).collect();
        let focused = beneath_root(&self.focused).unwrap_or_else(|| RowKey::root(root.clone()));
        self.opened = opened;
        self.focus(focused);
        self.root = root;
        self.open_row(RowKey::root(self.root.clone()))
    }

    fn adopt(&mut self, asked: Option<&Path>, listing: DirectoryListing) {
        let root = listing.root.clone();
        if let Some(asked) = asked.filter(|asked| *asked != root) {
            for directory in self.resolved.values_mut() {
                if directory.as_path() == asked {
                    directory.clone_from(&root);
                }
            }
            self.resolved.insert(spelling(asked), root.clone());
            self.tree
                .insert(asked.to_owned(), DirectoryEntries::Listed(listing.clone()));
        }
        self.resolved.insert(spelling(&root), root.clone());
        if let Some(parent) = &listing.parent {
            self.resolved
                .entry(spelling(parent))
                .or_insert_with(|| parent.clone());
        }
        self.tree.insert(root, DirectoryEntries::Listed(listing));
    }

    fn known_directory(&self, spelling: &str) -> Option<PathBuf> {
        if let Some(directory) = self.resolved.get(spelling) {
            return Some(directory.clone());
        }
        let (above, name) = self.split(spelling);
        if name.is_empty() || is_path_atom(name) {
            return None;
        }
        let Some(DirectoryEntries::Listed(listing)) = self.tree.get(&self.known_directory(above)?)
        else {
            return None;
        };
        listing
            .children
            .iter()
            .find(|child| child.name == name)
            .map(|child| self.resolve(&child.path))
    }

    fn resolve(&self, directory: &Path) -> PathBuf {
        self.resolved
            .get(spelling(directory).as_str())
            .cloned()
            .unwrap_or_else(|| directory.to_owned())
    }

    fn shorter<'a>(&self, spelling: &'a str) -> Option<&'a str> {
        let (above, _) = self.split(spelling);
        (spelling != "~" && above != spelling).then_some(above)
    }

    fn name_after(&self, leading: &str) -> String {
        let style = self.style();
        self.field
            .get(leading.len()..)
            .unwrap_or_default()
            .trim_start_matches(|character| style.is_separator(character))
            .split(|character| style.is_separator(character))
            .next()
            .unwrap_or_default()
            .to_owned()
    }

    fn settle_focus(&mut self) {
        let directories = self.directories();
        let drawn = directories.contains(&self.focused);
        if !self.filter.is_empty() && (!drawn || self.focused.is_root()) {
            let first = directories
                .into_iter()
                .nth(1)
                .unwrap_or_else(|| RowKey::root(self.root.clone()));
            self.focus(first);
        } else if !drawn {
            self.focus(RowKey::root(self.root.clone()));
        }
    }

    fn field_leading(&self) -> &str {
        let (leading, tail) = self.split(&self.field);
        if is_path_atom(tail) {
            &self.field
        } else {
            leading
        }
    }

    fn split<'a>(&self, text: &'a str) -> (&'a str, &'a str) {
        let style = self.style();
        let Some((index, separator)) = text
            .char_indices()
            .rfind(|(_, character)| style.is_separator(*character))
        else {
            return ("", text);
        };
        let after = index + separator.len_utf8();
        let head = &text[..index];
        let names_a_root = head.chars().all(|character| style.is_separator(character))
            || (style == PathStyle::Windows && head.ends_with(':'));
        let leading = if names_a_root { &text[..after] } else { head };
        (leading, &text[after..])
    }

    fn beneath(&self, path: &str) -> String {
        let style = self.style();
        let mut path = path.to_owned();
        if path
            .chars()
            .last()
            .is_some_and(|last| !style.is_separator(last))
        {
            path.push(style.separator());
        }
        path
    }

    fn style(&self) -> PathStyle {
        PathStyle::of_absolute(&self.base)
    }

    fn names_beneath_root(&self, row: &RowKey) -> Option<Vec<String>> {
        row.0
            .windows(2)
            .map(|pair| match self.tree.get(&pair[0]) {
                Some(DirectoryEntries::Listed(listing)) => listing
                    .children
                    .iter()
                    .find(|child| child.path == pair[1])
                    .map(|child| child.name.clone()),
                _ => None,
            })
            .collect()
    }

    fn push_children(&self, row: &RowKey, depth: usize, rows: &mut Vec<DirectoryBrowserRow>) {
        if !self.opened.contains(row) {
            return;
        }
        match self.tree.get(row.directory()) {
            None | Some(DirectoryEntries::Loading) => rows.push(DirectoryBrowserRow {
                depth,
                kind: DirectoryBrowserRowKind::Loading,
            }),
            Some(DirectoryEntries::Refused(_)) if row.is_root() => {}
            Some(DirectoryEntries::Refused(reason)) => rows.push(DirectoryBrowserRow {
                depth,
                kind: DirectoryBrowserRowKind::Refused(reason.clone()),
            }),
            Some(DirectoryEntries::Listed(listing)) => {
                let narrowed = row.is_root().then(|| self.filter.to_lowercase());
                let shown = listing.children.iter().filter(|child| {
                    (self.shows_hidden || !child.hidden)
                        && narrowed.as_ref().is_none_or(|filter| {
                            child.name.to_lowercase().starts_with(filter.as_str())
                        })
                });
                for child in shown {
                    let child_row = row.child(&child.path);
                    rows.push(self.directory_row(
                        depth,
                        Some(&child.name),
                        Some(&child.source_control),
                        child_row.clone(),
                    ));
                    self.push_children(&child_row, depth + 1, rows);
                }
            }
        }
    }

    fn directory_row(
        &self,
        depth: usize,
        name: Option<&str>,
        source_control: Option<&DirectorySourceControl>,
        key: RowKey,
    ) -> DirectoryBrowserRow {
        DirectoryBrowserRow {
            depth,
            kind: DirectoryBrowserRowKind::Directory {
                name: name.map(str::to_owned),
                opened: self.opened.contains(&key),
                focused: self.focused == key,
                source_control: source_control.cloned(),
                key,
            },
        }
    }

    fn move_focus(&mut self, distance: isize) {
        let mut directories = self.directories();
        let current = directories
            .iter()
            .position(|key| *key == self.focused)
            .unwrap_or(0);
        let length = directories.len() as isize;
        let next = (current as isize + distance).rem_euclid(length) as usize;
        self.focus(directories.swap_remove(next));
    }

    fn focus(&mut self, row: RowKey) {
        if self.focused != row {
            self.entering = None;
            self.focused = row;
        }
    }

    fn step_into(&mut self, row: &RowKey) {
        let directories = self.directories();
        let first_child = directories
            .iter()
            .position(|key| key == row)
            .and_then(|at| directories.get(at + 1))
            .filter(|next| next.0.len() == row.0.len() + 1);
        if let Some(child) = first_child.cloned() {
            self.focus(child);
        }
    }

    fn entering_listed(&mut self, directory: &Path) -> Option<RowKey> {
        self.entering
            .take_if(|row| row.directory() == directory)
            .filter(|row| *row == self.focused)
    }
}

fn is_path_atom(name: &str) -> bool {
    matches!(name, "~" | "." | "..")
}

fn is_drive_list(path: &Path) -> bool {
    path.as_os_str() == DRIVE_LIST
}

fn spelling(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use shaman_protocol::ChildDirectory;

    fn root() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\work")
        } else {
            PathBuf::from("/work")
        }
    }

    fn parent() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\")
        } else {
            PathBuf::from("/")
        }
    }

    #[test]
    fn a_choice_answers_where_the_browser_was_opened_from_and_so_its_purpose() {
        for provenance in [
            DirectoryBrowserProvenance::Standalone(DestinationPurpose::Landing(
                crate::landing::LandedBy::Choice,
            )),
            DirectoryBrowserProvenance::FromWorkspacePicker(DestinationPurpose::Landing(
                crate::landing::LandedBy::Choice,
            )),
            DirectoryBrowserProvenance::FromMovePicker(DestinationPurpose::Landing(
                crate::landing::LandedBy::Choice,
            )),
            DirectoryBrowserProvenance::FromListEditor,
        ] {
            let mut browser = DirectoryBrowser::default();
            browser.open(Origin::Local, root(), provenance.clone());
            let (answered, chosen) = browser.choose_focused().expect("the root is a directory");
            assert_eq!(answered, provenance);
            assert_eq!(chosen.path, root());
            assert!(!browser.is_open());
        }
    }

    #[test]
    fn go_up_and_set_field_and_toggle_hidden_work_as_specified() {
        let mut browser = DirectoryBrowser::default();
        let ask = browser.open(
            Origin::Local,
            root(),
            DirectoryBrowserProvenance::Standalone(DestinationPurpose::Landing(
                crate::landing::LandedBy::Choice,
            )),
        );
        assert!(!browser.can_go_up());
        browser.load(
            ask.listing_id,
            Ok(DirectoryListing {
                root: root(),
                parent: Some(parent()),
                source_control: DirectorySourceControl::Plain,
                children: vec![
                    ChildDirectory {
                        name: "crates".to_owned(),
                        path: root().join("crates"),
                        hidden: false,
                        source_control: DirectorySourceControl::Plain,
                    },
                    ChildDirectory {
                        name: ".git".to_owned(),
                        path: root().join(".git"),
                        hidden: true,
                        source_control: DirectorySourceControl::Plain,
                    },
                ],
            }),
        );
        assert!(browser.can_go_up());
        assert_eq!(browser.rows().len(), 2, "hidden directory left out");
        browser.toggle_hidden();
        assert_eq!(browser.rows().len(), 3, "hidden directory shown");

        // Narrowing by field focuses matching child, and Tab completes to it.
        let prefix = format!("{}cr", browser.field());
        browser.set_field(&prefix);
        assert_eq!(browser.filter(), "cr");
        assert_eq!(browser.focused().directory(), root().join("crates"));
        let (completed, ask) = browser.complete_field_checked();
        assert!(completed);
        assert!(browser.field().ends_with("crates/") || browser.field().ends_with(r"crates\"));
        let ask = ask.expect("completing onto crates asks for its listing");
        browser.load(
            ask.listing_id,
            Ok(DirectoryListing {
                root: root().join("crates"),
                parent: Some(root()),
                source_control: DirectorySourceControl::Plain,
                children: Vec::new(),
            }),
        );

        // Stepping up re-roots at parent (/work), then up again to /.
        let _ = browser.go_up();
        assert_eq!(browser.root(), root());
        let _ = browser.go_up();
        assert_eq!(browser.root(), parent());
    }
}
