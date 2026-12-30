//! A row of the Sidebar, at each density `sidebar.rowDensity` chooses for an active one, and the slim line every
//! settled one takes; the rule naming the settled shelf, the affordance closing it, and the card a one-line row shows
//! while the pointer rests on it.
//!
//! - **Detailed**, three lines, as the TUI lays them: the Workspace and the right slot, then the Icon and Title with
//!   the line to themselves, then the Checkout State.
//! - **Balanced**, two lines: the Icon and Title, then the Workspace, the Checkout State and the right slot at the end.
//! - **Compact**, one line: a mark for the Standing (a spinner while Working), the Icon, the Title, the Workspace where
//!   the scope ranges past one, then a duration or an age; the card says the rest.
//!
//! Detailed and Balanced keep the Rail, and the Standing's word in its colour. The open Session's row is filled.
//! A row says the pull request its Session is told by beside its Checkout State, in the pull request's own ink: boxed
//! where there are three lines, and not where there are two or one; a settled row gives its number alone. The card says
//! the rest of it.
//!
//! `[unreadable]` follows a Title and is never cut: the Title is cut instead.

use rune::{
    Align, Beat, Color, Easing, El, PointerPress, Sequence, Side, Transition, Tx, col, el, row,
    text,
};
use rune_kit::{Kit, Loader, Spinner};
use shaman_client_model::checkouts_and_paths::{
    CheckoutStateForm, CheckoutStateLabel, CheckoutStateReading,
};
use shaman_client_model::client::{RowBadge, RowPullRequest};
use shaman_client_model::header::INITIALISING_TITLE;
use shaman_client_model::keys::KeySurface;
use shaman_client_model::listing::ListedSession;
use shaman_client_model::listing::ListingScope;
use shaman_client_model::remote_access::Barred;
use shaman_client_model::sidebar::shelves::{Settlement, ended_at};
use shaman_client_model::sidebar::words::{
    self, Liveness, RightSlot, RowSays, standing_presentation,
};
use shaman_protocol::{
    Origin, SessionReference, SessionStanding, SessionTimestamp, SidebarRowDensity,
    UnreachableReason,
};

use super::SidebarItem;
use super::{
    Entry, is_origin_unreachable, key_of, place, remote_icon, row_key, title, unreachable_key,
    unreachable_login_key, unreachable_login_needed_key, unreachable_reason_key,
    unreachable_retry_key, withheld_key,
};
use crate::icons;
use crate::pr::parts as pr;
use crate::theme::{self, PullRequestInks};
use crate::unreachable::{LOGIN_NEEDED, TRYING};
use crate::window::Window;

/// The marker drawn on an Unreachable Remote's slim row.
pub(crate) const UNREACHABLE_MARKER: &str = "[unreachable]";

/// What the retry control on an Unreachable Remote's slim row reads.
pub(crate) const TRY_AGAIN: &str = "Try again";

/// The width of an active row's Rail, in points.
const RAIL: f32 = 3.0;

/// A two-second fade to half opacity and two seconds back, beginning at full strength, as the TUI's
/// working Standing Rail fades (`src/tui/shimmer.rs`).
const WORKING_RAIL_BEATS: &[Beat] = &[
    Beat::new(0.0).opacity(1.0),
    Beat::new(2.0).opacity(0.5).easing(Easing::EASE_IN_OUT),
    Beat::new(4.0).opacity(1.0).easing(Easing::EASE_IN_OUT),
];

/// How often the working Rail's fade is drawn, in frames a second: as the Spinner's is, whose wake it shares. Left to
/// itself a sequence draws the window at the display's own rate, up to 120 frames a second for as long as any Session
/// works, over a fade that moves under two hundredths of its opacity in one of these.
const WORKING_RAIL_FPS: f32 = 30.0;

/// The height of a slim row, a settled one's or a one-line active one's, in points.
const SLIM: f32 = 28.0;

/// The width of the card a one-line row shows beside it, in points.
const CARD_WIDTH: f32 = 300.0;

/// What every row of one frame is drawn against: the window, the density an active row takes, the moment ages are
/// read at, the Session open and whether the scope ranges past one Workspace.
pub(super) struct Drawing<'w> {
    window: &'w Window,
    density: SidebarRowDensity,
    now: u64,
    /// The Session whose Sidebar row should be filled (the top-level Session
    /// when a Subagent's Session is open).
    highlighted: Option<SessionReference>,
    /// The readable Sidebar row currently highlighted by keyboard navigation while the Sidebar holds focus.
    keyboard_highlight: Option<SidebarItem>,
    /// The Session currently open in the main view (for clearing Done/Failed
    /// Standing on the open Session itself).
    open: Option<&'w SessionReference>,
    /// The Session row the pointer currently rests on.
    hovered: Option<&'w SessionReference>,
    ranges_past_one: bool,
    every_machine: bool,
    inks: PullRequestInks,
}

