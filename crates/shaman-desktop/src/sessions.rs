//! The Sidebar: the column listing Sessions in the Sidebar's pane (`src/layout.rs`), as the TUI's Sidebar has it,
//! drawn for a window. At its head a search box by Title, and under it the selector naming what the Sidebar answers
//! for, with the new-Session affordance beside it ([`head`]); then the active rows, laid out as `sidebar.rowDensity`
//! says ([`rows`]), and a collapsible settled shelf whose heading counts its rows; a card
//! beside a one-line row the pointer rests on, and the menu a secondary press opens ([`menu`]); and at its foot the
//! strip naming the Channel where that is not the release one ([`foot`]).
//!
//! What is listed, on which shelf, in what order and in which words is the model's (`shaman-client-model`'s
//! `sidebar`, its `shelves` and `words`), which the TUI reads too. What the window holds of its own is here,
//! [`Sidebar`]: what the reader has typed into the search box, how much of the settled shelf is on show, which row the
//! pointer rests on and the menu open on a row.

use std::cell::Cell;
use std::path::Path;
use std::time::Duration;

use rune::{El, PointerPress, ScrollSpec, TextEdit, Tx, col, el, text};
use rune_kit::Kit;
use shaman_client_model::keys::FocusedSurface;
use shaman_client_model::listing::ListedSession;
use shaman_client_model::sidebar::shelves::{SettledShelf, Settlement, title_carries};
use shaman_client_model::sidebar::{SidebarListingScope, words};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{Outlook, SessionListItem, SessionReference, SessionTimestamp};

use crate::run::Ask;
use crate::whole_window::ServerStanding;
use crate::window::Window;

mod foot;
pub(crate) mod head;
mod menu;
mod rows;
#[cfg(test)]
mod tests;

pub(crate) use foot::{view as foot, window_title};

/// A step from the search field can land on a control as well as a readable row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SidebarItem {
    Session(SessionReference),
    Heading,
    ShowMore,
}

impl SidebarItem {
    fn key(&self) -> String {
        match self {
            Self::Session(session) => key_of(session),
            Self::Heading => "settled-heading".into(),
            Self::ShowMore => "show-more".into(),
        }
    }
}

/// What the window holds of its Sidebar beside what the model lists: the reader's look at it.
#[derive(Clone, Debug)]
pub(crate) struct Sidebar {
    /// What the reader has typed into the search box. While it says anything both shelves stand down and the Sidebar
    /// answers with the Sessions whose Titles carry it.
    pub(crate) search: TextEdit,
    /// Whether the selector's menu stands open.
    pub(crate) choosing_scope: bool,
    pub(crate) look_into: Option<head::LookIntoReturn>,
    /// Whether the shelf is expanded and how far the reader has browsed.
    pub(crate) shelf: SettledShelf,
    /// The Session row the pointer currently rests on, used for the hover Settle/Unsettle control and, at Compact
    /// density, the card beside the row.
    pub(crate) resting_on: Option<SessionReference>,
    /// The row or shelf control highlighted while the Sidebar holds focus.
    pub(crate) highlighted: Option<SidebarItem>,
    /// The menu a secondary press opened on a row, where one stands.
    pub(crate) menu: Option<RowMenu>,
    /// The menu a secondary press opened on an `[unreachable]` Remote row, where one stands.
    pub(crate) unreachable_menu: Option<UnreachableRowMenu>,
    /// When, on the clock Rune polls with, the Sidebar was last drawn again for the live work it shows, while it shows
    /// any.
    pub(crate) ticked_at: Option<f64>,
    /// Whether the Sidebar as last drawn shows a duration that counts live work, which is what has it drawn again on
    /// each tick. Drawing is what knows which rows stand where, so drawing notes it, as the TUI's Sidebar notes what
    /// its frame drew, and the poll reads it rather than reading the listing again.
    pub(crate) shows_live_work: Cell<bool>,
    /// Where the Sidebar reads the moment its rows' ages and durations count to.
    pub(crate) clock: Clock,
}

/// Where the Sidebar reads the moment its rows' ages and durations count to: the wall clock, or, in a test, one the
/// test holds and moves.
#[derive(Clone, Debug, Default)]
pub(crate) enum Clock {
    #[default]
    Wall,
    #[cfg(test)]
    Held(std::rc::Rc<Cell<u64>>),
}

