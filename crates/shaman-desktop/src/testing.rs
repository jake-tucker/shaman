//! What the crate's tests share: a window opened headless as the executable opens it, what it is fed, and what a test
//! asks of what it draws.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use rune::{ElementInfo, Env, Runtime};
use shaman_managed_client::channel::Channel;
use shaman_managed_client::{AnotherRelease, ManagedEvent};
use shaman_protocol::{AppearanceMode, EffectiveSettings, Health, LifecycleState, ServerIdentity};

use crate::notifications::NotificationPoster;
use crate::os::{PosedPaths, Recorded, RecordedNotifications, Services};
use crate::scenes;
use crate::start::{ReceivedRequests, StartEvent, StartRequests};
use crate::theme::{Form, Theme};
use crate::window::{SessionClock, Window, app};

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
    opened_as: Option<crate::layout::Opening>,
    poster: Option<(Arc<NotificationPoster>, RecordedNotifications)>,
}

impl Opening {
    pub(crate) fn new() -> Opening {
        Opening {
            channel: "debug",
            theme: Theme::NEUTRAL,
            os: Form::Light,
            opened_as: None,
            poster: None,
        }
    }

    /// Shares an existing process [`NotificationPoster`] and its recorded stand-in with this window.
    pub(crate) fn with_poster(
        self,
        poster: Arc<NotificationPoster>,
        recorded: RecordedNotifications,
    ) -> Opening {
        Opening {
            poster: Some((poster, recorded)),
            ..self
        }
    }