impl<'w> Drawing<'w> {
    pub(super) fn of(window: &'w Window, settlement: Settlement, kit: &Kit) -> Drawing<'w> {
        let scope = window.model.sidebar().scope();
        Drawing {
            window,
            density: window.model.settings().sidebar.row_density,
            now: settlement.at().0,
            highlighted: window.model.sidebar_highlight(),
            keyboard_highlight: (window.model.key_surface() == KeySurface::Sidebar)
                .then(|| window.focused_sidebar_item())
                .flatten(),
            open: window.model.open().route(),
            hovered: window.sidebar.resting_on.as_ref(),
            ranges_past_one: !matches!(scope, ListingScope::Workspace { .. }),
            every_machine: *scope == ListingScope::AllWorkspaces,
            inks: PullRequestInks::of(kit),
        }
    }
}

/// What one row says, read once for whichever way it is laid out.
struct Said {
    reference: SessionReference,
    key: String,
    title: String,
    title_pending: bool,
    icon: Option<char>,
    unreadable: bool,
    unreachable: bool,
    /// Whether its Remote lets this side change nothing of it.
    read_only: bool,
    open: bool,
    keyboard_highlighted: bool,
    place: String,
    workspace_icon: char,
    checkout: Option<(Option<char>, String)>,
    standing: Option<SessionStanding>,
    /// When the Session's active Working stretch began, so a fresh stretch restarts the Rail's fade.
    working_since: Option<SessionTimestamp>,
    /// When it began Monitoring, likewise.
    monitoring_since: Option<SessionTimestamp>,
    /// What the right slot says: an active row's, or when a settled row's work ended.
    slot: RightSlot,
    /// How long ago the Session last moved.
    moved: words::Age,
    settled: bool,
    hovered: bool,
    /// What the row says of its Session's work on pull requests.
    badge: Option<RowBadge>,
}

impl Said {
    fn of(drawing: &Drawing<'_>, session: &ListedSession, active: bool) -> Said {
        let summary = session.readable();
        let standing = active
            .then(|| session.reading(drawing.open).standing())
            .flatten();
        let working_since = active.then(|| session.working_since()).flatten();
        let slot = if active {
            words::active_slot(
                standing,
                Liveness {
                    working_since,
                    monitoring_since: session.monitoring_since(),
                },
                session.updated_at(),
                drawing.now,
            )
        } else {
            RightSlot::Age(words::compact_age(ended_at(session), drawing.now))
        };
        let mut checkout = summary
            .and_then(|summary| summary.checkout_state.as_ref())
            .and_then(CheckoutStateReading::of)
            .map(|reading| {
                let label = CheckoutStateLabel::spell(reading, CheckoutStateForm::Standing);
                (reading.glyph(), label.text())
            });
        // Where a pending Move will take the Session once its Turn settles, as the TUI's row says beside it.
        if let Some(destination) = summary.and_then(|summary| summary.session.pending_move.as_ref())
        {
            let bound_for = words::bound_for(&destination.destination.path);
            checkout = Some(match checkout {
                Some((glyph, said)) => (glyph, format!("{said} {bound_for}")),
                None => (None, bound_for),
            });
        }
        Said {
            reference: session.reference().clone(),
            key: row_key(session),
            title: title(session),
            title_pending: session.title_pending(),
            icon: session.icon().and_then(shaman_icons::glyph),
            unreadable: summary.is_none(),
            unreachable: is_origin_unreachable(drawing.window, &session.reference().origin),
            read_only: !drawing
                .window
                .model
                .access_on(&session.reference().origin)
                .operates(),
            open: drawing
                .highlighted
                .as_ref()
                .is_some_and(|highlighted| highlighted == session.reference()),
            keyboard_highlighted: matches!(&drawing.keyboard_highlight, Some(SidebarItem::Session(reference)) if reference == session.reference()),
            place: place(drawing.window, session),
            workspace_icon: session
                .workspace()
                .and_then(|workspace| workspace.icon.as_deref())
                .and_then(shaman_icons::glyph)
                .unwrap_or(shaman_icons::FOLDER),
            checkout,
            standing,
            working_since,
            monitoring_since: active.then(|| session.monitoring_since()).flatten(),
            slot,
            moved: words::compact_age(session.updated_at(), drawing.now),
            settled: !active,
            hovered: drawing
                .hovered
                .is_some_and(|hovered| hovered == session.reference()),
            badge: summary.and_then(|summary| {
                drawing
                    .window
                    .model
                    .row_badge(&session.reference().origin, summary)
            }),
        }
    }

    /// Whether this row should swap its right slot into a Settle or Unsettle button right now.
    fn shows_hover_settlement(&self) -> bool {
        if !self.hovered || self.unreadable || self.unreachable || self.read_only {
            return false;
        }
        if self.settled {
            return true;
        }
        matches!(
            self.standing,
            None | Some(SessionStanding::Done | SessionStanding::Failed)
        )
    }

    /// The Title a reader or screen reader sees for this row.
    fn display_title(&self) -> &str {
        if self.title_pending {
            INITIALISING_TITLE
        } else {
            &self.title
        }
    }

    /// The colour the Standing is drawn in, where there is one.
    fn tone(&self, kit: &Kit) -> Option<Color> {
        self.standing
            .map(|standing| crate::theme::role(kit, standing_presentation(standing).feedback))
    }

    /// What a screen reader is told of the row: its Title, then its Standing in words, that it is settled, or that it is
    /// unreadable, as its marker says.
    fn spoken(&self) -> String {
        let says = if self.unreadable {
            RowSays::Unreadable
        } else if self.settled {
            RowSays::Settled
        } else if let Some(standing) = self.standing {
            RowSays::Standing {
                standing,
                slot: &self.slot,
            }
        } else {
            RowSays::Nothing
        };
        words::row_name(self.display_title(), says)
    }

