//! How the window is laid out: three flat panes, the Sidebar the window's full height, the main view beside it and the
//! Aside on the far side, with the band above the main view and the Aside (`src/band.rs`). What the window opens with is
//! one value, [`Opening`], made by one function, [`opening`], from the Settings and the OS; and how the panes give way
//! to a window short of room, and come back as it returns, is [`Panes::settle`].
//!
//! The main view keeps a floor of [`MAIN_FLOOR`] points, and [`has_room`] is the one rule that floor is kept by. A
//! window with no room for all three closes the Aside first, then the Sidebar, which then peeks over the main view
//! from the window's leading edge or its toggle (Rune's `SidebarPeek`). A pane the window closed opens again when the
//! room returns; one the reader closed stays closed.
//!
//! Both widths are the window's own state, in [`Panes`], and a dragged width lasts while the app runs; nothing is
//! remembered between launches, so every launch opens at the same widths, as the Settings say.

use rune_kit::shell::PaneState;
use shaman_protocol::{AsideVisibility, EffectiveSettings, SidebarScope, SidebarVisibility};

use crate::platform::Platform;
use crate::theme::{self, Form};

/// A window's size, in points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Size {
    pub(crate) width: f32,
    pub(crate) height: f32,
}

impl Size {
    /// Its width and height, as Rune takes a size.
    pub(crate) const fn points(self) -> (f32, f32) {
        (self.width, self.height)
    }
}

/// The size the window opens at, the size the prototypes were drawn at.
pub(crate) const OPENING_SIZE: Size = Size {
    width: 1280.0,
    height: 800.0,
};

/// How wide a side pane opens, and how narrow and how wide a drag may make it, in points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PaneWidths {
    pub(crate) opens_at: f32,
    least: f32,
    most: f32,
}

impl PaneWidths {
    /// The pane as it opens, shown where `shown`.
    fn pane(self, shown: bool) -> PaneState {
        let pane = PaneState::new(self.opens_at).range(self.least, self.most);
        if shown { pane } else { pane.collapsed() }
    }
}

/// The Sidebar's widths.
pub(crate) const SIDEBAR: PaneWidths = PaneWidths {
    opens_at: 288.0,
    least: 220.0,
    most: 520.0,
};

/// The Aside's widths.
pub(crate) const ASIDE: PaneWidths = PaneWidths {
    opens_at: 300.0,
    least: 240.0,
    most: 560.0,
};

/// The least width the main view keeps, in points: a pane the window has no room for beside it closes.
pub(crate) const MAIN_FLOOR: f32 = 480.0;

/// The narrowest window that keeps the main view's floor beside panes `beside` points wide.
pub(crate) const fn least_width(beside: f32) -> f32 {
    MAIN_FLOOR + beside
}

/// Whether a window `width` points wide keeps the main view's floor beside panes `beside` points wide.
fn has_room(width: f32, beside: f32) -> bool {
    width >= least_width(beside)
}

/// What the window opens with: its frame, both panes' widths and which of them show, the scope the Sidebar opens on and
/// the form it paints in before a Server answers. Nothing else sets any of it at start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Opening {
    /// The window's size as it opens.
    pub(crate) size: Size,
    /// The platform whose window the view lays out.
    pub(crate) platform: Platform,
    /// Both panes, at the widths they open at, each shown or not.
    pub(crate) panes: Panes,
    /// What the Sidebar answers for as it opens.
    pub(crate) scope: SidebarScope,
    /// The form the Settings pin the window to, or none, where it paints in the OS's: with no Server's Settings in hand,
    /// always the OS's.
    pub(crate) pinned: Option<Form>,
}

