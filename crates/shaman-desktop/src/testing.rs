//! What the crate's tests share: a window opened headless as the executable opens it, what it is fed, and what a test
//! asks of what it draws.

use std::path::PathBuf;

use rune::{ElementInfo, Env, Runtime};
use shaman_managed_client::channel::Channel;
use shaman_managed_client::{AnotherRelease, ManagedEvent};
use shaman_protocol::{AppearanceMode, Health, LifecycleState, ServerIdentity, SettingsSnapshot};

use crate::os::{Recorded, Services};
use crate::scenes;
use crate::start::{ReceivedRequests, StartEvent, StartRequests};
use crate::theme::{Form, Theme};
use crate::window::{Window, app};

/// Every side a Server of another release may be on.
pub(crate) const RELEASES: [AnotherRelease; 3] = [
    AnotherRelease::Updated,
    AnotherRelease::ServerNewer,
    AnotherRelease::ServerOlder,
];

/// A window opened headless, with what it asks of the start and of the OS.
pub(crate) struct Opened {
    pub(crate) rt: Runtime<Window>,
    pub(crate) requests: ReceivedRequests,
    pub(crate) recorded: Recorded,
}

/// How a test opens a window: on the `debug` Channel, in the app's theme, under an OS in its light form, unless told
/// otherwise.
pub(crate) struct Opening {
    channel: &'static str,
    theme: Theme,
    os: Form,
}

impl Opening {
    pub(crate) fn new() -> Opening {
        Opening {
            channel: "debug",
            theme: Theme::NEUTRAL,
            os: Form::Light,
        }
    }

    pub(crate) fn on(self, channel: &'static str) -> Opening {
        Opening { channel, ..self }
    }

    pub(crate) fn theme(self, theme: Theme) -> Opening {
        Opening { theme, ..self }
    }

    /// Under an OS whose appearance is in `os`.
    pub(crate) fn os(self, os: Form) -> Opening {
        Opening { os, ..self }
    }

    /// The window as it opens, its runtime built from the app's real spec and framed once.
    pub(crate) fn open(self) -> Opened {
        let (start, requests) = StartRequests::channel();
        let (services, recorded) = Services::recording();
        let mut window = Window::opening(Channel::new(self.channel).unwrap(), start, services);
        window.theme = self.theme;
        let size = window.size;
        let mut rt = app(window).headless_runtime(size, Env::new(self.os.is_dark(), 2.0));
        rt.frame(0.0);
        Opened {
            rt,
            requests,
            recorded,
        }
    }
}

/// A window as it opens on the `debug` Channel, in the app's theme, under a light OS.
pub(crate) fn opened() -> Opened {
    Opening::new().open()
}

/// The scene named `name` set on the window, and drawn.
pub(crate) fn pose(rt: &mut Runtime<Window>, name: &str) {
    let scene = scenes::scene(name);
    rt.update(move |window, _| scene(window));
    rt.frame(0.0);
}

/// The element keyed `key` that the window draws, and not one leaving it.
pub(crate) fn find(rt: &Runtime<Window>, key: &str) -> Option<ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

/// The element keyed `key`, which the window must draw.
pub(crate) fn element(rt: &Runtime<Window>, key: &str) -> ElementInfo {
    find(rt, key).unwrap_or_else(|| panic!("no element keyed {key:?}"))
}

pub(crate) fn text_of(rt: &Runtime<Window>, key: &str) -> String {
    element(rt, key)
        .text
        .unwrap_or_else(|| panic!("{key:?} holds no text"))
}

pub(crate) fn press(rt: &mut Runtime<Window>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing to press keyed {key:?}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

/// `event` landed on the window as the process's start lands it, and drawn.
pub(crate) fn land(rt: &mut Runtime<Window>, event: StartEvent) {
    rt.update(move |window, tx| window.land(tx, event));
    rt.frame(0.0);
}

/// What the attached Server says, as the start lands it.
pub(crate) fn server(event: ManagedEvent) -> StartEvent {
    StartEvent::Server(Box::new(event))
}

/// The Server answering, ready.
pub(crate) fn answered() -> StartEvent {
    let identity = ServerIdentity {
        instance_id: uuid::Uuid::nil(),
        pid: 1,
        protocol_version: shaman_protocol::PROTOCOL_VERSION,
        build_identity: "shaman-build-v1:test".to_owned(),
    };
    server(ManagedEvent::Connected(Health::new(
        identity,
        LifecycleState::Ready,
    )))
}

/// The Settings a Server pushes, `appearance.mode` saying `mode`.
pub(crate) fn settings(mode: AppearanceMode) -> StartEvent {
    let mut snapshot = SettingsSnapshot::default();
    snapshot.settings.appearance.mode = mode;
    server(ManagedEvent::SettingsSnapshot(snapshot))
}

/// A directory that is absolute on the platform the tests run on, whichever platform's app a test places in it:
/// `Path::is_absolute` is the running platform's.
pub(crate) fn absolute_root() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\Users\someone")
    } else {
        PathBuf::from("/Users/someone")
    }
}

/// An app's bundle on a Mac, `Shaman.app` among the Applications.
pub(crate) fn bundle() -> PathBuf {
    absolute_root().join("Applications").join("Shaman.app")
}

/// The app's executable in [`bundle`]'s `Contents/MacOS`.
pub(crate) fn bundled_executable() -> PathBuf {
    bundle()
        .join("Contents")
        .join("MacOS")
        .join("shaman-desktop")
}

/// The app's executable where Cargo builds it, in no bundle.
pub(crate) fn built_executable() -> PathBuf {
    absolute_root()
        .join("target")
        .join("debug")
        .join("shaman-desktop")
}

/// The window attached, its Server having answered with Settings that say "system", and its run begun: what the run
/// is answered with comes back on what this answers.
pub(crate) fn running(
    rt: &mut Runtime<Window>,
) -> shaman_client_runtime::Replies<crate::run::Desktop> {
    land(rt, answered());
    land(rt, settings(AppearanceMode::System));
    let (replier, replies) = shaman_client_runtime::replies();
    land(rt, StartEvent::Running(replier));
    replies
}

/// `event` handed the window by its run as the `handed`th, and drawn.
pub(crate) fn hand(
    rt: &mut Runtime<Window>,
    handed: u64,
    event: shaman_client_runtime::RuntimeEvent,
) {
    let handed = shaman_client_runtime::Handed::for_tests(
        handed,
        shaman_client_runtime::Event::Runtime(event),
    );
    land(rt, StartEvent::Handed(Box::new(handed)));
}

/// Everything the window asked of its run since this was last asked, in the order it asked.
pub(crate) fn asked(
    replies: &mut shaman_client_runtime::Replies<crate::run::Desktop>,
) -> Vec<crate::run::Ask> {
    std::iter::from_fn(|| replies.ready())
        .flat_map(|reply| reply.asks)
        .collect()
}