    /// What a screen reader is told of the Session's work on pull requests, in the words its marks are called by.
    fn badge_spoken(&self) -> Option<String> {
        match self.badge? {
            RowBadge::PullRequest {
                number,
                look,
                checks,
                watch,
            } => Some(pr::pull_request_words(number, look, checks, watch)),
            // A settled row has no room for it.
            RowBadge::Unpushed(_) if self.settled => None,
            RowBadge::Unpushed(commits) => Some(unpushed_words(commits)),
        }
    }
}

fn unpushed_words(commits: u64) -> String {
    if commits == 1 {
        "1 commit not pushed".to_owned()
    } else {
        format!("{commits} commits not pushed")
    }
}

/// How much room a row has for its badge.
#[derive(Clone, Copy, PartialEq)]
enum BadgeRoom {
    /// A box of its own, as a row of three lines has.
    Boxed,
    /// The same with no box, and no mark before the number.
    Inline,
    /// The number, its checks, and a Watch only where it holds its Session monitoring.
    Least,
    /// The number alone.
    Number,
}

/// The pull request the row's Session is told by, or how many commits of its branch nobody else has.
fn badge(said: &Said, drawing: &Drawing<'_>, room: BadgeRoom, kit: &Kit) -> Option<El> {
    let key = format!("{}-badge", said.key);
    match said.badge? {
        RowBadge::PullRequest {
            number,
            look,
            checks,
            watch,
        } => {
            let ink = drawing.inks.look(look);
            let mut line = row().key(key.clone()).gap(4.0).center_y();
            if room == BadgeRoom::Boxed {
                line = line.child(
                    rune::icon(pr::look_icon(look), 10.5)
                        .color(ink)
                        .a11y_hidden(),
                );
            }
            line = line.child(
                text(format!("#{number}"))
                    .key(format!("{key}-number"))
                    .font(kit.ty.small_medium)
                    .color(ink),
            );
            if room != BadgeRoom::Number {
                line =
                    line.children(checks.map(|checks| {
                        pr::checks_mark(checks, 5.5, kit).key(format!("{key}-checks"))
                    }));
                line = line.children(
                    watch
                        .filter(|(_, holding)| *holding || room != BadgeRoom::Least)
                        .map(|(until, holding)| {
                            pr::watch_mark(until, holding, 12.0, kit).key(format!("{key}-watch"))
                        }),
                );
            }
            Some(if room == BadgeRoom::Boxed {
                line.px(5.0)
                    .radius(kit.radius.sm)
                    .fill(ink.alpha(PullRequestInks::TINT))
            } else {
                line
            })
        }
        RowBadge::Unpushed(commits) if matches!(room, BadgeRoom::Boxed | BadgeRoom::Inline) => {
            Some(
                text(format!("↑{commits}"))
                    .key(key)
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .label(unpushed_words(commits))
                    .help(unpushed_words(commits)),
            )
        }
        RowBadge::Unpushed(_) => None,
    }
}

/// A Session's Title, cut where it must be, and after it the marker no cut takes away.
/// While `said.title_pending` is true, renders muted `"Initialising…"` instead of the raw Prompt text.
fn titled(said: &Said, style: rune::TextStyle, color: Color, kit: &Kit) -> El {
    let (display, style, color) = if said.title_pending {
        (INITIALISING_TITLE.to_owned(), kit.ty.ui, kit.c.text_muted)
    } else {
        (said.title.clone(), style, color)
    };
    let mut line = row()
        .key(format!("{}-name", said.key))
        .grow(1.0)
        .min_w(0.0)
        .gap(5.0)
        .center_y()
        .child(
            row().shrink().min_w(0.0).child(
                text(display)
                    .key(format!("{}-title", said.key))
                    .font(style)
                    .color(color)
                    .truncate(),
            ),
        );
    if said.unreadable {
        line = line.child(
            text(words::UNREADABLE_MARKER)
                .key(format!("{}-unreadable", said.key))
                .font(style)
                .color(kit.c.text_faint),
        );
    }
    line
}

/// The Icon a row draws beside its Title, in a slot of its own whether or not it has one, so Titles line up.
/// When `show_pending_loader` is true and `said.title_pending`, draws a muted rotating `Loader` ring in the slot.
fn icon_slot(said: &Said, size: f32, color: Color, show_pending_loader: bool, kit: &Kit) -> El {
    let slot = row().w(size + 2.0).justify_center();
    if said.title_pending {
        return if show_pending_loader {
            slot.child(
                Loader::new()
                    .size((size - 1.0).max(11.0))
                    .color(kit.c.icon_muted)
                    .build(kit)
                    .key(format!("{}-loader", said.key)),
            )
        } else {
            slot
        };
    }
    match said.icon {
        Some(icon) => slot.child(icons::glyph(icon, size, color)),
        None => slot,
    }
}

/// Where the Session works: the Workspace's glyph and name.
fn placed(said: &Said, kit: &Kit) -> El {
    row()
        .key(format!("{}-place", said.key))
        .gap(5.0)
        .center_y()
        .min_w(0.0)
        .shrink()
        .child(icons::glyph(said.workspace_icon, 11.0, kit.c.icon_muted))
        .child(
            text(said.place.clone())
                .key(format!("{}-place-text", said.key))
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .truncate(),
        )
}

/// The Checkout State, led by the glyph for what HEAD stands on; a directory outside source control keeps the line
/// blank, as the TUI does.
fn checked_out(said: &Said, kit: &Kit) -> El {
    let line = row()
        .key(format!("{}-checkout", said.key))
        .gap(4.0)
        .center_y()
        .min_w(0.0)
        .shrink()
        .h(15.0);
    match &said.checkout {
        Some((glyph, state)) => line
            .children(glyph.map(|glyph| icons::glyph(glyph, 11.0, kit.c.icon_faint)))
            .child(
                text(state.clone())
                    .font(kit.ty.small)
                    .color(kit.c.text_faint)
                    .truncate(),
            ),
        None => line,
    }
}

/// The inline Settle or Unsettle button an eligible row shows in its right slot while the pointer rests on it.
fn hover_settle_button(said: &Said, kit: &Kit) -> El {
    let target_settled = !said.settled;
    let action = if said.settled {
        words::UNSETTLE
    } else {
        words::SETTLE
    };
    let session = said.reference.clone();
    let button = row()
        .key(format!("{}-settle", said.key))
        .px(6.0)
        .radius(kit.radius.sm)
        .center_y()
        .child(
            text(action)
                .font(kit.ty.small_medium)
                .color(kit.c.text_muted),
        );
    kit.interactive(button)
        .role("button")
        .label(format!("{action} {}", said.display_title()))
        .tab_index(-1)
        .preserve_focus_on_press(true)
        .on_press(move |window: &mut Window| {
            window.settle_session(session.clone(), target_settled);
        })
}

/// The right slot: while the pointer rests on an eligible row, the Settle or Unsettle button; otherwise the Standing's
/// word in its colour, or how long ago the Session moved.
fn slotted(said: &Said, kit: &Kit) -> El {
    if said.shows_hover_settlement() {
        return hover_settle_button(said, kit);
    }
    text(said.slot.to_string())
        .key(format!("{}-slot", said.key))
        .font(kit.ty.small)
        .color(said.tone(kit).unwrap_or(kit.c.text_faint))
}

/// An active row, laid out as `sidebar.rowDensity` says.
pub(super) fn active(drawing: &Drawing<'_>, row: &ListedSession, kit: &Kit) -> El {
    let said = Said::of(drawing, row, true);
    match drawing.density {
        SidebarRowDensity::Detailed => detailed(drawing, &said, kit),
        SidebarRowDensity::Balanced => balanced(drawing, &said, kit),
        SidebarRowDensity::Compact => compact(drawing, &said, kit),
    }
}

/// Three lines behind the Rail: the Workspace and the right slot, the Icon and Title, the Checkout State.
fn detailed(drawing: &Drawing<'_>, said: &Said, kit: &Kit) -> El {
    let first = row()
        .gap(8.0)
        .center_y()
        .child(row().grow(1.0).min_w(0.0).child(placed(said, kit)))
        .child(slotted(said, kit));
    let second = row()
        .gap(6.0)
        .center_y()
        .child(icon_slot(said, 14.0, kit.c.icon_base, true, kit))
        .child(titled(said, kit.ty.ui_medium, kit.c.text_base, kit));
    railed(
        said,
        col()
            .grow(1.0)
            .min_w(0.0)
            .gap(2.0)
            .child(first)
            .child(second)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(7.0)
                    .center_y()
                    .child(checked_out(said, kit))
                    .children(badge(said, drawing, BadgeRoom::Boxed, kit)),
            ),
        kit,
    )
}

