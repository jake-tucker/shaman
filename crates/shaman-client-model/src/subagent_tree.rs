//! The Subagent tree followed for the open Session: the shared reading,
//! ordering, trail, stoppability and per-tree subscription state drawn by both
//! the TUI and the desktop app (ADR-0084).
//!
//! A tree holds its top-level Session first, then every Subagent beneath the
//! Session that spawned it — branches with live work ahead of settled ones,
//! most recently spawned first — and, where a Sidekick's Session heads the
//! tree, its Subsessions and the Sessions it acted on beneath its own
//! Subagents, each with its own Subagents beneath it.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
    time::{Duration, Instant},
};

use shaman_protocol::{
    Activity, ActivityStatus, Outlook, ProviderId, SessionId, SessionReference, SessionSnapshot,
    SubagentTreeChange, SubagentTreeEntry, SubagentTreeSession, SubagentTreeSnapshot,
    SubagentTreeTopLevel,
};

use crate::remotes::RemoteRenames;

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
    pub node: TreeNode<'a>,
    /// For each level above this entry's own, below the top-level Session:
    /// whether a later sibling still follows at that level.
    pub continues: Vec<bool>,
    /// Whether this entry is the last beneath the Session above it.
    pub last: bool,
    /// Whether this entry spawned Subagents of its own, which hang beneath its
    /// lines.
    pub spawned: bool,
}

/// What an entry beneath the top-level Session stands for.
#[derive(Clone, Copy, Debug)]
pub enum TreeNode<'a> {
    /// A Subagent, beneath the Session that spawned it.
    Subagent(&'a SubagentTreeEntry),
    /// A Session a Sidekick has a hand in, beneath the Sidekick's Session.
    Session(&'a SubagentTreeSession),
}

impl<'a> TreeNode<'a> {
    pub const fn session_id(&self) -> SessionId {
        match self {
            Self::Subagent(entry) => entry.session_id,
            Self::Session(session) => session.session_id,
        }
    }

    /// The Remote the entry's Session lives on, by the name the tree's Server
    /// knows it by, and none for that Server's own.
    pub fn origin(&self) -> Option<&'a str> {
        match self {
            Self::Subagent(entry) => entry.origin.as_deref(),
            Self::Session(session) => session.origin.as_deref(),
        }
    }

    fn key(&self) -> EntryKey<'a> {
        (self.origin(), self.session_id())
    }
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

/// One step in the band's trail above an open Subagent's Session, or the
/// Sidekick that began an open Subsession: where pressing it returns, and its
/// Title.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrailCrumb {
    pub reference: SessionReference,
    pub title: String,
}

/// What the band says beside a Subsession's Title about the Sidekick that
/// began it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BegunByReading {
    /// A Sidekick's Session this Client can open to return to it.
    Clickable(TrailCrumb),
    /// A Sidekick that cannot be opened from here (one on a Peer, or one whose
    /// Session has been deleted): named in plain text.
    LabelOnly(String),
}

/// One working entry beneath an open Session, laid out as the tree it spawned
/// in for the Subagent Picker.
#[derive(Clone, Debug)]
pub struct WorkingTreeItem<'a> {
    pub reference: SessionReference,
    pub node: TreeNode<'a>,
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
/// status, and spawn order; the Sessions a Sidekick heading it has a hand in,
/// by each one's status and latest act.
#[derive(Clone, Debug)]
pub struct SubagentTreeReading {
    origin: Outlook,
    tree: SubagentTreeSnapshot,
}

impl SubagentTreeReading {
    pub fn new(origin: Outlook, snapshot: SubagentTreeSnapshot) -> Self {
        Self {
            origin,
            tree: snapshot,
        }
    }

    pub const fn origin(&self) -> &Outlook {
        &self.origin
    }

    pub const fn snapshot(&self) -> &SubagentTreeSnapshot {
        &self.tree
    }

    pub const fn top_level(&self) -> &SubagentTreeTopLevel {
        &self.tree.top_level
    }

    /// Whether a Sidekick's Session heads the tree, which then answers for
    /// every Session that Sidekick has a hand in.
    pub const fn is_sidekicks(&self) -> bool {
        self.tree.top_level.sidekick
    }

