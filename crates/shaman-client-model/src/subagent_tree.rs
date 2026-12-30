//! The Subagent tree followed for the open Session: the shared reading,
//! ordering, trail, stoppability and per-tree subscription state drawn by both
//! the TUI and the desktop app (ADR-0084).
//!
//! A tree holds its top-level Session first, then every Subagent beneath the
//! Session that spawned it — branches with live work ahead of settled ones,
//! most recently spawned first. A Sidekick's tree is read as any other's.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use shaman_protocol::{
    Activity, Origin, ProviderId, SessionId, SessionReference, SessionSnapshot, SubagentTreeChange,
    SubagentTreeEntry, SubagentTreeSnapshot, SubagentTreeTopLevel,
};

use crate::{
    pairings::{Named, Pairings, Reach},
    remotes::RemoteRenames,
};

/// How long a tree not yet in hand is drawn blank before it says Loading: the
/// same quiet period a Session still opening keeps, so a fast arrival never
/// flashes.
pub const TREE_LOADING_DELAY: Duration = Duration::from_millis(300);

/// An entry of a tree as its Server knows it: the Remote it lives on, by that
/// Server's name for it — none for that Server's own — and its identity there.
/// Two entries are one only where both agree.
type EntryKey<'a> = (Option<&'a str>, SessionId);

/// One entry beneath the top-level Session in depth-first order, with what its
/// tree guides need.
#[derive(Clone, Debug)]
pub struct TreeEntry<'a> {
    /// The Subagent, beneath the Session that spawned it.
    pub node: &'a SubagentTreeEntry,
    /// For each level above this entry's own, below the top-level Session:
    /// whether a later sibling still follows at that level.
    pub continues: Vec<bool>,
    /// Whether this entry is the last beneath the Session above it.
    pub last: bool,
    /// Whether this entry spawned Subagents of its own, which hang beneath its
    /// lines.
    pub spawned: bool,
}

/// The key an entry is known by within its tree.
fn key_of(entry: &SubagentTreeEntry) -> EntryKey<'_> {
    (entry.origin.as_deref(), entry.session_id)
}

/// The key of the Session that spawned an entry: on the Server its
/// `parent_origin` names, the tree's own where it names none.
fn parent_key_of(entry: &SubagentTreeEntry) -> EntryKey<'_> {
    (entry.parent_origin.as_deref(), entry.parent_session_id)
}

/// The Server and Workspace `entry`'s immediate parent in `tree` works in,
/// as the tree's Server names them: the top-level Session's where the tree
/// holds no entry for its spawner.
fn parent_place<'a>(
    tree: &'a SubagentTreeSnapshot,
    entry: &SubagentTreeEntry,
) -> (Option<&'a str>, &'a Path) {
    let (origin, session_id) = parent_key_of(entry);
    tree.subagents
        .iter()
        .find(|parent| parent.origin.as_deref() == origin && parent.session_id == session_id)
        .map_or((None, tree.top_level.workspace_path.as_path()), |parent| {
            (parent.origin.as_deref(), parent.workspace_path.as_path())
        })
}

/// Whether `entry` of `tree` lives on another Server, or works in another
/// Workspace, than the Session that spawned it: where an entry names where
/// it works, on every Client.
pub fn differs_from_parent(tree: &SubagentTreeSnapshot, entry: &SubagentTreeEntry) -> bool {
    parent_place(tree, entry) != (entry.origin.as_deref(), entry.workspace_path.as_path())
}

/// Whether any Subagent of `tree` lives on another Server or works in
/// another Workspace than the top-level Session, so the top-level entry
/// names its own Workspace too, on every Client.
pub fn spans_locations(tree: &SubagentTreeSnapshot) -> bool {
    let top = &tree.top_level.workspace_path;
    tree.subagents
        .iter()
        .any(|entry| entry.origin.is_some() || entry.workspace_path != *top)
}

impl TreeEntry<'_> {
    /// How deep beneath the top-level Session this entry stands (0 for direct
    /// children of the top-level Session).
    pub fn depth(&self) -> usize {
        self.continues.len()
    }

    /// The guides leading this entry's first line: a rule for each level above
    /// it with more to come, and its own branch.
    pub fn guides(&self) -> String {
        let mut guides = String::new();
        for continues in &self.continues {
            guides.push_str(if *continues { "│ " } else { "  " });
        }
        guides.push_str(if self.last { "└ " } else { "├ " });
        guides
    }

    /// The guides leading the lines beneath the entry's first: the rules above
    /// it as its first line draws them, its own branch's rule carried on to the
    /// sibling that follows it, and — in the column its Marker took — the rule
    /// its own Subagents hang from, where it spawned any.
    pub fn continuation_guides(&self) -> String {
        let mut guides = String::new();
        for continues in &self.continues {
            guides.push_str(if *continues { "│ " } else { "  " });
        }
        guides.push_str(if self.last { "  " } else { "│ " });
        guides.push_str(if self.spawned { "│ " } else { "  " });
        guides
    }
}

/// Where an entry of a tree works, as its middle line names it: its
/// Workspace, with that Workspace's Icon, preceded by the Remote it lives on
/// wherever that is not the tree's heading Origin.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EntryLocation {
    /// The Remote it lives on, by the name this Client knows it by — or the
    /// one the tree's Server gives it, where this Client holds no Pairing
    /// with it or it is this machine — where it is not the tree's heading
    /// Origin.
    pub remote: Option<String>,
    /// The presented root of the Workspace it works in, on its own Server.
    pub workspace_path: PathBuf,
    /// The Icon Catalog name of that Workspace's Icon, where it has one.
    pub workspace_icon: Option<String>,
}

/// One step in the band's trail above an open Subagent's Session: where
/// pressing it returns, and its Title.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrailCrumb {
    pub reference: SessionReference,
    pub title: String,
}

/// One working entry beneath an open Session, laid out as the tree it spawned
/// in for the Subagent Picker.
#[derive(Clone, Debug)]
pub struct WorkingTreeItem<'a> {
    /// The Session it opens, or, where this Client cannot reach it, the
    /// identity it is known by: its id on the Remote the tree's Server
    /// names, which nothing opens.
    pub reference: SessionReference,
    /// Where it lives, as this Client reaches it.
    pub reach: Reach,
    pub node: &'a SubagentTreeEntry,
    /// For each level above this entry's own, beneath the open Session: whether
    /// a later sibling still follows at that level.
    pub continues: Vec<bool>,
    /// Whether this entry is the last beneath the entry above it.
    pub last: bool,
}

impl WorkingTreeItem<'_> {
    /// How deep beneath the open Session this working entry stands (0 for
    /// direct children).
    pub fn depth(&self) -> usize {
        self.continues.len()
    }

    /// Tree guides leading this row in the Subagent Picker.
    pub fn guides(&self) -> String {
        let mut guides = String::new();
        for continues in &self.continues {
            guides.push_str(if *continues { "│ " } else { "  " });
        }
        guides.push_str(if self.last { "└ " } else { "├ " });
        guides
    }
}

/// One tree as the per-tree subscription has described it: its snapshot with
/// every change since applied. Its Subagents stand in the order the
/// subscription announced them, the tree order read from each entry's parent,
/// status, and spawn order. An entry on another Server is reached through
/// the Client's own [`Pairings`], by the key its entry gives.
#[derive(Clone, Debug)]
pub struct SubagentTreeReading {
    origin: Origin,
    tree: SubagentTreeSnapshot,
    pairings: Pairings,
}