    /// As `opening` says, where the window would open as `layout::opening` makes it.
    pub(crate) fn opened_as(self, opening: crate::layout::Opening) -> Opening {
        Opening {
            opened_as: Some(opening),
            ..self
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
        let (services, recorded) = match self.poster {
            Some((poster, recorded_notifications)) => {
                Services::recording_with_poster(poster, recorded_notifications)
            }
            None => Services::recording(),
        };
        let paths = PosedPaths {
            home: Some(absolute_root()),
            ..PosedPaths::temporary([])
        };
        let channel = Channel::new(self.channel).unwrap();
        let mut window = match self.opened_as {
            Some(opening) => Window::opened_as(opening, channel, start, services, &paths),
            None => Window::opening(channel, start, services, &paths),
        };
        window.theme = self.theme;
        // No test reads the wall clock by chance: a test that moves time sets a clock of its own.
        window.session_clock = SessionClock::at(Rc::new(Cell::new(NOW)));
        let size = window.size.points();
        let mut rt = app(window).headless_runtime(size, Env::new(self.os.is_dark(), 2.0));
        rt.frame(0.0);
        Opened {
            rt,
            requests,
            recorded,
        }
    }
}

/// What a test's window reads its Session's clock as, in milliseconds since the epoch, until a test sets a clock of
/// its own.
pub(crate) const NOW: u64 = 1_700_000_000_000;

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

/// What the element keyed `key` says: its own text, or where it holds none of its own, as a Message's Markdown does,
/// the texts drawn within it, in the order drawn, a line apart.
pub(crate) fn text_of(rt: &Runtime<Window>, key: &str) -> String {
    find(rt, key).unwrap_or_else(|| panic!("no element keyed {key:?}"));
    said_by(rt, key).unwrap_or_else(|| panic!("{key:?} holds no text"))
}

/// What the element keyed `key` says, as [`text_of`] reads it, where it is drawn and says anything.
pub(crate) fn said_by(rt: &Runtime<Window>, key: &str) -> Option<String> {
    let own = find(rt, key)?;
    if let Some(text) = own.text {
        return Some(text);
    }
    let texts = within(rt, key)
        .into_iter()
        .filter_map(|element| element.text)
        .collect::<Vec<_>>();
    (!texts.is_empty()).then(|| texts.join("\n"))
}

/// Every element drawn within the one keyed `key`, at any depth, in the order drawn, and not one leaving it.
pub(crate) fn within(rt: &Runtime<Window>, key: &str) -> Vec<ElementInfo> {
    let elements = rt.elements();
    let Some(at) = elements
        .iter()
        .position(|e| e.key.as_deref() == Some(key) && !e.exiting)
    else {
        return Vec::new();
    };
    let inside = |mut index: usize| {
        while let Some(parent) = elements[index].parent {
            if parent == at {
                return true;
            }
            index = parent;
        }
        false
    };
    (0..elements.len())
        .filter(|&index| inside(index) && !elements[index].exiting)
        .map(|index| elements[index].clone())
        .collect()
}

pub(crate) fn press(rt: &mut Runtime<Window>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing to press keyed {key:?}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

/// `event` landed on the window as the process's start lands it, and drawn. What a run hands over is handed by a run:
/// a window that has begun none begins one first, on a route nothing reads.
pub(crate) fn land(rt: &mut Runtime<Window>, event: StartEvent) {
    if matches!(event, StartEvent::Handed(_)) && rt.state.replier.is_none() {
        let (replier, _) = shaman_client_runtime::replies();
        rt.update(move |window, tx| window.land(tx, StartEvent::Running(replier)));
    }
    rt.update(move |window, tx| window.land(tx, event));
    rt.frame(0.0);
}

/// `event` as a run hands it over, numbered after every other a test has handed: what the Server attached to says.
pub(crate) fn handed(event: shaman_client_runtime::RuntimeEvent) -> StartEvent {
    static HANDED: AtomicU64 = AtomicU64::new(1_000);
    let handed = HANDED.fetch_add(1, Ordering::Relaxed);
    let handed = shaman_client_runtime::Handed::for_tests(
        handed,
        shaman_client_runtime::Event::Runtime(event),
    );
    StartEvent::Handed(Box::new(handed))
}

/// What the attached Server says, as the run hands it over.
pub(crate) fn server(event: ManagedEvent) -> StartEvent {
    handed(shaman_client_runtime::RuntimeEvent::Lifecycle(event))
}

/// The Server answering, ready.
pub(crate) fn answered() -> StartEvent {
    answered_as(uuid::Uuid::nil())
}

/// The Server answering as `instance`, ready and already onboarded.
pub(crate) fn answered_as(instance: uuid::Uuid) -> StartEvent {
    answered_with_onboarding(instance, true)
}

/// The Server answering as `instance`, ready, with `onboarded` stating whether it has been onboarded.
pub(crate) fn answered_with_onboarding(instance: uuid::Uuid, onboarded: bool) -> StartEvent {
    let identity = ServerIdentity {
        instance_id: instance,
        pid: 1,
        protocol_version: shaman_protocol::PROTOCOL_VERSION,
        build_identity: "shaman-build-v1:test".to_owned(),
    };
    server(ManagedEvent::Connected(
        Health::new(identity, LifecycleState::Ready).with_onboarded(onboarded),
    ))
}

/// The Settings a Server pushes, `appearance.mode` saying `mode`.
pub(crate) fn settings(mode: AppearanceMode) -> StartEvent {
    settings_as(|settings| settings.appearance.mode = mode)
}

/// The Settings a Server pushes, as `edit` leaves their defaults.
pub(crate) fn settings_as(edit: impl FnOnce(&mut EffectiveSettings)) -> StartEvent {
    server(crate::fixtures::settings_pushed(edit))
}

/// A full SettingsSnapshot (values, pinned Config Document map, diagnostics) pushed by the Server.
pub(crate) fn settings_snapshot_as(
    edit: impl FnOnce(&mut shaman_protocol::SettingsSnapshot),
) -> StartEvent {
    let mut snapshot = shaman_protocol::SettingsSnapshot::default();
    edit(&mut snapshot);
    server(ManagedEvent::SettingsSnapshot(snapshot))
}

/// Where an element stands, in points: its leading and top edges, its width and its height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rect {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
}

impl Rect {
    pub(crate) fn right(self) -> f32 {
        self.x + self.w
    }