    /// The guides leading the lines beneath the top-level entry's first: in the
    /// column its Marker took, the rule the entries beneath it hang from, where
    /// any stand beneath it.
    pub fn top_level_continuation_guides(&self) -> String {
        if self.entry_count() > 0 { "│ " } else { "  " }.to_owned()
    }

    /// How many entries stand beneath the top-level Session, at any depth.
    pub fn entry_count(&self) -> usize {
        self.tree.subagents.len() + self.tree.sessions.len()
    }

    /// The Session an entry of this tree stands for, as this Client reaches it
    /// — `origin` being the Remote the tree's Server names, if any: on the
    /// tree's own Server, or on that Remote, which opening it turns the Outlook
    /// toward. A Session on a Remote of a Remote is nothing this Client can
    /// reach, since a Pairing is one-way and goes no further.
    pub fn reference_to(
        &self,
        origin: Option<&str>,
        session_id: SessionId,
    ) -> Option<SessionReference> {
        match (origin, &self.origin) {
            (None, outlook) => Some(SessionReference::new(outlook.clone(), session_id)),
            (Some(remote), Outlook::Local) => Some(SessionReference::new(
                Outlook::Remote(remote.to_owned()),
                session_id,
            )),
            (Some(_), Outlook::Remote(_)) => None,
        }
    }

    /// Whether `reference` names a Session whose tree this is: the top-level
    /// Session, a Subagent beneath it, a Subsession — begun on this tree's
    /// Server or on a Remote of it — or a Subagent beneath one. A Session a
    /// Sidekick only acted on, and anything beneath it, heads a tree of its
    /// own, so opening it asks for that one.
    pub fn contains(&self, reference: &SessionReference) -> bool {
        self.heading(reference).is_some()
    }

    /// Whether `reference` stands in a Subsession of this tree, or beneath one,
    /// which the deletion of the Sidekick's Session heading the tree leaves
    /// standing.
    pub fn outlives_its_head(&self, reference: &SessionReference) -> bool {
        self.heading(reference)
            .is_some_and(|heading| heading != self.top_level_reference())
    }

    pub fn top_level_reference(&self) -> SessionReference {
        SessionReference::new(self.origin.clone(), self.tree.top_level.session_id)
    }

    /// Resolves `reference` into its tree-local `(Option<&str>, SessionId)`
    /// key, if `reference` can live in this tree.
    fn local_key<'a>(&'a self, reference: &'a SessionReference) -> Option<EntryKey<'a>> {
        let origin = if reference.origin == self.origin {
            None
        } else if self.origin == Outlook::Local {
            Some(reference.origin.remote_name()?)
        } else {
            return None;
        };
        Some((origin, reference.session_id))
    }

    /// The Session heading the Subagents `reference` stands among, where this
    /// is its tree: the top-level Session, or a Subsession beneath it. A
    /// Subsession on a Remote is reached only from this Client's own Server's
    /// trees, as its entry is.
    pub fn heading(&self, reference: &SessionReference) -> Option<SessionReference> {
        let (origin, mut at) = self.local_key(reference)?;
        // A Subagent cannot be its own ancestor, so a walk longer than the tree
        // is one round a cycle, and ends there.
        for _ in 0..=self.tree.subagents.len() {
            if origin.is_none() && at == self.tree.top_level.session_id {
                return Some(self.top_level_reference());
            }
            if let Some(session) = self
                .tree
                .sessions
                .iter()
                .find(|session| session.origin.as_deref() == origin && session.session_id == at)
            {
                return session
                    .subsession
                    .then(|| SessionReference::new(reference.origin.clone(), at));
            }
            at = self
                .tree
                .subagents
                .iter()
                .find(|entry| entry.origin.as_deref() == origin && entry.session_id == at)?
                .parent_session_id;
        }
        None
    }

    /// The Subagent entry matching `reference`, where this tree holds one.
    pub fn subagent_entry(&self, reference: &SessionReference) -> Option<&SubagentTreeEntry> {
        let (origin, id) = self.local_key(reference)?;
        self.tree
            .subagents
            .iter()
            .find(|entry| entry.origin.as_deref() == origin && entry.session_id == id)
    }

    /// The Sidekick-tracked Session entry matching `reference`, where this tree
    /// holds one.
    pub fn session_entry(&self, reference: &SessionReference) -> Option<&SubagentTreeSession> {
        let (origin, id) = self.local_key(reference)?;
        self.tree
            .sessions
            .iter()
            .find(|session| session.origin.as_deref() == origin && session.session_id == id)
    }

