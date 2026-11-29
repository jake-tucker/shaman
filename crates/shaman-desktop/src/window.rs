//! The window: what it holds, how it is drawn, and the Rune app that opens it.
//!
//! Nothing a window shows is held in a static or in the process: it is all in [`Window`], Rune's state for the window,
//! the model it draws from among it.

use std::hash::{Hash, Hasher};

use rune::{App, AppSpec, Cx, El, TextEdit, Titlebar, Tx, col, row, text};
use rune_kit::shell::{SidebarPeek, SplitView, TOOLBAR_HEIGHT};

use shaman_client_model::{client::ClientModel, draft::DraftKey, sidebar::SidebarListingScope};
use shaman_managed_client::channel::Channel;
use shaman_protocol::Workspace;

use crate::layout::{self, Panes};
use crate::os::{Paths, Services};
use crate::platform::{Controls, Platform};
use crate::run::Replier;
use crate::start::StartRequests;
use crate::theme::{self, Theme};
use crate::whole_window::{self, ServerStanding, Timings};
use crate::{aside, band, icons, sessions, transcript};

/// The band's height, in points: the height of Rune's split view's bands, above the Sidebar and above the main view
/// and the Aside, which a whole-window state's band keeps too. On macOS the traffic lights are centred in it.
pub(crate) const BAND: f32 = TOOLBAR_HEIGHT;

/// How far the band's content stands from the controls' room, or from the window's edge where there are none.
const BAND_INSET: f32 = 12.0;

/// The width of the focus ring an element with none of its own draws, in points: Rune's own default ring's (AppKit's),
/// so taking the kit's in its place changes only its colour.
const FOCUS_RING_WIDTH: f32 = 3.0;

/// How far outside an element's border box that ring stands, in points: Rune's default's, just outside the box.
const FOCUS_RING_OFFSET: f32 = 0.0;

/// A scene: its name, and what it sets of the window's state.
pub(crate) type Scene = (&'static str, fn(&mut Window));

/// What a window holds: Rune's state for it.
pub(crate) struct Window {
    /// The window's size as it opens, in points.
    pub(crate) size: (f32, f32),
    /// The platform whose window the view lays out.
    pub(crate) platform: Platform,
    /// The Sidebar and the Aside: both widths, which of them show, and which the window closed for want of room.
    pub(crate) panes: Panes,
    /// The Channel the window serves.
    pub(crate) channel: Channel,
    /// Where the window stands with its Server.
    pub(crate) server: ServerStanding,
    /// The button the keys were last handed to as a whole-window state came to stand, so each is handed them once.
    pub(crate) keys_held_by: Option<&'static str>,
    /// Where the window asks the process's start for a start.
    pub(crate) start: StartRequests,
    /// The OS's services, as the window's handlers reach them.
    pub(crate) services: Services,
    /// How long the window waits on what it waits on.
    pub(crate) timings: Timings,
    /// Whether this is a development build, whose failures name the script that builds the app with its `shaman`.
    pub(crate) development: bool,
    /// The theme the window is drawn in.
    pub(crate) theme: Theme,
    /// The model the window draws from, which every event its Server says lands in: its Settings, the Sessions it
    /// lists, the Session open and the draft the composer sends.
    pub(crate) model: ClientModel,
    /// The one route every reply the model makes takes back to the run, while one runs.
    pub(crate) replier: Option<Replier>,
    /// The composer's text as the reader edits it, with its caret and selection, which are the window's own: the
    /// model holds the draft, each edit handed to it as it is made.
    pub(crate) composer: TextEdit,
    /// Whose draft the composer shows: the Session in view as the composer last showed or handed over its draft.
    pub(crate) composing: Option<DraftKey>,
}

impl Window {
    /// The window as it opens on `channel`, laid out for this build's platform and starting its Server, which it asks
    /// for again through `start`, standing where `paths` says its user's home is. Its frame, its panes and the form it
    /// paints in are what [`layout::opening`] makes of the OS with no Server's Settings in hand, which nothing else sets
    /// at start; once the Settings arrive the window takes what that makes of them ([`Window::take_opening`]).
    pub(crate) fn opening(
        channel: Channel,
        start: StartRequests,
        services: Services,
        paths: &dyn Paths,
    ) -> Window {
        let opening = layout::opening(None, Platform::current());
        Window {
            size: opening.size,
            platform: opening.platform,
            panes: opening.panes,
            channel,
            server: ServerStanding::opening(),
            keys_held_by: None,
            start,
            services,
            timings: Timings::default(),
            development: cfg!(debug_assertions),
            theme: Theme::NEUTRAL,
            // Where the window stands, which nothing it draws yet narrows to: its user's home, as a window opened from
            // the OS has no other place of its own.
            model: ClientModel::new(Workspace::directory(paths.home().unwrap_or_default())),
            replier: None,
            composer: TextEdit::new(""),
            composing: None,
        }
    }

    /// Takes what the window opens with under its Server's Settings, now they have first arrived: which panes show,
    /// given way to the window as it is laid out now, and the scope the Sidebar answers for. Each has its say once, as
    /// the TUI's do; what the reader does after is theirs, and later Settings leave it alone. The frame is the one the
    /// window opened with, and the form follows the Settings as they move (`appearance.mode` is no Setting of a
    /// launch alone).
    pub(crate) fn take_opening(&mut self) {
        let opening = layout::opening(Some(self.model.settings()), self.platform);
        self.panes.reopen(opening.panes);
        let sidebar = self.model.sidebar_mut();
        let before = sidebar.scope().clone();
        sidebar.seed_scope(opening.scope);
        // Everywhere is listed Origin by Origin, so the window's first ask, made before the Settings arrived, is made
        // again as Everywhere asks it; a narrower scope draws from the one listing already asked for.
        if *sidebar.scope() != before && *sidebar.scope() == SidebarListingScope::Everywhere {
            sidebar.ask_for_sessions();
        }
    }
}

/// The Rune app for a window opening as `window`, as the executable runs it and a test drives it headless.
pub(crate) fn app(window: Window) -> App<Window> {
    // The window comes from `App::init` below. Rune requires a plain function as the spec's own `init` too, which is
    // never called.
    icons::register();
    let spec = AppSpec {
        scenes: scenes(),
        poll: Some(poll),
        ..AppSpec::new(
            "Shaman",
            window.size,
            || unreachable!("App::init supplies the window"),
            view,
        )
    };
    let app = App::new(spec).init(move || window);
    // Where no frame of the system's stands above the band, Rune keeps the window's own controls over it.
    if Platform::current().keeps_system_frame() {
        app
    } else {
        app.titlebar(Titlebar::new(BAND))
    }
}

/// What the window does at the start of every frame, and again after any handler that changed its state: takes note of
/// what the reader did to the panes, then waits on what a whole-window state waits on.
fn poll(window: &mut Window, clock: f64, tx: &mut Tx) -> bool {
    window.panes.observe();
    whole_window::poll(window, clock, tx)
}

/// The scenes a debug or test build pictures and tests the window in; a release build holds none.
fn scenes() -> &'static [Scene] {
    #[cfg(any(debug_assertions, test))]
    {
        crate::scenes::SCENES
    }
    #[cfg(not(any(debug_assertions, test)))]
    {
        &[]
    }
}