/// Two lines behind the Rail: the Icon and Title, then the Workspace, the Checkout State and the right slot.
fn balanced(drawing: &Drawing<'_>, said: &Said, kit: &Kit) -> El {
    let top = row()
        .gap(6.0)
        .center_y()
        .child(icon_slot(said, 14.0, kit.c.icon_base, true, kit))
        .child(titled(said, kit.ty.ui_medium, kit.c.text_base, kit));
    let room = drawing.window.panes.sidebar.width() - BALANCED_BESIDE - slot_room(said, kit);
    let (placing, badging) = balanced_fit(said, room, kit);
    let place = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(BALANCED_GAP)
        .center_y()
        // The branch gives way beside it, and it alone where there is none.
        .children(placing.then(|| {
            let placed = placed(said, kit);
            if said.checkout.is_some() {
                placed.shrink_by(0.0)
            } else {
                placed
            }
        }))
        .children(said.checkout.is_some().then(|| checked_out(said, kit)))
        .children(badging.and_then(|room| badge(said, drawing, room, kit)));
    let under = row()
        .gap(BALANCED_GAP)
        .center_y()
        .pl(BALANCED_INDENT)
        .child(place)
        .child(slotted(said, kit));
    railed(
        said,
        col().grow(1.0).min_w(0.0).gap(3.0).child(top).child(under),
        kit,
    )
}

/// How far apart what a Balanced row's second line says stands, and how far in it begins, under the Title.
const BALANCED_GAP: f32 = 8.0;
const BALANCED_INDENT: f32 = 22.0;
/// What of the Sidebar's width that line never has: the list's padding and the row's, the Rail, and its own indent.
const BALANCED_BESIDE: f32 = 12.0 + 10.0 + RAIL + 8.0 + BALANCED_INDENT;

/// The room the right slot takes with the gap before it, or would were its row rested on.
fn slot_room(said: &Said, kit: &Kit) -> f32 {
    let slot = pr::width(&said.slot.to_string(), kit.ty.small);
    let settle = pr::width(words::SETTLE, kit.ty.small_medium) + 12.0;
    BALANCED_GAP + slot.max(settle)
}

/// What a Balanced row's second line says in `room`: whether where its Session works stands there, and how much of its
/// badge. The branch tells one row from the next, so it keeps enough to be read by: the Workspace goes first, whole,
/// then the badge's marks, and last its number.
fn balanced_fit(said: &Said, room: f32, kit: &Kit) -> (bool, Option<BadgeRoom>) {
    let small = kit.ty.small;
    let Some((glyph, branch)) = &said.checkout else {
        return (true, Some(BadgeRoom::Inline));
    };
    let branch = pr::least_branch(branch, small) + if glyph.is_some() { 15.0 } else { 0.0 };
    let place = 16.0 + pr::width(&said.place, small) + BALANCED_GAP;
    let badge = |room| badge_width(said.badge, room, kit).map_or(0.0, |badge| badge + BALANCED_GAP);
    if place + branch + badge(BadgeRoom::Inline) <= room {
        return (true, Some(BadgeRoom::Inline));
    }
    let badging = [BadgeRoom::Inline, BadgeRoom::Least, BadgeRoom::Number]
        .into_iter()
        .find(|badging| branch + badge(*badging) <= room);
    (false, badging)
}

