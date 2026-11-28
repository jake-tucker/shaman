//! The window: what it holds, how it is drawn, and the Rune app that opens it.
//!
//! Nothing a window shows is held in a static or in the process: it is all in [`Window`], Rune's state for the window.

use rune::{App, AppSpec, Cx, El, Titlebar, col, row, text};

use shaman_managed_client::channel::Channel;

use crate::os::Services;
use crate::platform::{Controls, Platform};
use crate::start::StartRequests;
use crate::theme;
use crate::whole_window::{self, ServerStanding, Timings};

/// The size the window opens at, in points, the size the prototypes were drawn at.
const OPENING_SIZE: (f32, f32) = (1280.0, 800.0);

/// The band's height, in points. On macOS the traffic lights are centred in it.
pub(crate) const BAND: f32 = 40.0;

/// How far the band's content stands from the controls' room, or from the window's edge where there are none.
const BAND_INSET: f32 = 12.0;

/// A scene: its name, and what it sets of the window's state.
pub(crate) type Scene = (&'static str, fn(&mut Window));

/// What a window holds: Rune's state for it.
pub(crate) struct Window {
    /// The window's size as it opens, in points.
    pub(crate) size: (f32, f32),
    /// The platform whose window the view lays out.
    pub(crate) platform: Platform,
    /// The Channel the window serves.
    pub(crate) channel: Channel,
    /// Where the window stands with its Server.
    pub(crate) server: ServerStanding,
    /// Where the window asks the process's start for a start.
    pub(crate) start: StartRequests,
    /// The OS's services, as the window's handlers reach them.
    pub(crate) services: Services,
    /// How long the window waits on what it waits on.
    pub(crate) timings: Timings,
    /// Whether this is a development build, whose failures name the script that builds the app with its `shaman`.
    pub(crate) development: bool,
}

impl Window {
    /// The window as it opens on `channel`, laid out for this build's platform and starting its Server, which it asks
    /// for again through `start`: the one place its opening state is made, which nothing else sets at start.
    pub(crate) fn opening(channel: Channel, start: StartRequests, services: Services) -> Window {
        Window {
            size: OPENING_SIZE,
            platform: Platform::current(),
            channel,
            server: ServerStanding::opening(),
            start,
            services,
            timings: Timings::default(),
            development: cfg!(debug_assertions),
        }
    }
}

/// The Rune app for a window opening as `window`, as the executable runs it and a test drives it headless.
pub(crate) fn app(window: Window) -> App<Window> {
    // The window comes from `App::init` below. Rune requires a plain function as the spec's own `init` too, which is
    // never called.
    let spec = AppSpec {
        scenes: scenes(),
        poll: Some(whole_window::poll),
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

/// Draws the window: the band across its top, and beneath it the main view, or the whole-window state that stands
/// while there is no Server to draw from.
pub(crate) fn view(window: &Window, cx: &mut Cx<Window>) -> El {
    let kit = theme::kit(cx.system_dark());
    let controls = Controls::of(window.platform, cx.chrome_insets());
    let mut band = row()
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
    if !window.platform.keeps_system_frame() {
        band = band.window_drag();
    }
    let beneath = match &window.server {
        ServerStanding::WholeWindow(state) => whole_window::view(window, state, &kit),
        ServerStanding::Attached => main(window, &kit),
    };
    col()
        .key("window")
        .w_full()
        .h_full()
        .fill(kit.c.bg_base)
        .child(band)
        .child(beneath)
}

/// The main view, once there is a Server to draw from.
fn main(window: &Window, kit: &rune_kit::Kit) -> El {
    let mut main = col()
        .key("main")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .gap(4.0)
        .child(
            text("Shaman")
                .key("wordmark")
                .font(kit.ty.body)
                .color(kit.c.text_faint),
        );
    // Any Channel but the release one is named wherever the window stands; the release one, the ordinary case, is
    // never named.
    if !window.channel.is_release() {
        main = main.child(
            text(window.channel.as_str().to_owned())
                .key("channel")
                .font(kit.ty.small)
                .color(kit.c.text_faint),
        );
    }
    main
}

#[cfg(test)]
mod tests {
    use rune::{ElementInfo, Env, Runtime};

    use super::*;
    use crate::scenes;

    fn drawn(platform: Platform, dark: bool) -> Runtime<Window> {
        let (start, _) = StartRequests::channel();
        let window = Window::opening(
            Channel::new("debug").unwrap(),
            start,
            Services::recording().0,
        );
        let size = window.size;
        let mut rt = app(window).headless_runtime(size, Env::new(dark, 2.0));
        scenes::lay_out_for(platform)(&mut rt.state);
        rt.frame(0.0);
        rt
    }

    fn element(rt: &Runtime<Window>, key: &str) -> ElementInfo {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("no element keyed {key:?}"))
    }

    fn rect(rt: &Runtime<Window>, key: &str) -> [f32; 4] {
        element(rt, key).rect
    }

    #[test]
    fn the_band_keeps_clear_of_each_platforms_controls() {
        for platform in Platform::ALL {
            let rt = drawn(platform, false);
            let window = rect(&rt, "window");
            let band = rect(&rt, "band");
            let title = rect(&rt, "band-title");
            let main = rect(&rt, "main");
            let room = platform.controls_at_rest();
            let name = platform.name();
            assert_eq!(
                band[1], 0.0,
                "{name}: the band runs across the window's top"
            );
            assert_eq!(band[2], window[2], "{name}: and the whole of its width");
            assert!(
                title[0] >= room.leading + BAND_INSET,
                "{name}: the title stands clear of the controls before it: {title:?}"
            );
            assert!(
                title[0] + title[2] <= window[2] - room.trailing - BAND_INSET,
                "{name}: and of the controls after it: {title:?}"
            );
            assert_eq!(
                main[1],
                band[1] + band[3],
                "{name}: the main view stands under the band"
            );
            assert_eq!(main[1] + main[3], window[3], "{name}: to the window's foot");
        }
    }

    #[test]
    fn each_platform_lays_its_band_out_differently() {
        let title_x = |platform| rect(&drawn(platform, false), "band-title")[0];
        assert!(
            title_x(Platform::Mac) > title_x(Platform::Linux),
            "the traffic lights come before the Mac's title"
        );
        assert_eq!(
            title_x(Platform::Windows),
            title_x(Platform::Linux),
            "the caption buttons come after Windows' title"
        );
    }

    #[test]
    fn this_platforms_controls_take_what_rune_says_they_do() {
        let rt = drawn(Platform::current(), false);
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
        let mut rt = drawn(Platform::current(), false);
        let at_rest = rect(&rt, "band-title")[0];
        // As in full screen, where the window's controls take nothing of the band.
        rt.set_chrome_insets(rune::ChromeInsets::default());
        rt.frame(0.0);
        assert_eq!(rect(&rt, "band-title")[0], BAND_INSET, "was {at_rest}");
        let mut reported = rune::ChromeInsets::default();
        reported.leading = 100.0;
        rt.set_chrome_insets(reported);
        rt.frame(0.0);
        assert_eq!(rect(&rt, "band-title")[0], 100.0 + BAND_INSET);
    }

    #[test]
    fn the_window_is_drawn_in_each_form() {
        for dark in [false, true] {
            let rt = drawn(Platform::current(), dark);
            let window = element(&rt, "window");
            assert_eq!(window.fill, theme::kit(dark).c.bg_base, "dark: {dark}");
        }
    }
}