impl Clock {
    /// The moment it reads now.
    pub(crate) fn now(&self) -> SessionTimestamp {
        match self {
            Clock::Wall => SessionTimestamp::now(),
            #[cfg(test)]
            Clock::Held(at) => SessionTimestamp(at.get()),
        }
    }
}

impl Default for Sidebar {
    fn default() -> Self {
        Sidebar {
            search: TextEdit::new(""),
            choosing_scope: false,
            look_into: None,
            shelf: SettledShelf::default(),
            resting_on: None,
            highlighted: None,
            menu: None,
            unreachable_menu: None,
            ticked_at: None,
            shows_live_work: Cell::new(false),
            clock: Clock::default(),
        }
    }
}

/// The menu a secondary press opened on a row: the Session it was opened on, held by identity so a listing moving
/// behind it cannot retarget what it does, whether that Session stood settled or unreadable, and where the press fell.
#[derive(Clone, Debug)]
pub(crate) struct RowMenu {
    pub(crate) session: SessionReference,
    pub(crate) settled: bool,
    pub(crate) unreadable: bool,
    pub(crate) at: (f32, f32),
}

/// The menu a secondary press opened on an `[unreachable]` Remote row.
#[derive(Clone, Debug)]
pub(crate) struct UnreachableRowMenu {
    pub(crate) origin: Outlook,
    pub(crate) at: (f32, f32),
}

/// The key of the row that opens `session`.
pub(crate) fn row_key(session: &ListedSession) -> String {
    key_of(session.reference())
}

/// The key of the row that opens the Session `session` names: the one spelling of it.
pub(crate) fn key_of(session: &SessionReference) -> String {
    format!("session-{}", session.session_id)
}

/// The key of the slim `[unreachable]` row for the Remote `remote`.
pub(crate) fn unreachable_key(remote: &str) -> String {
    format!("unreachable-{remote}")
}

/// The key of the slim row standing in place of the Sessions the Remote `remote` withholds.
pub(crate) fn withheld_key(remote: &str) -> String {
    format!("withheld-{remote}")
}

/// The key of the "Try again" control on the `[unreachable]` row for the Remote `remote`.
pub(crate) fn unreachable_retry_key(remote: &str) -> String {
    format!("unreachable-{remote}-retry")
}

/// The key of the second line `"login needed"` on the `[unreachable]` row when a Relay needs a login.
pub(crate) fn unreachable_login_needed_key(remote: &str) -> String {
    format!("unreachable-{remote}-login-needed")
}

/// The key of the `"Copy login command"` control on the `[unreachable]` row when a Relay needs a login.
pub(crate) fn unreachable_copy_login_key(remote: &str) -> String {
    format!("unreachable-{remote}-copy-login")
}

/// The key of the second line naming a WSL unreachable reason on the `[unreachable]` row.
pub(crate) fn unreachable_reason_key(remote: &str) -> String {
    format!("unreachable-{remote}-reason")
}

/// The glyph standing for the Remote `remote`: its chosen Icon, or the plain monitor glyph where it has none.
pub(crate) fn remote_icon(window: &Window, remote: &str) -> char {
    window
        .model
        .remotes()
        .named(remote)
        .and_then(|entry| entry.icon.as_deref())
        .and_then(shaman_icons::glyph)
        .unwrap_or(shaman_icons::MONITOR)
}

/// Whether `origin` is a paired Remote that has stopped answering as the Sidebar draws it.
pub(crate) fn is_origin_unreachable(window: &Window, origin: &Outlook) -> bool {
    origin.remote_name().is_some()
        && (window.model.sidebar().is_recovering(origin)
            || window.model.connection().is_unreachable(origin))
}

/// What a row says of its Session: its Title, or, where it has none yet, the Session's id, as it is known before its
/// first Prompt titles it.
pub(crate) fn title(session: &ListedSession) -> String {
    let title = match &**session {
        SessionListItem::Readable(summary) => summary.title.trim(),
        SessionListItem::Unreadable(summary) => summary.title.trim(),
    };
    if title.is_empty() {
        session.reference().session_id.to_string()
    } else {
        title.to_owned()
    }
}