/// The one function the window's opening state is made by: from the Server's Settings, where they have arrived, and
/// from the OS, the platform the window is laid out for. With no Server's Settings, both panes show at their widths, the
/// Sidebar answers for all workspaces and the window paints in the OS's form, which is what the Settings say by
/// default; the window draws none of the panes until its Server has answered and its Settings have arrived, when this
/// is asked again of them (`Window::take_opening`).
///
/// `sidebar.initialVisibility`, `aside.initialVisibility` and `sidebar.initialScope` are read as the TUI reads them,
/// each having its say once, as the window opens. `sidebar.initialWidth` and `aside.initialWidth` are the TUI's alone,
/// in columns, and the window reads neither: its panes open at their fixed widths.
pub(crate) fn opening(settings: Option<&EffectiveSettings>, platform: Platform) -> Opening {
    let defaults = EffectiveSettings::default();
    let read = settings.unwrap_or(&defaults);
    Opening {
        size: OPENING_SIZE,
        platform,
        panes: Panes::new(
            read.sidebar.initial_visibility == SidebarVisibility::Shown,
            read.aside.initial_visibility == AsideVisibility::Shown,
        ),
        scope: read.sidebar.initial_scope,
        pinned: theme::pinned(settings.map(|settings| settings.appearance.mode)),
    }
}

/// The two side panes, each with its width and whether it shows, and which of them the window closed for want of
/// room.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Panes {
    /// The Sidebar, the window's full height at its leading edge.
    pub(crate) sidebar: PaneState,
    /// The Aside, at the window's trailing edge, beneath the band.
    pub(crate) aside: PaneState,
    /// Whether the window closed the Sidebar for want of room, so opens it again as the room returns.
    sidebar_gave_way: bool,
    /// Whether the window closed the Aside for want of room.
    aside_gave_way: bool,
    /// How the Aside stood before a view was lent it.
    aside_lent: Option<LentAside>,
    /// The window's width as it was last laid out, in whole points, once it has been.
    width: Option<f32>,
    /// The window and the panes as they were last fitted to each other.
    fitted: Option<Fitted>,
}

/// The window's width and each pane's width and openness, as the panes were last fitted to the window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fitted {
    width: f32,
    sidebar: (f32, bool),
    aside: (f32, bool),
}

impl Fitted {
    fn of(panes: &Panes, width: f32) -> Fitted {
        let pane = |pane: &PaneState| (pane.width(), pane.is_open());
        Fitted {
            width,
            sidebar: pane(&panes.sidebar),
            aside: pane(&panes.aside),
        }
    }

    /// Whether `now` differs from this only by a pane the reader opened: the window, and both widths, as they were.
    fn only_opened(self, now: Fitted) -> bool {
        self.width == now.width
            && self.sidebar.0 == now.sidebar.0
            && self.aside.0 == now.aside.0
            && (!self.sidebar.1 || now.sidebar.1)
            && (!self.aside.1 || now.aside.1)
    }
}

/// How the Aside stood as a view was lent it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct LentAside {
    /// Whether it showed, or with one lent it only where there is room, would have with room for it.
    showed: bool,
    /// Whether it was lent as a reader opens it, room or none.
    whatever_the_room: bool,
}

impl Panes {
    /// Both panes at the widths they open at, the Sidebar shown where `sidebar` and the Aside where `aside`.
    fn new(sidebar: bool, aside: bool) -> Panes {
        Panes {
            sidebar: SIDEBAR.pane(sidebar),
            aside: ASIDE.pane(aside),
            sidebar_gave_way: false,
            aside_gave_way: false,
            aside_lent: None,
            width: None,
            fitted: None,
        }
    }

    /// Takes `opened` in place of these panes, as the window opens under its Server's Settings, given way to the
    /// window as it is laid out now.
    pub(crate) fn reopen(&mut self, opened: Panes) {
        let width = self.width;
        *self = opened;
        self.width = width;
        self.settle();
    }

    /// Fits the panes to a window `width` points wide, as it is laid out.
    pub(crate) fn fit(&mut self, width: f32) {
        self.width = Some(width.round());
        self.settle();
    }