/// How wide [`badge`] stands with no box.
fn badge_width(badge: Option<RowBadge>, room: BadgeRoom, kit: &Kit) -> Option<f32> {
    match badge? {
        RowBadge::PullRequest {
            number,
            checks,
            watch,
            ..
        } => {
            let number = pr::width(&format!("#{number}"), kit.ty.small_medium);
            if room == BadgeRoom::Number {
                return Some(number);
            }
            let watched = watch.is_some_and(|(_, holding)| holding || room != BadgeRoom::Least);
            Some(
                number
                    + if checks.is_some() { 14.0 } else { 0.0 }
                    + if watched { 16.0 } else { 0.0 },
            )
        }
        RowBadge::Unpushed(commits) => matches!(room, BadgeRoom::Boxed | BadgeRoom::Inline)
            .then(|| pr::width(&format!("↑{commits}"), kit.ty.small)),
    }
}

/// A row of lines beside the Rail, which stands in the Standing's colour, or in none. While a reachable Session is
/// Working or Monitoring, the Rail fades smoothly between full and half opacity, the same for either.
fn railed(said: &Said, lines: El, kit: &Kit) -> El {
    let running_since = match said.standing {
        Some(SessionStanding::Working) => Some(said.working_since),
        Some(SessionStanding::Monitoring) => Some(said.monitoring_since),
        _ => None,
    }
    .filter(|_| !said.unreachable);
    let mut rail = el()
        .key(format!("{}-rail", said.key))
        .w(RAIL)
        .h_full()
        .radius(RAIL / 2.0)
        .fill(said.tone(kit).unwrap_or(kit.c.bg_base.alpha(0.0)))
        .a11y_hidden();
    if running_since.is_some() {
        rail = rail.sequence(
            Sequence::new(WORKING_RAIL_BEATS)
                .repeating()
                .fps(WORKING_RAIL_FPS),
        );
    }
    // Key the Rail's wrapper by the active stretch so a fresh Working or Monitoring stretch restarts the fade at full
    // strength, and stopping removes the loop track cleanly rather than keeping a cooled track on the same node.
    let slot_key = match running_since {
        Some(Some(since)) => format!("{}-rail-working-{}", said.key, since.0),
        Some(None) => format!("{}-rail-working", said.key),
        None => format!("{}-rail-steady", said.key),
    };
    let rail_slot = el()
        .key(format!("{}-rail-slot", said.key))
        .w(RAIL)
        .self_stretch()
        .a11y_hidden()
        .child(
            el().key(slot_key)
                .absolute(0.0, 0.0)
                .w(RAIL)
                .h_full()
                .transition(Transition::none())
                .a11y_hidden()
                .child(rail),
        );
    let built = row()
        .w_full()
        .gap(8.0)
        .py(6.0)
        .pl(2.0)
        .pr(8.0)
        .radius(kit.radius.md)
        .child(rail_slot)
        .child(lines);
    pressed(said, built, kit)
}

/// One line: the Standing's mark, the Icon, the Title, the Workspace where the scope ranges past one, then a duration
/// or an age. Resting the pointer on it shows its card.
fn compact(drawing: &Drawing<'_>, said: &Said, kit: &Kit) -> El {
    let mark = match (said.standing, said.tone(kit)) {
        (Some(SessionStanding::Working | SessionStanding::Monitoring), Some(color)) => {
            Spinner::new().size(12.0).color(color).build(kit)
        }
        (_, Some(color)) => el().size(8.0, 8.0).radius(4.0).fill(color),
        _ => el(),
    };
    // The duration live work counts, without the word the card says; otherwise the age.
    let after = match said.slot.duration() {
        Some(duration) => {
            text(duration.to_owned()).color(said.tone(kit).unwrap_or(kit.c.text_faint))
        }
        None => text(said.moved.to_string()).color(kit.c.text_faint),
    };
    let title_color = if said.unreadable {
        kit.c.text_muted
    } else {
        kit.c.text_base
    };
    let mut built = row()
        .w_full()
        .h(SLIM)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.md)
        .child(
            row()
                .key(format!("{}-mark", said.key))
                .w(14.0)
                .justify_center()
                .a11y_hidden()
                .child(mark),
        )
        .child(icon_slot(said, 13.0, kit.c.icon_base, false, kit))
        .child(titled(said, kit.ty.ui, title_color, kit));
    if drawing.ranges_past_one {
        built = built.child(
            text(said.place.clone())
                .key(format!("{}-place", said.key))
                .font(kit.ty.small)
                .color(kit.c.text_faint),
        );
    }
    let slot = if said.shows_hover_settlement() {
        hover_settle_button(said, kit)
    } else {
        after.key(format!("{}-slot", said.key)).font(kit.ty.small)
    };
    built = built
        .children(badge(said, drawing, BadgeRoom::Least, kit))
        .child(slot);
    pressed(said, built, kit)
}