    pub(crate) fn bottom(self) -> f32 {
        self.y + self.h
    }
}

/// Where the element keyed `key` that the window draws stands.
pub(crate) fn rect(rt: &Runtime<Window>, key: &str) -> Rect {
    let [x, y, w, h] = element(rt, key).rect;
    Rect { x, y, w, h }
}

/// Finds a node in Rune's JSON accessibility tree by its element key.
pub(crate) fn a11y_node<'a>(
    tree: &'a rune::rune_json::Value,
    key: &str,
) -> Option<&'a rune::rune_json::Value> {
    if tree.get("key").and_then(|v| v.as_str()) == Some(key) {
        return Some(tree);
    }
    tree.get("children")
        .and_then(|v| v.as_array())
        .and_then(|children| children.iter().find_map(|child| a11y_node(child, key)))
}

/// Lists the string accessibility states reported on `node`.
pub(crate) fn a11y_states(node: &rune::rune_json::Value) -> Vec<&str> {
    node.get("states")
        .and_then(|v| v.as_array())
        .map(|items| items.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default()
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

/// The window's run begun, then the window attached, its Server having answered with Settings that say "system": what
/// the run is answered with comes back on what this answers.
pub(crate) fn running(
    rt: &mut Runtime<Window>,
) -> shaman_client_runtime::Replies<crate::run::Desktop> {
    running_as(rt, uuid::Uuid::nil())
}

/// A run begun and its client attached, in the order a run's managed client tells it: connecting afresh, then its
/// Server answering as `instance` and pushing its Settings; answers what the window asks of the run.
pub(crate) fn running_as(
    rt: &mut Runtime<Window>,
    instance: uuid::Uuid,
) -> shaman_client_runtime::Replies<crate::run::Desktop> {
    let (replier, replies) = shaman_client_runtime::replies();
    land(rt, StartEvent::Running(replier));
    land(
        rt,
        StartEvent::ServerLog(
            absolute_root()
                .join(".local")
                .join("state")
                .join("shaman")
                .join("debug")
                .join("server.log"),
        ),
    );
    land(rt, server(ManagedEvent::Connecting));
    land(rt, answered_as(instance));
    land(rt, settings(AppearanceMode::System));
    land(rt, server(ManagedEvent::LandingMemory(Box::default())));
    replies
}

/// The window's Server answering where it opens: in its user's home, no Workspace having been worked in. A test whose
/// Landing is somewhere a Session may begin hands this, or an answer of its own ([`opens_in`]), after [`running`].
pub(crate) fn opens_at_home(rt: &mut Runtime<Window>) {
    opens_in(
        rt,
        shaman_protocol::ResolvedWorkspace::directory(absolute_root()),
    );
}

/// The reader has been on `origin`, chosen the Workspace at `directory` there, and come back to where the Landing stands.
pub(crate) fn chose_on(
    window: &mut Window,
    origin: shaman_protocol::Origin,
    directory: &std::path::Path,
) {
    use shaman_client_model::entrance::{ClientEvent, ReaderAct};
    let stands_on = window.model.landing_origin().clone();
    let stands_in = shaman_protocol::ResolvedWorkspace {
        workspace: window.model.landing().workspace().clone(),
        ..shaman_protocol::ResolvedWorkspace::directory(window.model.landing().source_directory())
    };
    let _ = window.apply(ClientEvent::Reader(ReaderAct::MoveLanding(origin)));
    window
        .model
        .adopt_landing(shaman_protocol::ResolvedWorkspace::directory(
            directory.to_path_buf(),
        ));
    let _ = window.apply(ClientEvent::Reader(ReaderAct::LandedIn(
        shaman_client_model::landing::LandedBy::Choice,
    )));
    let _ = window.apply(ClientEvent::Reader(ReaderAct::MoveLanding(stands_on)));
    window.model.adopt_landing(stands_in);
}

/// The Server of the machine the Landing stands on lists no Workspace, and no Session worked in any.
pub(crate) fn nothing_is_there(rt: &mut Runtime<Window>) {
    let origin = rt.state.model.landing_origin().clone();
    hand(
        rt,
        shaman_client_runtime::RuntimeEvent::Catalog {
            origin: origin.clone(),
            event: ManagedEvent::WorkspaceListing(shaman_protocol::WorkspaceListing {
                revision: shaman_protocol::WorkspaceListingRevision {
                    run: Default::default(),
                    changes: 1,
                },
                workspace_paths: Default::default(),
                workspaces: Vec::new(),
            }),
        },
    );
    rt.update(move |window, _| {
        let sidebar = window.model.sidebar_mut();
        sidebar.catch_up_origin(origin.clone());
        for request in sidebar.take_listing_requests() {
            if *request.origin() == origin {
                sidebar.load(&request, Vec::new());
            }
        }
        window.reply(Vec::new());
    });
    rt.frame(0.0);
}

/// The number of the ask the window has yet to be answered where it opens.
pub(crate) fn asked_where_it_opens(rt: &Runtime<Window>) -> u64 {
    assert!(rt.state.model.landing().is_opening());
    rt.state
        .model
        .resolutions()
        .awaited(shaman_client_model::workspaces::WorkspaceResolutionSurface::Landing)
        .expect("the window asked where it opens, and waits on the answer")
}

/// The window's Server answering that it opens in `resolved`, which the window, attached, waits to be told.
pub(crate) fn opens_in(rt: &mut Runtime<Window>, resolved: shaman_protocol::ResolvedWorkspace) {
    let request_id = asked_where_it_opens(rt);
    hand(
        rt,
        shaman_client_runtime::RuntimeEvent::WorkspaceResolved {
            origin: shaman_protocol::Origin::Local,
            surface: shaman_client_model::workspaces::WorkspaceResolutionSurface::Landing,
            request_id,
            result: Ok(resolved),
        },
    );
}

/// `event` handed the window by its run, and drawn.
pub(crate) fn hand(rt: &mut Runtime<Window>, event: shaman_client_runtime::RuntimeEvent) {
    land(rt, handed(event));
}

/// What the window has had its own Server remember of the Landing since its asks were last read, which this reads.
pub(crate) fn remembered(
    replies: &mut shaman_client_runtime::Replies<crate::run::Desktop>,
) -> Vec<shaman_protocol::LandingChoice> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            crate::run::Ask::Model(
                shaman_client_model::entrance::ClientTransition::RememberLandingChoice(choice),
            ) => Some(choice),
            _ => None,
        })
        .collect()
}

/// Everything the window asked of its run since this was last asked, in the order it asked.
pub(crate) fn asked(
    replies: &mut shaman_client_runtime::Replies<crate::run::Desktop>,
) -> Vec<crate::run::Ask> {
    std::iter::from_fn(|| replies.ready())
        .flat_map(|reply| reply.asks)
        .collect()
}

/// The answer to one of the window's own requests, handed the window by its run, and drawn.
pub(crate) fn hand_own(rt: &mut Runtime<Window>, answer: crate::run::OwnAnswer) {
    static HANDED: AtomicU64 = AtomicU64::new(500_000);
    let handed = HANDED.fetch_add(1, Ordering::Relaxed);
    let handed =
        shaman_client_runtime::Handed::for_tests(handed, shaman_client_runtime::Event::Own(answer));
    land(rt, StartEvent::Handed(Box::new(handed)));
}

/// Complete the ordered access snapshot in headless settings journeys.
pub(crate) fn access_snapshot(rt: &mut Runtime<Window>) {
    for event in [
        ManagedEvent::Peers(vec![]),
        ManagedEvent::Remotes(vec![]),
        crate::fixtures::identity_standing(),
    ] {
        land(rt, server(event));
    }
}