    /// Fits the panes to the window again wherever the window or either pane has moved since they were last fitted:
    /// the Aside closes where the main view would be left less than its floor beside both, then the Sidebar where it
    /// would be left less beside the Sidebar alone, and each the window closed opens again once there is room for it.
    /// A pane the reader closed is left closed; a pane the reader opened, the window and both widths standing as they
    /// were, is left open, room or none, and is no longer one the window closed.
    pub(crate) fn settle(&mut self) {
        self.sidebar_gave_way &= !self.sidebar.is_open();
        self.aside_gave_way &= !self.aside.is_open();
        let Some(width) = self.width else {
            return;
        };
        let now = Fitted::of(self, width);
        let was = self.fitted.replace(now);
        if was.is_some_and(|was| was.only_opened(now)) {
            return;
        }
        let sidebar_wanted = self.sidebar.is_open() || self.sidebar_gave_way;
        let beside = if sidebar_wanted {
            self.sidebar.width()
        } else {
            0.0
        };
        // The Aside gives way first, so it is asked to fit beside a Sidebar that would show.
        let aside_fits = has_room(width, beside + self.aside.width());
        give_way(&mut self.aside, &mut self.aside_gave_way, aside_fits);
        let sidebar_fits = has_room(width, self.sidebar.width());
        give_way(&mut self.sidebar, &mut self.sidebar_gave_way, sidebar_fits);
        self.fitted = Some(Fitted::of(self, width));
    }

    /// Shows the Aside for a view that stands in the panes for a while, where the window has room for it, remembering
    /// how it stood before.
    pub(crate) fn lend_aside(&mut self) {
        self.aside_lent.get_or_insert(LentAside {
            showed: self.aside.is_open() || self.aside_gave_way,
            whatever_the_room: false,
        });
        self.want_aside(true);
    }

    /// Shows the Aside for such a view as a reader opening it would: whatever room the window has.
    pub(crate) fn lend_aside_whatever_the_room(&mut self) {
        self.aside_lent.get_or_insert(LentAside {
            showed: self.aside.is_open(),
            whatever_the_room: true,
        });
        self.aside.set_open(true);
        self.settle();
    }

    /// Puts the Aside back as it was before it was [lent](Panes::lend_aside), where it was.
    pub(crate) fn return_aside(&mut self) {
        match self.aside_lent.take() {
            Some(LentAside {
                showed,
                whatever_the_room: true,
            }) => {
                self.aside.set_open(showed);
                self.settle();
            }
            Some(LentAside { showed, .. }) => self.want_aside(showed),
            None => {}
        }
    }

    /// Has the Aside show where `wanted` and the window has room for it, as the window itself asks: one it has no room
    /// for gives way as any other, where one the reader opens stands whatever the room. The Sidebar stands as it did.
    fn want_aside(&mut self, wanted: bool) {
        let beside = if self.sidebar.is_open() {
            self.sidebar.width()
        } else {
            0.0
        };
        let fits = self
            .width
            .is_none_or(|width| has_room(width, beside + self.aside.width()));
        self.aside.set_open(wanted && fits);
        self.aside_gave_way = wanted && !fits;
        self.fitted = self.width.map(|width| Fitted::of(self, width));
    }

    /// Shows the Sidebar where it is hidden and hides it where it shows, as the reader asks with its toggle or chord:
    /// a pane the reader has turned is theirs, whatever the window did with it before.
    pub(crate) fn toggle_sidebar(&mut self) {
        self.sidebar.toggle();
        self.sidebar_gave_way = false;
    }

    /// Whether the Sidebar fits beside the main view's floor at the window's last laid-out width.
    pub(crate) fn sidebar_fits(&self) -> bool {
        self.width
            .is_none_or(|width| has_room(width, self.sidebar.width()))
    }

    /// Opens the Sidebar docked where the window has room for it beside the main view's floor, or opens its peek over
    /// the main view where the window is too narrow ("Switch session", ⌘L / Ctrl+L).
    pub(crate) fn open_or_peek_sidebar(&mut self) {
        if self.sidebar.is_open() || self.sidebar.is_peeking() {
            return;
        }
        if self.sidebar_fits() {
            self.sidebar.set_open(true);
            self.sidebar_gave_way = false;
        } else {
            self.sidebar.peek();
        }
    }