/// A settled row: one slim line, with no Rail, at every density. Among every machine's, a Remote's settled row carries its
/// Remote's name, while this machine's carries nothing.
pub(super) fn settled(drawing: &Drawing<'_>, row_: &ListedSession, kit: &Kit) -> El {
    let said = Said::of(drawing, row_, false);
    let mut built = row()
        .w_full()
        .h(SLIM)
        .pl(13.0)
        .pr(8.0)
        .gap(6.0)
        .center_y()
        .radius(kit.radius.md)
        .child(icon_slot(&said, 13.0, kit.c.icon_faint, false, kit))
        .child(titled(&said, kit.ty.ui, kit.c.text_muted, kit));
    if drawing.every_machine
        && let Some(remote) = said.reference.origin.remote_name()
    {
        built = built.child(
            text(remote.to_owned())
                .key(format!("{}-remote", said.key))
                .font(kit.ty.small)
                .color(kit.c.text_faint),
        );
    }
    built = built
        .children(badge(&said, drawing, BadgeRoom::Number, kit))
        .child(slotted(&said, kit));
    pressed(&said, built, kit)
}

/// A slim subdued `[unreachable]` row at the foot of the active list for a Remote that stopped answering.
///
/// Pressing the row (or its action) retries immediately (reading `"Trying…"` while in flight). Where a Relay needs a
/// login, the row gains a second line, `"login needed"`, and its press, its action, and its context menu offer
/// `"Log in to reconnect"`.
pub(super) fn unreachable(window: &Window, origin: &Origin, kit: &Kit) -> El {
    let remote = origin
        .remote_name()
        .expect("an Unreachable entry is always a Remote");
    let key = unreachable_key(remote);
    let action = window.interruption_action(origin);
    let retrying = window.model.is_origin_retrying(origin);
    let menu_origin = origin.clone();

    let name_line = row()
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .center_y()
        .child(
            row().shrink().min_w(0.0).child(
                text(remote.to_owned())
                    .key(format!("{key}-name"))
                    .font(kit.ty.ui)
                    .color(kit.c.text_muted)
                    .truncate(),
            ),
        )
        .child(
            text(UNREACHABLE_MARKER)
                .key(format!("{key}-marker"))
                .font(kit.ty.small)
                .color(kit.c.text_faint),
        );

    if action != shaman_client_model::relays::RecoveryAction::Retry {
        let label = action.label();
        let why = match &action {
            shaman_client_model::relays::RecoveryAction::PairAgain => "Pairing ended",
            shaman_client_model::relays::RecoveryAction::Details { summary, .. } => *summary,
            shaman_client_model::relays::RecoveryAction::Relay {
                remedy: shaman_client_model::relays::RelayRemedy::Review,
                ..
            } => "Review relay access",
            _ => LOGIN_NEEDED,
        };
        let login_btn_relay = origin.clone();
        let login_row_relay = origin.clone();
        let login_btn = kit
            .interactive(
                row()
                    .key(unreachable_login_key(remote))
                    .px(6.0)
                    .py(2.0)
                    .radius(kit.radius.sm)
                    .center_y()
                    .child(
                        text(label)
                            .key(format!("unreachable-{remote}-login-label"))
                            .font(kit.ty.small_medium)
                            .color(kit.c.text_muted),
                    ),
            )
            .role("button")
            .label(format!("{label} for {remote}"))
            .preserve_focus_on_press(true)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.recover_origin(tx, &login_btn_relay);
            });
        let content = col().grow(1.0).min_w(0.0).gap(2.0).child(name_line).child(
            text(why)
                .key(unreachable_login_needed_key(remote))
                .font(kit.ty.small)
                .color(theme::role(
                    kit,
                    shaman_client_model::status::StatusRole::Warning,
                )),
        );
        let built = row()
            .w_full()
            .min_h(SLIM)
            .pl(13.0)
            .pr(6.0)
            .py(4.0)
            .gap(6.0)
            .center_y()
            .radius(kit.radius.md)
            .child(icons::glyph(
                remote_icon(window, remote),
                13.0,
                kit.c.icon_faint,
            ))
            .child(content)
            .child(login_btn);
        return kit
            .interactive(built)
            .key(key)
            .role("button")
            .label(format!("{remote}, unreachable, {why}"))
            .preserve_focus_on_press(true)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.recover_origin(tx, &login_row_relay);
            })
            .on_secondary_press(
                move |window: &mut Window, press: PointerPress, _: &mut Tx| {
                    window.open_unreachable_row_menu(menu_origin.clone(), press);
                },
            );
    }

    let wsl_reason = window
        .model
        .connection()
        .unreachable_reason(origin)
        .filter(|reason| {
            matches!(
                reason,
                UnreachableReason::WslDistroMissing { .. }
                    | UnreachableReason::WslServerStopped { .. }
                    | UnreachableReason::WslDistroStopped { .. }
                    | UnreachableReason::WslUnavailable { .. }
            )
        })
        .map(shaman_client_model::connection::unreachable_reason_brief);

    let retry_origin = origin.clone();
    let row_retry_origin = origin.clone();
    let retry_text = if retrying { TRYING } else { TRY_AGAIN };
    let retry_el = row()
        .key(unreachable_retry_key(remote))
        .px(6.0)
        .py(2.0)
        .radius(kit.radius.sm)
        .center_y()
        .child(
            text(retry_text)
                .font(kit.ty.small_medium)
                .color(kit.c.text_muted),
        );
    let retry = if retrying {
        retry_el
            .role("button")
            .label(format!("{TRYING} to reach {remote}"))
            .disabled(true)
    } else {
        kit.interactive(retry_el)
            .role("button")
            .label(format!("{TRY_AGAIN} to reach {remote}"))
            .preserve_focus_on_press(true)
            .on_press(move |window: &mut Window| {
                window.retry_unreachable_origin(retry_origin.clone());
            })
    };
    let (built, label) = if let Some(reason_text) = wsl_reason {
        let content = col().grow(1.0).min_w(0.0).gap(2.0).child(name_line).child(
            text(reason_text.clone())
                .key(unreachable_reason_key(remote))
                .font(kit.ty.small)
                .color(theme::role(
                    kit,
                    shaman_client_model::status::StatusRole::Warning,
                ))
                .truncate(),
        );
        let built = row()
            .w_full()
            .min_h(SLIM)
            .pl(13.0)
            .pr(6.0)
            .py(4.0)
            .gap(6.0)
            .center_y()
            .radius(kit.radius.md)
            .child(icons::glyph(
                remote_icon(window, remote),
                13.0,
                kit.c.icon_faint,
            ))
            .child(content)
            .child(retry);
        (built, format!("{remote}, unreachable, {reason_text}"))
    } else {
        let built = row()
            .w_full()
            .h(SLIM)
            .pl(13.0)
            .pr(6.0)
            .gap(6.0)
            .center_y()
            .radius(kit.radius.md)
            .child(icons::glyph(
                remote_icon(window, remote),
                13.0,
                kit.c.icon_faint,
            ))
            .child(row().grow(1.0).min_w(0.0).child(name_line))
            .child(retry);
        (built, format!("{remote}, unreachable"))
    };
    let mut row_interactive = kit
        .interactive(built)
        .key(key)
        .role("button")
        .label(label)
        .preserve_focus_on_press(true)
        .on_secondary_press(
            move |window: &mut Window, press: PointerPress, _: &mut Tx| {
                window.open_unreachable_row_menu(menu_origin.clone(), press);
            },
        );
    if !retrying {
        row_interactive = row_interactive.on_press(move |window: &mut Window| {
            window.retry_unreachable_origin(row_retry_origin.clone());
        });
    }
    row_interactive
}

