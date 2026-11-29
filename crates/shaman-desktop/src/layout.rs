//! How the window is laid out: three flat panes, the Sidebar the window's full height, the main view beside it and the
//! Aside on the far side, with the band above the main view and the Aside (`src/band.rs`). What the window opens with is
//! one value, [`Opening`], made by one function, [`opening`], from the Settings and the OS; and how the panes give way
//! to a window short of room, and come back as it returns, is [`Panes::fit`].
//!
//! The main view keeps a floor of [`MAIN_FLOOR`] points. A window with no room for all three closes the Aside first,
//! then the Sidebar, which then peeks over the main view from the window's leading edge or its toggle (Rune's
//! `SidebarPeek`). A pane the window closed opens again when the room returns; one the reader closed stays closed. At the
//! widths the panes open at, the Aside goes below 1068 points and the Sidebar below 768.
//!
//! Both widths are the window's own state, in [`Panes`], and a dragged width lasts while the app runs; nothing is
//! remembered between launches, so every launch opens at the same widths, as the Settings say.

use rune_kit::shell::PaneState;
use shaman_protocol::{AsideVisibility, EffectiveSettings, SidebarScope, SidebarVisibility};

use crate::platform::Platform;
use crate::theme::{self, Form};

/// The size the window opens at, in points, the size the prototypes were drawn at.
pub(crate) const OPENING_SIZE: (f32, f32) = (1280.0, 800.0);

/// The Sidebar's width as it opens, in points.
pub(crate) const SIDEBAR_WIDTH: f32 = 288.0;

/// The Aside's width as it opens, in points.
pub(crate) const ASIDE_WIDTH: f32 = 300.0;

/// How narrow and how wide a drag may make the Sidebar, in points.
const SIDEBAR_RANGE: (f32, f32) = (220.0, 520.0);

/// How narrow and how wide a drag may make the Aside, in points.
const ASIDE_RANGE: (f32, f32) = (240.0, 560.0);

/// The least width the main view keeps, in points: a pane the window has no room for beside it closes.
pub(crate) const MAIN_FLOOR: f32 = 480.0;

/// What the window opens with: its frame, both panes' widths and which of them show, the scope the Sidebar opens on and
/// the form it paints in before a Server answers. Nothing else sets any of it at start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Opening {
    /// The window's size as it opens, in points.
    pub(crate) size: (f32, f32),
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
    /// The window's width as it was last laid out, in points, once it has been.
    width: Option<f32>,
}

impl Panes {
    /// Both panes at the widths they open at, the Sidebar shown where `sidebar` and the Aside where `aside`.
    fn new(sidebar: bool, aside: bool) -> Panes {
        let pane = |width, (min, max), shown| {
            let pane = PaneState::new(width).range(min, max);
            if shown { pane } else { pane.collapsed() }
        };
        Panes {
            sidebar: pane(SIDEBAR_WIDTH, SIDEBAR_RANGE, sidebar),
            aside: pane(ASIDE_WIDTH, ASIDE_RANGE, aside),
            sidebar_gave_way: false,
            aside_gave_way: false,
            width: None,
        }
    }

    /// Takes `opened` in place of these panes, as the window opens under its Server's Settings, given way to the
    /// window as it is laid out now.
    pub(crate) fn reopen(&mut self, opened: Panes) {
        let width = self.width;
        *self = opened;
        if let Some(width) = width {
            self.fit(width);
        }
    }

    /// Lays the panes out for a window `width` points wide: the Aside closes where the main view would be left less
    /// than its floor beside both, then the Sidebar where it would be left less beside the Sidebar alone; each the
    /// window closed opens again once there is room for it. A pane the reader closed is left closed, and one the reader
    /// opened in a window short of room is left open.
    pub(crate) fn fit(&mut self, width: f32) {
        self.observe();
        let moved = self.width.is_none_or(|was| (was - width).abs() > 0.5);
        self.width = Some(width);
        if !moved {
            return;
        }
        let sidebar_wanted = self.sidebar.is_open() || self.sidebar_gave_way;
        let beside = if sidebar_wanted {
            self.sidebar.width()
        } else {
            0.0
        };
        // The Aside gives way first, so it is asked to fit beside a Sidebar that would show.
        let aside_fits = width >= MAIN_FLOOR + beside + self.aside.width();
        give_way(&mut self.aside, &mut self.aside_gave_way, aside_fits);
        let sidebar_fits = width >= MAIN_FLOOR + self.sidebar.width();
        give_way(&mut self.sidebar, &mut self.sidebar_gave_way, sidebar_fits);
    }