/// Draws the window: while there is no Server to draw from, the band across its top and the whole-window state
/// beneath it; once there is, its three panes, the Sidebar the window's full height, the main view beside it and the
/// Aside on the far side, under the band.
pub(crate) fn view(window: &Window, cx: &mut Cx<Window>) -> El {
    // The OS's form is read only where the mode pins none: what a pinned form forces on the frame echoes back as it.
    let form = theme::form(window.mode(), || {
        window.services.appearance.system(cx.env())
    });
    let styles = theme::styles(window.theme, form);
    let kit = &styles.kit;
    // An element with no ring of its own takes the kit's, where Rune would draw the OS's accent.
    cx.focus_ring(FOCUS_RING_WIDTH, FOCUS_RING_OFFSET, kit.c.border_focus);
    let controls = Controls::of(window.platform, cx.chrome_insets());
    let root = col()
        .key("window")
        .w_full()
        .h_full()
        .fill(kit.c.bg_base)
        // The panes give way to a window short of room as it is laid out.
        .on_layout(|window: &mut Window, rect| window.panes.fit(rect[2]));
    match &window.server {
        ServerStanding::WholeWindow(state) => root
            .child(whole_window_band(window, kit, controls))
            .child(whole_window::view(window, state, kit)),
        ServerStanding::Attached => {
            let version = styles_version(window.theme, form);
            root.child(panes(
                window,
                kit,
                controls,
                version,
                cx.is_reduced_motion(),
            ))
        }
    }
}

/// The band a whole-window state stands under: the app's name, clear of the window's own controls.
fn whole_window_band(window: &Window, kit: &rune_kit::Kit, controls: Controls) -> El {
    let band = row()
        .key("band")
        .w_full()
        .h(BAND)
        .items_center()
        .pl(controls.leading + BAND_INSET)
        .pr(controls.trailing + BAND_INSET)
        .fill(kit.c.layer_01)
        .border_sides([0.0, 0.0, 1.0, 0.0], kit.c.border_base)
        .child(
            text("Shaman")
                .key("band-title")
                .font(kit.ty.ui_medium)
                .color(kit.c.text_base),
        );
    // Where no frame of the system's stands above the band, a drag on the band moves the window.
    if window.platform.keeps_system_frame() {
        band
    } else {
        band.window_drag()
    }
}