impl SubagentTreeReading {
    /// The tree `snapshot` describes, headed on `origin`, reaching no Server
    /// but `origin` until it is told the Client's [`Pairings`].
    pub fn new(origin: Origin, snapshot: SubagentTreeSnapshot) -> Self {
        Self {
            origin,
            tree: snapshot,
            pairings: Pairings::default(),
        }
    }

    /// This tree, reaching other Servers through `pairings`.
    #[must_use]
    pub fn with_pairings(mut self, pairings: Pairings) -> Self {
        self.pairings = pairings;
        self
    }

    /// Reaches other Servers through `pairings` from now on.
    pub fn set_pairings(&mut self, pairings: Pairings) {
        self.pairings = pairings;
    }

    /// Where `entry` lives, as this Client reaches it: its Origin, or the
    /// Server it cannot be opened on.
    pub fn entry_reach(&self, entry: &SubagentTreeEntry) -> Reach {
        self.pairings.reach(Named::entry(&self.origin, entry))
    }

    pub const fn origin(&self) -> &Origin {
        &self.origin
    }

    pub const fn snapshot(&self) -> &SubagentTreeSnapshot {
        &self.tree
    }

    pub const fn top_level(&self) -> &SubagentTreeTopLevel {
        &self.tree.top_level
    }

    /// The guides leading the lines beneath the top-level entry's first: in the
    /// column its Marker took, the rule the entries beneath it hang from, where
    /// any stand beneath it.
    pub fn top_level_continuation_guides(&self) -> String {
        if self.entry_count() > 0 { "│ " } else { "  " }.to_owned()
    }

    /// How many entries stand beneath the top-level Session, at any depth.
    pub fn entry_count(&self) -> usize {
        self.depth_first().len()
    }

    /// The Session an entry of this tree stands for, as this Client reaches it
    /// — `origin` being the Remote the tree's Server names, if any: on the
    /// tree's own Server, or on the Server the key its entries give for
    /// `origin` names, which this Client knows by a name of its own. A
    /// Session on a Server this Client holds no Pairing with is nothing it
    /// can reach.
    pub fn reference_to(
        &self,
        origin: Option<&str>,
        session_id: SessionId,
    ) -> Option<SessionReference> {
        let fingerprint = origin.and_then(|origin| {
            self.tree
                .subagents
                .iter()
                .find(|entry| entry.origin.as_deref() == Some(origin))
                .and_then(|entry| entry.origin_fingerprint.as_deref())
        });
        self.pairings
            .reach(Named {
                heading: &self.origin,
                origin,
                origin_fingerprint: fingerprint,
            })
            .origin()
            .map(|reached| SessionReference::new(reached.clone(), session_id))
    }

    /// Whether `reference` names a Session whose tree this is: the top-level
    /// Session, or a Subagent beneath it.
    pub fn contains(&self, reference: &SessionReference) -> bool {
        let Some(mut at) = self.local_key(reference) else {
            return false;
        };
        // A Subagent cannot be its own ancestor, so a walk longer than the tree
        // is one round a cycle, and ends there.
        for _ in 0..=self.tree.subagents.len() {
            if self.is_top_level(at) {
                return true;
            }
            let Some(entry) = self.entry_at(at) else {
                return false;
            };
            at = parent_key_of(entry);
        }
        false
    }

    pub fn top_level_reference(&self) -> SessionReference {
        SessionReference::new(self.origin.clone(), self.tree.top_level.session_id)
    }