/// One entry of the Sidebar's body, top to bottom.
pub(crate) enum Entry<'a> {
    /// A Session still active, drawn at the row density the Settings choose.
    Active(&'a ListedSession),
    /// A slim `[unreachable]` row at the foot of the active list for a Remote that stopped answering, offering
    /// "Try again".
    Unreachable(Outlook),
    /// A slim row in place of the Sessions of a Remote that does not let this side read them, offering nothing: only its
    /// owner can.
    Withheld(Outlook),
    /// The heading closing the active rows and opening the settled shelf, which stands only where something is settled.
    Heading(usize),
    /// A Session set aside, drawn slim.
    Settled(&'a ListedSession),
    /// The affordance closing a settled shelf with more under it, and how many rows it brings up.
    ShowMore(usize),
}

/// The one slim row that stands for `origin` at the foot of the active list, where it does not answer or does not let
/// its Sessions be read.
fn standing_for<'a>(window: &Window, origin: &Outlook) -> Option<Entry<'a>> {
    if is_origin_unreachable(window, origin) {
        Some(Entry::Unreachable(origin.clone()))
    } else if !window.model.access_on(origin).reads() {
        Some(Entry::Withheld(origin.clone()))
    } else {
        None
    }
}

/// The Sidebar's body as the window stands: the active rows, any Unreachable Remote's slim row at the foot of the
/// active list, then the heading, as much of the settled shelf as is on show and the affordance bringing up more; or,
/// while the reader searches, the rows whose Titles carry the search, as one flat list keeping each row's shelf and
/// the order the shelves would draw them in.
pub(crate) fn body(window: &Window, settlement: Settlement) -> Vec<Entry<'_>> {
    let listed = window.model.sidebar();
    let query = window.sidebar.search.text.trim();
    let active = listed.active(settlement);
    let settled = listed.settled(settlement);
    if !query.is_empty() {
        let carries = |row: &&ListedSession| title_carries(query, row.title());
        return active
            .into_iter()
            .filter(carries)
            .map(Entry::Active)
            .chain(settled.into_iter().filter(carries).map(Entry::Settled))
            .collect();
    }
    let mut body = active.into_iter().map(Entry::Active).collect::<Vec<_>>();
    // An Unreachable Remote stands at the foot of the active list whichever scope is chosen: Everywhere has one row
    // per Unreachable Remote it ranges over, and a narrower scope has the Outlook's own.
    if *listed.scope() == SidebarListingScope::Everywhere {
        for origin in listed.everywhere_origins() {
            body.extend(standing_for(window, origin));
        }
    } else {
        body.extend(standing_for(window, listed.listing().outlook()));
    }
    if settled.is_empty() {
        return body;
    }
    let open = window.model.sidebar_highlight();
    let shelf = window
        .sidebar
        .shelf
        .project(settled, |row| Some(row.reference()) == open.as_ref());
    body.push(Entry::Heading(shelf.total));
    body.extend(shelf.rows.into_iter().map(Entry::Settled));
    body.extend(shelf.more.map(Entry::ShowMore));
    body
}

