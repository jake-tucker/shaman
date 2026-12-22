//! Which of the Sidebar's two shelves each row stands on, and in what order:
//! the active Sessions newest created first, the settled ones by when their
//! work ended, read against one [`Settlement`]; the scopes the selector
//! offers; and what a search by Title keeps. Every Client lists Sessions the
//! same way, so the TUI and the desktop app read their shelves here; how a shelf
//! is drawn, how much of it is on show and where the reader stands in it are
//! each Client's.

use std::cmp::Reverse;

use shaman_protocol::{AutoSettle, SessionListItem, SessionTimestamp};

use super::{SidebarListing, SidebarListingScope};
use crate::listing::ListedSession;

/// The settled rows a shelf opens on. Recent history is what a reader looks
/// back for, so that much is on show and the rest is theirs to ask for.
pub const SETTLED_SHELF_OPENING: usize = 10;

/// The settled rows one ask brings up, which is enough that a reader walking
/// back through a long history is not asking over and over.
pub const SETTLED_SHELF_BATCH: usize = 25;

/// How far one window has browsed in the current scope, even while collapsed.
#[derive(Clone, Copy, Debug, Default)]
pub struct SettledShelf {
    expanded: bool,
    batches: usize,
}

/// The heading counts every row, including those hidden below the next batch.
pub struct ShelfRows<T> {
    pub total: usize,
    pub rows: Vec<T>,
    pub more: Option<usize>,
}

impl SettledShelf {
    pub fn expanded(&self) -> bool {
        self.expanded
    }

    /// Change the disclosure, keeping the depth for the next opening.
    pub fn toggle(&mut self) {
        self.expanded = !self.expanded;
    }

    pub fn reset_depth(&mut self) {
        self.batches = 0;
    }

    pub fn show_more(&mut self) {
        self.batches = self.batches.saturating_add(1);
    }

    /// Keep the open row (and, while browsing, any row the keys must stay on)
    /// beyond the ordinary prefix. Count only *new* rows in the next batch.
    pub fn project<T>(&self, mut rows: Vec<T>, keep: impl Fn(&T) -> bool) -> ShelfRows<T> {
        let total = rows.len();
        let depth = if self.expanded {
            SETTLED_SHELF_OPENING.saturating_add(self.batches.saturating_mul(SETTLED_SHELF_BATCH))
        } else {
            0
        };
        let mut index = 0;
        let mut more = 0;
        rows.retain(|row| {
            let visible = index < depth || keep(row);
            if !visible && index < depth.saturating_add(SETTLED_SHELF_BATCH) {
                more += 1;
            }
            index += 1;
            visible
        });
        ShelfRows {
            total,
            rows,
            more: (self.expanded && more > 0).then_some(more),
        }
    }
}

/// What settles a Session, read at the moment the Sidebar lists one: the
/// auto-settle Setting against one reading of the clock (see
/// [`AutoSettle::settles`]). Each pass over the listing takes one reading and
/// hands it to both shelves, so a Session whose threshold falls between two
/// readings of the clock cannot come out on both of them or on neither.
#[derive(Clone, Copy, Debug)]
pub struct Settlement {
    auto: AutoSettle,
    now: SessionTimestamp,
}

impl Settlement {
    /// What settles a Session under `auto` as of `now`.
    pub const fn new(auto: AutoSettle, now: SessionTimestamp) -> Self {
        Self { auto, now }
    }

    /// What settles a Session under `auto` as of this moment.
    pub fn now(auto: AutoSettle) -> Self {
        Self::new(auto, SessionTimestamp::now())
    }

    /// The moment this reading was taken, against which a row says how long
    /// ago its Session moved.
    pub const fn at(&self) -> SessionTimestamp {
        self.now
    }

    /// Whether this Session stands on the settled shelf.
    pub fn settles(&self, session: &SessionListItem) -> bool {
        self.auto.settles(session, self.now)
    }
}

impl SidebarListing {
    /// The rows the selector's scope draws, every Session its own: each one
    /// the listing holds across every Server, until the reader narrows it.
    pub fn in_scope(&self) -> impl Iterator<Item = &ListedSession> {
        self.sessions()
            .into_iter()
            .filter(|session| self.scope().holds(session))
    }

    /// The active Sessions in scope: newest created first, and never reordered
    /// by activity, so a row a reader has their eye on holds its place while
    /// the work behind it moves.
    pub fn active(&self, settlement: Settlement) -> Vec<&ListedSession> {
        let mut rows = self
            .in_scope()
            .filter(|row| !settlement.settles(row))
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| Reverse(row.created_at()));
        rows
    }

    /// The Sessions in scope that are set aside, ordered by when the work ended
    /// rather than by when it began, so what wrapped up most recently is
    /// nearest the heading.
    pub fn settled(&self, settlement: Settlement) -> Vec<&ListedSession> {
        let mut rows = self
            .in_scope()
            .filter(|row| settlement.settles(row))
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| Reverse(ended_at(row)));
        rows
    }

    /// The scopes the selector offers: All workspaces first; then, once a
    /// Remote is paired, this machine and each Remote; then each Workspace the
    /// listing has work rooted in and the one this client itself runs in —
    /// which stands whether or not there is work in it yet, being where the
    /// next Session will be — this machine's before each Remote's.
    ///
    /// They are read off the whole listing rather than off the Sessions in
    /// scope, so narrowing never takes the others off the selector: a reader
    /// who narrowed has to be able to widen again, and to step straight across
    /// to a third.
    pub fn scopes(&self) -> Vec<SidebarListingScope> {
        let machines = self
            .origins()
            .iter()
            .filter(|_| self.origins().len() > 1)
            .cloned()
            .map(SidebarListingScope::Origin);
        let workspaces = self.origins().iter().flat_map(|origin| {
            let mut workspaces = self.listing().workspaces(origin);
            // Ordered by path, so the entries hold their places between one
            // listing and the next. The Workspace Picker orders the same
            // population by which held work most recently; the divergence is
            // deliberate — a persistent list wants entries that stay put, a
            // choose-and-dismiss picker wants the likeliest target near the
            // top.
            workspaces.sort_unstable_by(|left, right| left.path.cmp(&right.path));
            workspaces
                .into_iter()
                .map(|workspace| SidebarListingScope::Workspace {
                    origin: origin.clone(),
                    workspace,
                })
        });
        std::iter::once(SidebarListingScope::AllWorkspaces)
            .chain(machines)
            .chain(workspaces)
            .collect()
    }
}

/// When a Session's work ended, which is both where it sits on the settled
/// shelf and what its row says. Both read this one function, so the order and
/// the label can never disagree.
///
/// Settling by the reader's say-so is stamped with the moment it happened.
/// Settling on its own carries no such stamp — nothing is stored for it at all
/// — so the reading falls back to when the Session was last active, which is
/// the moment the idle it settled for began.
pub fn ended_at(session: &SessionListItem) -> SessionTimestamp {
    session.settled_at().unwrap_or_else(|| session.updated_at())
}

/// Whether this Title carries the query the reader typed: a plain
/// case-insensitive substring, because they are searching by words they
/// remember rather than spelling out a pattern.
///
/// The session picker matches the same Titles more loosely, by subsequence,
/// and rightly: it is a jump-to that a reader opens, narrows, and closes in one
/// breath. The Sidebar is a list they read, and a match they cannot see the
/// reason for is a row standing in the way of the ones they wanted.
pub fn title_carries(query: &str, title: &str) -> bool {
    title.to_lowercase().contains(&query.to_lowercase())
}