/// The three panes, once there is a Server to draw from, on Rune's split view with its main pane flat: the Sidebar,
/// listing this machine's Sessions, with its toggle in the band above it, after the traffic lights on a Mac; the main
/// view, the Session open, under the band that holds its header and the Aside's toggle; and the Aside. A closed
/// Sidebar peeks over the main view from the window's leading edge or its toggle. `version` names the styles they are
/// drawn in.
fn panes(
    window: &Window,
    kit: &rune_kit::Kit,
    controls: Controls,
    version: u64,
    reduced_motion: bool,
) -> El {
    let main = row()
        .key("main")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(transcript::view(window, kit, version));
    SplitView::new(main)
        .sidebar(
            &window.panes.sidebar,
            |window: &mut Window| &mut window.panes.sidebar,
            sessions::view(window, kit),
        )
        .inspector(
            &window.panes.aside,
            |window: &mut Window| &mut window.panes.aside,
            aside::view(kit),
        )
        .toolbar(band::toolbar(window, kit, controls))
        .titlebar_inset(controls.leading)
        .flat_main(true)
        .sidebar_peek(SidebarPeek::new().below(BAND))
        .reduced_motion(reduced_motion)
        .build(kit)
}

/// What names the styles a view is drawn in, the theme and its form, so a drawing kept against it is drawn again in
/// other colours.
fn styles_version(theme: Theme, form: theme::Form) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    theme.identity().hash(&mut hasher);
    form.is_dark().hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use rune::Runtime;
    use shaman_protocol::AppearanceMode;

    use super::*;
    use crate::os::Asked;
    use crate::testing::{Opened, Opening, answered, element, find, land, pose, press, settings};
    use crate::theme::Form;

    /// The window as it opens under an OS whose form is `os`, laid out for `platform`.
    fn drawn(platform: Platform, os: Form) -> Runtime<Window> {
        let mut rt = Opening::new().os(os).open().rt;
        pose(&mut rt, platform.name());
        rt
    }

    fn rect(rt: &Runtime<Window>, key: &str) -> [f32; 4] {
        element(rt, key).rect
    }

    /// Frames until the panes' springs have settled.
    fn settled(rt: &mut Runtime<Window>) {
        for _ in 0..8 {
            rt.frame(0.25);
        }
    }

    /// The window `width` points wide, as the reader leaves it, once its panes have given way and settled.
    fn resized(rt: &mut Runtime<Window>, width: f32) {
        rt.set_viewport((width, OPENING_HEIGHT), 2.0);
        rt.frame(0.0);
        settled(rt);
    }

    const OPENING_HEIGHT: f32 = layout::OPENING_SIZE.1;

    fn right(rect: [f32; 4]) -> f32 {
        rect[0] + rect[2]
    }

    fn bottom(rect: [f32; 4]) -> f32 {
        rect[1] + rect[3]
    }

    /// Which panes show, as the window draws them: the Sidebar's and the Aside's.
    fn showing(rt: &Runtime<Window>) -> (bool, bool) {
        let shown = |key| rect(rt, key)[2] > 0.5;
        (shown("sidebar-pane"), shown("inspector-pane"))
    }

    #[test]
    fn each_platforms_band_keeps_clear_of_its_controls() {
        for platform in Platform::ALL {
            let mut rt = drawn(platform, Form::Light);
            settled(&mut rt);
            let name = platform.name();
            let room = platform.controls_at_rest();
            let window = rect(&rt, "window");
            let sidebar = rect(&rt, "sidebar-pane");
            let band = rect(&rt, "toolbar");
            let toggle = rect(&rt, "sidebar-toggle");
            let aside_toggle = rect(&rt, "aside-toggle");
            let main = rect(&rt, "main-pane");
            let aside = rect(&rt, "inspector-pane");
            assert_eq!(
                (sidebar[0], sidebar[1], sidebar[2], sidebar[3]),
                (0.0, 0.0, layout::SIDEBAR_WIDTH, window[3]),
                "{name}: the Sidebar the window's full height, at its leading edge"
            );
            assert_eq!(
                (band[0], band[1], band[3]),
                (right(sidebar), 0.0, BAND),
                "{name}: the band across the top beside it"
            );
            assert_eq!(
                right(band),
                window[2],
                "{name}: to the window's trailing edge"
            );
            assert_eq!(
                main[0],
                right(sidebar),
                "{name}: the main view beside the Sidebar"
            );
            assert_eq!(main[1], bottom(band), "{name}: under the band");
            assert_eq!(
                (aside[0], aside[1], aside[2]),
                (right(main), bottom(band), layout::ASIDE_WIDTH),
                "{name}: the Aside on the far side, under the band"
            );
            assert_eq!(right(aside), window[2]);
            assert!(
                toggle[0] >= room.leading && bottom(toggle) <= BAND,
                "{name}: the Sidebar's toggle in the band above the Sidebar, after the controls before it: {toggle:?}"
            );
            assert!(
                right(aside_toggle) <= window[2] - room.trailing,
                "{name}: the Aside's toggle clear of the controls after it: {aside_toggle:?}"
            );
            let clear = rect(&rt, "band-clear");
            assert_eq!(
                clear[2], room.trailing,
                "{name}: the band keeps their room clear"
            );
            assert!(
                aside_toggle[0] > rect(&rt, "band-header")[0],
                "{name}: the toggle at the band's end, after the header"
            );
        }
    }

    #[test]
    fn each_platform_lays_its_band_out_by_its_insets() {
        let at = |platform, key| rect(&drawn(platform, Form::Light), key);
        // The traffic lights' 76 points, then the toggle 8 past them.
        assert_eq!(at(Platform::Mac, "sidebar-toggle")[0], 76.0 + 8.0);
        assert_eq!(at(Platform::Windows, "sidebar-toggle")[0], 12.0);
        assert_eq!(at(Platform::Linux, "sidebar-toggle")[0], 12.0);
        let windows = drawn(Platform::Windows, Form::Light);
        assert!(
            right(rect(&windows, "aside-toggle")) <= layout::OPENING_SIZE.0 - 138.0,
            "Windows' caption buttons take 138 points of the band's trailing end"
        );
        let linux = drawn(Platform::Linux, Form::Light);
        assert_eq!(
            rect(&linux, "band-clear")[2],
            0.0,
            "Linux's frame stands above the band"
        );
        assert!(right(rect(&linux, "aside-toggle")) > layout::OPENING_SIZE.0 - 138.0);
    }

    #[test]
    fn this_platforms_controls_take_what_rune_says_they_do() {
        let rt = drawn(Platform::current(), Form::Light);
        let reported = rt.chrome_insets();
        let at_rest = Platform::current().controls_at_rest();
        assert_eq!(
            (reported.leading, reported.trailing),
            (at_rest.leading, at_rest.trailing),
            "Rune's window controls on {} take other room than the band keeps for them on the others",
            Platform::current().name()
        );
    }

    #[test]
    fn the_band_follows_what_rune_reports_of_this_platforms_window() {
        let mut rt = drawn(Platform::current(), Form::Light);
        // As in full screen, where the window's controls take nothing of the band.
        rt.set_chrome_insets(rune::ChromeInsets::default());
        rt.frame(0.0);
        settled(&mut rt);
        assert_eq!(rect(&rt, "sidebar-toggle")[0], 12.0);
        assert_eq!(rect(&rt, "band-clear")[2], 0.0);
        let mut reported = rune::ChromeInsets::default();
        reported.leading = 100.0;
        reported.trailing = 50.0;
        rt.set_chrome_insets(reported);
        rt.frame(0.0);
        settled(&mut rt);
        assert_eq!(rect(&rt, "sidebar-toggle")[0], 100.0 + 8.0);
        assert_eq!(rect(&rt, "band-clear")[2], 50.0);
    }

    #[test]
    fn a_whole_window_states_band_keeps_clear_of_each_platforms_controls() {
        for platform in Platform::ALL {
            let mut rt = Opening::new().open().rt;
            rt.update(move |window, _| window.platform = platform);
            pose(&mut rt, "start-failed");
            let name = platform.name();
            let room = platform.controls_at_rest();
            let band = rect(&rt, "band");
            let title = rect(&rt, "band-title");
            assert_eq!((band[1], band[3]), (0.0, BAND), "{name}");
            assert!(title[0] >= room.leading + BAND_INSET, "{name}: {title:?}");
            assert!(
                right(title) <= band[2] - room.trailing - BAND_INSET,
                "{name}: {title:?}"
            );
            assert!(find(&rt, "sidebar-pane").is_none(), "{name}: no panes");
        }
    }

    // ---- What gives way ----

    #[test]
    fn a_window_short_of_room_closes_the_aside_first_then_the_sidebar_and_opens_them_as_it_returns()
    {
        let mut rt = drawn(Platform::current(), Form::Light);
        settled(&mut rt);
        assert_eq!(showing(&rt), (true, true));
        resized(&mut rt, 1068.0);
        assert_eq!(
            showing(&rt),
            (true, true),
            "room for all three, to the point"
        );
        resized(&mut rt, 1000.0);
        assert_eq!(showing(&rt), (true, false), "the Aside gives way first");
        assert!(rect(&rt, "main-pane")[2] >= layout::MAIN_FLOOR);
        resized(&mut rt, 760.0);
        assert_eq!(showing(&rt), (false, false), "then the Sidebar");
        assert_eq!(rect(&rt, "main-pane")[2], 760.0);
        resized(&mut rt, 900.0);
        assert_eq!(showing(&rt), (true, false), "the Sidebar comes back first");
        resized(&mut rt, 1280.0);
        assert_eq!(showing(&rt), (true, true), "then the Aside");
    }

    #[test]
    fn a_pane_the_reader_closed_stays_closed_as_the_room_returns() {
        let mut rt = drawn(Platform::current(), Form::Light);
        settled(&mut rt);
        press(&mut rt, "aside-toggle");
        press(&mut rt, "sidebar-toggle");
        settled(&mut rt);
        assert_eq!(showing(&rt), (false, false));
        resized(&mut rt, 700.0);
        resized(&mut rt, 1400.0);
        assert_eq!(showing(&rt), (false, false));
        press(&mut rt, "aside-toggle");
        settled(&mut rt);
        assert_eq!(showing(&rt), (false, true), "and opens as the reader asks");
    }

    #[test]
    fn a_pane_the_reader_opens_in_a_narrow_window_and_closes_again_stays_closed() {
        let mut rt = drawn(Platform::current(), Form::Light);
        resized(&mut rt, 760.0);
        assert_eq!(showing(&rt), (false, false));
        press(&mut rt, "sidebar-toggle");
        settled(&mut rt);
        assert!(showing(&rt).0, "the reader docks it");
        press(&mut rt, "sidebar-toggle");
        settled(&mut rt);
        resized(&mut rt, 1400.0);
        assert_eq!(
            showing(&rt),
            (false, true),
            "the Sidebar the reader closed stays closed"
        );
    }

    #[test]
    fn the_aside_toggle_says_what_it_does() {
        let mut rt = drawn(Platform::current(), Form::Light);
        let toggle = element(&rt, "aside-toggle");
        assert_eq!(toggle.role, "button");
        assert_eq!(toggle.label.as_deref(), Some(band::HIDE_ASIDE));
        press(&mut rt, "aside-toggle");
        assert_eq!(
            element(&rt, "aside-toggle").label.as_deref(),
            Some(band::SHOW_ASIDE)
        );
    }

    #[test]
    fn a_closed_sidebar_peeks_over_the_main_view_from_the_leading_edge_and_from_its_toggle() {
        let mut rt = drawn(Platform::current(), Form::Light);
        resized(&mut rt, 760.0);
        let main = rect(&rt, "main-pane");
        assert!(!rt.state.panes.sidebar.is_peeking());
        // The pointer rests at the window's leading edge, beneath the band.
        rt.pointer_move(4.0, 400.0);
        settled(&mut rt);
        assert!(rt.state.panes.sidebar.is_peeking(), "the edge peeks it");
        let floating = rect(&rt, "session-list");
        assert!(
            floating[0] >= 0.0 && floating[2] > 0.0 && floating[0] < main[0] + main[2],
            "over the main view: {floating:?}"
        );
        assert_eq!(
            rect(&rt, "main-pane"),
            main,
            "and moves nothing of the layout"
        );
        // Leaving it ends the peek.
        rt.pointer_move(700.0, 400.0);
        settled(&mut rt);
        assert!(!rt.state.panes.sidebar.is_peeking());
        // Resting on the toggle peeks it too.
        let (x, y) = rt.find("sidebar-toggle").expect("the toggle");
        rt.pointer_move(x, y);
        settled(&mut rt);
        assert!(rt.state.panes.sidebar.is_peeking(), "the toggle peeks it");
    }

    #[test]
    fn a_dragged_width_lasts_while_the_app_runs_and_is_not_remembered_between_launches() {
        let mut rt = drawn(Platform::current(), Form::Light);
        settled(&mut rt);
        let grip = rect(&rt, "sidebar-grip");
        let (x, y) = (grip[0] + grip[2] / 2.0, grip[1] + grip[3] / 2.0);
        rt.pointer_down(x, y);
        rt.pointer_move(x + 40.0, y);
        rt.pointer_move(x + 60.0, y);
        rt.pointer_up(x + 60.0, y);
        settled(&mut rt);
        let dragged = rt.state.panes.sidebar.width();
        assert!(
            dragged > layout::SIDEBAR_WIDTH,
            "the drag widened it: {dragged}"
        );
        assert_eq!(rect(&rt, "sidebar-pane")[2], dragged);
        // Through a Server lost and attached again, and the panes giving way and coming back.
        pose(&mut rt, "run-ended");
        pose(&mut rt, Platform::current().name());
        resized(&mut rt, 700.0);
        resized(&mut rt, 1280.0);
        assert_eq!(rt.state.panes.sidebar.width(), dragged);
        // A launch opens at the width it always opens at.
        let again = drawn(Platform::current(), Form::Light);
        assert_eq!(again.state.panes.sidebar.width(), layout::SIDEBAR_WIDTH);
    }

    // ---- What the window opens with ----

    /// A window that opened and attached under Settings as `edit` leaves their defaults.
    fn opened_under(edit: impl FnOnce(&mut shaman_protocol::EffectiveSettings)) -> Runtime<Window> {
        let mut rt = Opening::new().open().rt;
        let mut snapshot = shaman_protocol::SettingsSnapshot::default();
        edit(&mut snapshot.settings);
        land(&mut rt, answered());
        land(
            &mut rt,
            crate::testing::server(shaman_client_model::events::ManagedEvent::SettingsSnapshot(
                snapshot,
            )),
        );
        assert!(matches!(rt.state.server, ServerStanding::Attached));
        settled(&mut rt);
        rt
    }

    #[test]
    fn with_no_servers_settings_the_window_opens_as_the_one_function_says() {
        let opened = Opening::new().open();
        let window = &opened.rt.state;
        let opening = layout::opening(None, Platform::current());
        assert_eq!(window.size, opening.size);
        assert_eq!(window.platform, opening.platform);
        assert_eq!(
            (window.panes.sidebar, window.panes.aside),
            (opening.panes.sidebar, opening.panes.aside)
        );
        assert_eq!(theme::pinned(window.mode()), opening.pinned);
        assert_eq!(opening.pinned, None, "it paints in the OS's form");
        assert!(
            find(&opened.rt, "sidebar-pane").is_none(),
            "and draws no panes yet"
        );
    }

    #[test]
    fn the_window_opens_under_each_setting_of_visibility() {
        use shaman_protocol::{AsideVisibility, SidebarVisibility};
        for (sidebar, aside) in [
            (SidebarVisibility::Shown, AsideVisibility::Shown),
            (SidebarVisibility::Shown, AsideVisibility::Hidden),
            (SidebarVisibility::Hidden, AsideVisibility::Shown),
            (SidebarVisibility::Hidden, AsideVisibility::Hidden),
        ] {
            let rt = opened_under(|settings| {
                settings.sidebar.initial_visibility = sidebar;
                settings.aside.initial_visibility = aside;
            });
            assert_eq!(
                showing(&rt),
                (
                    sidebar == SidebarVisibility::Shown,
                    aside == AsideVisibility::Shown
                ),
                "{sidebar:?} and {aside:?}"
            );
        }
    }

    #[test]
    fn the_window_opens_under_each_setting_of_scope() {
        use shaman_client_model::sidebar::SidebarListingScope;
        use shaman_protocol::SidebarScope;
        for (setting, scope) in [
            (
                SidebarScope::AllWorkspaces,
                SidebarListingScope::AllWorkspaces,
            ),
            (SidebarScope::Everywhere, SidebarListingScope::Everywhere),
        ] {
            let rt = opened_under(|settings| settings.sidebar.initial_scope = setting);
            assert_eq!(rt.state.model.sidebar().scope(), &scope, "{setting:?}");
        }
        let rt = opened_under(|settings| {
            settings.sidebar.initial_scope = SidebarScope::CurrentWorkspace;
        });
        assert!(
            matches!(
                rt.state.model.sidebar().scope(),
                SidebarListingScope::Workspace(workspace)
                    if workspace.path == crate::testing::absolute_root()
            ),
            "the Workspace the window stands in: {:?}",
            rt.state.model.sidebar().scope()
        );
    }

    #[test]
    fn under_everywhere_the_window_asks_for_this_machines_sessions_again_as_everywhere_asks() {
        use shaman_client_runtime::RuntimeRequest;
        let mut rt = Opening::new().open().rt;
        let (replier, mut replies) = shaman_client_runtime::replies();
        land(&mut rt, crate::start::StartEvent::Running(replier));
        let _ = crate::testing::asked(&mut replies);
        land(&mut rt, answered());
        let mut snapshot = shaman_protocol::SettingsSnapshot::default();
        snapshot.settings.sidebar.initial_scope = shaman_protocol::SidebarScope::Everywhere;
        land(
            &mut rt,
            crate::testing::server(shaman_client_model::events::ManagedEvent::SettingsSnapshot(
                snapshot,
            )),
        );
        let asks = crate::testing::asked(&mut replies);
        assert!(
            asks.iter().any(|ask| matches!(
                ask,
                crate::run::Ask::Runtime(RuntimeRequest::ListSessions(request))
                    if *request.outlook() == shaman_protocol::Outlook::Local
            )),
            "this machine's Sessions are listed under Everywhere: {asks:?}"
        );
        assert_eq!(
            rt.state.model.sidebar().everywhere_origins(),
            [shaman_protocol::Outlook::Local]
        );
    }

    #[test]
    fn later_settings_leave_the_panes_as_the_reader_left_them() {
        use shaman_protocol::SidebarVisibility;
        let mut rt = opened_under(|_| {});
        press(&mut rt, "aside-toggle");
        let mut snapshot = shaman_protocol::SettingsSnapshot::default();
        snapshot.settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
        land(
            &mut rt,
            crate::testing::server(shaman_client_model::events::ManagedEvent::SettingsSnapshot(
                snapshot,
            )),
        );
        settled(&mut rt);
        assert_eq!(showing(&rt), (true, false));
    }

    #[test]
    fn two_windows_in_one_process_each_hold_their_own_outlook_scope_open_session_and_widths() {
        use shaman_client_model::sidebar::SidebarListingScope;
        let mut one = drawn(Platform::current(), Form::Light);
        let other = drawn(Platform::current(), Form::Light);
        one.update(|window, _| {
            window.panes.sidebar.set_width(400.0);
            window.panes.toggle_aside();
            window
                .model
                .sidebar_mut()
                .choose_scope(SidebarListingScope::Everywhere);
            crate::fixtures::turned(
                window,
                shaman_protocol::Outlook::Remote("studio".to_owned()),
            );
            window.leave_session();
        });
        one.frame(0.0);
        let (one, other) = (&one.state, &other.state);
        assert_eq!(other.panes.sidebar.width(), layout::SIDEBAR_WIDTH);
        assert!(other.panes.aside.is_open());
        assert_eq!(
            other.model.sidebar().scope(),
            &SidebarListingScope::AllWorkspaces
        );
        assert_eq!(other.model.outlook(), &shaman_protocol::Outlook::Local);
        assert!(other.model.open().route().is_some());
        assert_eq!(one.panes.sidebar.width(), 400.0);
        assert!(!one.panes.aside.is_open());
        assert_ne!(one.model.outlook(), other.model.outlook());
    }

    #[test]
    fn the_window_is_drawn_in_each_form() {
        for os in [Form::Light, Form::Dark] {
            let rt = drawn(Platform::current(), os);
            let window = element(&rt, "window");
            assert_eq!(window.fill, kit(os).c.bg_base, "{os:?}");
        }
    }

    // ---- The form the window paints in ----

    fn kit(form: Form) -> rune_kit::Kit {
        theme::styles(Theme::NEUTRAL, form).kit
    }

    /// A window as it opens under an OS whose form is `os`, once Rune's colour motion has settled.
    fn settled_under(os: Form) -> Opened {
        let mut opened = Opening::new().os(os).open();
        settle(&mut opened.rt);
        opened
    }

    /// Frames until Rune's colour motion has eased whatever changed.
    fn settle(rt: &mut Runtime<Window>) {
        for _ in 0..4 {
            rt.frame(0.5);
        }
    }

    /// The form the window is painted in, by its fill.
    fn painted(rt: &Runtime<Window>) -> Form {
        let fill = element(rt, "window").fill;
        [Form::Light, Form::Dark]
            .into_iter()
            .find(|form| kit(*form).c.bg_base == fill)
            .unwrap_or_else(|| panic!("the window is filled in neither form: {fill:?}"))
    }

    /// `event` landed, and its change eased in.
    fn landed(rt: &mut Runtime<Window>, event: crate::start::StartEvent) {
        land(rt, event);
        settle(rt);
    }

    /// The OS's appearance turned to `os`, as Rune hears it change.
    fn os_turns(rt: &mut Runtime<Window>, os: Form) {
        rt.set_system_dark(os.is_dark());
        settle(rt);
    }

    fn forced(opened: &Opened) -> Vec<Option<Form>> {
        opened
            .recorded
            .forced_or_read
            .borrow()
            .iter()
            .filter_map(|asked| match asked {
                Asked::Forced(form) => Some(*form),
                Asked::Read => None,
            })
            .collect()
    }

    /// Whether the OS's form has been read since the last thing forced on the frame.
    fn read_since_forced(opened: &Opened) -> bool {
        let asked = opened.recorded.forced_or_read.borrow();
        let since = asked
            .iter()
            .rposition(|asked| matches!(asked, Asked::Forced(_)))
            .map_or(0, |at| at + 1);
        asked[since..].contains(&Asked::Read)
    }

    #[test]
    fn with_no_settings_the_window_paints_in_the_oss_form_and_follows_it() {
        for os in [Form::Light, Form::Dark] {
            let mut opened = settled_under(os);
            assert_eq!(painted(&opened.rt), os, "starting");
            pose(&mut opened.rt, "start-failed");
            settle(&mut opened.rt);
            assert_eq!(painted(&opened.rt), os, "failed");
            let other = os.other();
            os_turns(&mut opened.rt, other);
            assert_eq!(painted(&opened.rt), other, "failed, once the OS turns");
            assert_eq!(forced(&opened), [], "nothing is forced without Settings");
        }
    }

    #[test]
    fn a_pinned_form_is_taken_as_the_settings_arrive() {
        let mut opened = settled_under(Form::Light);
        landed(&mut opened.rt, answered());
        assert_eq!(
            painted(&opened.rt),
            Form::Light,
            "the OS's, until the Settings arrive"
        );
        landed(&mut opened.rt, settings(AppearanceMode::Dark));
        assert!(matches!(opened.rt.state.server, ServerStanding::Attached));
        assert_eq!(painted(&opened.rt), Form::Dark);
        assert_eq!(forced(&opened), [Some(Form::Dark)]);
    }

    #[test]
    fn under_system_the_window_follows_the_os_live_and_forces_nothing() {
        let mut opened = settled_under(Form::Light);
        landed(&mut opened.rt, answered());
        landed(&mut opened.rt, settings(AppearanceMode::System));
        assert_eq!(painted(&opened.rt), Form::Light);
        os_turns(&mut opened.rt, Form::Dark);
        assert_eq!(painted(&opened.rt), Form::Dark);
        os_turns(&mut opened.rt, Form::Light);
        assert_eq!(painted(&opened.rt), Form::Light);
        landed(&mut opened.rt, settings(AppearanceMode::System));
        assert_eq!(forced(&opened), [], "system forces nothing");
    }

    #[test]
    fn under_a_pinned_form_the_oss_is_never_read() {
        for (mode, pinned) in [
            (AppearanceMode::Dark, Form::Dark),
            (AppearanceMode::Light, Form::Light),
        ] {
            let mut opened = settled_under(pinned.other());
            landed(&mut opened.rt, answered());
            landed(&mut opened.rt, settings(mode));
            assert_eq!(painted(&opened.rt), pinned, "{mode:?}");
            assert_eq!(forced(&opened), [Some(pinned)], "{mode:?}");
            for os in [pinned, pinned.other()] {
                os_turns(&mut opened.rt, os);
                assert_eq!(
                    painted(&opened.rt),
                    pinned,
                    "{mode:?} under an OS turned {os:?}"
                );
            }
            assert!(!read_since_forced(&opened), "{mode:?} read the OS's form");
            landed(&mut opened.rt, settings(mode));
            assert_eq!(
                forced(&opened),
                [Some(pinned)],
                "the same Settings again force nothing more"
            );
        }
    }

    #[test]
    fn back_from_a_pinned_form_the_override_is_cleared_before_the_os_is_read() {
        let mut opened = settled_under(Form::Light);
        landed(&mut opened.rt, answered());
        landed(&mut opened.rt, settings(AppearanceMode::Dark));
        assert_eq!(painted(&opened.rt), Form::Dark);
        let before = opened.recorded.forced_or_read.borrow().len();
        landed(&mut opened.rt, settings(AppearanceMode::System));
        let asked = opened.recorded.forced_or_read.borrow()[before..].to_vec();
        assert_eq!(
            asked.first(),
            Some(&Asked::Forced(None)),
            "the override is cleared first: {asked:?}"
        );
        assert!(
            asked.contains(&Asked::Read),
            "and the OS's form read after: {asked:?}"
        );
        assert_eq!(painted(&opened.rt), Form::Light);
        // One pinned form to the other forces the other, and reads nothing.
        landed(&mut opened.rt, settings(AppearanceMode::Light));
        landed(&mut opened.rt, settings(AppearanceMode::Dark));
        assert_eq!(
            forced(&opened),
            [Some(Form::Dark), None, Some(Form::Light), Some(Form::Dark)]
        );
        assert!(!read_since_forced(&opened));
        assert_eq!(painted(&opened.rt), Form::Dark);
    }

    #[test]
    fn each_pinned_form_is_a_scene() {
        for (name, pinned) in [("pinned-light", Form::Light), ("pinned-dark", Form::Dark)] {
            for os in [Form::Light, Form::Dark] {
                let mut opened = settled_under(os);
                pose(&mut opened.rt, name);
                settle(&mut opened.rt);
                assert!(find(&opened.rt, "main").is_some(), "{name} is attached");
                assert_eq!(painted(&opened.rt), pinned, "{name} under an OS in {os:?}");
            }
        }
    }
}