    /// Shows the Aside where it is hidden and hides it where it shows, as the reader asks with its toggle: a pane the
    /// reader has turned is theirs, whatever the window did with it before.
    pub(crate) fn toggle_aside(&mut self) {
        self.aside.toggle();
        self.aside_gave_way = false;
    }

    /// Whether the window closed the Sidebar for want of room.
    #[cfg(test)]
    pub(crate) fn sidebar_gave_way(&self) -> bool {
        self.sidebar_gave_way
    }

    /// Whether the window closed the Aside for want of room.
    #[cfg(test)]
    pub(crate) fn aside_gave_way(&self) -> bool {
        self.aside_gave_way
    }
}

/// Closes `pane` where it does not `fit`, noting that the window closed it, and opens it again where it fits and the
/// window had closed it.
fn give_way(pane: &mut PaneState, gave_way: &mut bool, fits: bool) {
    if !fits {
        if pane.is_open() {
            // A peek floats over the main view and takes no room of it, so it is left to the reader's pointer.
            pane.set_open(false);
            *gave_way = true;
        }
    } else if *gave_way {
        pane.set_open(true);
        *gave_way = false;
    }
}

#[cfg(test)]
mod tests {
    use shaman_protocol::AppearanceMode;

    use super::*;

    fn under(edit: impl FnOnce(&mut EffectiveSettings)) -> Opening {
        let mut settings = EffectiveSettings::default();
        edit(&mut settings);
        opening(Some(&settings), Platform::current())
    }

    /// Which panes show: the Sidebar and the Aside.
    fn open(panes: &Panes) -> (bool, bool) {
        (panes.sidebar.is_open(), panes.aside.is_open())
    }

    /// The narrowest window all three panes fit in at the widths they open at, and the narrowest the Sidebar fits in.
    const ALL_THREE: f32 = least_width(SIDEBAR.opens_at + ASIDE.opens_at);
    const SIDEBAR_ALONE: f32 = least_width(SIDEBAR.opens_at);

    #[test]
    fn the_panes_open_at_the_specs_widths_and_give_way_where_it_says() {
        assert_eq!(OPENING_SIZE.points(), (1280.0, 800.0));
        assert_eq!((SIDEBAR.opens_at, ASIDE.opens_at), (288.0, 300.0));
        // "The Aside goes below about 1070 points and the Sidebar below about 770."
        assert_eq!((ALL_THREE, SIDEBAR_ALONE), (1068.0, 768.0));
    }

    #[test]
    fn with_no_servers_settings_the_window_opens_as_the_settings_say_by_default() {
        for platform in Platform::ALL {
            let opened = opening(None, platform);
            assert_eq!(opened.size, OPENING_SIZE);
            assert_eq!(opened.platform, platform);
            assert_eq!(open(&opened.panes), (true, true), "both panes show");
            assert_eq!(opened.panes.sidebar.width(), SIDEBAR.opens_at);
            assert_eq!(opened.panes.aside.width(), ASIDE.opens_at);
            assert_eq!(opened.scope, SidebarScope::AllWorkspaces);
            assert_eq!(opened.pinned, None, "it paints in the OS's form");
            assert_eq!(
                opened,
                opening(Some(&EffectiveSettings::default()), platform),
                "the Settings' defaults open it the same"
            );
        }
    }

