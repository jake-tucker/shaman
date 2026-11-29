//! Which of the Sidebar's two shelves each row stands on, and in what order:
//! the active Sessions newest created first, the settled ones by when their
//! work ended, read against one [`Settlement`]; the scopes the selector
//! offers; and what a search by Title keeps. Every Client lists Sessions the
//! same way, so the TUI and the desktop app read their shelves here; how a shelf
//! is drawn, how much of it is on show and where the reader stands in it are
//! each Client's.

use std::cmp::Reverse;

use shaman_protocol::{AutoSettle, SessionListItem, SessionReference, SessionTimestamp};

use super::{SidebarListing, SidebarListingScope};
use crate::listing::{PresentedSession, present};

/// The settled rows a shelf opens on. Recent history is what a reader looks
/// back for, so that much is on show and the rest is theirs to ask for.
pub const SETTLED_SHELF_OPENING: usize = 10;

/// The settled rows one ask brings up, which is enough that a reader walking
/// back through a long history is not asking over and over.
pub const SETTLED_SHELF_BATCH: usize = 25;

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

    /// Whether this Session would stand on the settled shelf as a row of its
    /// own.
    pub fn settles(&self, session: &SessionListItem) -> bool {
        self.auto.settles(session, self.now)
    }

    /// Whether this row stands on the settled shelf. The Session the row
    /// speaks for in its own right decides, as any Session's does — the
    /// reader's say-so first — and a row standing in a narrowed listing only
    /// for the Subsessions it hides there goes where they would go. Either
    /// way a Subsession it carries with something to say holds it among the
    /// active, so hidden work never sinks out of sight behind its Sidekick's
    /// settling, and the Sidekick's Session itself stays settled.
    pub fn settles_row(&self, row: &PresentedSession<'_>) -> bool {
        let settles = if row.speaks_for_itself() {
            self.settles(row.session())
        } else {
            row.subsessions()
                .iter()
                .all(|subsession| self.settles(subsession))
        };
        settles && !row.carries_standing()
    }
}

impl SidebarListing {
    /// Every row the listing presents, across every Origin the scope draws
    /// from and before any narrowing: whether a Subsession is hidden turns on
    /// its Sidekick's Session being listed, wherever that Session is rooted.
    pub fn presented(&self) -> Vec<PresentedSession<'_>> {
        present(
            self.sessions_in_view(),
            self.owners(),
            self.hides_subsessions(),
            |origin| !self.is_recovering(origin) && !self.is_unrefreshed(origin),
        )
    }

    /// The rows the selector's scope draws, which is every one the listing
    /// presents until the reader narrows to a Workspace. Narrowing reads each
    /// Session a row stands for by where that Session is rooted, so a
    /// Sidekick's row stands in a Workspace its own Session is not rooted in
    /// for the Subsessions it hides there (see [`PresentedSession::narrowed`]).
    pub fn in_scope(&self) -> impl Iterator<Item = PresentedSession<'_>> {
        self.presented()
            .into_iter()
            .filter_map(|row| row.narrowed(|session| self.scope().holds(session)))
    }

    /// The active Sessions in scope: newest created first, and never reordered
    /// by activity, so a row a reader has their eye on holds its place while
    /// the work behind it moves.
    pub fn active(&self, settlement: Settlement) -> Vec<PresentedSession<'_>> {
        let mut rows = self
            .in_scope()
            .filter(|row| !settlement.settles_row(row))
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| Reverse(row.created_at()));
        rows
    }

    /// The Sessions in scope that are set aside, ordered by when the work ended
    /// rather than by when it began, so what wrapped up most recently is
    /// nearest the divider.
    pub fn settled(&self, settlement: Settlement) -> Vec<PresentedSession<'_>> {
        let mut rows = self
            .in_scope()
            .filter(|row| settlement.settles_row(row))
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| Reverse(ended_at(row.session())));
        rows
    }

    /// The row the Sidebar presents for `reference` in its scope: its own,
    /// or — for a Subsession the reader hides — its Sidekick's.
    pub fn row_for(&self, reference: &SessionReference) -> Option<SessionReference> {
        self.in_scope()
            .find(|row| row.stands_for(reference))
            .map(|row| row.reference().clone())
    }

    /// The scopes the selector offers: Everywhere first, then every Workspace
    /// on the Outlook collectively, then each such Workspace the listing has
    /// work rooted in and the one this client itself runs in — which stands
    /// whether or not there is work in it yet, being where the next Session
    /// will be.
    ///
    /// They are read off the whole listing rather than off the Sessions in
    /// scope, so narrowing to one Workspace never takes the others off the
    /// selector: a reader who narrowed has to be able to widen again, and to
    /// step straight across to a third.
    pub fn scopes(&self) -> Vec<SidebarListingScope> {
        // A Workspace holding nothing but Subsessions the reader hides is
        // offered all the same: narrowing to it shows the Sidekick's row
        // carrying them.
        let mut workspaces = self.listing().workspaces();
        // Ordered by path, so the entries hold their places between one
        // listing and the next. The Workspace Picker orders the same
        // population by which held work most recently; the divergence is
        // deliberate — a persistent list wants entries that stay put, a
        // choose-and-dismiss picker wants the likeliest target near the top.
        workspaces.sort_unstable_by(|left, right| left.path.cmp(&right.path));
        [
            SidebarListingScope::Everywhere,
            SidebarListingScope::AllWorkspaces,
        ]
        .into_iter()
        .chain(workspaces.into_iter().map(SidebarListingScope::Workspace))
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

/// The earliest of the moments a row's Sessions began some live reading,
/// which is how long the row has been saying it.
pub fn earliest(
    moments: impl Iterator<Item = Option<SessionTimestamp>>,
) -> Option<SessionTimestamp> {
    moments.flatten().min()
}

/// When the work `row` is running began, and `None` where it is running none.
pub fn working_since(row: &PresentedSession<'_>) -> Option<SessionTimestamp> {
    earliest(row.speaking().map(|session| session.working_since()))
}

/// When `row` began Monitoring, and `None` where it has no live Watch.
pub fn monitoring_since(row: &PresentedSession<'_>) -> Option<SessionTimestamp> {
    earliest(row.speaking().map(|session| session.monitoring_since()))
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