    /// The direct parent Session of a Subagent `reference` in this tree.
    pub fn parent_reference_of(&self, reference: &SessionReference) -> Option<SessionReference> {
        let entry = self.subagent_entry(reference)?;
        self.reference_to(entry.origin.as_deref(), entry.parent_session_id)
    }

    /// The trail of ancestor Sessions above a Subagent `open`, ordered from the
    /// top-level Session down to the Session that directly spawned `open`.
    /// Empty for a top-level Session or a Subsession itself (whose band shows
    /// `begun by …` instead).
    pub fn trail_for(&self, open: &SessionReference) -> Vec<TrailCrumb> {
        let Some(entry) = self.subagent_entry(open) else {
            return Vec::new();
        };
        let origin = entry.origin.as_deref();
        let mut chain = Vec::new();
        let mut at = entry.parent_session_id;
        let mut seen = HashSet::new();
        seen.insert(entry.session_id);
        for _ in 0..=self.tree.subagents.len() {
            if !seen.insert(at) {
                break;
            }
            if origin.is_none() && at == self.tree.top_level.session_id {
                chain.push(TrailCrumb {
                    reference: self.top_level_reference(),
                    title: self.tree.top_level.title.clone(),
                });
                break;
            }
            if let Some(session) = self
                .tree
                .sessions
                .iter()
                .find(|session| session.origin.as_deref() == origin && session.session_id == at)
            {
                if let Some(reference) = self.reference_to(origin, at) {
                    chain.push(TrailCrumb {
                        reference,
                        title: session.title.clone(),
                    });
                }
                if session.subsession && self.is_sidekicks() {
                    chain.push(TrailCrumb {
                        reference: self.top_level_reference(),
                        title: self.tree.top_level.title.clone(),
                    });
                }
                break;
            }
            if let Some(parent_entry) = self
                .tree
                .subagents
                .iter()
                .find(|e| e.origin.as_deref() == origin && e.session_id == at)
            {
                if let Some(reference) = self.reference_to(origin, parent_entry.session_id) {
                    let title = if !parent_entry.title.trim().is_empty() {
                        parent_entry.title.clone()
                    } else if !parent_entry.name.trim().is_empty() {
                        parent_entry.name.clone()
                    } else {
                        "Subagent".to_owned()
                    };
                    chain.push(TrailCrumb { reference, title });
                }
                at = parent_entry.parent_session_id;
            } else {
                break;
            }
        }
        chain.reverse();
        chain
    }

    /// Where `open` is a Subsession in this Sidekick's tree, the Sidekick that
    /// began it. None for a top-level Session, a Subagent, or a Session the
    /// Sidekick only acted on.
    pub fn begun_by_for(&self, open: &SessionReference) -> Option<TrailCrumb> {
        if !self.is_sidekicks() {
            return None;
        }
        let session = self.session_entry(open)?;
        session.subsession.then(|| TrailCrumb {
            reference: self.top_level_reference(),
            title: self.tree.top_level.title.clone(),
        })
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
        let (origin, mut at) = self.local_key(session)?;
        for _ in 0..=self.tree.subagents.len() {
            if let Some(reference) = self.reference_to(origin, at)
                && let Some(provider) = known_providers.get(&reference)
            {
                return Some(provider.clone());
            }
            if origin.is_none() && at == self.tree.top_level.session_id {
                return self.tree.top_level.provider.clone();
            }
            if let Some(tree_session) = self
                .tree
                .sessions
                .iter()
                .find(|s| s.origin.as_deref() == origin && s.session_id == at)
            {
                return tree_session.provider.clone();
            }
            at = self
                .tree
                .subagents
                .iter()
                .find(|e| e.origin.as_deref() == origin && e.session_id == at)?
                .parent_session_id;
        }
        None
    }

    pub fn apply(&mut self, change: SubagentTreeChange) {
        self.tree.apply(change);
    }