    /// Resolves `reference` into the key the tree knows it by, if
    /// `reference` can live in this tree.
    fn local_key(&self, reference: &SessionReference) -> Option<EntryKey<'_>> {
        if reference.origin == self.origin {
            return Some((None, reference.session_id));
        }
        Some((
            Some(self.tree_name_of(&reference.origin)?),
            reference.session_id,
        ))
    }

    /// The name the tree's Server gives the Server this Client reaches as
    /// `origin`, where any entry of the tree lives there.
    fn tree_name_of(&self, origin: &Origin) -> Option<&str> {
        self.tree.subagents.iter().find_map(|entry| {
            let name = entry.origin.as_deref()?;
            (self.entry_reach(entry).origin() == Some(origin)).then_some(name)
        })
    }

    /// Whether `key` names the top-level Session.
    fn is_top_level(&self, (origin, session_id): EntryKey<'_>) -> bool {
        origin.is_none() && session_id == self.tree.top_level.session_id
    }

    /// The Subagent entry the tree knows by `key`.
    fn entry_at(&self, (origin, session_id): EntryKey<'_>) -> Option<&SubagentTreeEntry> {
        self.tree
            .subagents
            .iter()
            .find(|entry| entry.origin.as_deref() == origin && entry.session_id == session_id)
    }

    /// The Subagent entry matching `reference`, where this tree holds one.
    pub fn subagent_entry(&self, reference: &SessionReference) -> Option<&SubagentTreeEntry> {
        self.entry_at(self.local_key(reference)?)
    }

    /// The direct parent Session of a Subagent `reference` in this tree, on
    /// whichever Server it lives.
    pub fn parent_reference_of(&self, reference: &SessionReference) -> Option<SessionReference> {
        let (origin, session_id) = parent_key_of(self.subagent_entry(reference)?);
        self.reference_to(origin, session_id)
    }

    /// The trail of ancestor Sessions above a Subagent `open`, ordered from the
    /// top-level Session down to the Session that directly spawned `open`.
    /// Empty for a top-level Session.
    pub fn trail_for(&self, open: &SessionReference) -> Vec<TrailCrumb> {
        let Some(entry) = self.subagent_entry(open) else {
            return Vec::new();
        };
        let mut chain = Vec::new();
        let mut at = parent_key_of(entry);
        let mut seen = HashSet::new();
        seen.insert(key_of(entry));
        for _ in 0..=self.tree.subagents.len() {
            if !seen.insert(at) {
                break;
            }
            if self.is_top_level(at) {
                chain.push(TrailCrumb {
                    reference: self.top_level_reference(),
                    title: self.tree.top_level.title.clone(),
                });
                break;
            }
            if let Some(parent_entry) = self.entry_at(at) {
                if let Some(reference) = self.reference_to(at.0, parent_entry.session_id) {
                    let title = if !parent_entry.title.trim().is_empty() {
                        parent_entry.title.clone()
                    } else if !parent_entry.name.trim().is_empty() {
                        parent_entry.name.clone()
                    } else {
                        "Subagent".to_owned()
                    };
                    chain.push(TrailCrumb { reference, title });
                }
                at = parent_key_of(parent_entry);
            } else {
                break;
            }
        }
        chain.reverse();
        chain
    }

    /// The Provider `session` runs on, walking up through spawners and known
    /// session Providers to the heading Session's Provider.
    pub fn provider_of(
        &self,
        session: &SessionReference,
        known_providers: &HashMap<SessionReference, ProviderId>,
    ) -> Option<ProviderId> {
        if let Some(provider) = known_providers.get(session) {
            return Some(provider.clone());
        }
        let mut at = self.local_key(session)?;
        for _ in 0..=self.tree.subagents.len() {
            if let Some(reference) = self.reference_to(at.0, at.1)
                && let Some(provider) = known_providers.get(&reference)
            {
                return Some(provider.clone());
            }
            if self.is_top_level(at) {
                return self.tree.top_level.provider.clone();
            }
            at = parent_key_of(self.entry_at(at)?);
        }
        None
    }

    pub fn apply(&mut self, change: SubagentTreeChange) {
        self.tree.apply(change);
    }

    /// Where `entry` works: its Workspace, and its Remote where that is not
    /// the tree's heading Origin.
    pub fn location_of(&self, entry: &SubagentTreeEntry) -> EntryLocation {
        let remote = entry.origin.as_deref().map(|named| {
            self.entry_reach(entry)
                .paired_remote()
                .unwrap_or(named)
                .to_owned()
        });
        EntryLocation {
            remote,
            workspace_path: entry.workspace_path.clone(),
            workspace_icon: entry.workspace_icon.clone(),
        }
    }

    /// Whether `entry` lives on another Server, or works in another
    /// Workspace, than the Session that spawned it.
    pub fn differs_from_parent(&self, entry: &SubagentTreeEntry) -> bool {
        differs_from_parent(&self.tree, entry)
    }

    /// What `entry`'s middle line names, where it has one: its location,
    /// wherever its Server or Workspace differs from its immediate parent's.
    /// An entry where its spawner works says nothing of where.
    pub fn location_beneath_parent(&self, entry: &SubagentTreeEntry) -> Option<EntryLocation> {
        self.differs_from_parent(entry)
            .then(|| self.location_of(entry))
    }

    /// Whether any Subagent of the tree lives on another Server or works in
    /// another Workspace than the top-level Session, so the top-level entry
    /// names its own Workspace too.
    pub fn top_level_spans_locations(&self) -> bool {
        spans_locations(&self.tree)
    }

    /// Where the top-level Session works, which its entry names where
    /// [`Self::top_level_spans_locations`] says the tree spans more than one
    /// place.
    pub fn top_level_location(&self) -> EntryLocation {
        EntryLocation {
            remote: None,
            workspace_path: self.tree.top_level.workspace_path.clone(),
            workspace_icon: self.tree.top_level.workspace_icon.clone(),
        }
    }

    /// Re-keys the tree's Origin in one atomic pass, and the names its
    /// entries give their Remotes where those are this Client's own: the
    /// names of this machine's own Server's tree. Another Server's names for
    /// its Remotes are its own, and stay.
    pub fn rename_origins(&mut self, renames: &RemoteRenames) {
        let names_are_ours = self.origin == Origin::Local;
        renames.apply_origin(&mut self.origin);
        if !names_are_ours {
            return;
        }
        for entry in &mut self.tree.subagents {
            for origin in [&mut entry.origin, &mut entry.parent_origin] {
                if let Some(old_name) = origin.as_deref()
                    && let Some(new_name) = renames.renamed_name(old_name)
                {
                    *origin = Some(new_name.to_owned());
                }
            }
        }
    }

    /// How many entries, at any depth, are working now.
    pub fn working_count(&self) -> usize {
        self.depth_first()
            .iter()
            .filter(|entry| entry.node.is_working())
            .count()
    }

    /// How many entries, at any depth, are Monitoring now.
    pub fn monitoring_count(&self) -> usize {
        self.depth_first()
            .iter()
            .filter(|entry| entry.node.is_monitoring())
            .count()
    }

    /// What a header counting the tree's entries says beside the count of
    /// those running: "3 active, 1 monitoring", naming neither where there
    /// are none of it, and nothing where nothing runs.
    pub fn running_words(&self) -> Option<String> {
        let said = [
            (self.working_count(), "active"),
            (self.monitoring_count(), "monitoring"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, word)| format!("{count} {word}"))
        .collect::<Vec<_>>();
        (!said.is_empty()).then(|| said.join(", "))
    }

    /// The Sessions whose branch holds work still going.
    fn live_branches(&self) -> HashSet<EntryKey<'_>> {
        self.branches_with(SubagentTreeEntry::is_working)
    }

    /// The Sessions whose branch holds an entry `going` says is: every such
    /// Subagent, and each Session above it — each known by its Origin and
    /// identity, so one of a Remote's never lends its work to one of this
    /// Server's sharing its identity.
    fn branches_with(&self, going: fn(&SubagentTreeEntry) -> bool) -> HashSet<EntryKey<'_>> {
        let parents = self
            .tree
            .subagents
            .iter()
            .map(|entry| (key_of(entry), parent_key_of(entry)))
            .collect::<HashMap<_, _>>();
        let mut live = HashSet::new();
        for entry in &self.tree.subagents {
            if !going(entry) {
                continue;
            }
            // A Session already marked had the Sessions above it marked with
            // it, which also ends a walk that runs round a cycle.
            let mut session = key_of(entry);
            while live.insert(session) {
                let Some(parent) = parents.get(&session) else {
                    break;
                };
                session = *parent;
            }
        }
        live
    }

    /// Every entry beneath the top-level Session depth-first: each Subagent
    /// after the Session that spawned it, its own descendants after it. Among
    /// sibling Subagents, a branch with work still going anywhere in it comes
    /// first, then one with a Subagent Monitoring, then the settled ones, and
    /// within each the most recently spawned comes first. A Subagent whose
    /// spawner the tree does not reach stands for nothing here.
    pub fn depth_first(&self) -> Vec<TreeEntry<'_>> {
        let live = self.live_branches();
        let monitoring = self.branches_with(SubagentTreeEntry::is_monitoring);
        let mut children: HashMap<EntryKey<'_>, Vec<&SubagentTreeEntry>> = HashMap::new();
        for entry in &self.tree.subagents {
            children
                .entry(parent_key_of(entry))
                .or_default()
                .push(entry);
        }
        for siblings in children.values_mut() {
            siblings.sort_by_key(|entry| {
                (
                    std::cmp::Reverse(live.contains(&key_of(entry))),
                    std::cmp::Reverse(monitoring.contains(&key_of(entry))),
                    std::cmp::Reverse(entry.spawn_order),
                )
            });
        }
        let top = children
            .remove(&(None, self.tree.top_level.session_id))
            .unwrap_or_default();
        let mut ordered = Vec::with_capacity(self.tree.subagents.len());
        let mut visited = HashSet::new();
        // Each frame: the siblings still to visit at one level, and the
        // continuation guides above that level.
        let mut stack: Vec<(std::vec::IntoIter<&SubagentTreeEntry>, Vec<bool>)> =
            vec![(top.into_iter(), Vec::new())];
        while let Some((siblings, continues)) = stack.last_mut() {
            let Some(node) = siblings.next() else {
                stack.pop();
                continue;
            };
            let last = siblings.len() == 0;
            let continues = continues.clone();
            ordered.push(TreeEntry {
                node,
                continues: continues.clone(),
                last,
                spawned: children.contains_key(&key_of(node)),
            });
            if visited.insert(key_of(node))
                && let Some(below) = children.remove(&key_of(node))
            {
                let mut deeper = continues;
                deeper.push(!last);
                stack.push((below.into_iter(), deeper));
            }
        }
        ordered
    }

    /// The working Subagents beneath `open`, laid out in the tree they spawned
    /// in for the Subagent Picker, on whichever Server they live, one this
    /// Client holds no Pairing with included.
    ///
    /// Settled Subagents, and those whose Remote does not answer, are
    /// omitted; their working descendants are lifted so no working Subagent
    /// is hidden.
    pub fn working_subtree_beneath<'a>(
        &'a self,
        open: &SessionReference,
    ) -> Vec<WorkingTreeItem<'a>> {
        let Some(root_key) = self.local_key(open) else {
            return Vec::new();
        };
        let live = self.live_branches();
        let mut children: HashMap<EntryKey<'_>, Vec<&SubagentTreeEntry>> = HashMap::new();
        for entry in &self.tree.subagents {
            children
                .entry(parent_key_of(entry))
                .or_default()
                .push(entry);
        }
        for siblings in children.values_mut() {
            // Preserve the order they spawned in, matching the tree they
            // spawned in.
            siblings.sort_by_key(|entry| entry.spawn_order);
        }

        // Collect direct working children of `parent`, lifting working
        // descendants through any settled intermediary so settled entries never
        // appear in the picker.
        fn collect_working_subagents<'a>(
            parent: EntryKey<'a>,
            children: &HashMap<EntryKey<'a>, Vec<&'a SubagentTreeEntry>>,
            live: &HashSet<EntryKey<'a>>,
            visited: &mut HashSet<EntryKey<'a>>,
            out: &mut Vec<&'a SubagentTreeEntry>,
        ) {
            let Some(list) = children.get(&parent) else {
                return;
            };
            for &entry in list {
                let key = key_of(entry);
                if !live.contains(&key) || !visited.insert(key) {
                    continue;
                }
                if entry.is_working() {
                    out.push(entry);
                } else {
                    collect_working_subagents(key, children, live, visited, out);
                }
            }
        }

        let mut visited = HashSet::new();
        visited.insert(root_key);
        let mut top = Vec::new();
        collect_working_subagents(root_key, &children, &live, &mut visited, &mut top);

        let mut ordered = Vec::new();
        let mut stack: Vec<(std::vec::IntoIter<&SubagentTreeEntry>, Vec<bool>)> =
            vec![(top.into_iter(), Vec::new())];
        while let Some((siblings, continues)) = stack.last_mut() {
            let Some(node) = siblings.next() else {
                stack.pop();
                continue;
            };
            let last = siblings.len() == 0;
            let continues = continues.clone();
            let reach = self.entry_reach(node);
            let lives_on = reach
                .origin()
                .cloned()
                .unwrap_or_else(|| Origin::Remote(node.origin.clone().unwrap_or_default()));
            ordered.push(WorkingTreeItem {
                reference: SessionReference::new(lives_on, node.session_id),
                reach,
                node,
                continues: continues.clone(),
                last,
            });
            let mut below = Vec::new();
            collect_working_subagents(key_of(node), &children, &live, &mut visited, &mut below);
            if !below.is_empty() {
                let mut deeper = continues;
                deeper.push(!last);
                stack.push((below.into_iter(), deeper));
            }
        }
        ordered
    }
}