/// The Sidebar: its head, the list beneath it and the strip at its foot. What stands over the window, the card beside
/// a row and the menus, goes on `layer`.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) -> El {
    let settlement = window.settlement();
    let body = body(window, settlement);
    // What has the Sidebar drawn again as time passes, as the TUI's: a duration an active row draws, which it draws
    // only where its Standing counts live work on a reachable Origin, in a Sidebar that shows.
    let open = window.model.open().route();
    let counts_live_work = body.iter().any(|entry| match entry {
        Entry::Active(row) if !is_origin_unreachable(window, &row.reference().origin) => row
            .reading(open)
            .standing()
            .is_some_and(|standing| words::standing_presentation(standing).counts.is_some()),
        Entry::Active(_)
        | Entry::Unreachable(_)
        | Entry::Withheld(_)
        | Entry::Heading(_)
        | Entry::Settled(_)
        | Entry::ShowMore(_) => false,
    });
    let pane = &window.panes.sidebar;
    let shows_live_work = counts_live_work && (pane.is_open() || pane.is_peeking());
    window.sidebar.shows_live_work.set(shows_live_work);
    let mut list = col()
        .key("session-rows")
        .grow(1.0)
        .w_full()
        .px(6.0)
        .pb(8.0)
        .gap(1.0);
    // An Unreachable Remote already stands at the foot of the active list with "Try again", so suppress its listing
    // error line while it is unreachable rather than duplicating the failure above the rows.
    let error = window
        .model
        .sidebar()
        .listing()
        .error()
        .filter(|_| !is_origin_unreachable(window, window.model.sidebar().listing().outlook()));
    if let Some(error) = error {
        list = list.child(
            text(error.to_owned())
                .key("sessions-error")
                .font(kit.ty.small)
                .color(kit.c.danger.fg)
                .wrap()
                .padding(8.0),
        );
    }
    if body.is_empty() {
        let searching = !window.sidebar.search.text.trim().is_empty();
        list = list.children(
            window
                .model
                .sidebar()
                .empty_reading(searching)
                .map(|reading| {
                    text(reading)
                        .key("sessions-empty")
                        .font(kit.ty.small)
                        .color(kit.c.text_faint)
                        .padding(8.0)
                }),
        );
    }
    let drawing = rows::Drawing::of(window, settlement, kit);
    for entry in &body {
        if matches!(entry, Entry::Heading(_)) {
            list = list.child(el().grow(1.0).a11y_hidden());
        }
        list = list.child(match entry {
            Entry::Active(row) => rows::active(&drawing, row, kit),
            Entry::Unreachable(outlook) => rows::unreachable(window, outlook, kit),
            Entry::Withheld(outlook) => rows::withheld(window, outlook, kit),
            Entry::Heading(total) => rows::heading(&drawing, *total, kit),
            Entry::Settled(row) => rows::settled(&drawing, row, kit),
            Entry::ShowMore(count) => rows::show_more(&drawing, *count, kit),
        });
    }
    if let Some(card) = rows::card(&drawing, &body, kit) {
        layer.push(card);
    }
    let scrolled = col()
        .key("session-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(list);
    col()
        .key("sessions")
        .w_full()
        .h_full()
        .on_focus_within_change(|window: &mut Window, within: bool, _| {
            if within {
                window.surface_entered_from_view(FocusedSurface::Sidebar);
            } else {
                window.surface_left_from_view(FocusedSurface::Sidebar);
            }
        })
        .child(head::view(window, kit, layer))
        .child(menu::rows(window, scrolled, kit, layer))
        .child(foot::view(window, kit))
        .children(shows_live_work.then(live_work_begun))
}

/// What has the window polled as live work first shows. Drawing is what notes that the Sidebar shows live work, after
/// the frame's poll has read it, and live work that arrives by an event a run hands over brings no other frame to poll
/// in: so an element stands while it shows, and its mounting asks for the poll that arms the tick.
fn live_work_begun() -> El {
    el().key("sessions-live-work")
        .a11y_hidden()
        .on_mount(|_: &mut Window, tx: &mut Tx| {
            tx.live_only();
            tx.request_poll();
        })
}

/// The name a row gives the place a Session works: its Workspace, preceded by its Remote where its Origin is one.
pub(crate) fn place(window: &Window, session: &ListedSession) -> String {
    let origin = &session.reference().origin;
    let workspace = session.workspace().map(|workspace| {
        window
            .model
            .checkouts_and_paths()
            .workspace_name(origin, &workspace.path)
    });
    match (origin.remote_name(), workspace) {
        (Some(remote), Some(workspace)) => format!("{remote} › {workspace}"),
        (Some(remote), None) => remote.to_owned(),
        (None, workspace) => workspace.unwrap_or_default(),
    }
}

/// What the selector calls `scope`, naming each Workspace as a row names it.
pub(crate) fn scope_label(window: &Window, scope: &SidebarListingScope) -> String {
    let origin = window.model.sidebar().listing().outlook().clone();
    scope.label(&|path: &Path| {
        window
            .model
            .checkouts_and_paths()
            .workspace_name(&origin, path)
    })
}