    /// Re-keys the tree's Origin and any Remote entry names in one atomic pass.
    pub fn rename_origins(&mut self, renames: &RemoteRenames) {
        renames.apply_origin(&mut self.origin);
        for session in &mut self.tree.sessions {
            if let Some(old_name) = session.origin.as_deref()
                && let Some(new_name) = renames.renamed_name(old_name)
            {
                session.origin = Some(new_name.to_owned());
            }
        }
        for entry in &mut self.tree.subagents {
            if let Some(old_name) = entry.origin.as_deref()
                && let Some(new_name) = renames.renamed_name(old_name)
            {
                entry.origin = Some(new_name.to_owned());
            }
        }
    }

    /// How many entries, at any depth, are working now.
    pub fn working_count(&self) -> usize {
        self.tree
            .subagents
            .iter()
            .filter(|entry| !entry.unanswered && entry.status == ActivityStatus::Active)
            .count()
            + self
                .tree
                .sessions
                .iter()
                .filter(|session| {
                    !session.unanswered
                        && !session.unconfirmed
                        && session.status == Some(ActivityStatus::Active)
                })
                .count()
    }

    /// The Sessions whose branch holds work still going: every working Subagent
    /// and Session, and each Session above it — each known by its Origin and
    /// identity, so one of a Remote's never lends its work to one of this
    /// Server's sharing its identity.
    fn live_branches(&self) -> HashSet<EntryKey<'_>> {
        let parents = self
            .tree
            .subagents
            .iter()
            .map(|entry| {
                let origin = entry.origin.as_deref();
                (
                    (origin, entry.session_id),
                    (origin, entry.parent_session_id),
                )
            })
            .collect::<HashMap<_, _>>();
        let mut live = self
            .tree
            .sessions
            .iter()
            .filter(|session| {
                !session.unanswered
                    && !session.unconfirmed
                    && session.status == Some(ActivityStatus::Active)
            })
            .map(|session| (session.origin.as_deref(), session.session_id))
            .collect::<HashSet<_>>();
        for entry in &self.tree.subagents {
            // What is not read now is no work going.
            if entry.unanswered || entry.status != ActivityStatus::Active {
                continue;
            }
            // A Session already marked had the Sessions above it marked with
            // it, which also ends a walk that runs round a cycle.
            let mut session = (entry.origin.as_deref(), entry.session_id);
            while live.insert(session) {
                let Some(parent) = parents.get(&session) else {
                    break;
                };
                session = *parent;
            }
        }
        live
    }

    /// The Sessions a Sidekick has a hand in with work going anywhere in their
    /// branch, in the order its tree lists them.
    pub fn working_sessions(&self) -> Vec<&SubagentTreeSession> {
        let live = self.live_branches();
        self.sessions_in_order()
            .into_iter()
            .filter(|session| {
                !session.unanswered
                    && !session.unconfirmed
                    && live.contains(&(session.origin.as_deref(), session.session_id))
            })
            .collect()
    }

    /// The Sessions a Sidekick has a hand in, in the order its tree lists them:
    /// those with work going anywhere in their branch first, and within each
    /// the one the Sidekick acted on most recently first.
    pub fn sessions_in_order(&self) -> Vec<&SubagentTreeSession> {
        let live = self.live_branches();
        let mut sessions = self.tree.sessions.iter().collect::<Vec<_>>();
        sessions.sort_by_key(|session| {
            (
                std::cmp::Reverse(live.contains(&(session.origin.as_deref(), session.session_id))),
                std::cmp::Reverse(session.acted_at),
            )
        });
        sessions
    }

    /// Every entry beneath the top-level Session depth-first: each Subagent
    /// after the Session that spawned it, its own descendants after it, and
    /// beneath a Sidekick's Session the Sessions it has a hand in after its own
    /// Subagents, each with its Subagents after it — a Remote's Session with
    /// the Subagents beneath it there alone. Among sibling Subagents, a branch
    /// with work still going anywhere in it comes before the settled ones, and
    /// within each the most recently spawned comes first; the Sessions keep the
    /// order [`Self::sessions_in_order`] gives them.
    pub fn depth_first(&self) -> Vec<TreeEntry<'_>> {
        let live = self.live_branches();
        let mut children: HashMap<EntryKey<'_>, Vec<TreeNode<'_>>> = HashMap::new();
        for entry in &self.tree.subagents {
            children
                .entry((entry.origin.as_deref(), entry.parent_session_id))
                .or_default()
                .push(TreeNode::Subagent(entry));
        }
        for siblings in children.values_mut() {
            siblings.sort_by_key(|node| match node {
                TreeNode::Subagent(entry) => (
                    std::cmp::Reverse(live.contains(&node.key())),
                    std::cmp::Reverse(entry.spawn_order),
                ),
                TreeNode::Session(_) => unreachable!("only subagents are gathered by spawner"),
            });
        }
        let mut top = children
            .remove(&(None, self.tree.top_level.session_id))
            .unwrap_or_default();
        top.extend(self.sessions_in_order().into_iter().map(TreeNode::Session));
        let mut ordered = Vec::with_capacity(self.entry_count());
        let mut visited = HashSet::new();
        // Each frame: the siblings still to visit at one level, and the
        // continuation guides above that level.
        let mut stack: Vec<(std::vec::IntoIter<TreeNode<'_>>, Vec<bool>)> =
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
                spawned: children.contains_key(&node.key()),
            });
            if visited.insert(node.key())
                && let Some(below) = children.remove(&node.key())
            {
                let mut deeper = continues;
                deeper.push(!last);
                stack.push((below.into_iter(), deeper));
            }
        }
        ordered
    }

    /// The working Subagents (and, when `open` is a Sidekick's Session heading
    /// the tree, the working Sessions the Sidekick has a hand in) beneath
    /// `open`, laid out in the tree they spawned in for the Subagent Picker.
    ///
    /// Settled Subagents are omitted; if a settled Subagent has working
    /// descendants, those working descendants are lifted so no working Subagent
    /// is hidden.
    pub fn working_subtree_beneath<'a>(
        &'a self,
        open: &SessionReference,
    ) -> Vec<WorkingTreeItem<'a>> {
        let root_origin: Option<&'a str> = if open.origin == self.origin {
            None
        } else if self.origin == Outlook::Local {
            let Some(remote) = open.origin.remote_name() else {
                return Vec::new();
            };
            // Borrow the matching origin string from `self.tree` so the
            // returned items borrow from `self` alone, not `open`.
            self.tree
                .sessions
                .iter()
                .find_map(|s| s.origin.as_deref().filter(|o| *o == remote))
                .or_else(|| {
                    self.tree
                        .subagents
                        .iter()
                        .find_map(|e| e.origin.as_deref().filter(|o| *o == remote))
                })
        } else {
            return Vec::new();
        };
        if open.origin != self.origin && root_origin.is_none() {
            return Vec::new();
        }
        let root_key: EntryKey<'a> = (root_origin, open.session_id);
        let live = self.live_branches();
        let mut children: HashMap<EntryKey<'_>, Vec<&SubagentTreeEntry>> = HashMap::new();
        for entry in &self.tree.subagents {
            children
                .entry((entry.origin.as_deref(), entry.parent_session_id))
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
            out: &mut Vec<TreeNode<'a>>,
        ) {
            let Some(list) = children.get(&parent) else {
                return;
            };
            for &entry in list {
                let key = (entry.origin.as_deref(), entry.session_id);
                if !live.contains(&key) || !visited.insert(key) {
                    continue;
                }
                if !entry.unanswered && entry.status == ActivityStatus::Active {
                    out.push(TreeNode::Subagent(entry));
                } else {
                    collect_working_subagents(key, children, live, visited, out);
                }
            }
        }

        let mut visited = HashSet::new();
        visited.insert(root_key);
        let mut top = Vec::new();
        collect_working_subagents(root_key, &children, &live, &mut visited, &mut top);

        // In a Sidekick's own Session, its working Subsessions and acted-on
        // Sessions stand after its own Subagents, with their working Subagents
        // beneath them.
        if self.is_sidekicks() && *open == self.top_level_reference() {
            for session in self.working_sessions() {
                if self
                    .reference_to(session.origin.as_deref(), session.session_id)
                    .is_some()
                {
                    let key = (session.origin.as_deref(), session.session_id);
                    if visited.insert(key) {
                        top.push(TreeNode::Session(session));
                    }
                }
            }
        }

        let mut ordered = Vec::new();
        let mut stack: Vec<(std::vec::IntoIter<TreeNode<'_>>, Vec<bool>)> =
            vec![(top.into_iter(), Vec::new())];
        while let Some((siblings, continues)) = stack.last_mut() {
            let Some(node) = siblings.next() else {
                stack.pop();
                continue;
            };
            let last = siblings.len() == 0;
            let continues = continues.clone();
            let Some(reference) = self.reference_to(node.origin(), node.session_id()) else {
                continue;
            };
            ordered.push(WorkingTreeItem {
                reference,
                node,
                continues: continues.clone(),
                last,
            });
            let mut below = Vec::new();
            collect_working_subagents(node.key(), &children, &live, &mut visited, &mut below);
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
    /// Subagents seen as `brokered: true` in any opened Session's Transcript.
    known_brokered: HashSet<SessionReference>,
    /// Providers seen on opened Sessions, for deciding whether a native
    /// Subagent may be stopped alone.
    known_providers: HashMap<SessionReference, ProviderId>,
}

impl SubagentTreeFollow {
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
            _ => open.clone(),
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
    /// a tree in hand (or ended) names it. Within a Sidekick's tree a
    /// Subsession heads its own Subagents, so it answers for them and for
    /// itself.
    pub fn top_level_of(&self, open: &SessionReference) -> Option<SessionReference> {
        let reading = self
            .tree_for(open)
            .or_else(|| self.ended_for(open).and_then(|end| end.tree.as_ref()))?;
        Some(
            reading
                .heading(open)
                .unwrap_or_else(|| reading.top_level_reference()),
        )
    }

    /// The working Sessions a Sidekick has a hand in, where `open` is the
    /// Sidekick's Session heading the tree in hand.
    pub fn working_sessions_beneath(
        &self,
        open: &SessionReference,
    ) -> Vec<(SessionReference, &SubagentTreeSession)> {
        self.tree_for(open)
            .filter(|reading| reading.top_level_reference() == *open)
            .map(|reading| {
                reading
                    .working_sessions()
                    .into_iter()
                    .filter_map(|session| {
                        reading
                            .reference_to(session.origin.as_deref(), session.session_id)
                            .map(|reference| (reference, session))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Notes that the reader opened `opened`, clearing any ended failure for
    /// its tree so the subscription is asked afresh, and starting its quiet
    /// loading window if no tree is in hand yet.
    pub fn note_opened(&mut self, opened: &SessionReference, now: Instant) {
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
            {
                self.known_brokered
                    .insert(SessionReference::new(reference.origin.clone(), *session_id));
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
                self.reading = Some(SubagentTreeReading::new(through.origin.clone(), snapshot));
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
                if let Some(open) = open
                    && self.through.as_ref() == Some(&through)
                    && self
                        .reading
                        .as_ref()
                        .is_some_and(|reading| reading.outlives_its_head(open))
                {
                    self.through = None;
                    self.reading = None;
                    return true;
                }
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
        renames.rekey_reference_set(&mut self.known_brokered);
        renames.rekey_reference_map(&mut self.known_providers);
    }

    /// Where a Session on a Remote listed in a Sidekick's tree works, for
    /// turning the Outlook toward that Remote when opening it.
    pub fn remote_entry_workspace(&self, reference: &SessionReference) -> Option<Option<&Path>> {
        let reading = self.reading.as_ref()?;
        let remote = reference.origin.remote_name()?;
        if reading.origin != Outlook::Local {
            return None;
        }
        let mut at = reference.session_id;
        for _ in 0..=reading.tree.subagents.len() {
            if let Some(session) = reading.tree.sessions.iter().find(|session| {
                session.session_id == at && session.origin.as_deref() == Some(remote)
            }) {
                let path = session.workspace_path.as_path();
                return Some((!path.as_os_str().is_empty()).then_some(path));
            }
            at = reading
                .tree
                .subagents
                .iter()
                .find(|entry| entry.session_id == at && entry.origin.as_deref() == Some(remote))?
                .parent_session_id;
        }
        None
    }

    /// The Remotes the tree in hand names Sessions on, whose catalogs say what
    /// those Sessions' Providers and Models are called.
    pub fn catalog_origins(&self) -> HashSet<Outlook> {
        let Some(reading) = self.reading.as_ref() else {
            return HashSet::new();
        };
        let sessions = reading
            .tree
            .sessions
            .iter()
            .map(|session| (session.origin.as_deref(), session.session_id));
        let subagents = reading
            .tree
            .subagents
            .iter()
            .map(|entry| (entry.origin.as_deref(), entry.session_id));
        sessions
            .chain(subagents)
            .filter(|(origin, _)| origin.is_some())
            .filter_map(|(origin, session_id)| reading.reference_to(origin, session_id))
            .map(|reference| reference.origin)
            .collect()
    }

    /// Whether `target` (a working Subagent or a working Session a Sidekick has
    /// a hand in) may be stopped on its own.
    ///
    /// - A top-level Session a Sidekick has a hand in may always be interrupted
    ///   (provided it is reachable and neither unanswered nor unconfirmed).
    /// - A brokered Subagent may always be stopped.
    /// - A native Subagent may be stopped where `stops_alone` says its
    ///   Provider, on the Origin named, stops one Subagent on its own.
    pub fn can_stop_entry(
        &self,
        target: &SessionReference,
        open_reference: Option<&SessionReference>,
        open_snapshot: Option<&SessionSnapshot>,
        stops_alone: impl Fn(&Outlook, &ProviderId) -> bool,
    ) -> bool {
        if let Some(reading) = &self.reading {
            if let Some(session) = reading.session_entry(target) {
                return !session.unanswered
                    && !session.unconfirmed
                    && reading
                        .reference_to(session.origin.as_deref(), session.session_id)
                        .is_some();
            }
            if let Some(entry) = reading.subagent_entry(target)
                && (entry.unanswered
                    || reading
                        .reference_to(entry.origin.as_deref(), entry.session_id)
                        .is_none())
            {
                return false;
            }
        }
        if self.known_brokered.contains(target) {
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
    /// brokered record belonging to a removed Remote `origin`. Within a Local
    /// Sidekick's tree, also drops Remote sessions and subagents hosted on
    /// `origin` so [`Self::catalog_origins`] no longer follows it.
    pub fn forget_origin(&mut self, origin: &Outlook) {
        if self.through.as_ref().is_some_and(|r| r.origin == *origin) {
            self.through = None;
        }
        if self.reading.as_ref().is_some_and(|r| r.origin == *origin) {
            self.reading = None;
            self.through = None;
        } else if let Some(reading) = &mut self.reading
            && let Outlook::Remote(remote_name) = origin
        {
            reading
                .tree
                .sessions
                .retain(|session| session.origin.as_deref() != Some(remote_name.as_str()));
            reading
                .tree
                .subagents
                .retain(|entry| entry.origin.as_deref() != Some(remote_name.as_str()));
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

    use shaman_protocol::{SessionTimestamp, SubagentTreeRevision};

    use super::*;

    fn top(session_id: SessionId, title: &str, sidekick: bool) -> SubagentTreeTopLevel {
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
            sidekick,
            workspace_path: PathBuf::new(),
            workspace_icon: None,
            provider: Some(ProviderId::new("claude")),
            model: None,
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
        }
    }

    fn tree_session(
        session_id: SessionId,
        title: &str,
        subsession: bool,
        status: Option<ActivityStatus>,
    ) -> SubagentTreeSession {
        SubagentTreeSession {
            session_id,
            origin: None,
            origin_fingerprint: None,
            unanswered: false,
            unconfirmed: false,
            subagents_unshown: false,
            title: title.to_owned(),
            subsession,
            workspace_path: PathBuf::new(),
            workspace_icon: None,
            provider: Some(ProviderId::new("claude")),
            model: None,
            status,
            worked_ms: None,
            working_since: None,
            monitoring_since: None,
            needs_intervention: false,
            waiting: Default::default(),
            acted_at: SessionTimestamp(1_000),
        }
    }

    #[test]
    fn trail_walks_from_top_level_through_nested_subagents() {
        let root = SessionId::new();
        let child = SessionId::new();
        let grandchild = SessionId::new();
        let reading = SubagentTreeReading::new(
            Outlook::Local,
            SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: top(root, "Main work", false),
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
                sessions: Vec::new(),
            },
        );
        let r = |id| SessionReference::new(Outlook::Local, id);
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

    #[test]
    fn sidekick_subsession_has_begun_by_and_acted_on_session_does_not() {
        let sidekick = SessionId::new();
        let subsession = SessionId::new();
        let acted_on = SessionId::new();
        let nested = SessionId::new();
        let reading = SubagentTreeReading::new(
            Outlook::Local,
            SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: top(sidekick, "Coordinate release", true),
                subagents: vec![subagent(
                    nested,
                    subsession,
                    0,
                    "Explore",
                    "Check crate",
                    ActivityStatus::Active,
                )],
                sessions: vec![
                    tree_session(subsession, "Fix parser", true, Some(ActivityStatus::Active)),
                    tree_session(
                        acted_on,
                        "Existing work",
                        false,
                        Some(ActivityStatus::Active),
                    ),
                ],
            },
        );
        let r = |id| SessionReference::new(Outlook::Local, id);
        assert!(reading.contains(&r(subsession)));
        assert!(reading.contains(&r(nested)));
        assert!(
            !reading.contains(&r(acted_on)),
            "a Session the Sidekick only acted on heads its own tree"
        );
        assert_eq!(
            reading.begun_by_for(&r(subsession)),
            Some(TrailCrumb {
                reference: r(sidekick),
                title: "Coordinate release".to_owned(),
            })
        );
        assert_eq!(reading.begun_by_for(&r(acted_on)), None);
        assert_eq!(
            reading.trail_for(&r(nested)),
            vec![
                TrailCrumb {
                    reference: r(sidekick),
                    title: "Coordinate release".to_owned(),
                },
                TrailCrumb {
                    reference: r(subsession),
                    title: "Fix parser".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn working_subtree_preserves_nested_spawn_tree_and_includes_sidekick_sessions() {
        let sidekick = SessionId::new();
        let own_sub = SessionId::new();
        let own_nested = SessionId::new();
        let settled_sub = SessionId::new();
        let subsession = SessionId::new();
        let subsession_child = SessionId::new();
        let reading = SubagentTreeReading::new(
            Outlook::Local,
            SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: top(sidekick, "Coordinate", true),
                subagents: vec![
                    subagent(own_sub, sidekick, 0, "Explore", "A", ActivityStatus::Active),
                    subagent(own_nested, own_sub, 0, "Read", "B", ActivityStatus::Active),
                    subagent(
                        settled_sub,
                        sidekick,
                        1,
                        "Done",
                        "C",
                        ActivityStatus::Completed,
                    ),
                    subagent(
                        subsession_child,
                        subsession,
                        0,
                        "Verify",
                        "D",
                        ActivityStatus::Active,
                    ),
                ],
                sessions: vec![tree_session(
                    subsession,
                    "Sub",
                    true,
                    Some(ActivityStatus::Active),
                )],
            },
        );
        let r = |id| SessionReference::new(Outlook::Local, id);
        let items = reading.working_subtree_beneath(&r(sidekick));
        let summary: Vec<(SessionId, usize, String)> = items
            .iter()
            .map(|item| (item.reference.session_id, item.depth(), item.guides()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (own_sub, 0, "├ ".to_owned()),
                (own_nested, 1, "│ └ ".to_owned()),
                (subsession, 0, "└ ".to_owned()),
                (subsession_child, 1, "  └ ".to_owned()),
            ]
        );
    }

    #[test]
    fn stoppability_allows_claude_codex_and_brokered_and_refuses_native_copilot() {
        let root = SessionId::new();
        let native_child = SessionId::new();
        let brokered_child = SessionId::new();
        let r = |id| SessionReference::new(Outlook::Local, id);

        let mut copilot_top = top(root, "Work", false);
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
                sessions: Vec::new(),
            }),
            Some(&r(root)),
        );
        follow.note_brokered(r(brokered_child));

        let floor = |_: &Outlook, provider: &ProviderId| {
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
        let studio = Outlook::Remote("studio".to_owned());
        let r = |id| SessionReference::new(studio.clone(), id);

        let mut gemini_top = top(root, "Work", false);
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
                sessions: Vec::new(),
            }),
            Some(&r(root)),
        );

        let asked = std::cell::RefCell::new(Vec::new());
        let stops = |origin: &Outlook, provider: &ProviderId| {
            asked.borrow_mut().push((origin.clone(), provider.clone()));
            provider.as_str() == "gemini"
        };
        assert!(follow.can_stop_entry(&r(child), None, None, stops));
        assert_eq!(
            asked.into_inner(),
            [(studio.clone(), ProviderId::new("gemini"))]
        );
        assert!(!follow.can_stop_entry(&r(child), None, None, |_: &Outlook, _: &ProviderId| false));
    }
}