    #[test]
    fn each_setting_of_visibility_shows_or_hides_its_pane_and_no_other() {
        for (sidebar, aside) in [
            (SidebarVisibility::Shown, AsideVisibility::Shown),
            (SidebarVisibility::Shown, AsideVisibility::Hidden),
            (SidebarVisibility::Hidden, AsideVisibility::Shown),
            (SidebarVisibility::Hidden, AsideVisibility::Hidden),
        ] {
            let opened = under(|settings| {
                settings.sidebar.initial_visibility = sidebar;
                settings.aside.initial_visibility = aside;
            });
            assert_eq!(
                open(&opened.panes),
                (
                    sidebar == SidebarVisibility::Shown,
                    aside == AsideVisibility::Shown
                ),
                "{sidebar:?} and {aside:?}"
            );
            // A hidden pane keeps the width it opens at, for when it is shown.
            assert_eq!(opened.panes.sidebar.width(), SIDEBAR.opens_at);
            assert_eq!(opened.panes.aside.width(), ASIDE.opens_at);
        }
    }

    #[test]
    fn each_setting_of_scope_is_the_scope_the_sidebar_opens_on() {
        for scope in [
            SidebarScope::AllWorkspaces,
            SidebarScope::ThisMachine,
            SidebarScope::CurrentWorkspace,
        ] {
            let opened = under(|settings| settings.sidebar.initial_scope = scope);
            assert_eq!(opened.scope, scope);
            assert_eq!(open(&opened.panes), (true, true));
        }
    }

    #[test]
    fn the_widths_the_tui_reads_in_columns_move_nothing_here() {
        let opened = under(|settings| {
            settings.sidebar.initial_width = 80;
            settings.aside.initial_width = 24;
        });
        assert_eq!(opened.panes.sidebar.width(), SIDEBAR.opens_at);
        assert_eq!(opened.panes.aside.width(), ASIDE.opens_at);
    }

    #[test]
    fn a_pinned_form_is_the_form_it_opens_in_once_settings_have_arrived() {
        for (mode, pinned) in [
            (AppearanceMode::System, None),
            (AppearanceMode::Light, Some(Form::Light)),
            (AppearanceMode::Dark, Some(Form::Dark)),
        ] {
            let opened = under(|settings| settings.appearance.mode = mode);
            assert_eq!(opened.pinned, pinned, "{mode:?}");
        }
    }

    fn panes() -> Panes {
        opening(None, Platform::current()).panes
    }

    #[test]
    fn a_window_short_of_room_closes_the_aside_first_then_the_sidebar() {
        let mut panes = panes();
        panes.fit(OPENING_SIZE.width);
        assert_eq!(open(&panes), (true, true));
        panes.fit(ALL_THREE);
        assert_eq!(
            open(&panes),
            (true, true),
            "room for all three to the point"
        );
        panes.fit(ALL_THREE - 1.0);
        assert_eq!(open(&panes), (true, false), "the Aside gives way first");
        panes.fit(SIDEBAR_ALONE);
        assert_eq!(open(&panes), (true, false));
        panes.fit(SIDEBAR_ALONE - 1.0);
        assert_eq!(open(&panes), (false, false), "then the Sidebar");
        assert!(panes.sidebar_gave_way() && panes.aside_gave_way());
    }

    #[test]
    fn a_pane_the_window_closed_opens_again_as_the_room_returns() {
        let mut panes = panes();
        panes.fit(SIDEBAR_ALONE - 1.0);
        assert_eq!(open(&panes), (false, false));
        panes.fit(SIDEBAR_ALONE);
        assert_eq!(open(&panes), (true, false), "the Sidebar comes back first");
        panes.fit(ALL_THREE);
        assert_eq!(open(&panes), (true, true), "then the Aside");
        assert!(!panes.sidebar_gave_way() && !panes.aside_gave_way());
    }

    #[test]
    fn a_pane_the_reader_closed_stays_closed() {
        let mut panes = panes();
        panes.fit(OPENING_SIZE.width);
        panes.toggle_aside();
        panes.sidebar.toggle();
        panes.settle();
        panes.fit(SIDEBAR_ALONE - 1.0);
        panes.fit(ALL_THREE + 100.0);
        assert_eq!(open(&panes), (false, false));
    }