/// A subscription that ended without a tree to go on showing, and what it
/// answered for.
#[derive(Clone, Debug)]
struct TreeEnd {
    through: SessionReference,
    tree: Option<SubagentTreeReading>,
    failure: Option<String>,
}

/// An open Session whose tree, not yet in hand, is asked through the
/// top-level Session heading it rather than through itself.
#[derive(Clone, Debug)]
struct AskedThrough {
    opened: SessionReference,
    tree: SessionReference,
}

/// What the Aside knows of the open Session's Subagent tree right now.
#[derive(Clone, Copy, Debug)]
pub enum SubagentTreeStatus<'a> {
    /// The tree is in hand.
    Ready(&'a SubagentTreeReading),
    /// The tree is still arriving; `loading` once its quiet delay has passed.
    Arriving { loading: bool },
    /// The tree could not be read, in the Server's words.
    Failed(&'a str),
    /// The tree's top-level Session was deleted.
    Gone,
}

/// The per-tree subscription state followed by a Client for its open Session,
/// together with what opened Sessions have revealed about brokered Subagents
/// and per-Session Providers.
#[derive(Clone, Debug, Default)]
pub struct SubagentTreeFollow {
    /// The Session the subscription whose tree is in hand was asked through.
    through: Option<SessionReference>,
    reading: Option<SubagentTreeReading>,
    /// The subscription that ended without a tree to go on showing.
    ended: Option<TreeEnd>,
    /// The quiet-period deadline for a tree not yet in hand, keyed by the
    /// Session it is asked through.
    waiting: Option<(SessionReference, Instant)>,
    /// The open Session whose tree, not yet in hand, is to be asked through
    /// the top-level Session named beside it rather than through itself: a
    /// remote Subagent opened from its Intervention's Notification.
    asked_through: Option<AskedThrough>,
    /// Subagents seen as `brokered: true` in any opened Session's Transcript.
    known_brokered: HashSet<SessionReference>,
    /// Providers seen on opened Sessions, for deciding whether a native
    /// Subagent may be stopped alone.
    known_providers: HashMap<SessionReference, ProviderId>,
    /// The Client's own Pairings, which every tree in hand reaches other
    /// Servers through.
    pairings: Pairings,
}

impl SubagentTreeFollow {
    /// Takes the Client's own Pairings, which every tree in hand reaches
    /// other Servers through from now on.
    pub fn know_pairings(&mut self, pairings: Pairings) {
        if let Some(reading) = &mut self.reading {
            reading.set_pairings(pairings.clone());
        }
        if let Some(reading) = self.ended.as_mut().and_then(|end| end.tree.as_mut()) {
            reading.set_pairings(pairings.clone());
        }
        self.pairings = pairings;
    }

    /// The Session the per-tree subscription should be asked through, or `None`
    /// when no Session is open. Moving between Sessions of the tree already in
    /// hand keeps the subscription it came from, so the Section stands as it
    /// is.
    pub fn tree_request(&self, open: Option<&SessionReference>) -> Option<SessionReference> {
        let open = open?;
        if self.ended_for(open).is_some() {
            return None;
        }
        Some(self.wanted(open))
    }

    fn wanted(&self, open: &SessionReference) -> SessionReference {
        match &self.through {
            Some(through) if self.covers(open) => through.clone(),
            _ => self
                .asked_through
                .as_ref()
                .filter(|asked| asked.opened == *open)
                .map_or_else(|| open.clone(), |asked| asked.tree.clone()),
        }
    }

    fn ended_for(&self, open: &SessionReference) -> Option<&TreeEnd> {
        self.ended.as_ref().filter(|end| {
            end.through == *open || end.tree.as_ref().is_some_and(|tree| tree.contains(open))
        })
    }

    fn covers(&self, open: &SessionReference) -> bool {
        self.reading
            .as_ref()
            .is_some_and(|reading| reading.contains(open))
    }

    /// The tree the open Session belongs to, where in hand.
    pub fn tree_for(&self, open: &SessionReference) -> Option<&SubagentTreeReading> {
        self.covers(open).then_some(()).and(self.reading.as_ref())
    }

    /// The top-level Session heading the Subagent tree `open` belongs to, where
    /// a tree in hand (or ended) names it.
    pub fn top_level_of(&self, open: &SessionReference) -> Option<SessionReference> {
        let reading = self
            .tree_for(open)
            .or_else(|| self.ended_for(open).and_then(|end| end.tree.as_ref()))?;
        Some(reading.top_level_reference())
    }

    /// Notes that the reader opened `opened`, clearing any ended failure for
    /// its tree so the subscription is asked afresh, and starting its quiet
    /// loading window if no tree is in hand yet.
    pub fn note_opened(&mut self, opened: &SessionReference, now: Instant) {
        self.note_opened_through(opened, None, now);
    }

    /// Notes that the reader opened `opened` as [`Self::note_opened`] does,
    /// asking its tree through the top-level Session `tree` where given and
    /// no tree in hand holds it.
    pub fn note_opened_through(
        &mut self,
        opened: &SessionReference,
        tree: Option<&SessionReference>,
        now: Instant,
    ) {
        self.asked_through = tree
            .filter(|tree| *tree != opened)
            .map(|tree| AskedThrough {
                opened: opened.clone(),
                tree: tree.clone(),
            });
        if self.ended_for(opened).is_some() {
            self.ended = None;
        }
        if !self.covers(opened) {
            let wanted = self.wanted(opened);
            let deadline = now.checked_add(TREE_LOADING_DELAY).unwrap_or(now);
            self.waiting = Some((wanted, deadline));
        } else {
            self.waiting = None;
        }
    }

    /// Notes that `landed` became the open Session without an opening this
    /// follow saw begin — a Client attaching before it moves its route — so
    /// a tree whose subscription ended is asked for again, as opening one of
    /// its Sessions asks.
    pub fn note_landed(&mut self, landed: &SessionReference) {
        if self.ended_for(landed).is_some() {
            self.ended = None;
        }
    }

    /// Records brokered Subagents and the Provider observed in `snapshot`,
    /// which lives at `reference`.
    pub fn note_snapshot(&mut self, reference: &SessionReference, snapshot: &SessionSnapshot) {
        let provider = snapshot
            .turns
            .iter()
            .rev()
            .find_map(|turn| turn.agent.as_ref())
            .map(|agent| agent.selection.provider.clone())
            .or_else(|| {
                snapshot
                    .session
                    .agent_selection
                    .as_ref()
                    .map(|selection| selection.provider.clone())
            });
        if let Some(provider) = provider {
            self.known_providers.insert(reference.clone(), provider);
        }
        for activity in &snapshot.activities {
            if let Activity::Subagent {
                session_id,
                brokered: true,
                ..
            } = activity
                && let Some(named) = Named::spawned_by(&reference.origin, activity)
                && let Reach::Paired(lives_on) = self.pairings.reach(named)
            {
                self.known_brokered
                    .insert(SessionReference::new(lives_on, *session_id));
            }
        }
    }

    /// Records `session` as a brokered Subagent explicitly (useful in tests and
    /// fixtures).
    pub fn note_brokered(&mut self, session: SessionReference) {
        self.known_brokered.insert(session);
    }

    /// When the tree the open Session wants may first say Loading, while that
    /// moment is still ahead.
    pub fn loading_deadline(
        &self,
        open: Option<&SessionReference>,
        now: Instant,
    ) -> Option<Instant> {
        let open = open?;
        let wanted = self.tree_request(Some(open))?;
        if self.covers(open) {
            return None;
        }
        self.waiting
            .as_ref()
            .filter(|(waited_for, deadline)| *waited_for == wanted && *deadline > now)
            .map(|(_, deadline)| *deadline)
    }

    /// How the tree for `open` stands as of `now`.
    pub fn status(&self, open: &SessionReference, now: Instant) -> SubagentTreeStatus<'_> {
        if let Some(end) = self.ended_for(open) {
            return end
                .failure
                .as_deref()
                .map_or(SubagentTreeStatus::Gone, SubagentTreeStatus::Failed);
        }
        if let Some(reading) = self.tree_for(open) {
            return SubagentTreeStatus::Ready(reading);
        }
        let wanted = self.wanted(open);
        let loading = self
            .waiting
            .as_ref()
            .is_some_and(|(waited_for, deadline)| *waited_for == wanted && now >= *deadline);
        SubagentTreeStatus::Arriving { loading }
    }

    /// Takes one event from the subscription asked through `through`, answering
    /// whether anything drawn from the tree may have moved.
    pub fn receive(
        &mut self,
        through: SessionReference,
        event: crate::events::SubagentTreeEvent,
        open: Option<&SessionReference>,
    ) -> bool {
        if self.tree_request(open).as_ref() != Some(&through) {
            return false;
        }
        match event {
            crate::events::SubagentTreeEvent::Snapshot(snapshot) => {
                self.reading = Some(
                    SubagentTreeReading::new(through.origin.clone(), snapshot)
                        .with_pairings(self.pairings.clone()),
                );
                self.through = Some(through);
                self.waiting = None;
                true
            }
            crate::events::SubagentTreeEvent::ChangeSkipped => false,
            crate::events::SubagentTreeEvent::Changed(change) => {
                if self.through.as_ref() != Some(&through) {
                    return false;
                }
                let Some(reading) = &mut self.reading else {
                    return false;
                };
                reading.apply(change);
                true
            }
            crate::events::SubagentTreeEvent::Failed(message) => {
                self.end_tree(through, Some(message));
                true
            }
            crate::events::SubagentTreeEvent::Deleted => {
                self.end_tree(through, None);
                true
            }
        }
    }

    fn end_tree(&mut self, through: SessionReference, failure: Option<String>) {
        let tree = if self.through.as_ref() == Some(&through) {
            self.through = None;
            self.reading.take()
        } else {
            None
        };
        self.waiting = None;
        self.ended = Some(TreeEnd {
            through,
            tree,
            failure,
        });
    }

    /// Re-keys the followed tree, waiting target and known maps in one atomic
    /// pass when Remotes are renamed.
    pub fn rename_origins(&mut self, renames: &RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        if let Some(through) = &mut self.through {
            renames.apply_reference(through);
        }
        if let Some(reading) = &mut self.reading {
            reading.rename_origins(renames);
        }
        if let Some(ended) = &mut self.ended {
            renames.apply_reference(&mut ended.through);
            if let Some(reading) = &mut ended.tree {
                reading.rename_origins(renames);
            }
        }
        if let Some((waiting, _)) = &mut self.waiting {
            renames.apply_reference(waiting);
        }
        if let Some(asked) = &mut self.asked_through {
            renames.apply_reference(&mut asked.opened);
            renames.apply_reference(&mut asked.tree);
        }
        renames.rekey_reference_set(&mut self.known_brokered);
        renames.rekey_reference_map(&mut self.known_providers);
    }

    /// The Remotes the tree in hand names Sessions on, whose catalogs say what
    /// those Sessions' Providers and Models are called.
    pub fn catalog_origins(&self) -> HashSet<Origin> {
        let Some(reading) = self.reading.as_ref() else {
            return HashSet::new();
        };
        reading
            .tree
            .subagents
            .iter()
            .filter(|entry| entry.origin.is_some())
            .filter_map(|entry| reading.entry_reach(entry).origin().cloned())
            .filter(|origin| matches!(origin, Origin::Remote(_)) && *origin != reading.origin)
            .collect()
    }

    /// Whether `target`, a working Subagent, may be stopped on its own.
    ///
    /// - One whose Remote does not answer, or that lives on a Server this
    ///   Client holds no Pairing with, may not.
    /// - A brokered Subagent may always be stopped, on whichever Server: a
    ///   peer-owned one, which a Peer spawned through the Broker, among them.
    /// - A native Subagent may be stopped where `stops_alone` says its
    ///   Provider, on the Origin named, stops one Subagent on its own.
    pub fn can_stop_entry(
        &self,
        target: &SessionReference,
        open_reference: Option<&SessionReference>,
        open_snapshot: Option<&SessionSnapshot>,
        stops_alone: impl Fn(&Origin, &ProviderId) -> bool,
    ) -> bool {
        if let Some(reading) = &self.reading
            && let Some(entry) = reading.subagent_entry(target)
        {
            if entry.unanswered || reading.entry_reach(entry).origin().is_none() {
                return false;
            }
            if entry.brokered {
                return true;
            }
        }
        if self.known_brokered.contains(target) {
            return true;
        }
        if open_reference == Some(target)
            && open_snapshot.is_some_and(|snapshot| snapshot.session.remote_parent.is_some())
        {
            return true;
        }
        if let (Some(open_ref), Some(snapshot)) = (open_reference, open_snapshot)
            && open_ref.origin == target.origin
            && snapshot.activities.iter().any(|activity| {
                matches!(
                    activity,
                    Activity::Subagent {
                        session_id,
                        brokered: true,
                        ..
                    } if *session_id == target.session_id
                )
            })
        {
            return true;
        }
        let own_provider = self.known_providers.get(target).cloned().or_else(|| {
            if open_reference == Some(target) {
                open_snapshot.and_then(snapshot_provider)
            } else {
                None
            }
        });
        if let Some(reading) = &self.reading {
            // A Subagent running on a different Provider than its parent is
            // brokered and therefore always stoppable.
            if let Some(own) = &own_provider
                && let Some(parent_ref) = reading.parent_reference_of(target)
                && let Some(parent_provider) =
                    reading.provider_of(&parent_ref, &self.known_providers)
                && *own != parent_provider
            {
                return true;
            }
            if let Some(provider) = own_provider
                .clone()
                .or_else(|| reading.provider_of(target, &self.known_providers))
            {
                return stops_alone(&target.origin, &provider);
            }
        }
        if let Some(provider) = own_provider.or_else(|| open_snapshot.and_then(snapshot_provider)) {
            return stops_alone(&target.origin, &provider);
        }
        false
    }

    /// Drops every tree, pending wait, ended marker, and cached Provider /
    /// brokered record belonging to a removed Remote `origin`. A tree headed
    /// elsewhere keeps its Subagents on `origin`, which the Pairings it is
    /// told next no longer reach: its Server says when they leave it.
    pub fn forget_origin(&mut self, origin: &Origin) {
        if self.through.as_ref().is_some_and(|r| r.origin == *origin) {
            self.through = None;
        }
        if self.reading.as_ref().is_some_and(|r| r.origin == *origin) {
            self.reading = None;
            self.through = None;
        }
        if self.ended.as_ref().is_some_and(|end| {
            end.through.origin == *origin
                || end.tree.as_ref().is_some_and(|tree| tree.origin == *origin)
        }) {
            self.ended = None;
        }
        if self
            .waiting
            .as_ref()
            .is_some_and(|(r, _)| r.origin == *origin)
        {
            self.waiting = None;
        }
        if self
            .asked_through
            .as_ref()
            .is_some_and(|asked| asked.opened.origin == *origin || asked.tree.origin == *origin)
        {
            self.asked_through = None;
        }
        self.known_brokered.retain(|r| r.origin != *origin);
        self.known_providers.retain(|r, _| r.origin != *origin);
    }
}