/// The slim subdued row that stands in place of the Sessions of a Remote that does not let this side read them: its
/// name and which way they are kept, `[access paused]` or `[sessions not allowed]`, and nothing to press, since only its
/// owner can allow them again. Resting on it says so.
pub(super) fn withheld(window: &Window, origin: &Origin, kit: &Kit) -> El {
    let remote = origin.remote_name().unwrap_or_default();
    let access = window.model.access_on(origin);
    let marker = access.barred().map(Barred::marker).unwrap_or_default();
    let key = withheld_key(remote);
    let why = access.why_unreadable().unwrap_or_default();
    row()
        .w_full()
        .h(SLIM)
        .pl(13.0)
        .pr(8.0)
        .gap(6.0)
        .center_y()
        .role("listitem")
        .label(format!("{remote} {marker}"))
        .description(why.clone())
        .help(why)
        .child(icons::glyph(
            remote_icon(window, remote),
            13.0,
            kit.c.icon_faint,
        ))
        .child(
            row().shrink().min_w(0.0).child(
                text(remote.to_owned())
                    .key(format!("{key}-name"))
                    .font(kit.ty.ui)
                    .color(kit.c.text_muted)
                    .truncate(),
            ),
        )
        .child(
            text(marker)
                .key(format!("{key}-marker"))
                .font(kit.ty.small)
                .color(kit.c.text_faint),
        )
        .key(key)
}

/// `built` made a row: keyed by its Session, filled where its Session is open, dimmed where it cannot be read or its
/// Remote is Unreachable, named for a screen reader with its Standing, opening its Session on a press and its menu on
/// a secondary press. A row the Client could not read opens nothing.
fn pressed(said: &Said, built: El, kit: &Kit) -> El {
    let mut built = built.key(said.key.clone()).label(said.spoken());
    if let Some(badge) = said.badge_spoken() {
        built = built.description(badge);
    }
    if said.open {
        built = built.fill(kit.c.layer_03);
    }
    if said.keyboard_highlighted {
        built = built.border(1.0, kit.c.border_focus);
    }
    let hover_ref = said.reference.clone();
    let track_hover = move |window: &mut Window, over: bool, _: &mut Tx| {
        let resting = &mut window.sidebar.resting_on;
        if over {
            *resting = Some(hover_ref.clone());
        } else if resting.as_ref() == Some(&hover_ref) {
            *resting = None;
        }
    };
    if said.unreadable {
        let menu = said.reference.clone();
        return built
            .role("listitem")
            .opacity(0.6)
            .on_hover_change(track_hover)
            .on_secondary_press(
                move |window: &mut Window, press: PointerPress, _: &mut Tx| {
                    window.open_row_menu(menu.clone(), press);
                },
            );
    }
    let opens = said.reference.clone();
    let menu = said.reference.clone();
    let interactive = kit
        .interactive(built)
        .role("button")
        .focus_selected(said.keyboard_highlighted)
        .on_hover_change(track_hover)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.panes.sidebar.end_peek();
            window.sidebar.search.focused = false;
            window.open_session(opens.clone());
            window.focus_main_foot(tx);
        })
        // Opening it leaves the keys in the composer.
        .preserve_focus_on_press(true)
        .on_secondary_press(
            move |window: &mut Window, press: PointerPress, _: &mut Tx| {
                window.open_row_menu(menu.clone(), press);
            },
        );
    if said.unreachable {
        interactive.opacity(0.6)
    } else {
        interactive
    }
}

fn shelf_button(drawing: &Drawing<'_>, item: SidebarItem, content: El, kit: &Kit) -> El {
    let focused = drawing.keyboard_highlight.as_ref() == Some(&item);
    let button = kit
        .interactive(content)
        .key(item.key())
        .role("button")
        .focus_selected(focused)
        .preserve_focus_on_press(true);
    if focused {
        button.border(1.0, kit.c.border_focus)
    } else {
        button
    }
}