    #[test]
    fn a_pane_the_reader_opens_in_a_window_short_of_room_stays_open_until_something_moves() {
        let mut panes = panes();
        panes.fit(SIDEBAR_ALONE - 1.0);
        panes.toggle_aside();
        panes.settle();
        assert_eq!(open(&panes), (false, true), "the reader's to open");
        assert!(!panes.aside_gave_way());
        // The reader docks the Sidebar too, and both are left open.
        panes.sidebar.toggle();
        panes.settle();
        assert_eq!(open(&panes), (true, true), "a pane opened is left open");
        panes.fit(SIDEBAR_ALONE - 2.0);
        assert_eq!(open(&panes), (false, false), "until the window moves");
    }

    #[test]
    fn a_pane_the_reader_opened_and_closed_again_after_the_window_closed_it_stays_closed() {
        let mut panes = panes();
        panes.fit(SIDEBAR_ALONE - 1.0);
        // The reader docks the Sidebar in the narrow window, then closes it.
        panes.sidebar.toggle();
        panes.settle();
        panes.sidebar.toggle();
        panes.settle();
        // And opens the Aside, then closes it.
        panes.toggle_aside();
        panes.settle();
        panes.toggle_aside();
        panes.settle();
        panes.fit(ALL_THREE + 100.0);
        assert_eq!(open(&panes), (false, false));
    }

    #[test]
    fn with_the_sidebar_closed_by_the_reader_the_aside_needs_room_for_itself_alone() {
        let aside_alone = least_width(ASIDE.opens_at);
        let mut panes = panes();
        panes.fit(OPENING_SIZE.width);
        panes.sidebar.toggle();
        panes.fit(aside_alone);
        assert_eq!(open(&panes), (false, true));
        panes.fit(aside_alone - 1.0);
        assert_eq!(open(&panes), (false, false));
    }

    #[test]
    fn closing_the_sidebar_makes_room_for_an_aside_the_window_closed() {
        let mut panes = panes();
        panes.fit(ALL_THREE - 1.0);
        assert_eq!(open(&panes), (true, false));
        panes.sidebar.toggle();
        panes.settle();
        assert_eq!(open(&panes), (false, true), "with no resize");
    }

    #[test]
    fn a_dragged_width_is_what_the_room_is_measured_by_as_it_is_dragged() {
        let mut panes = panes();
        panes.fit(OPENING_SIZE.width);
        panes.sidebar.set_width(SIDEBAR.most);
        panes.settle();
        assert_eq!(
            open(&panes),
            (true, false),
            "the widest Sidebar leaves no room for the Aside at the opening width"
        );
        assert_eq!(panes.sidebar.width(), SIDEBAR.most, "and the width lasts");
        panes.sidebar.set_width(SIDEBAR.opens_at);
        panes.settle();
        assert_eq!(
            open(&panes),
            (true, true),
            "dragged back, the Aside returns"
        );
        panes.aside.set_width(ASIDE.most);
        panes.settle();
        assert_eq!(open(&panes), (true, false), "nor does the widest Aside fit");
    }

    #[test]
    fn panes_reopened_under_the_settings_give_way_to_the_window_as_it_stands() {
        let mut panes = panes();
        // Too narrow for the Sidebar, and for the Aside beside the main view on its own.
        panes.fit(SIDEBAR_ALONE.min(least_width(ASIDE.opens_at)) - 1.0);
        assert_eq!(open(&panes), (false, false));
        let hidden = under(|settings| {
            settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
        });
        panes.reopen(hidden.panes);
        assert_eq!(
            open(&panes),
            (false, false),
            "the Settings hide the Sidebar, and the window has no room for the Aside beside the main view"
        );
        assert!(
            !panes.sidebar_gave_way(),
            "the Settings closed it, not the window"
        );
        panes.fit(ALL_THREE);
        assert_eq!(
            open(&panes),
            (false, true),
            "the Aside the window closed comes back; the Sidebar the Settings hid does not"
        );
    }
}
