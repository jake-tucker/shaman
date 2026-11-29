//! The window: what it holds, how it is drawn, and the Rune app that opens it.
//!
//! Nothing a window shows is held in a static or in the process: it is all in [`Window`], Rune's state for the window,
//! the model it draws from among it.

use std::hash::{Hash, Hasher};

use rune::{App, AppSpec, Cx, El, TextEdit, Titlebar, col, row, text};

use shaman_client_model::{client::ClientModel, draft::DraftKey};
use shaman_managed_client::channel::Channel;
use shaman_protocol::Workspace;

use crate::os::{Paths, Services};
use crate::platform::{Controls, Platform};
use crate::run::Replier;
use crate::start::StartRequests;
use crate::theme::{self, Theme};
use crate::whole_window::{self, ServerStanding, Timings};
use crate::{sessions, transcript};

/// The size the window opens at, in points, the size the prototypes were drawn at.
const OPENING_SIZE: (f32, f32) = (1280.0, 800.0);

/// The band's height, in points. On macOS the traffic lights are centred in it.
pub(crate) const BAND: f32 = 40.0;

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
    /// for again through `start`, standing where `paths` says its user's home is: the one place its opening state is
    /// made, which nothing else sets at start.
    pub(crate) fn opening(
        channel: Channel,
        start: StartRequests,
        services: Services,
        paths: &dyn Paths,
    ) -> Window {
        Window {
            size: OPENING_SIZE,
            platform: Platform::current(),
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
    // The OS's form is read only where the mode pins none: what a pinned form forces on the frame echoes back as it.
    let form = theme::form(window.mode(), || {
        window.services.appearance.system(cx.env())
    });
    let styles = theme::styles(window.theme, form);
    let kit = &styles.kit;
    // An element with no ring of its own takes the kit's, where Rune would draw the OS's accent.
    cx.focus_ring(FOCUS_RING_WIDTH, FOCUS_RING_OFFSET, kit.c.border_focus);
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
        ServerStanding::WholeWindow(state) => whole_window::view(window, state, kit),
        ServerStanding::Attached => main(window, kit, styles_version(window.theme, form)),
    };
    col()
        .key("window")
        .w_full()
        .h_full()
        .fill(kit.c.bg_base)
        .child(band)
        .child(beneath)
}

/// The main view, once there is a Server to draw from: the list of this machine's Sessions beside the Session open.
/// It is laid out plainly, the two side by side, for the window's layout to lay out again as it is chosen.
/// `version` names the styles it is drawn in.
fn main(window: &Window, kit: &rune_kit::Kit, version: u64) -> El {
    row()
        .key("main")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(sessions::view(window, kit))
        .child(transcript::view(window, kit, version))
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
    use crate::testing::{Opened, Opening, answered, element, find, land, pose, settings};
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

    #[test]
    fn the_band_keeps_clear_of_each_platforms_controls() {
        for platform in Platform::ALL {
            let rt = drawn(platform, Form::Light);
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
        let title_x = |platform| rect(&drawn(platform, Form::Light), "band-title")[0];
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