/// Draws the Sidebar again each `Timings::live_work_tick` while it shows live work, a duration counting how long a
/// Session has been Working or Monitoring, so the durations move; true when it is time to. A Sidebar showing none
/// asks for nothing.
pub(crate) fn poll(window: &mut Window, clock: f64, tx: &mut Tx) -> bool {
    let attached = matches!(window.server, ServerStanding::Attached);
    if !attached || !window.sidebar.shows_live_work.get() {
        window.sidebar.ticked_at = None;
        return false;
    }
    let tick = window.timings.live_work_tick.as_secs_f64();
    let since = *window.sidebar.ticked_at.get_or_insert(clock);
    let waited = clock - since;
    let ticks = waited >= tick;
    if ticks {
        window.sidebar.ticked_at = Some(clock);
    }
    // Woken for the next tick, a whole one away where this one ticked.
    let left = if ticks { tick } else { tick - waited };
    tx.wake_after(Duration::from_secs_f64(left));
    ticks
}

impl Window {
    /// What settles a Session as the Sidebar reads it now, by its clock and the auto-settle Setting.
    pub(crate) fn settlement(&self) -> Settlement {
        Settlement::new(
            self.model.settings().sidebar.auto_settle,
            self.sidebar.clock.now(),
        )
    }

    fn sidebar_items(&self) -> Vec<SidebarItem> {
        body(self, self.settlement())
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Active(row) | Entry::Settled(row) if row.readable().is_some() => {
                    Some(SidebarItem::Session(row.reference().clone()))
                }
                Entry::Heading(_) => Some(SidebarItem::Heading),
                Entry::ShowMore(_) => Some(SidebarItem::ShowMore),
                _ => None,
            })
            .collect()
    }

    fn focused_sidebar_item_in(&self, items: &[SidebarItem]) -> Option<SidebarItem> {
        self.sidebar
            .highlighted
            .clone()
            .filter(|item| items.contains(item))
            .or_else(|| {
                self.model
                    .sidebar_highlight()
                    .map(SidebarItem::Session)
                    .filter(|item| items.contains(item))
            })
            .or_else(|| items.first().cloned())
    }

    fn focused_sidebar_item(&self) -> Option<SidebarItem> {
        self.focused_sidebar_item_in(&self.sidebar_items())
    }

    /// Only a session can be acted on by a session command such as Delete.
    pub(crate) fn active_sidebar_highlight(&self) -> Option<SessionReference> {
        match self.focused_sidebar_item()? {
            SidebarItem::Session(session) => Some(session),
            _ => None,
        }
    }

    /// Begin keyboard navigation from the open session or the first available item.
    pub(crate) fn seed_sidebar_highlight(&mut self) {
        self.sidebar.highlighted = self.focused_sidebar_item();
    }

    /// Move through the controls and readable rows in their drawn order.
    fn step_sidebar_highlight(&mut self, delta: isize, tx: &mut Tx) {
        let items = self.sidebar_items();
        let Some(current) = self.focused_sidebar_item_in(&items) else {
            self.sidebar.highlighted = None;
            return;
        };
        let at = items
            .iter()
            .position(|item| *item == current)
            .unwrap_or_default();
        let next = at.saturating_add_signed(delta).min(items.len() - 1);
        let target = items[next].clone();
        tx.scroll_into_view_in("session-list", target.key());
        self.sidebar.highlighted = Some(target);
    }

    fn activate_sidebar_item(&mut self, tx: &mut Tx) -> bool {
        match self.focused_sidebar_item() {
            None => return false,
            Some(SidebarItem::Heading) => self.toggle_settled(tx),
            Some(SidebarItem::ShowMore) => self.show_more_settled(tx),
            Some(SidebarItem::Session(target)) => {
                self.panes.sidebar.end_peek();
                self.sidebar.search.focused = false;
                self.open_session(target);
                self.focus_main_foot(tx);
            }
        }
        true
    }

    fn toggle_settled(&mut self, tx: &mut Tx) {
        self.sidebar.shelf.toggle();
        if self.model.key_surface() == shaman_client_model::keys::KeySurface::Sidebar {
            self.sidebar.highlighted = Some(SidebarItem::Heading);
        }
        if self.sidebar.shelf.expanded()
            && let Some(row) = self
                .model
                .sidebar()
                .settled(self.settlement())
                .into_iter()
                .take(2)
                .next_back()
        {
            tx.scroll_into_view_in("session-list", key_of(row.reference()));
        }
    }

    /// Has the Sidebar answer for `scope`, as the selector chose: the settled shelf opens on its first rows again, since
    /// how deep a reader walked into one Workspace's history says nothing about another's. Entering Everywhere lists
    /// every Origin it ranges over afresh and opens their catalog streams; leaving Everywhere reconciles catalog
    /// origins so unused Remote streams close.
    pub(crate) fn choose_scope(&mut self, scope: SidebarListingScope) {
        self.leave_look_into();
        let sidebar = self.model.sidebar_mut();
        let was_everywhere = *sidebar.scope() == SidebarListingScope::Everywhere;
        let entering_everywhere = scope == SidebarListingScope::Everywhere && !was_everywhere;
        let leaving_everywhere = was_everywhere && scope != SidebarListingScope::Everywhere;
        if !sidebar.choose_scope(scope) {
            return;
        }
        self.sidebar.shelf.reset_depth();
        if entering_everywhere {
            self.model.sidebar_mut().ask_for_sessions();
            let asks = self.listing_asks();
            self.reply(asks);
        } else if leaving_everywhere {
            let catalog_origins = self.catalog_origins();
            self.reply(vec![Ask::Runtime(
                RuntimeRequest::ReconcileCatalogOrigins {
                    catalog_origins,
                    requests: Vec::new(),
                },
            )]);
        }
    }

    /// Retries an Unreachable Remote's catalog stream and listing immediately, as "Try again" on its `[unreachable]`
    /// row or the composer line (or `⌘R` / `Ctrl+R`) asks.
    pub(crate) fn retry_unreachable_origin(&mut self, outlook: Outlook) {
        self.sidebar.unreachable_menu = None;
        self.model.begin_retry_origin(&outlook);
        let request = self.model.sidebar_mut().retry_origin(outlook);
        self.reply(vec![Ask::Runtime(RuntimeRequest::RetryCatalogOrigin(
            request,
        ))]);
    }

    /// Opens the context menu on an `[unreachable]` Remote row.
    pub(crate) fn open_unreachable_row_menu(&mut self, origin: Outlook, press: PointerPress) {
        self.sidebar.menu = None;
        self.sidebar.unreachable_menu = Some(UnreachableRowMenu {
            origin,
            at: (press.x, press.y),
        });
    }

    /// Brings up the next of the settled shelf, as "Show N more" asks.
    fn show_more_settled(&mut self, tx: &mut Tx) {
        self.sidebar.shelf.show_more();
        if self.sidebar.highlighted == Some(SidebarItem::ShowMore)
            && let Some(last) = self.sidebar_items().pop()
        {
            tx.scroll_into_view_in("session-list", last.key());
            self.sidebar.highlighted = Some(last);
        }
    }

    /// Opens the menu a secondary press asks for on `session`'s row, at `press`. An unreadable row opens a menu
    /// offering Delete alone.
    pub(crate) fn open_row_menu(&mut self, session: SessionReference, press: PointerPress) {
        let Some(listed) = self.model.sidebar().listed_session(&session) else {
            return;
        };
        let unreadable = listed.readable().is_none();
        let settlement = self.settlement();
        // The shelf item acts on the row's own Session, as the TUI's does.
        let settled = !unreadable && settlement.settles(listed);
        self.sidebar.unreachable_menu = None;
        self.sidebar.menu = Some(RowMenu {
            session,
            settled,
            unreadable,
            at: (press.x, press.y),
        });
    }

    /// Sets `session` aside on the settled shelf, or brings it back among the active where `settled` is false, as its
    /// row's menu asks. The row moves as the Server's Session catalog says it has.
    pub(crate) fn settle_session(&mut self, session: SessionReference, settled: bool) {
        self.sidebar.menu = None;
        self.apply_and_reply(shaman_client_model::entrance::ClientEvent::Reader(
            shaman_client_model::entrance::ReaderAct::Settle { session, settled },
        ));
    }
}