    /// Takes note of what the reader has done since: a pane open is no longer one the window closed, so a reader who
    /// opened a pane the window had closed, then closed it, keeps it closed as the room returns.
    pub(crate) fn observe(&mut self) {
        self.sidebar_gave_way &= !self.sidebar.is_open();
        self.aside_gave_way &= !self.aside.is_open();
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

    fn shown(opening: &Opening) -> (bool, bool) {
        (
            opening.panes.sidebar.is_open(),
            opening.panes.aside.is_open(),
        )
    }

    #[test]
    fn with_no_servers_settings_the_window_opens_as_the_settings_say_by_default() {
        for platform in Platform::ALL {
            let opened = opening(None, platform);
            assert_eq!(opened.size, (1280.0, 800.0));
            assert_eq!(opened.platform, platform);
            assert_eq!(shown(&opened), (true, true), "both panes show");
            assert_eq!(opened.panes.sidebar.width(), 288.0);
            assert_eq!(opened.panes.aside.width(), 300.0);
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
                shown(&opened),
                (
                    sidebar == SidebarVisibility::Shown,
                    aside == AsideVisibility::Shown
                ),
                "{sidebar:?} and {aside:?}"
            );
            // A hidden pane keeps the width it opens at, for when it is shown.
            assert_eq!(opened.panes.sidebar.width(), 288.0);
            assert_eq!(opened.panes.aside.width(), 300.0);
        }
    }

    #[test]
    fn each_setting_of_scope_is_the_scope_the_sidebar_opens_on() {
        for scope in [
            SidebarScope::AllWorkspaces,
            SidebarScope::CurrentWorkspace,
            SidebarScope::Everywhere,
        ] {
            let opened = under(|settings| settings.sidebar.initial_scope = scope);
            assert_eq!(opened.scope, scope);
            assert_eq!(shown(&opened), (true, true));
        }
    }

    #[test]
    fn the_widths_the_tui_reads_in_columns_move_nothing_here() {
        let opened = under(|settings| {
            settings.sidebar.initial_width = 80;
            settings.aside.initial_width = 24;
        });
        assert_eq!(opened.panes.sidebar.width(), 288.0);
        assert_eq!(opened.panes.aside.width(), 300.0);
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

    fn open(panes: &Panes) -> (bool, bool) {
        (panes.sidebar.is_open(), panes.aside.is_open())
    }

    #[test]
    fn a_window_short_of_room_closes_the_aside_first_then_the_sidebar() {
        let mut panes = panes();
        panes.fit(1280.0);
        assert_eq!(open(&panes), (true, true));
        panes.fit(1068.0);
        assert_eq!(
            open(&panes),
            (true, true),
            "room for all three to the point"
        );
        panes.fit(1067.0);
        assert_eq!(open(&panes), (true, false), "the Aside gives way first");
        panes.fit(768.0);
        assert_eq!(open(&panes), (true, false));
        panes.fit(767.0);
        assert_eq!(open(&panes), (false, false), "then the Sidebar");
        assert!(panes.sidebar_gave_way() && panes.aside_gave_way());
    }

    #[test]
    fn a_pane_the_window_closed_opens_again_as_the_room_returns() {
        let mut panes = panes();
        panes.fit(700.0);
        assert_eq!(open(&panes), (false, false));
        panes.fit(800.0);
        assert_eq!(open(&panes), (true, false), "the Sidebar comes back first");
        panes.fit(1100.0);
        assert_eq!(open(&panes), (true, true), "then the Aside");
        assert!(!panes.sidebar_gave_way() && !panes.aside_gave_way());
    }

    #[test]
    fn a_pane_the_reader_closed_stays_closed() {
        let mut panes = panes();
        panes.fit(1280.0);
        panes.toggle_aside();
        panes.sidebar.toggle();
        panes.fit(700.0);
        panes.fit(1400.0);
        assert_eq!(open(&panes), (false, false));
    }

    #[test]
    fn a_pane_the_reader_opened_and_closed_again_after_the_window_closed_it_stays_closed() {
        let mut panes = panes();
        panes.fit(700.0);
        // The reader docks the Sidebar in the narrow window, then closes it.
        panes.sidebar.toggle();
        panes.observe();
        panes.sidebar.toggle();
        panes.observe();
        // And opens the Aside, then closes it.
        panes.toggle_aside();
        panes.toggle_aside();
        panes.fit(1400.0);
        assert_eq!(open(&panes), (false, false));
    }

    #[test]
    fn with_the_sidebar_closed_by_the_reader_the_aside_needs_room_for_itself_alone() {
        let mut panes = panes();
        panes.fit(1280.0);
        panes.sidebar.toggle();
        panes.fit(800.0);
        assert_eq!(open(&panes), (false, true), "480 and 300 fit in 800");
        panes.fit(779.0);
        assert_eq!(open(&panes), (false, false));
    }

    #[test]
    fn a_dragged_width_is_what_the_room_is_measured_by() {
        let mut panes = panes();
        panes.fit(1280.0);
        panes.sidebar.set_width(400.0);
        panes.fit(1179.0);
        assert_eq!(open(&panes), (true, false), "400, 480 and 300 need 1180");
        assert_eq!(panes.sidebar.width(), 400.0, "and the width lasts");
    }

    #[test]
    fn panes_reopened_under_the_settings_give_way_to_the_window_as_it_stands() {
        let mut panes = panes();
        panes.fit(760.0);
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
        panes.fit(1100.0);
        assert_eq!(
            open(&panes),
            (false, true),
            "the Aside the window closed comes back; the Sidebar the Settings hid does not"
        );
    }
}