pub(super) fn heading(drawing: &Drawing<'_>, total: usize, kit: &Kit) -> El {
    let expanded = drawing.window.sidebar.shelf.expanded();
    let chevron = if expanded {
        kit.glyph.chevron_down
    } else {
        kit.glyph.caret_right
    };
    let content = row()
        .w_full()
        .h(28.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(kit.radius.md)
        .child(rune::icon(chevron, 12.0).color(kit.c.icon_muted))
        .child(
            text(words::SETTLED)
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
        .child(el().grow(1.0))
        .child(
            text(total.to_string())
                .font(kit.ty.small)
                .color(kit.c.text_faint),
        );
    shelf_button(drawing, SidebarItem::Heading, content, kit)
        .label(words::settled_label(total))
        .expanded(expanded)
        .on_press(Window::toggle_settled)
}

/// The affordance closing a settled shelf with more under it, bringing up `count` more.
pub(super) fn show_more(drawing: &Drawing<'_>, count: usize, kit: &Kit) -> El {
    let said = words::show_more(count);
    let content = row()
        .w_full()
        .h(26.0)
        .pl(13.0)
        .center_y()
        .radius(kit.radius.md)
        .child(
            text(said.clone())
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        );
    shelf_button(drawing, SidebarItem::ShowMore, content, kit)
        .label(said)
        .on_press(Window::show_more_settled)
}

/// The card a one-line active row shows beside it while the pointer rests on it: the whole Title, the Standing's word,
/// the Workspace, the Checkout State and when the Session last moved. None at any other density, or where the row the
/// pointer rested on has left the list.
pub(super) fn card(drawing: &Drawing<'_>, body: &[Entry<'_>], kit: &Kit) -> Option<El> {
    if drawing.density != SidebarRowDensity::Compact {
        return None;
    }
    let resting = drawing.window.sidebar.resting_on.as_ref()?;
    let resting_row = body.iter().find_map(|entry| match entry {
        Entry::Active(row) if row.reference() == resting => Some(row),
        _ => None,
    })?;
    let said = Said::of(drawing, resting_row, true);
    let c = &kit.c;
    // The whole Title, wrapped to the card's width — or the initialising indicator while deriving.
    let mut title = if said.title_pending {
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(Loader::new().size(13.0).color(c.icon_muted).build(kit))
            .child(
                text(INITIALISING_TITLE)
                    .key("session-card-title")
                    .font(kit.ty.ui)
                    .color(c.text_muted)
                    .grow(1.0)
                    .min_w(0.0),
            )
    } else {
        row()
            .w_full()
            .gap(8.0)
            .children(said.icon.map(|icon| icons::glyph(icon, 15.0, c.icon_base)))
            .child(
                text(said.title.clone())
                    .key("session-card-title")
                    .font(kit.ty.ui_medium)
                    .color(c.text_base)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            )
    };
    if said.unreadable {
        title = title.child(
            text(words::UNREADABLE_MARKER)
                .font(kit.ty.ui_medium)
                .color(c.text_faint),
        );
    }
    let mut card = col()
        .key("session-card")
        .w(CARD_WIDTH)
        .padding(12.0)
        .gap(6.0)
        .radius(kit.radius.lg)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .shadow(8.0, 24.0, c.scrim)
        .anchored(key_of(&said.reference), Side::Right, Align::Start, 10.0)
        .child(title);
    if let Some(standing) = said.standing {
        card = card.child(
            text(words::standing_word(standing))
                .key("session-card-standing")
                .font(kit.ty.small_medium)
                .color(said.tone(kit).unwrap_or(c.text_muted)),
        );
    }
    card = card.child(
        text(said.place.clone())
            .key("session-card-place")
            .font(kit.ty.small)
            .color(c.text_muted),
    );
    if said.checkout.is_some() {
        card = card.child(checked_out(&said, kit).key("session-card-checkout"));
    }
    if let Some(pull_request) = resting_row.readable().and_then(RowPullRequest::listed) {
        card = card.child(pull_request_section(&pull_request, &drawing.inks, kit));
    }
    Some(
        card.child(
            text(said.moved.last_moved())
                .key("session-card-moved")
                .font(kit.ty.small)
                .color(c.text_faint),
        ),
    )
}

/// The card's part on the pull request its Session is told by: how it stands, its whole title, its checks, and how it
/// is watched.
fn pull_request_section(pull_request: &RowPullRequest, inks: &PullRequestInks, kit: &Kit) -> El {
    let c = &kit.c;
    let mut head = row()
        .w_full()
        .gap(7.0)
        .center_y()
        .child(pr::look_pill(pull_request.look, inks, kit))
        .child(
            text(format!("#{}", pull_request.number))
                .key("session-card-pull-request-number")
                .font(kit.ty.small_medium)
                .color(c.text_base)
                .grow(1.0),
        );
    if let Some(checks) = pull_request.checks {
        head = head
            .child(pr::checks_mark(checks, 6.0, kit).a11y_hidden())
            .child(
                text(checks.0)
                    .key("session-card-checks")
                    .font(kit.ty.small)
                    .color(c.text_base),
            );
    }
    let mut section = col()
        .key("session-card-pull-request")
        .w_full()
        .min_w(0.0)
        .mt(4.0)
        .pt(8.0)
        .gap(5.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
        .child(head);
    if !pull_request.title.is_empty() {
        section = section.child(
            text(pull_request.title.clone())
                .key("session-card-pull-request-title")
                .font(kit.ty.small)
                .color(c.text_base)
                .wrap()
                .min_w(0.0),
        );
    }
    section.child(
        text(pull_request.watch.clone())
            .key("session-card-watch")
            .font(kit.ty.small)
            .color(if pull_request.holding {
                c.info.fg
            } else {
                c.text_muted
            }),
    )
}