fn snapshot_provider(snapshot: &SessionSnapshot) -> Option<ProviderId> {
    snapshot
        .turns
        .iter()
        .rev()
        .find_map(|turn| turn.agent.as_ref())
        .map(|agent| agent.selection.provider.clone())
        .or_else(|| {
            snapshot
                .session
                .agent_selection
                .as_ref()
                .map(|selection| selection.provider.clone())
        })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use shaman_protocol::{ActivityStatus, SubagentTreeRevision};

    use super::*;
    use crate::{
        fixtures::{pairings, remote_entry},
        pairings::{Pairings, Reach},
    };

    fn top(session_id: SessionId, title: &str) -> SubagentTreeTopLevel {
        SubagentTreeTopLevel {
            session_id,
            title: title.to_owned(),
            title_pending: false,
            working_since: None,
            monitoring_since: None,
            status: None,
            worked_ms: None,
            own_working_since: None,
            needs_intervention: false,
            waiting: Default::default(),
            workspace_path: PathBuf::new(),
            workspace_icon: None,
            provider: Some(ProviderId::new("claude")),
            model: None,
            remote_parent: None,
        }
    }

    fn subagent(
        session_id: SessionId,
        parent: SessionId,
        spawn_order: u32,
        name: &str,
        title: &str,
        status: ActivityStatus,
    ) -> SubagentTreeEntry {
        SubagentTreeEntry {
            unanswered: false,
            origin: None,
            origin_fingerprint: None,
            session_id,
            parent_session_id: parent,
            spawn_order,
            name: name.to_owned(),
            title: title.to_owned(),
            model: None,
            status,
            worked_ms: Some(0),
            working_since: None,
            monitoring_since: None,
            needs_intervention: false,
            waiting: Default::default(),
            brokered: false,
            parent_origin: None,
            provider: None,
            queued_delegations: 0,
            workspace_icon: None,
            workspace_path: std::path::PathBuf::new(),
        }
    }

    #[test]
    fn trail_walks_from_top_level_through_nested_subagents() {
        let root = SessionId::new();
        let child = SessionId::new();
        let grandchild = SessionId::new();
        let reading = SubagentTreeReading::new(
            Origin::Local,
            SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: top(root, "Main work"),
                subagents: vec![
                    subagent(
                        child,
                        root,
                        0,
                        "Explore",
                        "Map layout",
                        ActivityStatus::Active,
                    ),
                    subagent(
                        grandchild,
                        child,
                        0,
                        "Research",
                        "Inspect panes",
                        ActivityStatus::Active,
                    ),
                ],
            },
        );
        let r = |id| SessionReference::new(Origin::Local, id);
        assert_eq!(reading.trail_for(&r(root)), vec![]);
        assert_eq!(
            reading.trail_for(&r(child)),
            vec![TrailCrumb {
                reference: r(root),
                title: "Main work".to_owned(),
            }]
        );
        assert_eq!(
            reading.trail_for(&r(grandchild)),
            vec![
                TrailCrumb {
                    reference: r(root),
                    title: "Main work".to_owned(),
                },
                TrailCrumb {
                    reference: r(child),
                    title: "Map layout".to_owned(),
                },
            ]
        );
    }

    /// `entry` as one living on `studio`, spawned by a Session there where
    /// `parent_origin` names it too.
    fn on_studio(entry: SubagentTreeEntry, parent_origin: Option<&str>) -> SubagentTreeEntry {
        remote_entry(entry, "studio", "studio-fp", parent_origin)
    }

    /// A Local tree: `P` heading it, a remote brokered Subagent `R` on
    /// `studio` beneath `P`, a Subagent `C` that `R` spawned on `studio`,
    /// and a local Subagent `L` beneath `P`.
    struct CrossServer {
        reading: SubagentTreeReading,
        p: SessionId,
        r: SessionId,
        c: SessionId,
        l: SessionId,
    }

    fn cross_server() -> CrossServer {
        let (p, r, c, l) = (
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
        );
        let reading = SubagentTreeReading::new(
            Origin::Local,
            SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: top(p, "Plan"),
                subagents: vec![
                    subagent(l, p, 0, "Explore", "Local work", ActivityStatus::Completed),
                    on_studio(
                        subagent(r, p, 1, "Build", "Remote work", ActivityStatus::Active),
                        None,
                    ),
                    on_studio(
                        subagent(c, r, 0, "Test", "Remote child", ActivityStatus::Active),
                        Some("studio"),
                    ),
                ],
            },
        )
        .with_pairings(pairings(None, &[("studio", "studio-fp")]));
        CrossServer {
            reading,
            p,
            r,
            c,
            l,
        }
    }

    #[test]
    fn an_entry_hangs_beneath_its_spawner_on_the_server_its_parent_origin_names() {
        let CrossServer {
            reading,
            p,
            r,
            c,
            l,
        } = cross_server();
        let local = |id| SessionReference::new(Origin::Local, id);
        let studio = |id| SessionReference::new(Origin::Remote("studio".to_owned()), id);

        let order = reading
            .depth_first()
            .iter()
            .map(|entry| (entry.node.session_id, entry.depth()))
            .collect::<Vec<_>>();
        assert_eq!(order, vec![(r, 0), (c, 1), (l, 0)]);

        assert!(reading.contains(&studio(c)));
        assert!(reading.contains(&studio(r)));
        assert_eq!(reading.parent_reference_of(&studio(r)), Some(local(p)));
        assert_eq!(reading.parent_reference_of(&studio(c)), Some(studio(r)));
        assert_eq!(
            reading.trail_for(&studio(c)),
            vec![
                TrailCrumb {
                    reference: local(p),
                    title: "Plan".to_owned(),
                },
                TrailCrumb {
                    reference: studio(r),
                    title: "Remote work".to_owned(),
                },
            ]
        );
        assert_eq!(reading.working_count(), 2);
        let working = reading
            .working_subtree_beneath(&local(p))
            .iter()
            .map(|item| (item.reference.clone(), item.depth()))
            .collect::<Vec<_>>();
        assert_eq!(working, vec![(studio(r), 0), (studio(c), 1)]);
    }

    #[test]
    fn branches_monitoring_stand_between_those_working_and_those_settled() {
        let root = SessionId::new();
        let entry = |spawn_order, parent, status, monitoring: bool| SubagentTreeEntry {
            monitoring_since: monitoring.then_some(shaman_protocol::SessionTimestamp(1)),
            ..subagent(
                SessionId::new(),
                parent,
                spawn_order,
                "Explore",
                "Look",
                status,
            )
        };
        let working = entry(0, root, ActivityStatus::Active, false);
        // Settled itself, over one of its own that Monitors.
        let above = entry(1, root, ActivityStatus::Completed, false);
        let beneath = entry(0, above.session_id, ActivityStatus::Completed, true);
        let failed = entry(2, root, ActivityStatus::Failed, true);
        let settled = entry(3, root, ActivityStatus::Completed, false);
        // Not read now, so nothing of it is known to run.
        let mut unanswered = entry(4, root, ActivityStatus::Completed, true);
        unanswered.unanswered = true;
        let expected = [&working, &failed, &above, &beneath, &unanswered, &settled]
            .map(|entry| entry.session_id);
        let reading = |subagents| {
            SubagentTreeReading::new(
                Origin::Local,
                SubagentTreeSnapshot {
                    revision: SubagentTreeRevision::INITIAL,
                    top_level: top(root, "Main work"),
                    subagents,
                },
            )
        };

        let tree = reading(vec![
            working.clone(),
            above,
            beneath.clone(),
            failed,
            settled.clone(),
            unanswered,
        ]);
        assert_eq!(
            tree.depth_first()
                .iter()
                .map(|entry| entry.node.session_id)
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            tree.running_words().as_deref(),
            Some("1 active, 2 monitoring")
        );
        assert_eq!(
            reading(vec![working]).running_words().as_deref(),
            Some("1 active")
        );
        assert_eq!(reading(vec![settled]).running_words(), None);
    }

    #[test]
    fn stoppability_allows_claude_codex_and_brokered_and_refuses_native_copilot() {
        let root = SessionId::new();
        let native_child = SessionId::new();
        let brokered_child = SessionId::new();
        let r = |id| SessionReference::new(Origin::Local, id);

        let mut copilot_top = top(root, "Work");
        copilot_top.provider = Some(ProviderId::new("copilot"));

        let mut follow = SubagentTreeFollow::default();
        let now = Instant::now();
        follow.note_opened(&r(root), now);
        follow.receive(
            r(root),
            crate::events::SubagentTreeEvent::Snapshot(SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: copilot_top,
                subagents: vec![
                    subagent(
                        native_child,
                        root,
                        0,
                        "Explore",
                        "Native",
                        ActivityStatus::Active,
                    ),
                    subagent(
                        brokered_child,
                        root,
                        1,
                        "Explore",
                        "Brokered",
                        ActivityStatus::Active,
                    ),
                ],
            }),
            Some(&r(root)),
        );
        follow.note_brokered(r(brokered_child));

        let floor = |_: &Origin, provider: &ProviderId| {
            crate::providers::floor_capabilities(provider).supports_subagent_stop
        };
        assert!(!follow.can_stop_entry(&r(native_child), None, None, floor));
        assert!(follow.can_stop_entry(&r(brokered_child), None, None, floor));
    }

    /// Whether a native Subagent stops alone is what its Provider, on the
    /// Origin the Subagent lives on, declares, an ACP Provider's included.
    #[test]
    fn a_native_subagent_stops_alone_where_its_origins_catalog_says_its_provider_can() {
        let root = SessionId::new();
        let child = SessionId::new();
        let studio = Origin::Remote("studio".to_owned());
        let r = |id| SessionReference::new(studio.clone(), id);

        let mut gemini_top = top(root, "Work");
        gemini_top.provider = Some(ProviderId::new("gemini"));
        let mut follow = SubagentTreeFollow::default();
        let now = Instant::now();
        follow.note_opened(&r(root), now);
        follow.receive(
            r(root),
            crate::events::SubagentTreeEvent::Snapshot(SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: gemini_top,
                subagents: vec![subagent(
                    child,
                    root,
                    0,
                    "Explore",
                    "Native",
                    ActivityStatus::Active,
                )],
            }),
            Some(&r(root)),
        );

        let asked = std::cell::RefCell::new(Vec::new());
        let stops = |origin: &Origin, provider: &ProviderId| {
            asked.borrow_mut().push((origin.clone(), provider.clone()));
            provider.as_str() == "gemini"
        };
        assert!(follow.can_stop_entry(&r(child), None, None, stops));
        assert_eq!(
            asked.into_inner(),
            [(studio.clone(), ProviderId::new("gemini"))]
        );
        assert!(!follow.can_stop_entry(&r(child), None, None, |_: &Origin, _: &ProviderId| false));
    }

    /// A tree headed on the Remote `a`: `P` heading it, `R` on a Remote `a`
    /// calls `workshop` (this Client's `desk`), `C` that `R` spawned there,
    /// `U` on a Remote this Client holds no Pairing with, and `M` on this
    /// machine's own Server, which `a` calls `laptop`.
    fn headed_on_a() -> (SubagentTreeReading, [SessionId; 5]) {
        let ids = [
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
        ];
        let [p, r, c, u, m] = ids;
        let on = remote_entry;
        let snapshot = SubagentTreeSnapshot {
            revision: SubagentTreeRevision::INITIAL,
            top_level: top(p, "Plan"),
            subagents: vec![
                on(
                    subagent(r, p, 0, "Build", "Remote work", ActivityStatus::Active),
                    "workshop",
                    "desk-fp",
                    None,
                ),
                on(
                    subagent(c, r, 0, "Test", "Remote child", ActivityStatus::Active),
                    "workshop",
                    "desk-fp",
                    Some("workshop"),
                ),
                on(
                    subagent(u, p, 1, "Scout", "Unpaired", ActivityStatus::Active),
                    "vault",
                    "vault-fp",
                    None,
                ),
                on(
                    subagent(m, p, 2, "Home", "Here", ActivityStatus::Active),
                    "laptop",
                    "own-fp",
                    None,
                ),
            ],
        };
        let reading = SubagentTreeReading::new(Origin::Remote("a".to_owned()), snapshot)
            .with_pairings(desk_pairings());
        (reading, ids)
    }

    fn desk_pairings() -> Pairings {
        pairings(Some("own-fp"), &[("desk", "desk-fp")])
    }

    #[test]
    fn an_entry_on_another_server_is_reached_by_its_key_under_this_clients_own_name() {
        let (reading, [p, r, c, u, m]) = headed_on_a();
        let a = |id| SessionReference::new(Origin::Remote("a".to_owned()), id);
        let desk = |id| SessionReference::new(Origin::Remote("desk".to_owned()), id);

        assert_eq!(reading.reference_to(Some("workshop"), r), Some(desk(r)));
        assert_eq!(
            reading.reference_to(Some("laptop"), m),
            Some(SessionReference::new(Origin::Local, m))
        );
        assert!(reading.contains(&desk(c)));
        assert!(reading.contains(&SessionReference::new(Origin::Local, m)));
        assert_eq!(reading.parent_reference_of(&desk(c)), Some(desk(r)));
        assert_eq!(reading.parent_reference_of(&desk(r)), Some(a(p)));

        let unpaired = reading
            .snapshot()
            .subagents
            .iter()
            .find(|entry| entry.session_id == u)
            .unwrap();
        assert_eq!(
            reading.entry_reach(unpaired),
            Reach::NotPaired {
                origin: "vault".to_owned()
            }
        );
        assert_eq!(reading.reference_to(Some("vault"), u), None);
    }

    #[test]
    fn an_ended_tree_is_asked_for_again_once_a_session_of_it_lands() {
        let (root, child) = (SessionId::new(), SessionId::new());
        let r = |id| SessionReference::new(Origin::Local, id);
        let mut follow = SubagentTreeFollow::default();
        follow.receive(
            r(root),
            crate::events::SubagentTreeEvent::Snapshot(SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: top(root, "Delegate"),
                subagents: vec![subagent(
                    child,
                    root,
                    0,
                    "Explore",
                    "Map",
                    ActivityStatus::Active,
                )],
            }),
            Some(&r(root)),
        );
        follow.receive(
            r(root),
            crate::events::SubagentTreeEvent::Failed("revoked".to_owned()),
            Some(&r(root)),
        );
        assert_eq!(follow.tree_request(Some(&r(child))), None);

        follow.note_landed(&r(SessionId::new()));
        assert_eq!(
            follow.tree_request(Some(&r(child))),
            None,
            "another tree's session landing asks nothing of this one"
        );
        follow.note_landed(&r(child));
        assert_eq!(
            follow.tree_request(Some(&r(child))),
            Some(r(child)),
            "a session of the ended tree landing asks for it afresh"
        );
    }

    #[test]
    fn a_followed_tree_reaches_its_remote_entries_through_the_pairings_it_is_told() {
        let (reading, [p, r, _, u, _]) = headed_on_a();
        let a = |id| SessionReference::new(Origin::Remote("a".to_owned()), id);
        let desk = |id| SessionReference::new(Origin::Remote("desk".to_owned()), id);
        let mut follow = SubagentTreeFollow::default();
        follow.know_pairings(desk_pairings());
        follow.note_opened(&a(p), Instant::now());
        follow.receive(
            a(p),
            crate::events::SubagentTreeEvent::Snapshot(reading.snapshot().clone()),
            Some(&a(p)),
        );

        assert_eq!(
            follow.catalog_origins(),
            HashSet::from([Origin::Remote("desk".to_owned())])
        );
        // A brokered Subagent on a paired Remote may be stopped, whatever its
        // Provider; one on a Remote this Client cannot reach may not.
        let never = |_: &Origin, _: &ProviderId| false;
        assert!(follow.can_stop_entry(&desk(r), None, None, never));
        assert!(!follow.can_stop_entry(
            &SessionReference::new(Origin::Remote("vault".to_owned()), u),
            None,
            None,
            never
        ));

        // Losing the Pairing leaves the entry standing, no longer reached.
        follow.know_pairings(Pairings::new(Some("own-fp".to_owned()), &[]));
        let tree = follow.tree_for(&a(p)).unwrap();
        assert_eq!(tree.reference_to(Some("workshop"), r), None);
        assert!(follow.catalog_origins().is_empty());
    }

    #[test]
    fn an_entry_names_its_place_only_where_it_differs_from_its_immediate_parent() {
        let (p, same, moved, r, beside_r, apart_from_r) = (
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
        );
        let at = |mut entry: SubagentTreeEntry, path: &str| {
            entry.workspace_path = PathBuf::from(path);
            entry
        };
        let mut heading = top(p, "Plan");
        heading.workspace_path = PathBuf::from("/work");
        let studio_pairing = pairings(None, &[("atelier", "studio-fp")]);
        let done = ActivityStatus::Completed;
        let reading = SubagentTreeReading::new(
            Origin::Local,
            SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: heading.clone(),
                subagents: vec![
                    at(subagent(same, p, 0, "A", "Same", done), "/work"),
                    at(subagent(moved, p, 1, "B", "Moved", done), "/other"),
                    at(
                        on_studio(subagent(r, p, 2, "C", "Remote", done), None),
                        "/work",
                    ),
                    at(
                        on_studio(
                            subagent(beside_r, r, 0, "D", "Beside", done),
                            Some("studio"),
                        ),
                        "/work",
                    ),
                    at(
                        on_studio(
                            subagent(apart_from_r, r, 1, "E", "Apart", done),
                            Some("studio"),
                        ),
                        "/elsewhere",
                    ),
                ],
            },
        )
        .with_pairings(studio_pairing);
        let entry = |id| {
            reading
                .snapshot()
                .subagents
                .iter()
                .find(|entry| entry.session_id == id)
                .unwrap()
        };
        let place = |id| {
            reading
                .location_beneath_parent(entry(id))
                .map(|location| (location.remote, location.workspace_path))
        };

        assert_eq!(place(same), None);
        assert_eq!(place(moved), Some((None, PathBuf::from("/other"))));
        // On a Remote, named as this Client knows it, even in the same path.
        assert_eq!(
            place(r),
            Some((Some("atelier".to_owned()), PathBuf::from("/work")))
        );
        // Beside its remote spawner: nothing to say.
        assert_eq!(place(beside_r), None);
        // Apart from it: its Remote is still named, the heading's being
        // another Server.
        assert_eq!(
            place(apart_from_r),
            Some((Some("atelier".to_owned()), PathBuf::from("/elsewhere")))
        );
        assert!(reading.top_level_spans_locations());
        assert_eq!(
            reading.top_level_location(),
            EntryLocation {
                remote: None,
                workspace_path: PathBuf::from("/work"),
                workspace_icon: None,
            }
        );

        let alone = SubagentTreeReading::new(
            Origin::Local,
            SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: heading,
                subagents: vec![at(subagent(same, p, 0, "A", "Same", done), "/work")],
            },
        );
        assert!(!alone.top_level_spans_locations());
    }

    #[test]
    fn a_working_subtree_ends_on_its_last_row_whether_or_not_it_can_be_opened() {
        let (p, r, n) = (SessionId::new(), SessionId::new(), SessionId::new());
        let active = ActivityStatus::Active;
        let reading = SubagentTreeReading::new(
            Origin::Local,
            SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: top(p, "Plan"),
                subagents: vec![
                    on_studio(subagent(r, p, 0, "A", "Paired", active), None),
                    remote_entry(
                        subagent(n, p, 1, "B", "Unpaired", active),
                        "vault",
                        "vault-fp",
                        None,
                    ),
                ],
            },
        )
        .with_pairings(pairings(None, &[("studio", "studio-fp")]));

        let items = reading.working_subtree_beneath(&SessionReference::new(Origin::Local, p));
        assert_eq!(
            items
                .iter()
                .map(|item| (
                    item.node.session_id,
                    item.guides(),
                    item.reach.origin().is_some()
                ))
                .collect::<Vec<_>>(),
            vec![(r, "├ ".to_owned(), true), (n, "└ ".to_owned(), false)]
        );
    }
}
